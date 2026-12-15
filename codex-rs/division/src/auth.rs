//! Division account sign-in for the CLI.
//!
//! Sign-in happens on the Division website, the same way the Orchestra IDE does it:
//!
//! 1. The CLI starts a loopback server on `127.0.0.1` and opens
//!    `<website>/orchestra/login?state=...&redirect_uri=http://127.0.0.1:<port>/division-auth/callback`.
//! 2. The user signs in on the website and approves "Orchestra にログイン".
//! 3. The website redirects the browser to the loopback `redirect_uri` with `state` and a
//!    one-time `token_hash`.
//! 4. The CLI checks `state`, then redeems `token_hash` with Supabase (`/auth/v1/verify`,
//!    `type=magiclink`) for its own session.
//!
//! When the browser runs on another machine, [`DeviceLogin`] uses the website's device-code
//! endpoints instead and yields the same `token_hash`.
//!
//! The resulting credentials are stored in `$CODEX_HOME/division_auth.json`.

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use std::time::Instant;

use rand::RngCore;
use serde::Deserialize;
use serde::Serialize;
use tiny_http::Header;
use tiny_http::Response;
use tiny_http::Server;
use url::Url;

/// Public Division (Supabase) settings, shared with the Orchestra IDE.
/// The anon key is public; access is enforced by Supabase Row Level Security.
pub const DIVISION_SUPABASE_URL: &str = "https://wmhrbhcnxglvqwvnbxlt.supabase.co";
pub const DIVISION_SUPABASE_ANON_KEY: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJzdXBhYmFzZSIsInJlZiI6IndtaHJiaGNueGdsdnF3dm5ieGx0Iiwicm9sZSI6ImFub24iLCJpYXQiOjE3NzU3OTg1MDAsImV4cCI6MjA5MTM3NDUwMH0.4qjCIOjFwm4XnmtqZN_N0zcZlhjGc2GQ4-x7ygMa3hM";
/// The Division website, where sign-in happens.
pub const DIVISION_WEBSITE_URL: &str = "https://division.he-ro.io";
/// The Division API.
pub const DIVISION_API_BASE_URL: &str = "https://api.division.he-ro.io";

/// Path of the loopback callback. The website only redirects to loopback URLs.
pub const CALLBACK_PATH: &str = "/division-auth/callback";
/// File under `CODEX_HOME` that holds the Division credentials.
pub const AUTH_FILE_NAME: &str = "division_auth.json";

const LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Endpoints used for sign-in. [`DivisionAuthEndpoints::default`] points at production;
/// the `ORCHESTRA_DIVISION_WEBSITE_URL`, `ORCHESTRA_DIVISION_SUPABASE_URL`,
/// `ORCHESTRA_DIVISION_SUPABASE_ANON_KEY` and `ORCHESTRA_DIVISION_API_URL` variables override it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DivisionAuthEndpoints {
    pub website_url: String,
    pub supabase_url: String,
    pub supabase_anon_key: String,
    pub api_base_url: String,
}

impl Default for DivisionAuthEndpoints {
    fn default() -> Self {
        Self {
            website_url: DIVISION_WEBSITE_URL.to_string(),
            supabase_url: DIVISION_SUPABASE_URL.to_string(),
            supabase_anon_key: DIVISION_SUPABASE_ANON_KEY.to_string(),
            api_base_url: DIVISION_API_BASE_URL.to_string(),
        }
    }
}

impl DivisionAuthEndpoints {
    pub fn from_env() -> Self {
        let default = Self::default();
        let var = |name: &str, fallback: String| {
            std::env::var(name)
                .ok()
                .map(|value| value.trim().trim_end_matches('/').to_string())
                .filter(|value| !value.is_empty())
                .unwrap_or(fallback)
        };
        Self {
            website_url: var("ORCHESTRA_DIVISION_WEBSITE_URL", default.website_url),
            supabase_url: var("ORCHESTRA_DIVISION_SUPABASE_URL", default.supabase_url),
            supabase_anon_key: var(
                "ORCHESTRA_DIVISION_SUPABASE_ANON_KEY",
                default.supabase_anon_key,
            ),
            api_base_url: var("ORCHESTRA_DIVISION_API_URL", default.api_base_url),
        }
    }
}

/// Division plan of the signed-in account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DivisionPlan {
    #[default]
    Free,
    Plus,
}

impl DivisionPlan {
    /// Maps `profiles.plan`. Every paid tier (Orchestra Plus, Pro and Max)
    /// unlocks the same features, so they all count as [`DivisionPlan::Plus`].
    pub fn from_profile_plan(plan: Option<&str>) -> Self {
        match plan {
            Some("plus" | "orchestra_plus" | "orchestra_pro" | "orchestra_max") => Self::Plus,
            _ => Self::Free,
        }
    }
}

/// Credentials stored in `division_auth.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DivisionAuth {
    pub user_id: String,
    pub email: String,
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds at which `access_token` expires, when Supabase reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub plan: DivisionPlan,
    /// Division API key (`ak_...`). Only set for Plus accounts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Whether the Division API has accepted `api_key` once.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub api_key_verified: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum DivisionAuthError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("Division への通信に失敗しました: {0}")]
    Http(#[from] reqwest::Error),
    #[error("ログインに失敗しました: {0}")]
    Rejected(String),
    #[error("ログインがタイムアウトしました。もう一度お試しください。")]
    TimedOut,
    #[error("ログインがキャンセルされました。")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, DivisionAuthError>;

/// Path of the Division credentials file under `codex_home`.
pub fn auth_file_path(codex_home: &Path) -> PathBuf {
    codex_home.join(AUTH_FILE_NAME)
}

/// Reads stored Division credentials. Returns `Ok(None)` when not signed in.
pub fn load_auth(codex_home: &Path) -> io::Result<Option<DivisionAuth>> {
    let path = auth_file_path(codex_home);
    match std::fs::read_to_string(&path) {
        Ok(contents) => serde_json::from_str(&contents)
            .map(Some)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Writes Division credentials, readable only by the current user.
pub fn save_auth(codex_home: &Path, auth: &DivisionAuth) -> io::Result<()> {
    std::fs::create_dir_all(codex_home)?;
    let path = auth_file_path(codex_home);
    let json = serde_json::to_string_pretty(auth).map_err(io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        std::io::Write::write_all(&mut file, json.as_bytes())?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, &path)
}

/// Removes stored Division credentials. Returns whether a file was removed.
pub fn delete_auth(codex_home: &Path) -> io::Result<bool> {
    match std::fs::remove_file(auth_file_path(codex_home)) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

fn generate_state() -> String {
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A pending browser sign-in: the loopback server is listening and the login URL is ready.
pub struct BrowserLogin {
    server: Server,
    state: String,
    login_url: String,
    endpoints: DivisionAuthEndpoints,
}

impl BrowserLogin {
    /// Binds the loopback server on an ephemeral port and builds the login URL.
    pub fn start(endpoints: DivisionAuthEndpoints) -> Result<Self> {
        let server = Server::http("127.0.0.1:0").map_err(|err| {
            DivisionAuthError::Io(io::Error::other(format!(
                "ローカルのログインサーバーを起動できませんでした: {err}"
            )))
        })?;
        let port = match server.server_addr().to_ip() {
            Some(SocketAddr::V4(addr)) => addr.port(),
            Some(SocketAddr::V6(addr)) => addr.port(),
            None => {
                return Err(DivisionAuthError::Io(io::Error::other(
                    "ローカルのログインサーバーのポートを取得できませんでした",
                )));
            }
        };
        let state = generate_state();
        let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
        let login_url = build_login_url(&endpoints.website_url, &state, &redirect_uri)?;
        Ok(Self {
            server,
            state,
            login_url,
            endpoints,
        })
    }

    /// The URL to open in the browser.
    pub fn login_url(&self) -> &str {
        &self.login_url
    }

    /// Blocks until the website redirects back, then redeems the token.
    /// Must run on a blocking thread (e.g. `tokio::task::spawn_blocking`).
    pub fn wait_blocking(self) -> Result<DivisionAuth> {
        let token_hash = self.wait_for_token_hash()?;
        redeem_token_hash_blocking(&self.endpoints, &token_hash)
    }

    fn wait_for_token_hash(&self) -> Result<String> {
        let deadline = Instant::now() + LOGIN_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(DivisionAuthError::TimedOut);
            }
            let Some(request) = self.server.recv_timeout(remaining)? else {
                return Err(DivisionAuthError::TimedOut);
            };
            match parse_callback(request.url(), &self.state) {
                CallbackOutcome::Token(token_hash) => {
                    respond_html(request, 200, SUCCESS_PAGE);
                    return Ok(token_hash);
                }
                CallbackOutcome::Denied(message) => {
                    respond_html(request, 400, &failure_page(&message));
                    return Err(DivisionAuthError::Rejected(message));
                }
                CallbackOutcome::Ignore => {
                    respond_html(request, 404, "Not Found");
                }
            }
        }
    }
}

fn build_login_url(website_url: &str, state: &str, redirect_uri: &str) -> Result<String> {
    let mut url = Url::parse(&format!(
        "{}/orchestra/login",
        website_url.trim_end_matches('/')
    ))
    .map_err(|err| DivisionAuthError::Io(io::Error::new(io::ErrorKind::InvalidInput, err)))?;
    url.query_pairs_mut()
        .append_pair("state", state)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("client", "cli");
    Ok(url.into())
}

#[derive(Debug, PartialEq, Eq)]
enum CallbackOutcome {
    Token(String),
    Denied(String),
    Ignore,
}

/// Checks a request path against the callback path and the expected state.
/// Requests that do not carry our state (favicon, stale tabs, forged links) are ignored.
fn parse_callback(request_url: &str, expected_state: &str) -> CallbackOutcome {
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{request_url}")) else {
        return CallbackOutcome::Ignore;
    };
    if url.path() != CALLBACK_PATH {
        return CallbackOutcome::Ignore;
    }
    let mut state = None;
    let mut token_hash = None;
    let mut error = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "state" => state = Some(value.into_owned()),
            "token_hash" => token_hash = Some(value.into_owned()),
            "error" | "error_description" => error = Some(value.into_owned()),
            _ => {}
        }
    }
    if state.as_deref() != Some(expected_state) {
        return CallbackOutcome::Ignore;
    }
    match (token_hash, error) {
        (Some(token_hash), _) if !token_hash.is_empty() => CallbackOutcome::Token(token_hash),
        (_, Some(error)) => CallbackOutcome::Denied(error),
        _ => CallbackOutcome::Denied("トークンが含まれていませんでした。".to_string()),
    }
}

fn respond_html(request: tiny_http::Request, status: u16, body: &str) {
    let mut response = Response::from_string(body).with_status_code(status);
    if let Ok(header) = Header::from_bytes("Content-Type", "text/html; charset=utf-8") {
        response = response.with_header(header);
    }
    let _ = request.respond(response);
}

const SUCCESS_PAGE: &str = "<!DOCTYPE html><html lang=\"ja\"><head><meta charset=\"utf-8\"><title>Orchestra CLI</title></head>\
<body style=\"font-family:sans-serif;text-align:center;padding-top:4rem\">\
<h1>Orchestra CLI にログインしました</h1><p>このタブは閉じてターミナルに戻ってください。</p></body></html>";

fn failure_page(message: &str) -> String {
    let escaped = message
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        "<!DOCTYPE html><html lang=\"ja\"><head><meta charset=\"utf-8\"><title>Orchestra CLI</title></head>\
<body style=\"font-family:sans-serif;text-align:center;padding-top:4rem\">\
<h1>ログインできませんでした</h1><p>{escaped}</p></body></html>"
    )
}

/// A device-code sign-in, for when the browser is on another machine.
pub struct DeviceLogin {
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: String,
    device_code: String,
    interval: Duration,
    expires_at: Instant,
    endpoints: DivisionAuthEndpoints,
}

#[derive(Deserialize)]
struct DeviceStartResponse {
    device_code: Option<String>,
    user_code: Option<String>,
    verification_uri: Option<String>,
    verification_uri_complete: Option<String>,
    expires_in: Option<u64>,
    interval: Option<u64>,
    error_description: Option<String>,
}

#[derive(Deserialize)]
struct DevicePollResponse {
    token_hash: Option<String>,
    error: Option<String>,
}

fn http_client() -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .user_agent(concat!("orchestra-cli/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

impl DeviceLogin {
    /// Requests a device code from the website. Blocking.
    pub fn start_blocking(endpoints: DivisionAuthEndpoints) -> Result<Self> {
        let response = http_client()?
            .post(format!(
                "{}/api/orchestra/device/start",
                endpoints.website_url
            ))
            .send()?;
        let ok = response.status().is_success();
        let json: DeviceStartResponse = response.json()?;
        match (ok, json.device_code, json.user_code, json.verification_uri) {
            (true, Some(device_code), Some(user_code), Some(verification_uri)) => Ok(Self {
                verification_uri_complete: json
                    .verification_uri_complete
                    .unwrap_or_else(|| verification_uri.clone()),
                user_code,
                verification_uri,
                device_code,
                interval: Duration::from_secs(json.interval.unwrap_or(5).max(1)),
                expires_at: Instant::now() + Duration::from_secs(json.expires_in.unwrap_or(600)),
                endpoints,
            }),
            _ => Err(DivisionAuthError::Rejected(
                json.error_description
                    .unwrap_or_else(|| "ログインコードを発行できませんでした。".to_string()),
            )),
        }
    }

    /// Polls until the code is approved, then redeems the token. Blocking.
    pub fn wait_blocking(self) -> Result<DivisionAuth> {
        let client = http_client()?;
        let mut interval = self.interval;
        loop {
            std::thread::sleep(interval);
            if Instant::now() >= self.expires_at {
                return Err(DivisionAuthError::TimedOut);
            }
            let poll = client
                .post(format!(
                    "{}/api/orchestra/device/poll",
                    self.endpoints.website_url
                ))
                .json(&serde_json::json!({ "device_code": self.device_code }))
                .send()
                .and_then(reqwest::blocking::Response::json::<DevicePollResponse>);
            let poll = match poll {
                Ok(poll) => poll,
                // Transient network errors: try again on the next tick.
                Err(_) => continue,
            };
            if let Some(token_hash) = poll.token_hash {
                return redeem_token_hash_blocking(&self.endpoints, &token_hash);
            }
            match poll.error.as_deref() {
                Some("authorization_pending") => {}
                Some("slow_down") => interval += Duration::from_secs(5),
                Some("access_denied") => {
                    return Err(DivisionAuthError::Rejected(
                        "ブラウザでログインが拒否されました。".to_string(),
                    ));
                }
                Some("expired_token") => return Err(DivisionAuthError::TimedOut),
                _ => {
                    return Err(DivisionAuthError::Rejected(
                        "ログインに失敗しました。もう一度お試しください。".to_string(),
                    ));
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct SupabaseSession {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_at: Option<i64>,
    user: Option<SupabaseUser>,
    msg: Option<String>,
    error_description: Option<String>,
    message: Option<String>,
}

#[derive(Deserialize)]
struct SupabaseUser {
    id: String,
    email: Option<String>,
}

#[derive(Deserialize)]
struct ProfileRow {
    plan: Option<String>,
    division_api_key: Option<String>,
}

#[derive(Deserialize)]
struct ApiKeyRow {
    key: Option<String>,
}

/// Redeems a one-time `token_hash` for a Supabase session, then loads the plan and API key.
pub fn redeem_token_hash_blocking(
    endpoints: &DivisionAuthEndpoints,
    token_hash: &str,
) -> Result<DivisionAuth> {
    let client = http_client()?;
    let response = client
        .post(format!("{}/auth/v1/verify", endpoints.supabase_url))
        .header("apikey", &endpoints.supabase_anon_key)
        .json(&serde_json::json!({ "type": "magiclink", "token_hash": token_hash }))
        .send()?;
    let session = session_from_response(response)?;
    finish_session_blocking(&client, endpoints, session)
}

/// Exchanges a refresh token for a new session (e.g. when the access token has expired).
pub fn refresh_blocking(
    endpoints: &DivisionAuthEndpoints,
    auth: &DivisionAuth,
) -> Result<DivisionAuth> {
    let client = http_client()?;
    let response = client
        .post(format!(
            "{}/auth/v1/token?grant_type=refresh_token",
            endpoints.supabase_url
        ))
        .header("apikey", &endpoints.supabase_anon_key)
        .json(&serde_json::json!({ "refresh_token": auth.refresh_token }))
        .send()?;
    let session = session_from_response(response)?;
    finish_session_blocking(&client, endpoints, session)
}

/// Refresh the access token when it expires within this many seconds.
const REFRESH_MARGIN_SECS: i64 = 10 * 60;

/// Returns a bearer token for the Division API from the saved credentials.
///
/// The Division API key is preferred because it does not expire. A key that has
/// not been used yet is checked against the API first: a key the API does not
/// know (for example a stale one copied from the profile) is dropped from the
/// saved credentials, and the session token is used instead. Otherwise the
/// Supabase access token is used, refreshed and saved first when it is about
/// to expire. Returns `Ok(None)` when no Division account is signed in.
pub fn bearer_token_blocking(
    codex_home: &Path,
    endpoints: &DivisionAuthEndpoints,
) -> Result<Option<String>> {
    let Some(mut auth) = load_auth(codex_home)? else {
        return Ok(None);
    };
    if let Some(api_key) = auth.api_key.clone().filter(|key| !key.is_empty()) {
        if auth.api_key_verified {
            return Ok(Some(api_key));
        }
        match check_api_key_blocking(endpoints, &api_key) {
            ApiKeyCheck::Accepted => {
                auth.api_key_verified = true;
                save_auth(codex_home, &auth)?;
                return Ok(Some(api_key));
            }
            // The API could not be asked: use the key and check it next time.
            ApiKeyCheck::Unknown => return Ok(Some(api_key)),
            ApiKeyCheck::Rejected => {
                auth.api_key = None;
                auth.api_key_verified = false;
                save_auth(codex_home, &auth)?;
                return session_token_blocking(codex_home, endpoints, auth, Some(&api_key))
                    .map(Some);
            }
        }
    }
    session_token_blocking(codex_home, endpoints, auth, None).map(Some)
}

/// The Supabase access token, refreshed and saved first when it is about to expire.
fn session_token_blocking(
    codex_home: &Path,
    endpoints: &DivisionAuthEndpoints,
    auth: DivisionAuth,
    rejected_api_key: Option<&str>,
) -> Result<String> {
    if !access_token_expiring(&auth, now_unix()) {
        return Ok(auth.access_token);
    }
    let mut refreshed = refresh_blocking(endpoints, &auth)?;
    // A refresh looks the API key up again; keep a key the API rejected out.
    if refreshed.api_key.is_some() && refreshed.api_key.as_deref() == rejected_api_key {
        refreshed.api_key = None;
    }
    let token = refreshed.access_token.clone();
    save_auth(codex_home, &refreshed)?;
    Ok(token)
}

enum ApiKeyCheck {
    Accepted,
    Rejected,
    Unknown,
}

/// Asks the Division API whether it knows `api_key`, with `GET /api/projects`,
/// which answers 401 to a key that is not in its key table.
fn check_api_key_blocking(endpoints: &DivisionAuthEndpoints, api_key: &str) -> ApiKeyCheck {
    let Ok(client) = http_client() else {
        return ApiKeyCheck::Unknown;
    };
    let response = client
        .get(format!(
            "{}/api/projects",
            endpoints.api_base_url.trim_end_matches('/')
        ))
        .bearer_auth(api_key)
        .send();
    match response {
        Ok(response) if response.status().is_success() => ApiKeyCheck::Accepted,
        Ok(response) if response.status() == reqwest::StatusCode::UNAUTHORIZED => {
            ApiKeyCheck::Rejected
        }
        _ => ApiKeyCheck::Unknown,
    }
}

fn access_token_expiring(auth: &DivisionAuth, now: i64) -> bool {
    // Without an expiry, refresh: Supabase access tokens last an hour.
    auth.expires_at
        .is_none_or(|expires_at| expires_at - now <= REFRESH_MARGIN_SECS)
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// Best-effort sign-out of the stored session on Supabase.
pub fn sign_out_blocking(endpoints: &DivisionAuthEndpoints, auth: &DivisionAuth) -> Result<()> {
    http_client()?
        .post(format!("{}/auth/v1/logout", endpoints.supabase_url))
        .header("apikey", &endpoints.supabase_anon_key)
        .bearer_auth(&auth.access_token)
        .send()?;
    Ok(())
}

fn session_from_response(response: reqwest::blocking::Response) -> Result<SupabaseSession> {
    let ok = response.status().is_success();
    let session: SupabaseSession = response.json()?;
    if !ok || session.access_token.is_none() || session.user.is_none() {
        let message = session
            .error_description
            .or(session.msg)
            .or(session.message)
            .unwrap_or_else(|| "Supabase セッションを取得できませんでした。".to_string());
        return Err(DivisionAuthError::Rejected(message));
    }
    Ok(session)
}

fn finish_session_blocking(
    client: &reqwest::blocking::Client,
    endpoints: &DivisionAuthEndpoints,
    session: SupabaseSession,
) -> Result<DivisionAuth> {
    let (Some(access_token), Some(user)) = (session.access_token, session.user) else {
        return Err(DivisionAuthError::Rejected(
            "Supabase セッションを取得できませんでした。".to_string(),
        ));
    };
    let (plan, profile_api_key) =
        fetch_plan_and_api_key(client, endpoints, &user.id, &access_token);
    let mut api_key = None;
    // As in the IDE, only Plus accounts get a Division API key. The API checks keys
    // against its key table, so a key from there wins over the profile's copy.
    if plan == DivisionPlan::Plus {
        match fetch_or_create_api_key(client, endpoints, &user.id, &access_token) {
            Ok(key) => api_key = Some(key),
            Err(_) if profile_api_key.is_some() => api_key = profile_api_key,
            Err(err) => eprintln!(
                "警告: Division API キーを取得できませんでした ({err})。セッショントークンで接続しますが、API に拒否される場合があります。"
            ),
        }
    } else if plan == DivisionPlan::Free {
        eprintln!(
            "注意: Free プランのため Division API キーは発行されません。API がキーを必須とする場合、リクエストは 401 になります。"
        );
    }
    Ok(DivisionAuth {
        user_id: user.id,
        email: user.email.unwrap_or_default(),
        access_token,
        refresh_token: session.refresh_token.unwrap_or_default(),
        expires_at: session.expires_at,
        plan,
        api_key,
        api_key_verified: false,
    })
}

fn fetch_plan_and_api_key(
    client: &reqwest::blocking::Client,
    endpoints: &DivisionAuthEndpoints,
    user_id: &str,
    access_token: &str,
) -> (DivisionPlan, Option<String>) {
    let rows = client
        .get(format!("{}/rest/v1/profiles", endpoints.supabase_url))
        .query(&[
            ("select", "plan,division_api_key".to_string()),
            ("id", format!("eq.{user_id}")),
        ])
        .header("apikey", &endpoints.supabase_anon_key)
        .bearer_auth(access_token)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .and_then(reqwest::blocking::Response::json::<Vec<ProfileRow>>);
    let Some(row) = rows.ok().and_then(|rows| rows.into_iter().next()) else {
        return (DivisionPlan::Free, None);
    };
    let plan = DivisionPlan::from_profile_plan(row.plan.as_deref());
    (plan, row.division_api_key.filter(|key| !key.is_empty()))
}

fn fetch_or_create_api_key(
    client: &reqwest::blocking::Client,
    endpoints: &DivisionAuthEndpoints,
    user_id: &str,
    access_token: &str,
) -> Result<String> {
    let existing = client
        .get(format!("{}/rest/v1/ApiKey", endpoints.supabase_url))
        .query(&[
            ("select", "key".to_string()),
            ("userId", format!("eq.{user_id}")),
            ("revoked", "eq.false".to_string()),
            ("order", "createdAt.desc".to_string()),
            ("limit", "1".to_string()),
        ])
        .header("apikey", &endpoints.supabase_anon_key)
        .bearer_auth(access_token)
        .send()?
        .error_for_status()?
        .json::<Vec<ApiKeyRow>>()?;
    if let Some(key) = existing.into_iter().find_map(|row| row.key) {
        return Ok(key);
    }
    let created = client
        .post(format!("{}/api/api-keys", endpoints.api_base_url))
        .bearer_auth(access_token)
        .json(&serde_json::json!({ "name": "orchestra-cli" }))
        .send()?
        .error_for_status()?
        .json::<ApiKeyRow>()?;
    created.key.ok_or_else(|| {
        DivisionAuthError::Rejected("Division API がキーを返しませんでした。".into())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn login_url_carries_state_and_loopback_redirect() {
        let url = build_login_url(
            "https://division.example/",
            "abc123",
            "http://127.0.0.1:4242/division-auth/callback",
        )
        .unwrap();
        assert_eq!(
            url,
            "https://division.example/orchestra/login?state=abc123&redirect_uri=http%3A%2F%2F127.0.0.1%3A4242%2Fdivision-auth%2Fcallback&client=cli"
        );
    }

    #[test]
    fn callback_requires_matching_state() {
        assert_eq!(
            parse_callback("/division-auth/callback?state=s1&token_hash=t1", "s1"),
            CallbackOutcome::Token("t1".to_string())
        );
        assert_eq!(
            parse_callback("/division-auth/callback?state=other&token_hash=t1", "s1"),
            CallbackOutcome::Ignore
        );
        assert_eq!(
            parse_callback("/favicon.ico", "s1"),
            CallbackOutcome::Ignore
        );
        assert_eq!(
            parse_callback("/division-auth/callback?state=s1&error=access_denied", "s1"),
            CallbackOutcome::Denied("access_denied".to_string())
        );
    }

    #[test]
    fn state_is_long_enough_for_the_website() {
        let state = generate_state();
        assert_eq!(state.len(), 48);
        assert!(state.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn every_paid_tier_counts_as_plus() {
        for plan in ["plus", "orchestra_plus", "orchestra_pro", "orchestra_max"] {
            assert_eq!(
                DivisionPlan::from_profile_plan(Some(plan)),
                DivisionPlan::Plus
            );
        }
        for plan in [None, Some("free"), Some("")] {
            assert_eq!(DivisionPlan::from_profile_plan(plan), DivisionPlan::Free);
        }
    }

    fn sample_auth(expires_at: Option<i64>, api_key: Option<&str>) -> DivisionAuth {
        DivisionAuth {
            user_id: "u".into(),
            email: "e@example.com".into(),
            access_token: "access".into(),
            refresh_token: "refresh".into(),
            expires_at,
            plan: DivisionPlan::Plus,
            api_key: api_key.map(str::to_string),
            api_key_verified: false,
        }
    }

    /// A one-request fake Division API answering `status`; returns its base URL.
    fn fake_api(status: u16) -> String {
        let server = Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr().to_ip().unwrap());
        std::thread::spawn(move || {
            if let Ok(request) = server.recv() {
                let _ = request.respond(Response::from_string("{}").with_status_code(status));
            }
        });
        url
    }

    #[test]
    fn rejected_api_key_is_dropped_for_the_session_token() {
        let dir = tempfile::tempdir().unwrap();
        let endpoints = DivisionAuthEndpoints {
            supabase_url: "http://127.0.0.1:9".into(),
            api_base_url: fake_api(401),
            ..DivisionAuthEndpoints::default()
        };
        save_auth(
            dir.path(),
            &sample_auth(Some(now_unix() + 3600), Some("ak_stale")),
        )
        .unwrap();
        assert_eq!(
            bearer_token_blocking(dir.path(), &endpoints).unwrap(),
            Some("access".to_string())
        );
        let saved = load_auth(dir.path()).unwrap().unwrap();
        assert_eq!(saved.api_key, None);
        assert!(!saved.api_key_verified);
    }

    #[test]
    fn accepted_api_key_is_checked_once() {
        let dir = tempfile::tempdir().unwrap();
        let endpoints = DivisionAuthEndpoints {
            supabase_url: "http://127.0.0.1:9".into(),
            api_base_url: fake_api(200),
            ..DivisionAuthEndpoints::default()
        };
        save_auth(dir.path(), &sample_auth(Some(1), Some("ak_good"))).unwrap();
        assert_eq!(
            bearer_token_blocking(dir.path(), &endpoints).unwrap(),
            Some("ak_good".to_string())
        );
        assert!(load_auth(dir.path()).unwrap().unwrap().api_key_verified);
        // The fake API is gone now: a verified key needs no second check.
        let offline = DivisionAuthEndpoints {
            api_base_url: "http://127.0.0.1:9".into(),
            ..endpoints
        };
        assert_eq!(
            bearer_token_blocking(dir.path(), &offline).unwrap(),
            Some("ak_good".to_string())
        );
    }

    #[test]
    fn access_token_is_refreshed_shortly_before_expiry() {
        let now = 1_000_000;
        assert!(!access_token_expiring(
            &sample_auth(Some(now + 3600), None),
            now
        ));
        assert!(access_token_expiring(
            &sample_auth(Some(now + 60), None),
            now
        ));
        assert!(access_token_expiring(
            &sample_auth(Some(now - 1), None),
            now
        ));
        assert!(access_token_expiring(&sample_auth(None, None), now));
    }

    #[test]
    fn bearer_token_prefers_api_key_then_fresh_access_token() {
        let dir = tempfile::tempdir().unwrap();
        // Unreachable endpoints: none of these cases may need a refresh, and an
        // API key that cannot be checked is still used.
        let endpoints = DivisionAuthEndpoints {
            supabase_url: "http://127.0.0.1:9".into(),
            api_base_url: "http://127.0.0.1:9".into(),
            ..DivisionAuthEndpoints::default()
        };
        assert_eq!(bearer_token_blocking(dir.path(), &endpoints).unwrap(), None);

        save_auth(dir.path(), &sample_auth(Some(1), Some("ak_key"))).unwrap();
        assert_eq!(
            bearer_token_blocking(dir.path(), &endpoints).unwrap(),
            Some("ak_key".to_string())
        );

        save_auth(dir.path(), &sample_auth(Some(now_unix() + 3600), None)).unwrap();
        assert_eq!(
            bearer_token_blocking(dir.path(), &endpoints).unwrap(),
            Some("access".to_string())
        );
    }

    #[test]
    fn auth_round_trips_through_file() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_auth(dir.path()).unwrap(), None);
        let auth = DivisionAuth {
            user_id: "u".into(),
            email: "e@example.com".into(),
            access_token: "a".into(),
            refresh_token: "r".into(),
            expires_at: Some(1),
            plan: DivisionPlan::Plus,
            api_key: Some("ak_x".into()),
            api_key_verified: true,
        };
        save_auth(dir.path(), &auth).unwrap();
        assert_eq!(load_auth(dir.path()).unwrap(), Some(auth));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(auth_file_path(dir.path()))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(delete_auth(dir.path()).unwrap());
        assert!(!delete_auth(dir.path()).unwrap());
    }

    #[test]
    fn browser_login_round_trip_through_loopback() {
        let login = BrowserLogin::start(DivisionAuthEndpoints::default()).unwrap();
        let url = Url::parse(login.login_url()).unwrap();
        let pairs: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        let redirect = Url::parse(&pairs["redirect_uri"]).unwrap();
        assert_eq!(redirect.host_str(), Some("127.0.0.1"));
        let callback = format!("{redirect}?state={}&token_hash=tok", pairs["state"]);
        let handle = std::thread::spawn(move || {
            // A stray request first, then the real callback.
            let _ = reqwest::blocking::get(format!(
                "http://127.0.0.1:{}/favicon.ico",
                redirect.port().unwrap()
            ));
            reqwest::blocking::get(callback).unwrap().status()
        });
        assert_eq!(login.wait_for_token_hash().unwrap(), "tok");
        assert_eq!(handle.join().unwrap(), 200);
    }
}
