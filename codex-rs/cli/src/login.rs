//! CLI login commands and their direct-user observability surfaces.
//!
//! The TUI path already installs a broader tracing stack with feedback, OpenTelemetry, and other
//! interactive-session layers. Direct `codex login` intentionally does less: it preserves the
//! existing stderr/browser UX and adds only a small file-backed tracing layer for login-specific
//! targets. Keeping that setup local avoids pulling the TUI's session-oriented logging machinery
//! into a one-shot CLI command while still producing a durable `codex-login.log` artifact that
//! support can request from users.

use codex_cloud_config::ConfigServerLoginMethod;
use codex_core::config::Config;
use codex_division::auth::BrowserLogin;
use codex_division::auth::DeviceLogin;
use codex_division::auth::DivisionAuth;
use codex_division::auth::DivisionAuthEndpoints;
use codex_division::auth::DivisionPlan;
use codex_core::config::edit::ConfigEdit;
use codex_core::config::edit::ConfigEditsBuilder;
use codex_login::AuthManager;
use codex_login::WorkloadIdentityAccount;
use codex_login::is_workload_identity_selected;
use codex_login::login_with_api_key;
use codex_login::logout_with_revoke;
use codex_mcp::ema_auth_scope;
use codex_protocol::auth::AuthMode;
use codex_protocol::config_types::ForcedLoginMethod;
use codex_rmcp_client::EnterpriseOAuthCredentialGuard;
use codex_utils_cli::CliConfigOverrides;
use std::fs::OpenOptions;
use std::io::IsTerminal;
use std::io::Read;
use std::path::Path;
use tracing_appender::non_blocking;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::Layer;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

const API_KEY_LOGIN_DISABLED_MESSAGE: &str = "API key login is disabled by this workspace.";
const LOGIN_SUCCESS_MESSAGE: &str = "Successfully logged in";
const API_KEY_AUTHENTICATION_NOTICE: &str = "Authentication is checked when you send a request.";
const DEFAULT_LOGIN_LOG_FILTER: &str = "codex_cli=info,codex_core=info,codex_login=info,codex_division=info,codex_otel::auth_storage=warn";

/// Installs a small file-backed tracing layer for direct `codex login` flows.
///
/// This deliberately duplicates a narrow slice of the TUI logging setup instead of reusing it
/// wholesale. The TUI stack includes session-oriented layers that are valuable for interactive
/// runs but unnecessary for a one-shot login command. Keeping the direct CLI path local lets this
/// command produce a durable `codex-login.log` artifact without coupling it to the TUI's broader
/// telemetry and feedback initialization.
fn init_login_file_logging(config: &Config) -> Option<WorkerGuard> {
    let log_dir = match codex_core::config::log_dir(config) {
        Ok(log_dir) => log_dir,
        Err(err) => {
            eprintln!("Warning: failed to resolve login log directory: {err}");
            return None;
        }
    };

    if let Err(err) = std::fs::create_dir_all(&log_dir) {
        eprintln!(
            "Warning: failed to create login log directory {}: {err}",
            log_dir.display()
        );
        return None;
    }

    let mut log_file_opts = OpenOptions::new();
    log_file_opts.create(true).append(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        log_file_opts.mode(0o600);
    }

    let log_path = log_dir.join("codex-login.log");
    let log_file = match log_file_opts.open(&log_path) {
        Ok(log_file) => log_file,
        Err(err) => {
            eprintln!(
                "Warning: failed to open login log file {}: {err}",
                log_path.display()
            );
            return None;
        }
    };

    let (non_blocking, guard) = non_blocking(log_file);
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOGIN_LOG_FILTER));
    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(non_blocking)
        .with_target(true)
        .with_ansi(false)
        .with_filter(env_filter);

    // Direct `codex login` otherwise relies on ephemeral stderr and browser output.
    // Persist the same login targets to a file so support can inspect auth failures
    // without reproducing them through TUI or app-server.
    if let Err(err) = tracing_subscriber::registry().with(file_layer).try_init() {
        eprintln!(
            "Warning: failed to initialize login log file {}: {err}",
            log_path.display()
        );
        return None;
    }

    Some(guard)
}

/// Signs into the config server if needed, then reloads configuration.
async fn sign_in_to_config_server_and_reload_config(
    config: &mut Config,
    cli_config_overrides: &CliConfigOverrides,
    method: ConfigServerLoginMethod,
) -> std::io::Result<()> {
    let requirements = config.config_layer_stack.requirements_toml();
    let network = codex_app_server::in_process::EmbeddedNetworkPolicy::load(
        &codex_config::LoaderOverrides::default(),
    )
    .await;
    let bootstrap_auth = network.bind_bootstrap_auth(config.auth_config());
    let auth_route_config = bootstrap_auth.auth_route_config.clone();
    let resolution = codex_cloud_config::ensure_config_server_login(
        bootstrap_auth,
        requirements,
        async move |_| method,
    )
    .await?;
    *config = crate::cloud_config::load_config_with_resolution(
        cli_config_overrides,
        Default::default(),
        resolution.as_ref(),
    )
    .await
    .map_err(|error| std::io::Error::other(format!("{error:#}")))?;
    network.activate(config);
    config.application_auth_route_config = Some(auth_route_config);
    Ok(())
}

fn finish_login(result: std::io::Result<()>) -> ! {
    match result {
        Ok(_) => {
            eprintln!("{LOGIN_SUCCESS_MESSAGE}");
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("Error logging in: {e}");
            std::process::exit(1);
        }
    }
}

/// Signs in with a Division account on the Division website.
///
/// By default this opens the browser and waits for the website to redirect back to a loopback
/// server (`http://127.0.0.1:<port>/division-auth/callback`). With `device_code`, it prints a code
/// to enter on the website instead, for machines without a local browser.
pub async fn run_login_with_division(
    cli_config_overrides: CliConfigOverrides,
    device_code: bool,
) -> ! {
    let config = load_config_or_exit(cli_config_overrides).await;
    let _login_log_guard = init_login_file_logging(&config);
    let codex_home = config.codex_home.to_path_buf();
    let endpoints = DivisionAuthEndpoints::from_env();
    tracing::info!(device_code, "starting Division login flow");

    let result = if device_code {
        run_division_device_login(endpoints).await
    } else {
        run_division_browser_login(endpoints).await
    };
    let auth = match result {
        Ok(auth) => auth,
        Err(err) => {
            eprintln!("Error logging in: {err}");
            std::process::exit(1);
        }
    };
    if let Err(err) = codex_division::auth::save_auth(&codex_home, &auth) {
        eprintln!("Error saving Division credentials: {err}");
        std::process::exit(1);
    }
    eprintln!("{LOGIN_SUCCESS_MESSAGE} as {}", division_account_label(&auth));
    std::process::exit(0);
}

async fn run_division_browser_login(
    endpoints: DivisionAuthEndpoints,
) -> codex_division::auth::Result<DivisionAuth> {
    let login = BrowserLogin::start(endpoints)?;
    let url = login.login_url().to_string();
    let opened = webbrowser::open(&url).is_ok();
    if opened {
        eprintln!("Opening the Division sign-in page in your browser.");
    }
    eprintln!(
        "If your browser did not open, open this URL to sign in:\n\n{url}\n\nOn a remote or headless machine? Use `orchestra login --device-auth` instead."
    );
    run_blocking(move || login.wait_blocking()).await
}

async fn run_division_device_login(
    endpoints: DivisionAuthEndpoints,
) -> codex_division::auth::Result<DivisionAuth> {
    let login = run_blocking(move || DeviceLogin::start_blocking(endpoints)).await?;
    eprintln!(
        "Open this page in any browser and sign in with your Division account:\n\n  {}\n\nThen enter this code:\n\n  {}\n\n(Or open {} directly.)\nWaiting for approval...",
        login.verification_uri, login.user_code, login.verification_uri_complete
    );
    run_blocking(move || login.wait_blocking()).await
}

async fn run_blocking<T: Send + 'static>(
    f: impl FnOnce() -> codex_division::auth::Result<T> + Send + 'static,
) -> codex_division::auth::Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| codex_division::auth::DivisionAuthError::Cancelled)?
}

fn division_account_label(auth: &DivisionAuth) -> String {
    let plan = match auth.plan {
        DivisionPlan::Free => "Free",
        DivisionPlan::Plus => "Plus",
    };
    let who = if auth.email.is_empty() {
        auth.user_id.as_str()
    } else {
        auth.email.as_str()
    };
    format!("{who} (Division {plan})")
}

pub async fn run_login_with_api_key(
    cli_config_overrides: CliConfigOverrides,
    api_key: String,
) -> ! {
    let config = load_managed_login_config_or_exit(cli_config_overrides).await;
    let _login_log_guard = init_login_file_logging(&config);
    tracing::info!("starting api key login flow");

    if !config
        .auth_config()
        .is_login_method_allowed(ForcedLoginMethod::Api)
    {
        eprintln!("{API_KEY_LOGIN_DISABLED_MESSAGE}");
        std::process::exit(1);
    }

    match login_with_api_key(
        &config.codex_home,
        &api_key,
        config.cli_auth_credentials_store_mode,
        config.auth_keyring_backend_kind(),
    ) {
        Ok(_) => {
            eprintln!("API key saved. {API_KEY_AUTHENTICATION_NOTICE}");
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("Error logging in: {e}");
            std::process::exit(1);
        }
    }
}

pub fn read_api_key_from_stdin() -> String {
    read_stdin_secret(
        "--with-api-key expects the API key on stdin. Try piping it, e.g. `printenv OPENAI_API_KEY | codex login --with-api-key`.",
        "Reading API key from stdin...",
        "No API key provided via stdin.",
    )
}

fn read_stdin_secret(terminal_message: &str, reading_message: &str, empty_message: &str) -> String {
    let mut stdin = std::io::stdin();

    if stdin.is_terminal() {
        eprintln!("{terminal_message}");
        std::process::exit(1);
    }

    eprintln!("{reading_message}");

    let mut buffer = String::new();
    if let Err(err) = stdin.read_to_string(&mut buffer) {
        eprintln!("Failed to read stdin: {err}");
        std::process::exit(1);
    }

    let secret = buffer.trim().to_string();
    if secret.is_empty() {
        eprintln!("{empty_message}");
        std::process::exit(1);
    }

    secret
}

pub async fn run_login_status(cli_config_overrides: CliConfigOverrides) -> ! {
    let config = load_config_or_exit(cli_config_overrides).await;

    match codex_division::auth::load_auth(&config.codex_home) {
        Ok(Some(auth)) => {
            eprintln!(
                "Logged in using Division account - {}",
                division_account_label(&auth)
            );
            std::process::exit(0);
        }
        Ok(None) => {}
        Err(err) => {
            eprintln!("Error reading Division credentials: {err}");
            std::process::exit(1);
        }
    }

    if is_workload_identity_selected() {
        match AuthManager::shared_from_config(&config, /*enable_codex_api_key_env*/ false).await {
            Ok(manager) => {
                eprintln!(
                    "{}",
                    workload_identity_status(manager.workload_identity_account())
                );
                std::process::exit(0);
            }
            Err(err) => {
                eprintln!("Error checking login status: {err}");
                std::process::exit(1);
            }
        }
    }

    let auth_config = config.auth_config();
    match auth_config
        .load_auth(/*enable_codex_api_key_env*/ false)
        .await
    {
        Ok(Some(auth)) => match auth.auth_mode() {
            AuthMode::ApiKey => match auth.get_token() {
                Ok(api_key) => {
                    eprintln!("API key configured - {}", safe_format_key(&api_key));
                    eprintln!("{API_KEY_AUTHENTICATION_NOTICE}");
                    std::process::exit(0);
                }
                Err(e) => {
                    eprintln!("Unexpected error retrieving API key: {e}");
                    std::process::exit(1);
                }
            },
            AuthMode::Chatgpt | AuthMode::ChatgptAuthTokens => {
                eprintln!("Logged in using ChatGPT");
                std::process::exit(0);
            }
            AuthMode::Headers => {
                unreachable!("header auth cannot be loaded from auth storage")
            }
            AuthMode::AgentIdentity => {
                eprintln!("Logged in using access token");
                std::process::exit(0);
            }
            AuthMode::PersonalAccessToken => {
                eprintln!("Logged in using personal access token");
                std::process::exit(0);
            }
            AuthMode::BedrockApiKey => {
                eprintln!("Logged in using Amazon Bedrock API key");
                std::process::exit(0);
            }
            AuthMode::BedrockAccessKeys => {
                eprintln!("Logged in using Amazon Bedrock AWS access keys");
                std::process::exit(0);
            }
        },
        Ok(None) => {
            eprintln!("Not logged in");
            std::process::exit(1);
        }
        Err(err) => {
            eprintln!("Error checking login status: {err}");
            std::process::exit(1);
        }
    }
}

fn workload_identity_status(account: Option<WorkloadIdentityAccount>) -> String {
    let mut lines = vec!["Logged in using workload identity".to_string()];
    match account {
        Some(WorkloadIdentityAccount::Chatgpt {
            principal_id,
            workspace_id,
            email,
        }) => {
            lines.push(format!("ChatGPT principal ID: {principal_id}"));
            lines.push(format!("Workspace ID: {workspace_id}"));
            if let Some(email) = email {
                lines.push(format!("Account email: {email}"));
            }
        }
        Some(WorkloadIdentityAccount::Api {
            service_account_id,
            project_id,
        }) => {
            lines.push(format!("API service account ID: {service_account_id}"));
            lines.push(format!("API project ID: {project_id}"));
        }
        None => {}
    }
    lines.join("\n")
}

async fn logout_config_server(
    config: &Config,
    loader_overrides: &codex_config::LoaderOverrides,
) -> std::io::Result<bool> {
    let network = codex_app_server::in_process::EmbeddedNetworkPolicy::load(loader_overrides).await;
    match codex_cloud_config::managed_config_auth_manager(
        network.bind_bootstrap_auth(config.auth_config()),
        config.config_layer_stack.requirements_toml(),
    )
    .await?
    {
        Some((_, Some(manager))) => {
            let _attempt = manager.try_start_login()?;
            manager.logout().await
        }
        Some((_, None)) | None => Ok(false),
    }
}

pub async fn run_logout(cli_config_overrides: CliConfigOverrides) -> ! {
    let config = load_config_or_exit(cli_config_overrides).await;
    let auth_route_config = config.auth_route_config();
    let config_server_logout = if config
        .config_layer_stack
        .requirements_toml()
        .requires_remote_config()
    {
        logout_config_server(&config, &Default::default()).await
    } else {
        Ok(false)
    };
    if let Err(error) = &config_server_logout
        && error
            .get_ref()
            .and_then(|source| source.downcast_ref::<codex_login::OAuthSessionError>())
            == Some(&codex_login::OAuthSessionError::LoginInProgress)
    {
        eprintln!("Error logging out: {error}");
        std::process::exit(1);
    }

    // Cleanup is independent of the current feature gate. Retain the grant lock
    // through account removal so another process cannot commit a late login.
    let enterprise_guard = async {
        let Some(profile) = &config.mcp_enterprise_managed_auth else {
            return Ok::<_, anyhow::Error>(None);
        };
        let auth = config
            .auth_config()
            .load_auth(/*enable_codex_api_key_env*/ false)
            .await?;
        let Some(scope) = ema_auth_scope(auth.as_ref()) else {
            return Ok(None);
        };
        EnterpriseOAuthCredentialGuard::acquire_for_logout(
            &profile.idp.credential_name(&scope),
            &profile.idp.issuer,
            config.mcp_oauth_credentials_store_mode,
            config.auth_keyring_backend_kind(),
        )
        .await
    }
    .await;
    let cleanup_failed = match &enterprise_guard {
        Ok(Some(guard)) => guard.delete_tokens().is_err(),
        Ok(None) => false,
        Err(_) => true,
    };
    if cleanup_failed {
        eprintln!("Warning: failed to remove enterprise authorization; continuing account logout");
    }

    let logged_out = match logout_with_revoke(
        &config.codex_home,
        config.cli_auth_credentials_store_mode,
        config.auth_keyring_backend_kind(),
        &auth_route_config,
    )
    .await
    {
        Ok(logged_out) => logged_out,
        Err(err) => {
            eprintln!("Error logging out: {err}");
            std::process::exit(1);
        }
    };
    drop(enterprise_guard);

    let division_logged_out = match codex_division::auth::load_auth(&config.codex_home) {
        Ok(Some(auth)) => {
            let endpoints = DivisionAuthEndpoints::from_env();
            // Best-effort revocation; the local credentials are removed either way.
            let _ = tokio::task::spawn_blocking(move || {
                codex_division::auth::sign_out_blocking(&endpoints, &auth)
            })
            .await;
            match codex_division::auth::delete_auth(&config.codex_home) {
                Ok(removed) => removed,
                Err(err) => {
                    eprintln!("Error removing Division credentials: {err}");
                    std::process::exit(1);
                }
            }
        }
        Ok(None) => false,
        Err(_) => codex_division::auth::delete_auth(&config.codex_home).unwrap_or(false),
    };

    let cleared_bedrock_config =
        if let Some(paths) = ConfigEditsBuilder::bedrock_provider_config_paths_to_clear(&config) {
            let edits = paths
                .into_iter()
                .map(|segments| ConfigEdit::ClearPath { segments });
            if let Err(err) = ConfigEditsBuilder::for_config(&config)
                .with_edits(edits)
                .apply()
                .await
            {
                eprintln!("Error clearing Amazon Bedrock configuration after logout: {err}");
                std::process::exit(1);
            }
            true
        } else {
            false
        };

    let config_server_logged_out = match config_server_logout {
        Ok(removed) => removed,
        Err(error) => {
            eprintln!("Error logging out: {error}");
            std::process::exit(1);
        }
    };
    if logged_out || division_logged_out || config_server_logged_out || cleared_bedrock_config {
        eprintln!("Successfully logged out");
    } else {
        eprintln!("Not logged in");
    }
    std::process::exit(0);
}

async fn load_managed_login_config_or_exit(cli_config_overrides: CliConfigOverrides) -> Config {
    let mut config = load_config_or_exit(cli_config_overrides.clone()).await;
    if config
        .config_layer_stack
        .requirements_toml()
        .requires_remote_config()
        && let Err(error) = sign_in_to_config_server_and_reload_config(
            &mut config,
            &cli_config_overrides,
            ConfigServerLoginMethod::Browser,
        )
        .await
    {
        finish_login(Err(error));
    }
    config
}

async fn load_config_or_exit(cli_config_overrides: CliConfigOverrides) -> Config {
    let cli_overrides = match cli_config_overrides.parse_overrides() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("Error parsing -c overrides: {e}");
            std::process::exit(1);
        }
    };

    match Config::load_with_cli_overrides(cli_overrides).await {
        Ok(config) => match config.auth_config().validate() {
            Ok(()) => config,
            Err(e) => {
                eprintln!("Error loading configuration: {e}");
                std::process::exit(1);
            }
        },
        Err(e) => {
            eprintln!("Error loading configuration: {e}");
            std::process::exit(1);
        }
    }
}

fn safe_format_key(key: &str) -> String {
    if key.len() <= 13 {
        return "***".to_string();
    }
    let prefix = &key[..8];
    let suffix = &key[key.len() - 5..];
    format!("{prefix}***{suffix}")
}

#[cfg(test)]
#[path = "login_status_tests.rs"]
mod status_tests;

#[cfg(test)]
#[path = "login_storage_tests.rs"]
mod storage_tests;

#[cfg(test)]
mod tests {
    use codex_config::LoaderOverrides;
        use codex_core::config::ConfigBuilder;
        use codex_login::OAuthDeviceCodePrompt;
    use codex_login::load_auth_dot_json;
    use codex_login::login_with_api_key;
    use pretty_assertions::assert_eq;
    use std::io::ErrorKind;
    use std::net::TcpListener;
    use tempfile::tempdir;

    use super::clear_existing_auth_before_login;
    use super::config_server_device_code_message;
    use super::logout_config_server;
    use super::safe_format_key;

    #[test]
    fn config_server_device_code_prompt_shows_verification_url_and_code() {
        insta::assert_snapshot!(codex_cloud_config::config_server_sign_in_message("https://login.example/authorize"), @"To sign in to the config server, open https://login.example/authorize");
        let prompt = OAuthDeviceCodePrompt {
            verification_uri: "https://login.example/device"
                .parse()
                .expect("valid verification URL"),
            user_code: "ABCD-EFGH".into(),
        };
        insta::assert_snapshot!(config_server_device_code_message(&prompt), @"To sign in to the config server, open https://login.example/device and enter code ABCD-EFGH.");
    }

    #[tokio::test]
    async fn logout_config_server_rejects_an_in_progress_first_login() -> anyhow::Result<()> {
        let home = tempdir()?;
        let requirements_path = home.path().join("requirements.toml");
        std::fs::write(
            &requirements_path,
            r#"
[config_server]
base_url = "https://config.example.test"
[config_server.oauth]
authorization_url = "https://login.example.test/authorize"
token_url = "https://login.example.test/token"
client_id = "cli"
"#,
        )?;
        let overrides = LoaderOverrides {
            system_requirements_path: Some(requirements_path),
            ignore_project_config: true,
            ..LoaderOverrides::without_managed_config_for_tests()
        };
        let config = ConfigBuilder::default()
            .codex_home(home.path().to_path_buf())
            .loader_overrides(overrides.clone())
            .build()
            .await?;
        let network = codex_app_server::in_process::EmbeddedNetworkPolicy::load(&overrides).await;
        let (_, manager) = codex_cloud_config::managed_config_auth_manager(
            network.bind_bootstrap_auth(config.auth_config()),
            config.config_layer_stack.requirements_toml(),
        )
        .await?
        .expect("config server");
        let _attempt = manager.as_ref().unwrap().try_start_login()?;

        let error = logout_config_server(&config, &overrides)
            .await
            .expect_err("first login still owns the grant reservation");
        assert_eq!(error.kind(), ErrorKind::WouldBlock);
        Ok(())
    }

    #[tokio::test]
    async fn logout_config_server_respects_local_network_policy() -> anyhow::Result<()> {
        let home = tempdir()?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let requirements_path = home.path().join("requirements.toml");
        std::fs::write(
            &requirements_path,
            format!(
                r#"
[config_server]
base_url = "https://{address}"

[application.network.domains]
"127.0.0.1" = "deny"
"#,
            ),
        )?;
        let overrides = LoaderOverrides {
            system_requirements_path: Some(requirements_path),
            ignore_project_config: true,
            ..LoaderOverrides::without_managed_config_for_tests()
        };
        let config = ConfigBuilder::default()
            .codex_home(home.path().to_path_buf())
            .loader_overrides(overrides.clone())
            .build()
            .await?;

        let error = logout_config_server(&config, &overrides)
            .await
            .expect_err("logout discovery should fail for a denied destination");
        assert_eq!(error.to_string(), "OAuth discovery failed");

        assert_eq!(
            listener
                .accept()
                .expect_err("logout discovery connected to a denied destination")
                .kind(),
            ErrorKind::WouldBlock
        );
        Ok(())
    }

    #[tokio::test]
    async fn clears_existing_auth_before_login() {
        let codex_home = tempdir().expect("create temporary Codex home");
        login_with_api_key(
            codex_home.path(),
            "sk-existing",
            AuthCredentialsStoreMode::File,
            AuthKeyringBackendKind::default(),
        )
        .expect("save existing auth");

        clear_existing_auth_before_login(
            codex_home.path(),
            AuthCredentialsStoreMode::File,
            AuthKeyringBackendKind::default(),
            &codex_login::test_support::transport_default_auth_route_config(),
        )
        .await;

        let auth = load_auth_dot_json(
            codex_home.path(),
            AuthCredentialsStoreMode::File,
            AuthKeyringBackendKind::default(),
        )
        .expect("load auth after cleanup");
        assert_eq!(auth, None);
    }

    #[test]
    fn formats_long_key() {
        let key = "sk-proj-1234567890ABCDE";
        assert_eq!(safe_format_key(key), "sk-proj-***ABCDE");
    }

    #[test]
    fn short_key_returns_stars() {
        let key = "sk-proj-12345";
        assert_eq!(safe_format_key(key), "***");
    }
}
