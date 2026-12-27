//! `orchestra division`: Division projects and models, and running a request with them.

use std::io::IsTerminal;
use std::io::Read;
use std::io::Write;
use std::path::PathBuf;

use clap::Args;
use clap::Parser;
use codex_division::apply::ApplyOutcome;
use codex_division::auth::DivisionAuthEndpoints;
use codex_division::models::DivisionModel;
use codex_division::orchestrate::CommandPolicy;
use codex_division::orchestrate::RunEvent;
use codex_division::orchestrate::RunObserver;
use codex_division::orchestrate::RunOptions;
use codex_division::projects::DivisionProject;
use codex_division::projects::SelectedProject;

/// Run requests as a Division Project: the project's agents split the work,
/// each role runs on the Division API, and a reviewer checks the result.
#[derive(Debug, Parser)]
pub struct DivisionCli {
    #[command(subcommand)]
    command: DivisionSubcommand,
}

#[derive(Debug, clap::Subcommand)]
enum DivisionSubcommand {
    /// List the Division projects of your account.
    Projects,

    /// Choose the project that `orchestra division run` uses.
    Use {
        /// Project ID or name.
        project: String,
    },

    /// List the models that can run a request on their own.
    Models,

    /// Run a request as a Division Project, or with one model, in the current folder.
    Run(DivisionRunArgs),
}

#[derive(Debug, Args)]
struct DivisionRunArgs {
    /// The request. Read from stdin when omitted.
    prompt: Option<String>,

    /// Project ID or name. Defaults to the one chosen with `orchestra division use`.
    #[arg(long, short = 'p')]
    project: Option<String>,

    /// Run with this model alone instead of a project (ID or name).
    #[arg(long, short = 'm', conflicts_with = "project")]
    model: Option<String>,

    /// The folder the agents read and change. Defaults to the current folder.
    #[arg(long = "cd", short = 'C', value_name = "DIR")]
    cwd: Option<PathBuf>,

    /// Preview the proposed code and commands without writing files or running commands.
    #[arg(long)]
    no_apply: bool,

    /// Run the agents' commands without asking.
    #[arg(long, conflicts_with_all = ["no_commands", "no_apply"])]
    run_commands: bool,

    /// Never run the agents' commands.
    #[arg(long)]
    no_commands: bool,
}

fn exit_with(message: impl std::fmt::Display) -> ! {
    eprintln!("{message}");
    std::process::exit(1);
}

fn codex_home() -> PathBuf {
    match codex_core::config::find_codex_home() {
        Ok(path) => path.to_path_buf(),
        Err(err) => exit_with(format!("Could not find CODEX_HOME: {err}")),
    }
}

fn bearer_token(codex_home: &std::path::Path, endpoints: &DivisionAuthEndpoints) -> String {
    match codex_division::auth::bearer_token_blocking(codex_home, endpoints) {
        Ok(Some(token)) => token,
        Ok(None) => exit_with("Not logged in to Division. Run `orchestra login` first."),
        Err(err) => exit_with(format!(
            "Could not get a Division token: {err}. Run `orchestra login` again."
        )),
    }
}

fn list_projects(endpoints: &DivisionAuthEndpoints, token: &str) -> Vec<DivisionProject> {
    match codex_division::projects::list_projects_blocking(&endpoints.api_base_url, token) {
        Ok(projects) => projects,
        Err(err) => exit_with(format!("Could not list your Division projects: {err}")),
    }
}

fn list_models(endpoints: &DivisionAuthEndpoints, token: &str) -> Vec<DivisionModel> {
    match codex_division::models::list_models_blocking(&endpoints.api_base_url, token) {
        Ok(models) => models,
        Err(err) => exit_with(format!("Could not list the Division models: {err}")),
    }
}

/// The project named by `--project`, the chosen one, or the most recent one.
fn project_for_run(
    query: Option<&str>,
    codex_home: &std::path::Path,
    endpoints: &DivisionAuthEndpoints,
    token: &str,
) -> SelectedProject {
    match query {
        Some(query) => {
            let projects = list_projects(endpoints, token);
            let project = find_or_exit(&projects, query);
            SelectedProject {
                id: project.id.clone(),
                name: project.display_name().to_string(),
            }
        }
        None => match codex_division::projects::load_selected_project(codex_home) {
            Ok(Some(project)) => project,
            Ok(None) => {
                let projects = list_projects(endpoints, token);
                let Some(latest) = projects.first() else {
                    exit_with(format!(
                        "Your Division account has no projects. Create one on {}.",
                        endpoints.website_url
                    ));
                };
                eprintln!(
                    "No project chosen; using your most recent one. Choose with `orchestra division use`."
                );
                SelectedProject {
                    id: latest.id.clone(),
                    name: latest.display_name().to_string(),
                }
            }
            Err(err) => exit_with(format!("Could not read the chosen project: {err}")),
        },
    }
}

fn find_or_exit<'a>(projects: &'a [DivisionProject], query: &str) -> &'a DivisionProject {
    codex_division::projects::find_project(projects, query).unwrap_or_else(|| {
        exit_with(format!(
            "No Division project matches \"{query}\". Run `orchestra division projects` to see yours."
        ))
    })
}

pub async fn run_division_command(cli: DivisionCli) -> ! {
    let result = tokio::task::spawn_blocking(move || run_blocking(cli)).await;
    match result {
        Ok(code) => std::process::exit(code),
        Err(err) => exit_with(err),
    }
}

fn run_blocking(cli: DivisionCli) -> i32 {
    let codex_home = codex_home();
    let endpoints = DivisionAuthEndpoints::from_env();
    match cli.command {
        DivisionSubcommand::Projects => {
            let token = bearer_token(&codex_home, &endpoints);
            let projects = list_projects(&endpoints, &token);
            if projects.is_empty() {
                println!(
                    "Your Division account has no projects. Create one on {}.",
                    endpoints.website_url
                );
                return 0;
            }
            let selected = codex_division::projects::load_selected_project(&codex_home)
                .ok()
                .flatten()
                .map(|p| p.id);
            for project in &projects {
                let mark = if selected.as_deref() == Some(project.id.as_str()) {
                    "*"
                } else {
                    " "
                };
                println!("{mark} {}  {}", project.display_name(), project.id);
            }
            if selected.is_none() {
                println!("\nChoose one with `orchestra division use <name or ID>`.");
            }
            0
        }
        DivisionSubcommand::Use { project } => {
            let token = bearer_token(&codex_home, &endpoints);
            let projects = list_projects(&endpoints, &token);
            let project = find_or_exit(&projects, &project);
            let selected = SelectedProject {
                id: project.id.clone(),
                name: project.display_name().to_string(),
            };
            if let Err(err) =
                codex_division::projects::save_selected_project(&codex_home, &selected)
            {
                exit_with(format!("Could not save the project: {err}"));
            }
            // The TUI would otherwise keep opening with the single model chosen there.
            if let Err(err) = codex_division::models::save_selected_model(&codex_home, None) {
                exit_with(format!("Could not clear the chosen model: {err}"));
            }
            println!("Division project: {} ({})", selected.name, selected.id);
            0
        }
        DivisionSubcommand::Models => {
            let token = bearer_token(&codex_home, &endpoints);
            for model in list_models(&endpoints, &token) {
                println!("{}  {} ({})", model.id, model.name, model.provider);
            }
            0
        }
        DivisionSubcommand::Run(args) => run_project(args, &codex_home, &endpoints),
    }
}

fn read_prompt(prompt: Option<String>) -> String {
    let prompt = match prompt {
        Some(prompt) => prompt,
        None if std::io::stdin().is_terminal() => {
            exit_with("Give a request, for example: orchestra division run \"Add a login page\"")
        }
        None => {
            let mut text = String::new();
            if let Err(err) = std::io::stdin().read_to_string(&mut text) {
                exit_with(format!("Could not read the request from stdin: {err}"));
            }
            text
        }
    };
    let prompt = prompt.trim().to_string();
    if prompt.is_empty() {
        exit_with("The request is empty.");
    }
    prompt
}

fn run_project(
    args: DivisionRunArgs,
    codex_home: &std::path::Path,
    endpoints: &DivisionAuthEndpoints,
) -> i32 {
    let prompt = read_prompt(args.prompt);
    let workspace = match args.cwd {
        Some(dir) => dir,
        None => std::env::current_dir().unwrap_or_else(|err| exit_with(err)),
    };
    let workspace = std::fs::canonicalize(&workspace)
        .unwrap_or_else(|err| exit_with(format!("Cannot open {}: {err}", workspace.display())));
    let token = bearer_token(codex_home, endpoints);

    let model = args.model.map(|query| {
        let models = list_models(endpoints, &token);
        codex_division::models::find_model(&models, &query)
            .cloned()
            .unwrap_or_else(|| {
                exit_with(format!(
                    "No Division model matches \"{query}\". Run `orchestra division models` to see them."
                ))
            })
    });
    let project = model
        .is_none()
        .then(|| project_for_run(args.project.as_deref(), codex_home, endpoints, &token));

    let interactive = std::io::stdin().is_terminal();
    let commands = if args.no_commands {
        CommandPolicy::Skip
    } else if args.run_commands {
        CommandPolicy::Run
    } else if interactive {
        CommandPolicy::Ask
    } else {
        CommandPolicy::Skip
    };
    match (&model, &project) {
        (Some(model), _) => eprintln!("Model: {} ({})", model.name, model.id),
        (None, Some(project)) => {
            eprintln!("Division project: {} ({})", project.name, project.id);
        }
        (None, None) => {}
    }
    eprintln!("Folder: {}", workspace.display());
    let options = RunOptions {
        api_base_url: endpoints.api_base_url.clone(),
        token,
        project_id: project.map(|project| project.id).unwrap_or_default(),
        workspace,
        input: prompt,
        apply_changes: !args.no_apply,
        commands,
    };
    let mut printer = Printer::default();
    let result = match &model {
        Some(model) => {
            codex_division::models::run_model_blocking(&options, model, &[], &mut printer)
        }
        None => codex_division::orchestrate::run_blocking(&options, &mut printer),
    };
    match result {
        Ok(summary) => {
            println!();
            if !summary.succeeded() {
                eprintln!(
                    "Failed steps: {}/{}. Failed commands: {}/{}.",
                    summary.failed_steps,
                    summary.steps,
                    summary.failed_commands(),
                    summary.commands.len()
                );
                1
            } else {
                0
            }
        }
        Err(err) => {
            println!();
            eprintln!("The run failed: {err}");
            1
        }
    }
}

struct Printer {
    at_line_start: bool,
}

impl Default for Printer {
    fn default() -> Self {
        Self {
            at_line_start: true,
        }
    }
}

impl Printer {
    fn line(&mut self, text: impl std::fmt::Display) {
        if !self.at_line_start {
            println!();
        }
        println!("{text}");
        self.at_line_start = true;
    }
}

impl RunObserver for Printer {
    fn event(&mut self, event: RunEvent) {
        match event {
            RunEvent::WorkspaceRead { paths, files } => {
                self.line(format!(
                    "Read {paths} files from the folder ({files} with their text)."
                ));
            }
            RunEvent::Planned {
                steps,
                from_workflow,
            } => {
                let source = if from_workflow {
                    "The project's workflow"
                } else {
                    "The leader's plan"
                };
                self.line(format!("\n{source}:"));
                for (i, step) in steps.iter().enumerate() {
                    self.line(format!("  {}. {} — {}", i + 1, step.role, step.title));
                }
            }
            RunEvent::StepStarted {
                number,
                total,
                role,
                title,
            } => {
                self.line(format!("\n── {number}/{total} {role} — {title} ──"));
            }
            RunEvent::Text(text) => {
                print!("{text}");
                let _ = std::io::stdout().flush();
                self.at_line_start = text.ends_with('\n');
            }
            RunEvent::StepFinished { number, error } => {
                if let Some(error) = error {
                    self.line(format!("Step {number} failed: {error}"));
                }
            }
            RunEvent::FilesApplied(results) => {
                for result in results {
                    let outcome = match result.outcome {
                        ApplyOutcome::Created => "created".to_string(),
                        ApplyOutcome::Overwritten => "overwritten".to_string(),
                        ApplyOutcome::Edited => "edited".to_string(),
                        ApplyOutcome::Skipped(reason) => format!("not changed ({reason})"),
                    };
                    self.line(format!("  {}: {outcome}", result.path));
                }
            }
            RunEvent::CommandSkipped(command) => {
                self.line(format!("Not run: {command}"));
            }
            RunEvent::CommandStarted(command) => {
                self.line(format!("$ {command}"));
            }
            RunEvent::CommandFinished(result) => {
                if !result.output.is_empty() {
                    self.line(result.output.trim_end());
                }
                let status = if result.timed_out {
                    "timed out".to_string()
                } else {
                    match result.exit_code {
                        Some(code) => format!("exit {code}"),
                        None => "did not finish".to_string(),
                    }
                };
                self.line(format!("({status})"));
            }
        }
    }

    fn approve_command(&mut self, command: &str) -> bool {
        self.line(format!("\nThe agents want to run:\n  {command}"));
        print!("Run it? [y/N] ");
        let _ = std::io::stdout().flush();
        let mut answer = String::new();
        if std::io::stdin().read_line(&mut answer).is_err() {
            return false;
        }
        self.at_line_start = true;
        matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_cannot_force_command_execution() {
        let args = ["division", "run", "update files", "--no-apply"];
        assert!(DivisionCli::try_parse_from(args).is_ok());
        let err =
            DivisionCli::try_parse_from(args.into_iter().chain(["--run-commands"])).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }
}
