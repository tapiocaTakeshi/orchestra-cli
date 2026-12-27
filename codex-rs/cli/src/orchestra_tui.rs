//! `orchestra orchestra`: a full-screen TUI that runs requests as a Division Project or
//! with a single model.
//!
//! The screen shows the conversation, a project's plan on its left and the request box
//! at the bottom, whose border names the folder and what runs the request. Each run happens on a worker thread; its
//! [`RunEvent`]s reach the UI through a channel, and command approvals come back
//! through a reply channel.
//!
//! Ctrl+R (or `--remote-control`) turns on remote control through the Division relay
//! ([`codex_division::remote`]): the screen is mirrored to a pairing URL, and requests and
//! approvals sent from that page run here as if they had been typed.

mod theme;

use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::Sender;
use std::time::Duration;
use std::time::Instant;

use clap::Args;
use codex_division::apply::ApplyOutcome;
use codex_division::auth::DivisionAuthEndpoints;
use codex_division::models::DivisionModel;
use codex_division::models::ModelTurn;
use codex_division::orchestrate::CommandPolicy;
use codex_division::orchestrate::RunEvent;
use codex_division::orchestrate::RunObserver;
use codex_division::orchestrate::RunOptions;
use codex_division::orchestrate::RunSummary;
use codex_division::projects::DivisionProject;
use codex_division::projects::SelectedProject;
use codex_division::remote::RemoteCommand;
use codex_division::remote::RemoteEvent;
use codex_division::remote::RemoteLink;
use codex_division::remote::RemoteSessionInfo;
use codex_division::remote::RemoteStep;
use crossterm::event::Event;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;
use crossterm::execute;
use crossterm::terminal::EnterAlternateScreen;
use crossterm::terminal::LeaveAlternateScreen;
use crossterm::terminal::disable_raw_mode;
use crossterm::terminal::enable_raw_mode;
use ratatui::Frame;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Constraint;
use ratatui::layout::Layout;
use ratatui::layout::Margin;
use ratatui::layout::Position;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::style::Style;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Block;
use ratatui::widgets::Borders;
use ratatui::widgets::Clear;
use ratatui::widgets::List;
use ratatui::widgets::ListItem;
use ratatui::widgets::ListState;
use ratatui::widgets::Paragraph;
use ratatui::widgets::Wrap;

use theme::Theme;

const MAX_INPUT_ROWS: usize = 6;
const SPINNER: [&str; 8] = ["⣾", "⣽", "⣻", "⢿", "⡿", "⣟", "⣯", "⣷"];

/// Open the Orchestra TUI: run requests as a Division Project or with one model in this folder.
#[derive(Debug, Args)]
pub struct OrchestraTuiArgs {
    /// Project ID or name. Defaults to the one chosen with `orchestra division use`.
    #[arg(long, short = 'p')]
    pub project: Option<String>,

    /// Run with this model alone instead of a project (ID or name, such as `grok-4.7`).
    /// `orchestra division models` lists them.
    #[arg(long, short = 'm', conflicts_with = "project")]
    pub model: Option<String>,

    /// The folder the agents read and change. Defaults to the current folder.
    #[arg(long = "cd", short = 'C', value_name = "DIR")]
    pub cwd: Option<PathBuf>,

    /// Turn on remote control at start: show a URL to run requests here from a phone or
    /// another PC (through Division). Ctrl+R turns it on and off in the TUI.
    #[arg(long = "remote-control")]
    pub remote_control: bool,
}

pub async fn run_orchestra_tui(args: OrchestraTuiArgs) -> ! {
    let result = tokio::task::spawn_blocking(move || run_blocking(args)).await;
    match result {
        Ok(Ok(())) => std::process::exit(0),
        Ok(Err(message)) => {
            eprintln!("{message}");
            std::process::exit(1);
        }
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(1);
        }
    }
}

fn run_blocking(args: OrchestraTuiArgs) -> Result<(), String> {
    let codex_home = codex_core::config::find_codex_home()
        .map_err(|err| format!("Could not find CODEX_HOME: {err}"))?
        .to_path_buf();
    let endpoints = DivisionAuthEndpoints::from_env();
    let workspace = match args.cwd {
        Some(dir) => dir,
        None => std::env::current_dir().map_err(|err| err.to_string())?,
    };
    let workspace = std::fs::canonicalize(&workspace)
        .map_err(|err| format!("Cannot open {}: {err}", workspace.display()))?;

    // Sign-in and what runs the requests are resolved before the screen opens, so errors print normally.
    let token = bearer_token(&codex_home, &endpoints)?;
    let target = resolve_target(
        &codex_home,
        &endpoints,
        &token,
        args.project.as_deref(),
        args.model.as_deref(),
    )?;

    let mut app = App::new(codex_home, endpoints, workspace, target);
    if args.remote_control {
        app.toggle_remote();
    }
    let mut terminal = TerminalGuard::enter().map_err(|err| err.to_string())?;
    let result = app.run(&mut terminal.terminal);
    drop(terminal);
    result.map_err(|err| err.to_string())
}

fn bearer_token(codex_home: &Path, endpoints: &DivisionAuthEndpoints) -> Result<String, String> {
    match codex_division::auth::bearer_token_blocking(codex_home, endpoints) {
        Ok(Some(token)) => Ok(token),
        Ok(None) => Err("Not logged in to Division. Run `orchestra login` first.".to_string()),
        Err(err) => Err(format!(
            "Could not get a Division token: {err}. Run `orchestra login` again."
        )),
    }
}

fn list_projects(
    endpoints: &DivisionAuthEndpoints,
    token: &str,
) -> Result<Vec<DivisionProject>, String> {
    codex_division::projects::list_projects_blocking(&endpoints.api_base_url, token)
        .map_err(|err| format!("Could not list your Division projects: {err}"))
}

fn selected(project: &DivisionProject) -> SelectedProject {
    SelectedProject {
        id: project.id.clone(),
        name: project.display_name().to_string(),
    }
}

/// What runs a request.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Project(SelectedProject),
    Model(DivisionModel),
}

impl Target {
    fn name(&self) -> &str {
        match self {
            Target::Project(project) => &project.name,
            Target::Model(model) => &model.name,
        }
    }

    fn detail(&self) -> &str {
        match self {
            Target::Project(_) => "Division Project",
            Target::Model(model) => &model.provider,
        }
    }

    /// Remembers the choice for the next start.
    fn save(&self, codex_home: &Path) -> io::Result<()> {
        match self {
            Target::Project(project) => {
                codex_division::projects::save_selected_project(codex_home, project)?;
                codex_division::models::save_selected_model(codex_home, None)
            }
            Target::Model(model) => {
                codex_division::models::save_selected_model(codex_home, Some(model))
            }
        }
    }
}

fn list_models(
    endpoints: &DivisionAuthEndpoints,
    token: &str,
) -> Result<Vec<DivisionModel>, String> {
    codex_division::models::list_models_blocking(&endpoints.api_base_url, token)
        .map_err(|err| format!("Could not list the Division models: {err}"))
}

fn resolve_target(
    codex_home: &Path,
    endpoints: &DivisionAuthEndpoints,
    token: &str,
    project: Option<&str>,
    model: Option<&str>,
) -> Result<Target, String> {
    if let Some(query) = model {
        let models = list_models(endpoints, token)?;
        return codex_division::models::find_model(&models, query)
            .cloned()
            .map(Target::Model)
            .ok_or_else(|| {
                format!(
                    "No Division model matches \"{query}\". Run `orchestra division models` to see them."
                )
            });
    }
    if project.is_none() {
        match codex_division::models::load_selected_model(codex_home) {
            Ok(Some(model)) => return Ok(Target::Model(model)),
            Ok(None) => {}
            Err(err) => return Err(format!("Could not read the chosen model: {err}")),
        }
    }
    resolve_project(codex_home, endpoints, token, project).map(Target::Project)
}

fn resolve_project(
    codex_home: &Path,
    endpoints: &DivisionAuthEndpoints,
    token: &str,
    query: Option<&str>,
) -> Result<SelectedProject, String> {
    if let Some(query) = query {
        let projects = list_projects(endpoints, token)?;
        return codex_division::projects::find_project(&projects, query)
            .map(selected)
            .ok_or_else(|| {
                format!(
                    "No Division project matches \"{query}\". Run `orchestra division projects` to see yours."
                )
            });
    }
    match codex_division::projects::load_selected_project(codex_home) {
        Ok(Some(project)) => Ok(project),
        Ok(None) => {
            let projects = list_projects(endpoints, token)?;
            projects.first().map(selected).ok_or_else(|| {
                format!(
                    "Your Division account has no projects. Create one on {}, or run with one model: `orchestra orchestra --model <ID>` (`orchestra division models` lists them).",
                    endpoints.website_url
                )
            })
        }
        Err(err) => Err(format!("Could not read the chosen project: {err}")),
    }
}

type Term = Terminal<CrosstermBackend<io::Stdout>>;

/// Restores the terminal on drop, including when the UI returns early with an error.
struct TerminalGuard {
    terminal: Term,
}

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(stdout, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(err);
        }
        let terminal = Terminal::new(CrosstermBackend::new(stdout))?;
        Ok(Self { terminal })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
    }
}

/// Messages from the worker thread to the UI.
enum WorkerMsg {
    Event(RunEvent),
    Approve {
        command: String,
        reply: Sender<bool>,
    },
    Finished(Result<RunSummary, String>),
}

struct ChannelObserver {
    tx: Sender<WorkerMsg>,
}

impl RunObserver for ChannelObserver {
    fn event(&mut self, event: RunEvent) {
        let _ = self.tx.send(WorkerMsg::Event(event));
    }

    fn approve_command(&mut self, command: &str) -> bool {
        let (reply, answer) = mpsc::channel();
        if self
            .tx
            .send(WorkerMsg::Approve {
                command: command.to_string(),
                reply,
            })
            .is_err()
        {
            return false;
        }
        answer.recv().unwrap_or(false)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepStatus {
    Pending,
    Running,
    Done,
    Failed,
}

impl StepStatus {
    fn name(self) -> &'static str {
        match self {
            StepStatus::Pending => "pending",
            StepStatus::Running => "running",
            StepStatus::Done => "done",
            StepStatus::Failed => "failed",
        }
    }
}

struct Step {
    role: String,
    title: String,
    status: StepStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineKind {
    Text,
    Info,
    Heading,
    Command,
    Error,
    User,
}

impl LineKind {
    fn name(self) -> &'static str {
        match self {
            LineKind::Text => "text",
            LineKind::Info => "info",
            LineKind::Heading => "heading",
            LineKind::Command => "command",
            LineKind::Error => "error",
            LineKind::User => "user",
        }
    }

    fn style(self, theme: &Theme) -> Style {
        match self {
            LineKind::Text => Style::default().fg(theme.text_soft),
            LineKind::Info => Style::default().fg(theme.muted),
            LineKind::Heading => Style::default().fg(theme.text).bold(),
            LineKind::Command => Style::default().fg(theme.command),
            LineKind::Error => Style::default().fg(theme.error),
            LineKind::User => Style::default().fg(theme.text).bg(theme.bg_raised),
        }
    }
}

/// A list of projects or models that typing narrows down.
struct Picker {
    title: &'static str,
    rows: Vec<Target>,
    filter: String,
    state: ListState,
}

impl Picker {
    fn new(title: &'static str, rows: Vec<Target>, current: &Target, filter: &str) -> Self {
        let mut picker = Self {
            title,
            rows,
            filter: filter.to_string(),
            state: ListState::default(),
        };
        let selected = picker.matches().iter().position(|row| *row == current);
        picker.state.select(Some(selected.unwrap_or(0)));
        picker
    }

    /// Rows that contain every word of the filter in their name, ID or provider.
    fn matches(&self) -> Vec<&Target> {
        let filter = self.filter.to_lowercase();
        self.rows
            .iter()
            .filter(|row| {
                let id = match row {
                    Target::Project(project) => &project.id,
                    Target::Model(model) => &model.id,
                };
                let text = format!("{} {id} {}", row.name(), row.detail()).to_lowercase();
                filter.split_whitespace().all(|word| text.contains(word))
            })
            .collect()
    }

    fn move_by(&mut self, delta: isize) {
        let last = self.matches().len().saturating_sub(1);
        let next = self
            .state
            .selected()
            .unwrap_or(0)
            .saturating_add_signed(delta);
        self.state.select(Some(next.min(last)));
    }

    fn chosen(&self) -> Option<Target> {
        let index = self.state.selected()?;
        self.matches().get(index).map(|row| (*row).clone())
    }
}

enum Mode {
    Input,
    Approve {
        command: String,
        reply: Sender<bool>,
    },
    Pick(Picker),
    /// The remote control URL and its QR code, to scan with a phone.
    RemotePairing,
}

struct App {
    codex_home: PathBuf,
    endpoints: DivisionAuthEndpoints,
    workspace: PathBuf,
    target: Target,
    /// The conversation so far with single models, sent along with the next request.
    history: Vec<ModelTurn>,
    /// The request that is running and when it started.
    current: Option<(String, Instant)>,
    apply_changes: bool,
    input: String,
    log: Vec<(LineKind, String)>,
    /// The last log line is still receiving streamed text.
    log_open: bool,
    /// Lines scrolled up from the bottom; 0 follows new output.
    scroll_from_bottom: usize,
    steps: Vec<Step>,
    running: Option<Receiver<WorkerMsg>>,
    mode: Mode,
    status: String,
    should_quit: bool,
    /// Remote control through the Division relay, when on.
    remote: Option<RemoteLink>,
    /// The plan and footer state last sent to the relay, so only changes are sent.
    remote_sent: Option<(Vec<RemoteStep>, RemoteEvent)>,
}

impl App {
    fn new(
        codex_home: PathBuf,
        endpoints: DivisionAuthEndpoints,
        workspace: PathBuf,
        target: Target,
    ) -> Self {
        Self {
            codex_home,
            endpoints,
            workspace,
            target,
            history: Vec::new(),
            current: None,
            apply_changes: true,
            input: String::new(),
            log: Vec::new(),
            log_open: false,
            scroll_from_bottom: 0,
            steps: Vec::new(),
            running: None,
            mode: Mode::Input,
            status: String::new(),
            should_quit: false,
            remote: None,
            remote_sent: None,
        }
    }

    fn run(&mut self, terminal: &mut Term) -> io::Result<()> {
        while !self.should_quit {
            self.drain_worker();
            self.drain_remote();
            self.sync_remote();
            terminal.draw(|frame| self.draw(frame))?;
            if crossterm::event::poll(Duration::from_millis(50))? {
                match crossterm::event::read()? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => self.on_key(key),
                    Event::Paste(text) => {
                        if matches!(self.mode, Mode::Input) {
                            self.input.push_str(&text.replace(['\r', '\n'], " "));
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    // ── log ──────────────────────────────────────────────────────────────

    fn push(&mut self, kind: LineKind, text: impl Into<String>) {
        let text = text.into();
        for line in text.split('\n') {
            self.log.push((kind, line.to_string()));
        }
        self.log_open = false;
        self.mirror(RemoteEvent::Line {
            kind: kind.name().to_string(),
            text,
        });
    }

    fn push_stream(&mut self, text: &str) {
        self.mirror(RemoteEvent::Stream {
            text: text.to_string(),
        });
        let mut parts = text.split('\n');
        if let Some(first) = parts.next() {
            match self.log.last_mut() {
                Some((LineKind::Text, last)) if self.log_open => last.push_str(first),
                _ => self.log.push((LineKind::Text, first.to_string())),
            }
        }
        for part in parts {
            self.log.push((LineKind::Text, part.to_string()));
        }
        self.log_open = !text.ends_with('\n');
        if !self.log_open
            && let Some((LineKind::Text, last)) = self.log.last()
            && last.is_empty()
        {
            // A trailing newline leaves an empty line that the next text continues.
            self.log_open = true;
        }
    }

    // ── worker ───────────────────────────────────────────────────────────

    fn start_run(&mut self) {
        let prompt = self.input.trim().to_string();
        let (command, argument) = prompt.split_once(' ').unwrap_or((&prompt, ""));
        match command {
            "/model" => {
                self.input.clear();
                self.open_model_picker(argument.trim());
            }
            "/project" => {
                self.input.clear();
                self.open_project_picker(argument.trim());
            }
            _ => self.start_run_with(prompt),
        }
    }

    fn start_run_with(&mut self, prompt: String) {
        if prompt.is_empty() || self.running.is_some() {
            return;
        }
        let token = match bearer_token(&self.codex_home, &self.endpoints) {
            Ok(token) => token,
            Err(err) => {
                self.push(LineKind::Error, err);
                return;
            }
        };
        if self.input.trim() == prompt {
            self.input.clear();
        }
        self.push(LineKind::Text, "");
        self.push(LineKind::User, format!("❯ {prompt}"));
        self.steps.clear();
        self.scroll_from_bottom = 0;
        let options = RunOptions {
            api_base_url: self.endpoints.api_base_url.clone(),
            token,
            project_id: match &self.target {
                Target::Project(project) => project.id.clone(),
                Target::Model(_) => String::new(),
            },
            workspace: self.workspace.clone(),
            input: prompt.clone(),
            apply_changes: self.apply_changes,
            commands: CommandPolicy::Ask,
        };
        let target = self.target.clone();
        let history = self.history.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut observer = ChannelObserver { tx: tx.clone() };
            let result = match target {
                Target::Project(_) => {
                    codex_division::orchestrate::run_blocking(&options, &mut observer)
                }
                Target::Model(model) => codex_division::models::run_model_blocking(
                    &options,
                    &model,
                    &history,
                    &mut observer,
                ),
            }
            .map_err(|err| err.to_string());
            let _ = tx.send(WorkerMsg::Finished(result));
        });
        self.running = Some(rx);
        self.current = Some((prompt, Instant::now()));
        self.status = "実行中…".to_string();
    }

    fn drain_worker(&mut self) {
        let Some(rx) = self.running.take() else {
            return;
        };
        let mut finished = false;
        loop {
            match rx.try_recv() {
                Ok(WorkerMsg::Event(event)) => self.on_run_event(event),
                Ok(WorkerMsg::Approve { command, reply }) => {
                    self.status = "コマンドの実行を確認しています".to_string();
                    self.mode = Mode::Approve { command, reply };
                    // Wait for the answer before reading more events.
                    break;
                }
                Ok(WorkerMsg::Finished(result)) => {
                    self.on_finished(result);
                    finished = true;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.on_finished(Err("実行スレッドが終了しました。".to_string()));
                    finished = true;
                    break;
                }
            }
        }
        if !finished {
            self.running = Some(rx);
        }
    }

    fn on_run_event(&mut self, event: RunEvent) {
        match event {
            RunEvent::WorkspaceRead { paths, files } => {
                self.push(
                    LineKind::Info,
                    format!(
                        "フォルダから {paths} 件のファイルを読みました（本文つき {files} 件）。"
                    ),
                );
            }
            RunEvent::Planned {
                steps,
                from_workflow,
            } => {
                let source = if from_workflow {
                    "プロジェクトのワークフロー"
                } else {
                    "リーダーの計画"
                };
                self.push(
                    LineKind::Heading,
                    format!("{source}: {} ステップ", steps.len()),
                );
                self.steps = steps
                    .into_iter()
                    .map(|step| Step {
                        role: step.role,
                        title: step.title,
                        status: StepStatus::Pending,
                    })
                    .collect();
            }
            RunEvent::StepStarted {
                number,
                total,
                role,
                title,
            } => {
                if let Some(step) = self.steps.get_mut(number.saturating_sub(1)) {
                    step.status = StepStatus::Running;
                }
                self.push(LineKind::Text, "");
                if matches!(self.target, Target::Model(_)) {
                    self.status = format!("{role} が回答中…");
                    self.push(LineKind::Heading, format!("◆ {role}"));
                } else {
                    self.status = format!("{number}/{total} {role} を実行中…");
                    self.push(
                        LineKind::Heading,
                        format!("◆ {number}/{total} {role} — {title}"),
                    );
                }
            }
            RunEvent::Text(text) => self.push_stream(&text),
            RunEvent::StepFinished { number, error } => {
                let failed = error.is_some();
                if let Some(error) = error {
                    self.push(
                        LineKind::Error,
                        format!("ステップ {number} が失敗しました: {error}"),
                    );
                }
                if let Some(step) = self.steps.get_mut(number.saturating_sub(1)) {
                    step.status = if failed {
                        StepStatus::Failed
                    } else {
                        StepStatus::Done
                    };
                }
            }
            RunEvent::FilesApplied(results) => {
                for result in results {
                    let (kind, outcome) = match result.outcome {
                        ApplyOutcome::Created => (LineKind::Info, "作成".to_string()),
                        ApplyOutcome::Overwritten => (LineKind::Info, "上書き".to_string()),
                        ApplyOutcome::Edited => (LineKind::Info, "編集".to_string()),
                        ApplyOutcome::Skipped(reason) => {
                            (LineKind::Error, format!("変更なし（{reason}）"))
                        }
                    };
                    self.push(kind, format!("  {}: {outcome}", result.path));
                }
            }
            RunEvent::CommandSkipped(command) => {
                self.push(LineKind::Info, format!("実行しませんでした: {command}"));
            }
            RunEvent::CommandStarted(command) => {
                self.push(LineKind::Command, format!("$ {command}"));
            }
            RunEvent::CommandFinished(result) => {
                let output = result.output.trim_end();
                if !output.is_empty() {
                    self.push(LineKind::Text, output);
                }
                let status = if result.timed_out {
                    "タイムアウト".to_string()
                } else {
                    match result.exit_code {
                        Some(code) => format!("exit {code}"),
                        None => "終了しませんでした".to_string(),
                    }
                };
                let kind = if result.succeeded() {
                    LineKind::Info
                } else {
                    LineKind::Error
                };
                self.push(kind, format!("({status})"));
            }
        }
    }

    fn on_finished(&mut self, result: Result<RunSummary, String>) {
        self.mode = Mode::Input;
        let current = self.current.take();
        if let (Target::Model(_), Some((request, _)), Ok(summary)) =
            (&self.target, current, &result)
            && !summary.answer.trim().is_empty()
        {
            self.history.push(ModelTurn {
                request,
                answer: summary.answer.clone(),
            });
        }
        match result {
            Ok(summary) if !summary.succeeded() => {
                let message = format!(
                    "失敗したステップは {} / {} 件、コマンドは {} / {} 件です。",
                    summary.failed_steps,
                    summary.steps,
                    summary.failed_commands(),
                    summary.commands.len()
                );
                self.push(LineKind::Error, message.clone());
                self.status = message;
            }
            Ok(summary) => {
                if matches!(self.target, Target::Project(_)) {
                    self.push(
                        LineKind::Info,
                        format!("完了しました（{} ステップ）。", summary.steps),
                    );
                }
                self.status = "完了".to_string();
            }
            Err(err) => {
                self.push(LineKind::Error, format!("実行に失敗しました: {err}"));
                self.status = "失敗しました".to_string();
            }
        }
    }

    // ── keys ─────────────────────────────────────────────────────────────

    fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('d')) {
            self.should_quit = true;
            return;
        }
        match &mut self.mode {
            Mode::Approve { .. } => {
                let answer = match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') => Some(true),
                    KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc | KeyCode::Enter => {
                        Some(false)
                    }
                    _ => None,
                };
                if let Some(answer) = answer
                    && let Mode::Approve { reply, .. } =
                        std::mem::replace(&mut self.mode, Mode::Input)
                {
                    let _ = reply.send(answer);
                    self.status = "実行中…".to_string();
                }
            }
            Mode::Pick(picker) => match key.code {
                KeyCode::Up => picker.move_by(-1),
                KeyCode::Down => picker.move_by(1),
                KeyCode::PageUp => picker.move_by(-10),
                KeyCode::PageDown => picker.move_by(10),
                KeyCode::Esc => self.mode = Mode::Input,
                KeyCode::Backspace => {
                    picker.filter.pop();
                    picker.state.select(Some(0));
                }
                KeyCode::Char(c) if !ctrl => {
                    picker.filter.push(c);
                    picker.state.select(Some(0));
                }
                KeyCode::Enter => {
                    if let Some(target) = picker.chosen() {
                        self.mode = Mode::Input;
                        self.switch_to(target);
                    }
                }
                _ => {}
            },
            Mode::RemotePairing => match key.code {
                KeyCode::Char('x') | KeyCode::Char('X') => {
                    self.mode = Mode::Input;
                    self.toggle_remote();
                }
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    if let Some(remote) = &self.remote {
                        copy_to_clipboard(&remote.url);
                        self.status = "URL をクリップボードにコピーしました".to_string();
                    }
                }
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => self.mode = Mode::Input,
                _ => {}
            },
            Mode::Input => self.on_input_key(key, ctrl),
        }
    }

    fn switch_to(&mut self, target: Target) {
        if let Err(err) = target.save(&self.codex_home) {
            self.push(
                LineKind::Error,
                format!("選択を保存できませんでした: {err}"),
            );
        }
        self.status = match &target {
            Target::Project(project) => format!("プロジェクト: {}", project.name),
            Target::Model(model) => format!("単独モデル: {}", model.name),
        };
        self.steps.clear();
        self.target = target;
    }

    fn on_input_key(&mut self, key: KeyEvent, ctrl: bool) {
        match key.code {
            KeyCode::Enter => self.start_run(),
            KeyCode::Esc if self.running.is_none() && self.input.is_empty() => {
                self.should_quit = true;
            }
            KeyCode::Esc => self.input.clear(),
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::PageUp => self.scroll_from_bottom += 10,
            KeyCode::PageDown => {
                self.scroll_from_bottom = self.scroll_from_bottom.saturating_sub(10);
            }
            KeyCode::Up if ctrl => self.scroll_from_bottom += 1,
            KeyCode::Down if ctrl => {
                self.scroll_from_bottom = self.scroll_from_bottom.saturating_sub(1);
            }
            KeyCode::Char('p') if ctrl => self.open_project_picker(""),
            KeyCode::Char('o') if ctrl => self.open_model_picker(""),
            KeyCode::Char('a') if ctrl && self.running.is_none() => {
                self.apply_changes = !self.apply_changes;
            }
            KeyCode::Char('a') if ctrl => {
                self.status = "実行中は適用モードを変更できません".to_string();
            }
            KeyCode::Char('l') if ctrl => {
                self.log.clear();
                self.history.clear();
                self.log_open = false;
                self.scroll_from_bottom = 0;
                self.mirror(RemoteEvent::Clear {});
            }
            KeyCode::Char('r') if ctrl && self.remote.is_some() => self.mode = Mode::RemotePairing,
            KeyCode::Char('r') if ctrl => self.toggle_remote(),
            KeyCode::Char(c) if !ctrl => self.input.push(c),
            _ => {}
        }
    }

    // ── remote control ───────────────────────────────────────────────────

    fn mirror(&self, event: RemoteEvent) {
        if let Some(remote) = &self.remote {
            remote.send(event);
        }
    }

    fn toggle_remote(&mut self) {
        if self.remote.take().is_some() {
            self.remote_sent = None;
            self.push(
                LineKind::Info,
                "リモート操作をオフにしました。URL は使えなくなりました。",
            );
            return;
        }
        let codex_home = self.codex_home.clone();
        let endpoints = self.endpoints.clone();
        let tokens: codex_division::remote::TokenSource =
            Arc::new(move || bearer_token(&codex_home, &endpoints).ok());
        let info = RemoteSessionInfo {
            name: remote_session_name(&self.workspace),
            workspace: Some(self.workspace.display().to_string()),
            project_id: match &self.target {
                Target::Project(project) => Some(project.id.clone()),
                Target::Model(_) => None,
            },
            project_name: Some(self.target.name().to_string()),
        };
        self.status = "リモート操作を準備しています…".to_string();
        match RemoteLink::start(&self.endpoints.api_base_url, tokens, &info) {
            Ok(link) => {
                let url = link.url.clone();
                copy_to_clipboard(&url);
                // The page starts empty: send what is on screen now.
                for (kind, text) in &self.log {
                    link.send(RemoteEvent::Line {
                        kind: kind.name().to_string(),
                        text: text.clone(),
                    });
                }
                self.remote = Some(link);
                self.remote_sent = None;
                self.push(LineKind::Text, "");
                self.push(LineKind::Heading, "リモート操作: オン");
                self.push(
                    LineKind::Info,
                    "QR コードをスマートフォンで読み取るか、次の URL を開くと、この画面を見ながら依頼を送れます（URL はクリップボードにコピー済み。Ctrl+R で QR コードをもう一度表示）。",
                );
                self.push(LineKind::Command, url);
                self.push(
                    LineKind::Info,
                    "URL を知っている人はこのフォルダで依頼を実行できます。共有しないでください。オフにするには Ctrl+R → x。",
                );
                self.status = "リモート操作: オン".to_string();
                // A long URL wraps in the output pane and is hard to copy; the QR code is not.
                self.mode = Mode::RemotePairing;
            }
            Err(err) => {
                self.push(
                    LineKind::Error,
                    format!("リモート操作を開始できませんでした: {err}"),
                );
                self.status = "リモート操作を開始できませんでした".to_string();
            }
        }
    }

    fn drain_remote(&mut self) {
        let mut commands = Vec::new();
        if let Some(remote) = &self.remote {
            while let Some(command) = remote.try_command() {
                commands.push(command);
            }
        }
        for command in commands {
            self.on_remote_command(command);
        }
    }

    fn on_remote_command(&mut self, command: RemoteCommand) {
        match command {
            RemoteCommand::Request(prompt) => {
                if matches!(self.mode, Mode::RemotePairing) {
                    // The phone is connected: the pairing popup has done its job.
                    self.mode = Mode::Input;
                }
                if self.running.is_some() || !matches!(self.mode, Mode::Input) {
                    self.push(
                        LineKind::Error,
                        format!("実行中のため、リモートからの依頼は受け付けませんでした: {prompt}"),
                    );
                    return;
                }
                self.push(LineKind::Info, "リモートから依頼を受け取りました。");
                self.start_run_with(prompt);
            }
            RemoteCommand::Approve(answer) => {
                if let Mode::Approve { .. } = self.mode
                    && let Mode::Approve { command, reply } =
                        std::mem::replace(&mut self.mode, Mode::Input)
                {
                    let verdict = if answer { "許可" } else { "拒否" };
                    self.push(
                        LineKind::Info,
                        format!("リモートでコマンドを{verdict}しました: {command}"),
                    );
                    let _ = reply.send(answer);
                    self.status = "実行中…".to_string();
                }
            }
            RemoteCommand::Ended(reason) => {
                self.remote = None;
                self.remote_sent = None;
                self.push(
                    LineKind::Error,
                    format!("リモート操作を終了しました: {reason}"),
                );
            }
        }
    }

    /// Sends the plan and the footer state when they changed.
    fn sync_remote(&mut self) {
        let Some(remote) = &self.remote else {
            return;
        };
        let steps: Vec<RemoteStep> = self
            .steps
            .iter()
            .map(|step| RemoteStep {
                role: step.role.clone(),
                title: step.title.clone(),
                status: step.status.name().to_string(),
            })
            .collect();
        let status = RemoteEvent::Status {
            status: self.status.clone(),
            running: self.running.is_some(),
            apply_changes: self.apply_changes,
            project: self.target.name().to_string(),
            approval: match &self.mode {
                Mode::Approve { command, .. } => Some(command.clone()),
                _ => None,
            },
        };
        let (steps_changed, status_changed) = match &self.remote_sent {
            Some((sent_steps, sent_status)) => (*sent_steps != steps, *sent_status != status),
            None => (true, true),
        };
        if steps_changed {
            remote.send(RemoteEvent::Steps {
                steps: steps.clone(),
            });
        }
        if status_changed {
            remote.send(status.clone());
        }
        if steps_changed || status_changed {
            self.remote_sent = Some((steps, status));
        }
    }

    fn open_model_picker(&mut self, filter: &str) {
        if self.running.is_some() {
            self.status = "実行中はモデルを変更できません".to_string();
            return;
        }
        let models = bearer_token(&self.codex_home, &self.endpoints)
            .and_then(|token| list_models(&self.endpoints, &token));
        match models {
            Ok(models) => {
                let rows = models.into_iter().map(Target::Model).collect();
                self.mode = Mode::Pick(Picker::new("単独モデル", rows, &self.target, filter));
            }
            Err(err) => self.push(LineKind::Error, err),
        }
    }

    fn open_project_picker(&mut self, filter: &str) {
        if self.running.is_some() {
            self.status = "実行中はプロジェクトを変更できません".to_string();
            return;
        }
        let projects = bearer_token(&self.codex_home, &self.endpoints)
            .and_then(|token| list_projects(&self.endpoints, &token));
        match projects {
            Ok(projects) if projects.is_empty() => {
                self.push(
                    LineKind::Error,
                    format!(
                        "Division アカウントにプロジェクトがありません。{} で作成してください。",
                        self.endpoints.website_url
                    ),
                );
            }
            Ok(projects) => {
                let rows = projects
                    .iter()
                    .map(|project| Target::Project(selected(project)))
                    .collect();
                self.mode = Mode::Pick(Picker::new("プロジェクト", rows, &self.target, filter));
            }
            Err(err) => self.push(LineKind::Error, err),
        }
    }

    // ── drawing ──────────────────────────────────────────────────────────

    fn draw(&mut self, frame: &mut Frame) {
        let theme = Theme::current();
        let screen = frame.area();
        frame.render_widget(Block::default().style(theme.canvas()), screen);
        let area = screen.inner(Margin::new(1, 0));

        // The borders, the `❯ ` prefix and a column on each side.
        let input_width = usize::from(area.width.saturating_sub(6)).max(1);
        let rows = theme::wrap_columns(&self.input, input_width);
        let input_rows = rows.len().min(MAX_INPUT_ROWS);
        let [body, status, input, footer] = Layout::vertical([
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(input_rows as u16 + 2),
            Constraint::Length(1),
        ])
        .areas(area);

        let steps_width = if self.steps.is_empty() || body.width < 70 {
            0
        } else {
            (body.width / 3).clamp(24, 40)
        };
        let [steps, log] =
            Layout::horizontal([Constraint::Length(steps_width), Constraint::Min(10)]).areas(body);
        if steps_width > 0 {
            self.draw_steps(frame, steps, theme);
        }
        self.draw_log(frame, log, theme);
        self.draw_status(frame, status, theme);
        self.draw_input(frame, input, &rows[rows.len() - input_rows..], theme);
        draw_footer(frame, footer, theme);

        match &mut self.mode {
            Mode::Approve { command, .. } => draw_approval(frame, command, theme),
            Mode::Pick(picker) => draw_picker(frame, picker, theme),
            Mode::RemotePairing => {
                if let Some(remote) = &self.remote {
                    draw_pairing(frame, &remote.qr, &remote.url, theme);
                } else {
                    self.mode = Mode::Input;
                }
            }
            Mode::Input => {}
        }
    }

    fn draw_steps(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let done = self
            .steps
            .iter()
            .filter(|step| step.status == StepStatus::Done)
            .count();
        let title = Line::from(vec![
            Span::styled("計画 ", Style::default().fg(theme.text).bold()),
            Span::styled(
                format!("{done}/{}", self.steps.len()),
                Style::default().fg(theme.muted),
            ),
        ]);
        let mut items = vec![ListItem::new(vec![title, Line::default()])];
        items.extend(self.steps.iter().map(|step| {
            let (mark, color, text) = match step.status {
                StepStatus::Pending => ("○", theme.dim, theme.muted),
                StepStatus::Running => ("◆", theme.running, theme.text),
                StepStatus::Done => ("✓", theme.success, theme.text_soft),
                StepStatus::Failed => ("✗", theme.error, theme.text_soft),
            };
            ListItem::new(vec![
                Line::from(vec![
                    Span::styled(format!("{mark} "), Style::default().fg(color)),
                    Span::styled(step.role.clone(), Style::default().fg(text)),
                ]),
                Line::styled(format!("  {}", step.title), Style::default().fg(theme.dim)),
            ])
        }));
        // Keep the running step in view when the plan is taller than the pane.
        let running = self
            .steps
            .iter()
            .rposition(|step| step.status != StepStatus::Pending);
        let mut state = ListState::default();
        state.select(running.map(|index| index + 1));
        let list = List::new(items).block(
            Block::default()
                .borders(Borders::RIGHT)
                .border_style(Style::default().fg(theme.border)),
        );
        frame.render_stateful_widget(list, area, &mut state);
    }

    fn draw_log(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let area = area.inner(Margin::new(1, 0));
        let width = usize::from(area.width);
        let mut lines = theme::hero_lines(theme, width, &self.workspace.display().to_string());
        if self.log.is_empty() {
            let slack = usize::from(area.height).saturating_sub(lines.len());
            lines.splice(0..0, vec![Line::default(); slack / 3]);
        }
        let mut in_code = false;
        for (kind, text) in &self.log {
            if *kind == LineKind::Text {
                lines.push(theme::answer_line(theme, text, &mut in_code));
                continue;
            }
            in_code = false;
            let style = kind.style(theme);
            if *kind == LineKind::User {
                // Fill the whole row, so a request reads as a block.
                let text = text.strip_prefix("❯ ").unwrap_or(text);
                let rows = theme::wrap_columns(text, width.saturating_sub(3).max(1));
                for (index, row) in rows.into_iter().enumerate() {
                    let mark = if index == 0 { "❯ " } else { "  " };
                    let pad = width.saturating_sub(theme::text_width(&row) + 2);
                    lines.push(Line::styled(
                        format!("{mark}{row}{}", " ".repeat(pad)),
                        style,
                    ));
                }
            } else if let Some(rest) = text.strip_prefix("◆ ") {
                lines.push(Line::from(vec![
                    Span::styled("◆ ", Style::default().fg(theme.running)),
                    Span::styled(rest.to_string(), style),
                ]));
            } else {
                lines.push(Line::styled(text.clone(), style));
            }
        }
        let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
        let total = paragraph.line_count(area.width);
        let max_scroll = total.saturating_sub(area.height as usize);
        self.scroll_from_bottom = self.scroll_from_bottom.min(max_scroll);
        let top = max_scroll - self.scroll_from_bottom;
        let paragraph = paragraph.scroll((u16::try_from(top).unwrap_or(u16::MAX), 0));
        frame.render_widget(paragraph, area);
    }

    fn draw_status(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let mut spans = vec![Span::raw(" ")];
        let mut color = theme.muted;
        if let (Some(_), Some((_, started))) = (&self.running, &self.current) {
            let elapsed = started.elapsed();
            let frame = (elapsed.as_millis() / 100) as usize % SPINNER.len();
            spans.push(Span::styled(
                format!("{} ", SPINNER[frame]),
                Style::default().fg(theme.running),
            ));
            spans.push(Span::styled(
                format!("{}s  ", elapsed.as_secs()),
                Style::default().fg(theme.dim),
            ));
            color = theme.text_soft;
        }
        spans.push(Span::styled(
            self.status.clone(),
            Style::default().fg(color),
        ));
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    /// The request box. Its top border names the folder and its bottom border what runs
    /// the request.
    fn draw_input(&self, frame: &mut Frame, area: Rect, rows: &[String], theme: &Theme) {
        let active = matches!(self.mode, Mode::Input) && self.running.is_none();
        let (border, prefix) = if active {
            (theme.border_active, theme.text)
        } else {
            (theme.border, theme.dim)
        };
        let folder = self.workspace.display().to_string();
        let folder = theme::keep_end(&folder, usize::from(area.width.saturating_sub(8)));
        let muted = Style::default().fg(theme.muted);
        let mut info = vec![
            Span::raw(" "),
            Span::styled(
                self.target.name().to_string(),
                Style::default().fg(theme.model),
            ),
        ];
        if !self.target.detail().is_empty() {
            info.push(Span::styled(format!(" · {}", self.target.detail()), muted));
        }
        if !self.apply_changes {
            info.push(Span::styled(" · ", muted));
            info.push(Span::styled(
                "プレビュー",
                Style::default().fg(theme.preview),
            ));
        }
        if self.remote.is_some() {
            info.push(Span::styled(" · ", muted));
            info.push(Span::styled(
                "リモート操作",
                Style::default().fg(theme.running),
            ));
        }
        info.push(Span::raw(" "));
        let block = theme
            .panel(border)
            .title_top(Line::styled(format!(" {folder} "), muted))
            .title_bottom(Line::from(info));
        let inner = block.inner(area).inner(Margin::new(1, 0));
        frame.render_widget(block, area);

        let mut lines: Vec<Line> = rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                Line::from(vec![
                    Span::styled(
                        if index == 0 { "❯ " } else { "  " },
                        Style::default().fg(prefix).bold(),
                    ),
                    Span::styled(row.clone(), Style::default().fg(theme.text)),
                ])
            })
            .collect();
        if self.input.is_empty()
            && let Some(line) = lines.first_mut()
        {
            line.push_span(Span::styled(
                "何を作りますか？",
                Style::default().fg(theme.dim),
            ));
        }
        frame.render_widget(Paragraph::new(lines), inner);
        if matches!(self.mode, Mode::Input)
            && let Some(last) = rows.last()
        {
            let x = inner.x + 2 + theme::text_width(last) as u16;
            let y = inner.y + rows.len().saturating_sub(1) as u16;
            frame.set_cursor_position(Position::new(
                x.min(area.right().saturating_sub(2)),
                y.min(area.bottom().saturating_sub(1)),
            ));
        }
    }
}

fn draw_footer(frame: &mut Frame, area: Rect, theme: &Theme) {
    // The keys at the end are the first to go on a narrow screen.
    let keys = [
        ("Enter", "実行"),
        ("Ctrl+O", "モデル"),
        ("Ctrl+P", "プロジェクト"),
        ("Ctrl+A", "適用切替"),
        ("Ctrl+R", "リモート"),
        ("Ctrl+C", "終了"),
        ("PgUp/PgDn", "スクロール"),
        ("Ctrl+L", "消去"),
    ];
    frame.render_widget(Paragraph::new(key_hints(&keys, theme)), area);
}

fn key_hints(keys: &[(&'static str, &'static str)], theme: &Theme) -> Line<'static> {
    let mut spans = vec![Span::raw(" ")];
    for (index, (key, label)) in keys.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(" │ ", Style::default().fg(theme.border)));
        }
        spans.push(Span::styled(*key, Style::default().fg(theme.text_soft)));
        spans.push(Span::styled(
            format!(" {label}"),
            Style::default().fg(theme.dim),
        ));
    }
    Line::from(spans)
}

/// Asks the terminal to put `text` on the clipboard (OSC 52). Windows Terminal, iTerm2 and most
/// modern terminals honor it; others ignore it, and the URL is still on screen.
fn copy_to_clipboard(text: &str) {
    use base64::Engine;
    use std::io::Write;
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    let mut stdout = io::stdout();
    let _ = write!(stdout, "\x1b]52;c;{encoded}\x07");
    let _ = stdout.flush();
}

/// Draws a QR code with half blocks: each text row shows two module rows, light modules white
/// and dark ones black, inside the quiet zone the code needs to scan.
fn qr_lines(qr: &[Vec<bool>]) -> Vec<Line<'static>> {
    const QUIET: usize = 2;
    let size = qr.len();
    let total = size + 2 * QUIET;
    let dark = |x: usize, y: usize| -> bool {
        x >= QUIET
            && y >= QUIET
            && x < size + QUIET
            && y < size + QUIET
            && qr[y - QUIET].get(x - QUIET).copied().unwrap_or(false)
    };
    let color = |is_dark: bool| if is_dark { Color::Black } else { Color::White };
    (0..total)
        .step_by(2)
        .map(|y| {
            let spans: Vec<Span<'static>> = (0..total)
                .map(|x| {
                    let top = dark(x, y);
                    let bottom = y + 1 < total && dark(x, y + 1);
                    Span::styled("▀", Style::default().fg(color(top)).bg(color(bottom)))
                })
                .collect();
            Line::from(spans)
        })
        .collect()
}

fn draw_pairing(frame: &mut Frame, qr: &[Vec<bool>], url: &str, theme: &Theme) {
    let mut lines = Vec::new();
    let qr_rows = qr_lines(qr);
    let qr_width = qr_rows.first().map_or(0, Line::width);
    let area = frame.area();
    let fits = !qr_rows.is_empty()
        && qr_width + 4 <= area.width as usize
        && qr_rows.len() + 6 <= area.height as usize;
    if fits {
        lines.extend(qr_rows);
    } else if !qr.is_empty() {
        lines
            .push(Line::from("ウィンドウを大きくすると QR コードが表示されます。").fg(theme.muted));
        lines.push(Line::from(""));
    }
    lines.push(Line::from(url.to_string()).fg(theme.text));
    lines.push(key_hints(
        &[
            ("Esc", "閉じる"),
            ("c", "URL をコピー"),
            ("x", "リモート操作をオフ"),
        ],
        theme,
    ));
    let width = (qr_width.max(60) + 4).min(area.width as usize) as u16;
    let height =
        (lines.len() + 2 + url.len() / width.max(1) as usize).min(area.height as usize) as u16;
    let popup = centered(area, width, height);
    frame.render_widget(Clear, popup);
    let paragraph = Paragraph::new(lines)
        .alignment(ratatui::layout::Alignment::Center)
        .wrap(Wrap { trim: false })
        .block(
            theme
                .panel(theme.border_active)
                .title(" リモート操作 — スマートフォンのカメラで読み取り "),
        );
    frame.render_widget(paragraph, popup);
}

/// The name the control page shows for this CLI: the computer and the folder.
fn remote_session_name(workspace: &Path) -> String {
    let host = ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .find_map(|key| std::env::var(key).ok().filter(|v| !v.trim().is_empty()));
    let folder = workspace
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| workspace.display().to_string());
    match host {
        Some(host) => format!("{host} — {folder}"),
        None => folder,
    }
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    }
}

fn draw_approval(frame: &mut Frame, command: &str, theme: &Theme) {
    let screen = frame.area();
    let width = screen.width.min(76);
    let rows = theme::wrap_columns(command, usize::from(width.saturating_sub(6)).max(1));
    let area = centered(
        screen,
        width,
        u16::try_from(rows.len())
            .unwrap_or(u16::MAX)
            .saturating_add(6),
    );
    frame.render_widget(Clear, area);
    let block = theme.panel(theme.command).title(" コマンドの確認 ");
    let inner = block.inner(area).inner(Margin::new(1, 0));
    frame.render_widget(block, area);
    // The keys keep their row however long the command is.
    let [text, keys] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);
    let mut lines = vec![
        Line::from("次のコマンドを実行しますか？").fg(theme.text),
        Line::default(),
    ];
    lines.extend(rows.iter().enumerate().map(|(index, row)| {
        let mark = if index == 0 { "$ " } else { "  " };
        Line::from(format!("{mark}{row}")).fg(theme.command)
    }));
    frame.render_widget(Paragraph::new(lines), text);
    let hints = key_hints(&[("y", "実行"), ("n", "実行しない")], theme);
    frame.render_widget(Paragraph::new(hints), keys);
}

fn draw_picker(frame: &mut Frame, picker: &mut Picker, theme: &Theme) {
    let screen = frame.area();
    // Sized by the full list, so the box does not jump while typing.
    let height = u16::try_from(picker.rows.len())
        .unwrap_or(u16::MAX)
        .saturating_add(6)
        .min(24);
    let area = centered(screen, 72, height);
    frame.render_widget(Clear, area);
    let block = theme.panel(theme.border_active).title(Line::styled(
        format!(" {} ", picker.title),
        Style::default().fg(theme.text).bold(),
    ));
    let inner = block.inner(area).inner(Margin::new(1, 0));
    frame.render_widget(block, area);
    let [search, _, list, _, keys] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(0),
        Constraint::Length(1),
    ])
    .areas(inner);

    let mut line = Line::from(Span::styled("❯ ", Style::default().fg(theme.text).bold()));
    if picker.filter.is_empty() {
        line.push_span(Span::styled(
            "入力して絞り込み",
            Style::default().fg(theme.dim),
        ));
    } else {
        line.push_span(Span::styled(
            picker.filter.clone(),
            Style::default().fg(theme.text),
        ));
    }
    frame.render_widget(Paragraph::new(line), search);
    let x = search.x + 2 + theme::text_width(&picker.filter) as u16;
    frame.set_cursor_position(Position::new(
        x.min(search.right().saturating_sub(1)),
        search.y,
    ));

    let width = usize::from(list.width).saturating_sub(2);
    let items: Vec<ListItem> = picker
        .matches()
        .into_iter()
        .map(|row| {
            // The ID tells apart models that share a display name.
            let detail = match row {
                Target::Project(_) => String::new(),
                Target::Model(model) if model.id == model.name => model.provider.clone(),
                Target::Model(model) => format!("{}  {}", model.id, model.provider),
            };
            let used = theme::text_width(row.name()) + theme::text_width(&detail);
            ListItem::new(Line::from(vec![
                Span::styled(row.name().to_string(), Style::default().fg(theme.text_soft)),
                Span::raw(" ".repeat(width.saturating_sub(used).max(1))),
                Span::styled(detail, Style::default().fg(theme.dim)),
            ]))
        })
        .collect();
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new("一致するものがありません").fg(theme.muted),
            list,
        );
    } else {
        let widget = List::new(items)
            .highlight_style(Style::default().bg(theme.bg_selected))
            .highlight_symbol("❯ ");
        frame.render_stateful_widget(widget, list, &mut picker.state);
    }
    let hints = [("↑↓", "移動"), ("Enter", "決定"), ("Esc", "閉じる")];
    frame.render_widget(Paragraph::new(key_hints(&hints, theme)), keys);
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn app() -> App {
        App::new(
            PathBuf::from("/tmp/home"),
            DivisionAuthEndpoints::default(),
            PathBuf::from("/tmp/work"),
            Target::Project(SelectedProject {
                id: "p1".into(),
                name: "Main".into(),
            }),
        )
    }

    fn model(id: &str, provider: &str) -> Target {
        Target::Model(DivisionModel {
            id: id.into(),
            name: id.to_uppercase(),
            provider: provider.into(),
        })
    }

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        terminal.backend().to_string()
    }

    fn texts(app: &App) -> Vec<&str> {
        app.log.iter().map(|(_, text)| text.as_str()).collect()
    }

    #[test]
    fn streamed_text_continues_the_open_line() {
        let mut app = app();
        app.push_stream("Hel");
        app.push_stream("lo\nwor");
        app.push_stream("ld\n");
        app.push_stream("next");
        assert_eq!(texts(&app), vec!["Hello", "world", "next"]);
    }

    #[test]
    fn plan_and_steps_update_status() {
        let mut app = app();
        app.on_run_event(RunEvent::Planned {
            steps: vec![
                codex_division::orchestrate::PlannedStep {
                    role: "coder".into(),
                    title: "write".into(),
                },
                codex_division::orchestrate::PlannedStep {
                    role: "reviewer".into(),
                    title: "check".into(),
                },
            ],
            from_workflow: false,
        });
        app.on_run_event(RunEvent::StepStarted {
            number: 1,
            total: 2,
            role: "coder".into(),
            title: "write".into(),
        });
        app.on_run_event(RunEvent::StepFinished {
            number: 1,
            error: None,
        });
        app.on_run_event(RunEvent::StepStarted {
            number: 2,
            total: 2,
            role: "reviewer".into(),
            title: "check".into(),
        });
        let statuses: Vec<StepStatus> = app.steps.iter().map(|step| step.status).collect();
        assert_eq!(statuses, vec![StepStatus::Done, StepStatus::Running]);
    }

    #[test]
    fn failed_commands_are_not_reported_as_success() {
        let mut app = app();
        app.on_finished(Ok(RunSummary {
            commands: vec![codex_division::orchestrate::CommandResult {
                command: "test".to_string(),
                exit_code: Some(1),
                output: String::new(),
                timed_out: false,
            }],
            ..RunSummary::default()
        }));
        assert!(app.status.contains("コマンドは 1 / 1 件"));
    }

    #[test]
    fn preview_toggle_cannot_mislabel_an_active_run() {
        let mut app = app();
        let toggle = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL);
        app.on_key(toggle);
        assert!(!app.apply_changes);
        let (_tx, rx) = mpsc::channel();
        app.running = Some(rx);
        app.on_key(toggle);
        assert!(!app.apply_changes);
    }

    #[test]
    fn approval_answer_reaches_the_worker() {
        let mut app = app();
        let (reply, answer) = mpsc::channel();
        app.mode = Mode::Approve {
            command: "ls".into(),
            reply,
        };
        app.on_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert_eq!(answer.recv().unwrap(), true);
        assert!(matches!(app.mode, Mode::Input));
    }

    #[test]
    fn remote_requests_wait_for_the_current_run() {
        let mut app = app();
        let (_tx, rx) = mpsc::channel();
        app.running = Some(rx);
        app.input = "typing".to_string();
        app.on_remote_command(RemoteCommand::Request("build it".to_string()));
        assert_eq!(
            texts(&app),
            vec!["実行中のため、リモートからの依頼は受け付けませんでした: build it"]
        );
        assert_eq!(app.input, "typing");
    }

    #[test]
    fn remote_approval_answers_the_worker() {
        let mut app = app();
        let (reply, answer) = mpsc::channel();
        app.mode = Mode::Approve {
            command: "npm test".to_string(),
            reply,
        };
        app.on_remote_command(RemoteCommand::Approve(true));
        assert_eq!(answer.recv().ok(), Some(true));
        assert!(matches!(app.mode, Mode::Input));
        assert_eq!(
            texts(&app),
            vec!["リモートでコマンドを許可しました: npm test"]
        );
    }

    #[test]
    fn a_remote_request_closes_the_pairing_popup() {
        let mut app = app();
        let (_tx, rx) = mpsc::channel();
        app.running = Some(rx);
        app.mode = Mode::RemotePairing;
        app.on_remote_command(RemoteCommand::Request("build it".to_string()));
        assert!(matches!(app.mode, Mode::Input));
    }

    #[test]
    fn qr_codes_draw_two_rows_per_line_inside_a_quiet_zone() {
        let qr: Vec<Vec<bool>> = (0..21)
            .map(|y| (0..21).map(|x| (x + y) % 2 == 0).collect())
            .collect();
        let lines = qr_lines(&qr);
        // 21 modules + 2×2 quiet zone = 25 rows → 13 lines, 25 columns.
        assert_eq!(lines.len(), 13);
        assert!(lines.iter().all(|line| line.width() == 25));
        let first = &lines[0].spans[0];
        assert_eq!(first.style.fg, Some(Color::White));
        assert_eq!(first.style.bg, Some(Color::White));
        let inside = &lines[1].spans[2];
        assert_eq!(inside.style.fg, Some(Color::Black));
        assert_eq!(inside.style.bg, Some(Color::White));
    }

    #[test]
    fn remote_approval_without_a_question_is_ignored() {
        let mut app = app();
        app.on_remote_command(RemoteCommand::Approve(true));
        assert!(matches!(app.mode, Mode::Input));
        assert!(app.log.is_empty());
    }

    #[test]
    fn renders_at_every_size() {
        let mut app = app();
        app.push(LineKind::User, format!("❯ {}", "依頼".repeat(60)));
        app.push(LineKind::Heading, "見出し");
        app.push_stream("本文のテキスト");
        app.input = "長い入力".repeat(80);
        app.steps.push(Step {
            role: "coder".into(),
            title: "write".into(),
            status: StepStatus::Running,
        });
        for (width, height) in [(1, 1), (8, 4), (30, 10), (80, 24), (200, 60)] {
            app.mode = Mode::Input;
            screen(&mut app, width, height);
            let (reply, _answer) = mpsc::channel();
            app.mode = Mode::Approve {
                command: "echo ".repeat(200),
                reply,
            };
            screen(&mut app, width, height);
            let rows = vec![model("grok-4.7", "xAI")];
            app.mode = Mode::Pick(Picker::new("単独モデル", rows, &app.target, ""));
            screen(&mut app, width, height);
        }
    }

    #[test]
    fn start_screen_shows_the_card_and_what_runs_requests() {
        let mut app = app();
        let start = screen(&mut app, 100, 30);
        assert!(start.contains("Orchestra CLI"));
        assert!(start.contains("Main · Division Project"));
        app.target = model("grok-4.7", "xAI");
        app.apply_changes = false;
        assert!(screen(&mut app, 100, 30).contains("GROK-4.7 · xAI"));
    }

    #[test]
    fn picker_filters_by_words_and_switches_the_target() {
        let home = tempfile::tempdir().unwrap();
        let mut app = app();
        app.codex_home = home.path().to_path_buf();
        let rows = vec![
            model("claude-opus-5-6", "Anthropic"),
            model("grok-4.6", "xAI"),
            model("grok-4.7", "xAI"),
        ];
        app.mode = Mode::Pick(Picker::new("単独モデル", rows, &app.target, ""));
        for c in "xai 4".chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        // Moving past the end stays on the last match.
        for _ in 0..5 {
            app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.target, model("grok-4.7", "xAI"));
        let saved = codex_division::models::load_selected_model(home.path()).unwrap();
        assert_eq!(saved.map(Target::Model), Some(app.target.clone()));

        app.switch_to(Target::Project(SelectedProject {
            id: "p1".into(),
            name: "Main".into(),
        }));
        assert_eq!(
            codex_division::models::load_selected_model(home.path()).unwrap(),
            None
        );
    }

    #[test]
    fn only_model_runs_are_remembered_for_the_next_request() {
        let mut app = app();
        let summary = RunSummary {
            answer: "回答".to_string(),
            ..RunSummary::default()
        };
        app.target = model("grok-4.7", "xAI");
        app.current = Some(("質問".to_string(), Instant::now()));
        app.on_finished(Ok(summary));
        assert_eq!(
            app.history,
            vec![ModelTurn {
                request: "質問".to_string(),
                answer: "回答".to_string(),
            }]
        );
        app.current = Some(("失敗".to_string(), Instant::now()));
        app.on_finished(Err("network".to_string()));
        assert_eq!(app.history.len(), 1);
    }
}
