//! `orchestra orchestra`: a full-screen TUI that runs requests as a Division Project.
//!
//! The screen shows the project's plan on the left, the agents' output on the right
//! and a request box at the bottom. Each run happens on a worker thread; its
//! [`RunEvent`]s reach the UI through a channel, and command approvals come back
//! through a reply channel.
//!
//! Ctrl+R (or `--remote-control`) turns on remote control through the Division relay
//! ([`codex_division::remote`]): the screen is mirrored to a pairing URL, and requests and
//! approvals sent from that page run here as if they had been typed.

use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::Sender;
use std::time::Duration;

use clap::Args;
use codex_division::apply::ApplyOutcome;
use codex_division::auth::DivisionAuthEndpoints;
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
use ratatui::layout::Position;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::style::Modifier;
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

/// Open the Orchestra TUI: run requests as a Division Project in this folder.
#[derive(Debug, Args)]
pub struct OrchestraTuiArgs {
    /// Project ID or name. Defaults to the one chosen with `orchestra division use`.
    #[arg(long, short = 'p')]
    pub project: Option<String>,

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

    // Sign-in and project are resolved before the screen opens, so errors print normally.
    let token = bearer_token(&codex_home, &endpoints)?;
    let project = resolve_project(&codex_home, &endpoints, &token, args.project.as_deref())?;

    let mut app = App::new(codex_home, endpoints, workspace, project);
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
                    "Your Division account has no projects. Create one on {}.",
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

    fn style(self) -> Style {
        match self {
            LineKind::Text => Style::default(),
            LineKind::Info => Style::default().fg(Color::DarkGray),
            LineKind::Heading => Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
            LineKind::Command => Style::default().fg(Color::Yellow),
            LineKind::Error => Style::default().fg(Color::Red),
            LineKind::User => Style::default()
                .fg(Color::Magenta)
                .add_modifier(Modifier::BOLD),
        }
    }
}

enum Mode {
    Input,
    Approve {
        command: String,
        reply: Sender<bool>,
    },
    PickProject {
        projects: Vec<DivisionProject>,
        state: ListState,
    },
    /// The remote control URL and its QR code, to scan with a phone.
    RemotePairing,
}

struct App {
    codex_home: PathBuf,
    endpoints: DivisionAuthEndpoints,
    workspace: PathBuf,
    project: SelectedProject,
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
        project: SelectedProject,
    ) -> Self {
        let mut app = Self {
            codex_home,
            endpoints,
            workspace,
            project,
            apply_changes: true,
            input: String::new(),
            log: Vec::new(),
            log_open: false,
            scroll_from_bottom: 0,
            steps: Vec::new(),
            running: None,
            mode: Mode::Input,
            status: "依頼を入力して Enter で実行".to_string(),
            should_quit: false,
            remote: None,
            remote_sent: None,
        };
        app.push(LineKind::Heading, "Orchestra — Division Project");
        app.push(
            LineKind::Info,
            "依頼を入力すると、プロジェクトのリーダーがタスクに分け、各ロールが実行し、レビュアーが確認します。",
        );
        app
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
        self.start_run_with(prompt);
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
        self.push(LineKind::User, format!("› {prompt}"));
        self.steps.clear();
        self.scroll_from_bottom = 0;
        let options = RunOptions {
            api_base_url: self.endpoints.api_base_url.clone(),
            token,
            project_id: self.project.id.clone(),
            workspace: self.workspace.clone(),
            input: prompt,
            apply_changes: self.apply_changes,
            commands: CommandPolicy::Ask,
        };
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut observer = ChannelObserver { tx: tx.clone() };
            let result = codex_division::orchestrate::run_blocking(&options, &mut observer)
                .map_err(|err| err.to_string());
            let _ = tx.send(WorkerMsg::Finished(result));
        });
        self.running = Some(rx);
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
                self.status = format!("{number}/{total} {role} を実行中…");
                self.push(LineKind::Text, "");
                self.push(
                    LineKind::Heading,
                    format!("── {number}/{total} {role} — {title} ──"),
                );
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
                self.push(
                    LineKind::Info,
                    format!("完了しました（{} ステップ）。", summary.steps),
                );
                self.status = "完了。次の依頼を入力できます".to_string();
            }
            Err(err) => {
                self.push(
                    LineKind::Error,
                    format!("Division Project の実行に失敗しました: {err}"),
                );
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
            Mode::PickProject { projects, state } => match key.code {
                KeyCode::Up => state.select_previous(),
                KeyCode::Down => state.select_next(),
                KeyCode::Esc => self.mode = Mode::Input,
                KeyCode::Enter => {
                    let chosen = state
                        .selected()
                        .and_then(|index| projects.get(index))
                        .map(selected);
                    self.mode = Mode::Input;
                    if let Some(project) = chosen {
                        if let Err(err) = codex_division::projects::save_selected_project(
                            &self.codex_home,
                            &project,
                        ) {
                            self.push(
                                LineKind::Error,
                                format!("プロジェクトを保存できませんでした: {err}"),
                            );
                        }
                        self.push(LineKind::Info, format!("プロジェクト: {}", project.name));
                        self.project = project;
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
            KeyCode::Char('p') if ctrl => self.open_project_picker(),
            KeyCode::Char('a') if ctrl && self.running.is_none() => {
                self.apply_changes = !self.apply_changes;
            }
            KeyCode::Char('a') if ctrl => {
                self.status = "実行中は適用モードを変更できません".to_string();
            }
            KeyCode::Char('l') if ctrl => {
                self.log.clear();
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
            project_id: Some(self.project.id.clone()),
            project_name: Some(self.project.name.clone()),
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
            project: self.project.name.clone(),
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

    fn open_project_picker(&mut self) {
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
                let current = projects
                    .iter()
                    .position(|project| project.id == self.project.id)
                    .unwrap_or(0);
                let mut state = ListState::default();
                state.select(Some(current));
                self.mode = Mode::PickProject { projects, state };
            }
            Err(err) => self.push(LineKind::Error, err),
        }
    }

    // ── drawing ──────────────────────────────────────────────────────────

    fn draw(&mut self, frame: &mut Frame) {
        let [header, body, input, footer] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(5),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        self.draw_header(frame, header);

        let steps_width = if self.steps.is_empty() || body.width < 70 {
            0
        } else {
            (body.width / 3).clamp(24, 48)
        };
        let [steps, log] =
            Layout::horizontal([Constraint::Length(steps_width), Constraint::Min(10)]).areas(body);
        if steps_width > 0 {
            self.draw_steps(frame, steps);
        }
        self.draw_log(frame, log);
        self.draw_input(frame, input);
        self.draw_footer(frame, footer);

        match &mut self.mode {
            Mode::Approve { command, .. } => draw_approval(frame, command),
            Mode::PickProject { projects, state } => draw_picker(frame, projects, state),
            Mode::RemotePairing => {
                if let Some(remote) = &self.remote {
                    draw_pairing(frame, &remote.qr, &remote.url);
                } else {
                    self.mode = Mode::Input;
                }
            }
            Mode::Input => {}
        }
    }

    fn draw_header(&self, frame: &mut Frame, area: Rect) {
        let apply = if self.apply_changes {
            "ファイル変更: 適用".green()
        } else {
            "プレビュー: 変更・コマンド実行なし".cyan()
        };
        let lines = vec![
            Line::from(vec![
                " ORCHESTRA ".bold().red().reversed(),
                "  ".into(),
                self.project.name.clone().bold(),
                "  ".into(),
                apply,
                if self.remote.is_some() {
                    "  リモート操作: オン".magenta().bold()
                } else {
                    "".into()
                },
            ]),
            Line::from(vec![
                " ".into(),
                self.workspace.display().to_string().dark_gray(),
            ]),
        ];
        frame.render_widget(Paragraph::new(lines), area);
    }

    fn draw_steps(&self, frame: &mut Frame, area: Rect) {
        let items: Vec<ListItem> = self
            .steps
            .iter()
            .enumerate()
            .map(|(i, step)| {
                let (mark, style) = match step.status {
                    StepStatus::Pending => ("○", Style::default().fg(Color::DarkGray)),
                    StepStatus::Running => ("●", Style::default().fg(Color::Yellow)),
                    StepStatus::Done => ("✓", Style::default().fg(Color::Green)),
                    StepStatus::Failed => ("✗", Style::default().fg(Color::Red)),
                };
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(format!("{mark} "), style),
                        Span::styled(format!("{}. {}", i + 1, step.role), style.bold()),
                    ]),
                    Line::from(format!("   {}", step.title)).dark_gray(),
                ])
            })
            .collect();
        let list = List::new(items).block(Block::default().borders(Borders::ALL).title(" 計画 "));
        frame.render_widget(list, area);
    }

    fn draw_log(&mut self, frame: &mut Frame, area: Rect) {
        let lines: Vec<Line> = self
            .log
            .iter()
            .map(|(kind, text)| Line::styled(text.clone(), kind.style()))
            .collect();
        let block = Block::default().borders(Borders::ALL).title(" 出力 ");
        let inner = block.inner(area);
        let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
        let total = paragraph.line_count(inner.width);
        let max_scroll = total.saturating_sub(inner.height as usize);
        self.scroll_from_bottom = self.scroll_from_bottom.min(max_scroll);
        let top = max_scroll - self.scroll_from_bottom;
        let paragraph = paragraph
            .block(block)
            .scroll((u16::try_from(top).unwrap_or(u16::MAX), 0));
        frame.render_widget(paragraph, area);
    }

    fn draw_input(&self, frame: &mut Frame, area: Rect) {
        let title = if self.running.is_some() {
            " 依頼（実行中） "
        } else {
            " 依頼 "
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .title(title)
            .border_style(if self.running.is_some() {
                Style::default().fg(Color::DarkGray)
            } else {
                Style::default().fg(Color::Cyan)
            });
        let inner = block.inner(area);
        // Show the end of long input.
        let width = Line::from(self.input.as_str()).width();
        let visible = inner.width.saturating_sub(1) as usize;
        let mut shown: &str = &self.input;
        while Line::from(shown).width() > visible {
            let mut chars = shown.chars();
            chars.next();
            shown = chars.as_str();
        }
        frame.render_widget(Paragraph::new(shown.to_string()).block(block), area);
        if matches!(self.mode, Mode::Input) {
            let x = inner.x + Line::from(shown).width().min(width) as u16;
            frame.set_cursor_position(Position::new(x, inner.y));
        }
    }

    fn draw_footer(&self, frame: &mut Frame, area: Rect) {
        let keys = " Enter 実行 · Ctrl+P プロジェクト · Ctrl+A 適用切替 · Ctrl+R リモート（QR） · PgUp/PgDn スクロール · Ctrl+L 消去 · Ctrl+C 終了";
        let line = Line::from(vec![
            Span::styled(
                format!(" {} ", self.status),
                Style::default().fg(Color::Cyan),
            ),
            keys.dark_gray(),
        ]);
        frame.render_widget(Paragraph::new(line), area);
    }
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

fn draw_pairing(frame: &mut Frame, qr: &[Vec<bool>], url: &str) {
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
        lines.push(Line::from("ウィンドウを大きくすると QR コードが表示されます。").dark_gray());
        lines.push(Line::from(""));
    }
    lines.push(Line::from(url.to_string()).cyan());
    lines.push(Line::from(vec![
        "Esc".bold(),
        " 閉じる  ".into(),
        "c".bold(),
        " URL をコピー  ".into(),
        "x".bold().red(),
        " リモート操作をオフ".into(),
    ]));
    let width = (qr_width.max(60) + 4).min(area.width as usize) as u16;
    let height =
        (lines.len() + 2 + url.len() / width.max(1) as usize).min(area.height as usize) as u16;
    let popup = centered(area, width, height);
    frame.render_widget(Clear, popup);
    let paragraph = Paragraph::new(lines)
        .alignment(ratatui::layout::Alignment::Center)
        .wrap(Wrap { trim: false })
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" リモート操作 — スマートフォンのカメラで読み取り ")
                .border_style(Style::default().fg(Color::Magenta)),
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

fn draw_approval(frame: &mut Frame, command: &str) {
    let area = centered(frame.area(), 70, 7);
    frame.render_widget(Clear, area);
    let text = vec![
        Line::from("エージェントが次のコマンドを実行しようとしています:"),
        Line::from(""),
        Line::from(format!("  {command}")).cyan(),
        Line::from(""),
        Line::from(vec![
            "y".bold().green(),
            " 実行  ".into(),
            "n".bold().red(),
            " 実行しない".into(),
        ]),
    ];
    let paragraph = Paragraph::new(text).wrap(Wrap { trim: false }).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" コマンドの確認 ")
            .border_style(Style::default().fg(Color::Yellow)),
    );
    frame.render_widget(paragraph, area);
}

fn draw_picker(frame: &mut Frame, projects: &[DivisionProject], state: &mut ListState) {
    let height = u16::try_from(projects.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(20);
    let area = centered(frame.area(), 60, height);
    frame.render_widget(Clear, area);
    let items: Vec<ListItem> = projects
        .iter()
        .map(|project| ListItem::new(project.display_name().to_string()))
        .collect();
    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" プロジェクト（↑↓ で選択、Enter で決定、Esc で閉じる） "),
        )
        .highlight_style(Style::default().fg(Color::Black).bg(Color::Cyan))
        .highlight_symbol("› ");
    frame.render_stateful_widget(list, area, state);
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn app() -> App {
        let mut app = App::new(
            PathBuf::from("/tmp/home"),
            DivisionAuthEndpoints::default(),
            PathBuf::from("/tmp/work"),
            SelectedProject {
                id: "p1".into(),
                name: "Main".into(),
            },
        );
        app.log.clear();
        app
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
    fn renders_without_panicking() {
        let mut app = app();
        app.push(LineKind::Heading, "見出し");
        app.push_stream("本文のテキスト");
        let backend = ratatui::backend::TestBackend::new(80, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let rendered = format!("{:?}", terminal.backend().buffer());
        assert!(rendered.contains("ORCHESTRA"));
    }
}
