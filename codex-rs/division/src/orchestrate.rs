//! Runs a request as a Division Project: the multi-agent flow of Orchestra.
//!
//! 1. The CLI reads the workspace (the local file-searcher).
//! 2. The project's leader splits the request into tasks (`POST /api/tasks/create`).
//! 3. Each task runs on the Division API with the role the project assigns
//!    (`POST /api/tasks/execute`), in dependency order, seeing the earlier outputs.
//!    Code that coder roles write is applied to the workspace, and their commands
//!    run in it when allowed.
//! 4. A reviewer reviews the result.
//!
//! This follows Orchestra's `sendDivisionAPIChat`, without its approval pauses,
//! loops and parallel lanes: every step runs in order.

use std::collections::HashMap;
use std::collections::HashSet;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::time::Duration;
use std::time::Instant;

use serde::Deserialize;

use crate::apply::ApplyOutcome;
use crate::apply::ApplyResult;
use crate::apply::apply_changes;
use crate::apply::try_parse_output;
use crate::workspace::WorkspaceContext;
use crate::workspace::collect_with_priority;
use crate::workspace::collect_workspace;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// A role can take minutes; this only stops a request that never ends.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const MAX_CHARS_PER_CONTEXT: usize = 8_000;
const MAX_TOTAL_CONTEXT_CHARS: usize = 150_000;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
const COMMAND_OUTPUT_CAP: usize = 200_000;
const COMMAND_OUTPUT_IN_PROMPT: usize = 6_000;
const REVIEW_ROLE: &str = "review";

/// An error of a Division Project run.
#[derive(Debug, thiserror::Error)]
pub enum DivisionRunError {
    #[error("could not reach the Division API: {0}")]
    Http(#[from] reqwest::Error),
    #[error("the Division API did not accept your sign-in. Run `orchestra login` again")]
    Unauthorized,
    #[error("the Division API answered HTTP {status}: {body}")]
    Api { status: u16, body: String },
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Failed(String),
}

pub(crate) fn api_client() -> Result<reqwest::blocking::Client, DivisionRunError> {
    Ok(reqwest::blocking::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .user_agent(concat!("orchestra-cli/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

pub(crate) fn error_for_response(
    response: reqwest::blocking::Response,
) -> Result<reqwest::blocking::Response, DivisionRunError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(DivisionRunError::Unauthorized);
    }
    let body = response.text().unwrap_or_default();
    Err(DivisionRunError::Api {
        status: status.as_u16(),
        body: truncate_chars(body.trim(), 300),
    })
}

/// The rules for writing code that the CLI can apply (the same as Orchestra's).
pub const CODE_OUTPUT_INSTRUCTIONS: &str = "## 出力ルール（必ず守ってください）

コードを出力する際は、必ず以下のいずれかの形式を使用してください。形式を守らないとファイルに反映されません。

### 新規ファイル作成 / ファイル全体上書き
コードブロックの言語の後にコロン（:）でファイルパスを指定してください（ワークスペースルートからの相対パス）。

例:
```ts:src/components/Button.tsx
export const Button = () => <button>Click</button>;
```

### 既存ファイルの部分編集（推奨）
既存ファイルの一部を変更する場合は、SEARCH/REPLACE形式を使用してください。

例:
```ts:src/utils/api.ts
<<<SEARCH
const BASE_URL = 'https://old.example.com';
===
const BASE_URL = 'https://new.example.com';
>>>REPLACE
```

### ターミナルコマンド
実行が必要なコマンドは bash ブロック（ファイルパス指定なし）で出力してください。

```bash
npm install react react-dom
```

### 重要な注意点
- ファイルパスは必ず指定してください（パスがないコードブロックはコマンドとして扱われるか、無視されます）
- SEARCH部分は既存ファイルの内容と完全に一致する必要があります（インデント・空白も含めて）
- 既存ファイルを編集する場合は、ファイル全体ではなく SEARCH/REPLACE で必要な箇所だけ変更してください

### 禁止されるコマンド（出力しないでください）
あなたは対話的シェルではなくワンショット生成です。`find` / `ls` / `cat` / `grep` / `head` / `tail` / `pwd` などの探索系コマンドを出力しても結果は返りません。ワークスペースの情報はプロンプトに含まれています。情報が足りない場合は、最もあり得る構成を仮定して実装を進めてください。";

/// Whether the commands that roles write are run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandPolicy {
    /// List the commands without running them.
    Skip,
    /// Ask [`RunObserver::approve_command`] for each command.
    Ask,
    /// Run every command.
    Run,
}

/// What a run needs.
#[derive(Debug, Clone)]
pub struct RunOptions {
    pub api_base_url: String,
    pub token: String,
    pub project_id: String,
    /// The folder the roles read and write.
    pub workspace: PathBuf,
    pub input: String,
    /// Write the code that roles produce to the workspace.
    pub apply_changes: bool,
    pub commands: CommandPolicy,
}

/// A step of the plan, as shown before running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedStep {
    pub role: String,
    pub title: String,
}

/// The result of one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResult {
    pub command: String,
    /// `None` when the command was killed or did not start.
    pub exit_code: Option<i32>,
    pub output: String,
    pub timed_out: bool,
}

impl CommandResult {
    pub fn succeeded(&self) -> bool {
        !self.timed_out && self.exit_code == Some(0)
    }
}

/// Progress of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunEvent {
    /// The workspace was read: `files` with text, of `paths` found.
    WorkspaceRead {
        paths: usize,
        files: usize,
    },
    /// The leader planned the steps.
    Planned {
        steps: Vec<PlannedStep>,
        /// The steps are the project's own workflow from the Division website.
        from_workflow: bool,
    },
    StepStarted {
        number: usize,
        total: usize,
        role: String,
        title: String,
    },
    /// Text the running step wrote.
    Text(String),
    StepFinished {
        number: usize,
        error: Option<String>,
    },
    FilesApplied(Vec<ApplyResult>),
    /// A command left unrun.
    CommandSkipped(String),
    CommandStarted(String),
    CommandFinished(CommandResult),
}

/// Receives the progress of a run.
pub trait RunObserver {
    fn event(&mut self, event: RunEvent);

    /// Asked before each command under [`CommandPolicy::Ask`].
    fn approve_command(&mut self, _command: &str) -> bool {
        false
    }
}

/// The outcome of a run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunSummary {
    pub session_id: String,
    pub steps: usize,
    pub failed_steps: usize,
    pub applied: Vec<ApplyResult>,
    pub commands: Vec<CommandResult>,
    pub review: String,
    /// The answer of a single-model run, with its command results.
    pub answer: String,
}

impl RunSummary {
    pub fn failed_commands(&self) -> usize {
        self.commands
            .iter()
            .filter(|command| !command.succeeded())
            .count()
    }

    pub fn succeeded(&self) -> bool {
        self.failed_steps == 0 && self.failed_commands() == 0
    }
}

/// A task of the leader's plan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DivisionTask {
    pub task_id: String,
    pub role: String,
    pub title: String,
    pub description: String,
    pub reason: String,
    /// Output the server already produced.
    pub output: String,
    /// A workflow step's own system prompt.
    pub system_prompt: String,
    pub depends_on: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskCreateResponse {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    tasks: serde_json::Value,
    #[serde(default)]
    workflow: Option<bool>,
    #[serde(default)]
    error: Option<String>,
}

fn json_id(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn json_text(object: &serde_json::Map<String, serde_json::Value>, key: &str) -> String {
    object
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Normalizes the tasks of `/api/tasks/create`. Rows carry their ID as `id` (or
/// `taskId`), and `dependsOn` holds the leader's task numbers (`orderIndex`).
pub(crate) fn normalize_tasks(value: &serde_json::Value) -> Vec<DivisionTask> {
    let rows: Vec<&serde_json::Map<String, serde_json::Value>> = value
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(serde_json::Value::as_object)
                .collect()
        })
        .unwrap_or_default();
    let mut used = HashSet::new();
    let ids: Vec<String> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let mut id = row
                .get("taskId")
                .and_then(json_id)
                .or_else(|| row.get("id").and_then(json_id))
                .unwrap_or_else(|| format!("task-{i}"));
            if used.contains(&id) {
                id = format!("{id}-{i}");
            }
            used.insert(id.clone());
            id
        })
        .collect();
    let mut id_of_index = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        let index = row
            .get("orderIndex")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(i as u64);
        id_of_index.insert(index, ids[i].clone());
    }
    let known: HashSet<&String> = ids.iter().collect();
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            let mut depends_on = Vec::new();
            for dep in row
                .get("dependsOn")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
            {
                let resolved = match dep {
                    serde_json::Value::Number(n) => {
                        n.as_u64().and_then(|n| id_of_index.get(&n)).cloned()
                    }
                    serde_json::Value::String(s) => {
                        let s = s.trim().to_string();
                        if known.contains(&s) {
                            Some(s)
                        } else {
                            s.parse::<u64>()
                                .ok()
                                .and_then(|n| id_of_index.get(&n))
                                .cloned()
                        }
                    }
                    _ => None,
                };
                if let Some(dep) = resolved
                    && dep != ids[i]
                    && !depends_on.contains(&dep)
                {
                    depends_on.push(dep);
                }
            }
            DivisionTask {
                task_id: ids[i].clone(),
                role: json_text(row, "role"),
                title: json_text(row, "title"),
                description: json_text(row, "description"),
                reason: json_text(row, "reason"),
                output: json_text(row, "output"),
                system_prompt: json_text(row, "systemPrompt"),
                depends_on,
            }
        })
        .collect()
}

pub(crate) fn is_file_search_role(role: &str) -> bool {
    matches!(
        role.to_ascii_lowercase().as_str(),
        "file-search" | "filesearch" | "file_search" | "file-searcher" | "filesearcher"
    )
}

pub(crate) fn is_code_role(role: &str) -> bool {
    matches!(
        role.to_ascii_lowercase().as_str(),
        "coder" | "coding" | "code"
    )
}

fn is_review_role(role: &str) -> bool {
    matches!(role.to_ascii_lowercase().as_str(), "review" | "reviewer")
}

/// Removes the leader's reviewer tasks (the run reviews once, at the end), passing
/// their dependencies on to the tasks that depended on them, then orders the tasks
/// so each comes after its dependencies (keeping the leader's order otherwise).
pub(crate) fn plan_tasks(tasks: Vec<DivisionTask>, from_workflow: bool) -> Vec<DivisionTask> {
    let excluded: HashMap<String, Vec<String>> = if from_workflow {
        HashMap::new()
    } else {
        tasks
            .iter()
            .filter(|t| is_review_role(&t.role))
            .map(|t| (t.task_id.clone(), t.depends_on.clone()))
            .collect()
    };
    fn kept(
        deps: &[String],
        excluded: &HashMap<String, Vec<String>>,
        seen: &mut HashSet<String>,
    ) -> Vec<String> {
        let mut out = Vec::new();
        for dep in deps {
            match excluded.get(dep) {
                None => out.push(dep.clone()),
                Some(inner) => {
                    if seen.insert(dep.clone()) {
                        out.extend(kept(inner, excluded, seen));
                    }
                }
            }
        }
        out
    }
    let tasks: Vec<DivisionTask> = tasks
        .into_iter()
        .filter(|t| !excluded.contains_key(&t.task_id))
        .map(|mut t| {
            let mut deps = kept(&t.depends_on, &excluded, &mut HashSet::new());
            let mut seen = HashSet::new();
            deps.retain(|d| seen.insert(d.clone()));
            t.depends_on = deps;
            t
        })
        .collect();

    // Stable topological order. Unknown dependencies are ignored; a cycle keeps
    // the leader's order for the tasks left.
    let ids: HashSet<String> = tasks.iter().map(|t| t.task_id.clone()).collect();
    let mut done: HashSet<String> = HashSet::new();
    let mut remaining: Vec<DivisionTask> = tasks;
    let mut ordered = Vec::with_capacity(remaining.len());
    while !remaining.is_empty() {
        let ready = remaining.iter().position(|t| {
            t.depends_on
                .iter()
                .all(|d| done.contains(d) || !ids.contains(d))
        });
        let task = remaining.remove(ready.unwrap_or(0));
        done.insert(task.task_id.clone());
        ordered.push(task);
    }
    ordered
}

pub(crate) fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let kept: String = text.chars().take(max).collect();
    format!("{kept}\n…(長いため省略)")
}

/// The execute route accepts localWorkspaceContext and input, but drops chatHistory.
/// Budget prior results separately so a large workspace can't hide a prerequisite.
fn with_prior_context(input: String, outputs: &[(DivisionTask, String)]) -> String {
    let mut entries = Vec::new();
    let mut total = 0;
    for (task, output) in outputs.iter().rev() {
        if output.trim().is_empty() || is_file_search_role(&task.role) {
            continue;
        }
        let entry = format!(
            "## 先行タスクの出力: {} — {}\n\n{}",
            task.role,
            task.title,
            truncate_chars(output.trim(), MAX_CHARS_PER_CONTEXT)
        );
        total += entry.chars().count() + 2;
        if total > MAX_TOTAL_CONTEXT_CHARS {
            entries.push("（古い先行出力は上限のため省略）".to_string());
            break;
        }
        entries.push(entry);
    }
    if entries.is_empty() {
        return input;
    }
    entries.reverse();
    entries.push(input);
    entries.join("\n\n")
}

/// The input of a step (Orchestra's `startTaskExecute`).
pub(crate) fn task_input(request: &str, task: &DivisionTask, existing_files: &[String]) -> String {
    let mut lines = vec![
        "## ユーザーの元のリクエスト".to_string(),
        request.to_string(),
        String::new(),
        "## あなたの担当タスク".to_string(),
        format!("- ロール: {}", task.role),
        format!("- タイトル: {}", task.title),
    ];
    if !task.description.is_empty() {
        lines.push(format!("- 説明: {}", task.description));
    }
    if !task.reason.is_empty() {
        lines.push(format!("- 目的: {}", task.reason));
    }
    lines.push(String::new());
    lines.push("## 指示".to_string());
    lines.push("先行タスクの出力がある場合は上に記載しています。それを参考に、あなたの担当タスクを遂行してください。出力は Markdown 形式で、後続エージェントが直接利用できるよう具体的・網羅的にまとめてください。".to_string());
    if is_code_role(&task.role) {
        lines.push(String::new());
        lines.push("### 出力フォーマット (必須)".to_string());
        lines.push("- 既存ファイルの編集: SEARCH/REPLACE ブロック".to_string());
        lines.push("- 新規ファイル: ```lang:path/to/file``` ブロック".to_string());
        lines.push("- セットアップ・動作確認のコマンド (依存の追加、テスト実行など): ```bash``` ブロック。サーバーの起動など終わらないコマンドは書かない".to_string());
        lines.push("- 探索系コマンド (find / ls / cat / grep / head / tail) は禁止。コンテキストは既に揃っています。".to_string());
        if !existing_files.is_empty() {
            lines.push(String::new());
            lines.push("### ワークスペースに既に存在するファイル（必ず編集すること）".to_string());
            for path in existing_files.iter().take(200) {
                lines.push(format!("- `{path}`"));
            }
            lines.push(String::new());
            lines.push("上記ファイルは既に存在します。SEARCH/REPLACE 形式で**差分編集**してください。新規作成ブロックで同じパスを上書きしないでください。".to_string());
        }
        lines.push(String::new());
        lines.push(CODE_OUTPUT_INSTRUCTIONS.to_string());
    }
    lines.join("\n")
}

pub(crate) fn render_command_results(results: &[CommandResult]) -> String {
    results
        .iter()
        .map(|r| {
            let status = if r.timed_out {
                "タイムアウト".to_string()
            } else {
                match r.exit_code {
                    Some(0) => "成功 (exit 0)".to_string(),
                    Some(code) => format!("失敗 (exit {code})"),
                    None => "失敗".to_string(),
                }
            };
            format!(
                "### `{}` — {status}\n\n```\n{}\n```",
                r.command,
                truncate_chars(r.output.trim(), COMMAND_OUTPUT_IN_PROMPT)
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The final reviewer's input (Orchestra's `reviewPrompt`).
fn review_input(
    request: &str,
    output_count: usize,
    summary: &RunSummary,
    failures: &[String],
    apply_changes: bool,
    skipped_commands: usize,
) -> String {
    let mut lines = vec![
        "## ユーザーの要求".to_string(),
        request.to_string(),
        String::new(),
    ];
    if !apply_changes {
        lines.push(
            "プレビューです。変更もコマンドも実行していません。提案内容のみ評価してください。"
                .to_string(),
        );
    }
    if !failures.is_empty() {
        lines.push("## 失敗したステップ（未完了として扱ってください）".to_string());
        lines.extend(failures.iter().map(|failure| format!("- {failure}")));
    }
    if !summary.applied.is_empty() {
        lines.push("## ファイルの反映結果（本文はワークスペースを参照）".to_string());
        for change in &summary.applied {
            match &change.outcome {
                ApplyOutcome::Skipped(reason) => {
                    lines.push(format!("- {}: 未反映 ({reason})", change.path))
                }
                _ => lines.push(format!("- {}: 反映済み", change.path)),
            }
        }
        lines.push(String::new());
    }
    if skipped_commands > 0 {
        lines.push(format!(
            "未実行のコマンドが {skipped_commands} 件あります。成功とみなさないでください。"
        ));
    }
    let commands = &summary.commands;
    if !commands.is_empty() {
        lines.push("## コマンドの実行結果（作業フォルダで実際に実行したもの）".to_string());
        lines.push(render_command_results(commands));
        lines.push(String::new());
    }
    lines.push("## 指示".to_string());
    lines.push("あなたはファイルを開いたりコマンドを実行したりできません。確認のための文章は書かず、添付の内容だけで判定してください。".to_string());
    if !commands.is_empty() {
        lines.push("コマンドの実行結果 (成功・失敗と出力) も判定の根拠にしてください。失敗したコマンドがあれば、その原因と直し方を具体的に書いてください。".to_string());
    }
    lines.push(format!(
        "Leader が分解した各タスクの出力 ({output_count} 件、長い場合は一部省略) を参照してください。それら全体を最終レビューし、評価結果と改善提案を Markdown で返してください。"
    ));
    lines.push(String::new());
    lines.push("### 出力要件".to_string());
    lines.push("- 1 行目に必ず `判定: 合格` または `判定: 不合格` を明記。".to_string());
    lines.push("- 続けて、観点別の所見・具体的な改善指示を箇条書きで。修正対象ファイル / 関数 / 実装手順を具体的に書いてください。".to_string());
    lines.join("\n")
}

/// Division sends errors both as standalone events and as a status in a final response.
fn check_execute_status(value: &serde_json::Value, event: &str) -> Result<(), DivisionRunError> {
    let error = value
        .get("error")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    if event == "error"
        || error.is_some()
        || matches!(
            value["status"].as_str(),
            Some("error" | "failed" | "cancelled" | "canceled")
        )
    {
        let message = error
            .or_else(|| value["errorMsg"].as_str())
            .or_else(|| value["message"].as_str())
            .unwrap_or("Division task failed");
        return Err(DivisionRunError::Failed(message.to_string()));
    }
    Ok(())
}

fn checked_output(output: String) -> Result<String, DivisionRunError> {
    if output.trim().is_empty() {
        return Err(DivisionRunError::Failed(
            "Division returned no output".to_string(),
        ));
    }
    Ok(output)
}

/// Accept Division's JSON-tagged SSE events and older named SSE events. A dropped
/// connection is not a successful response, even if the last code fence closed.
pub(crate) fn read_execute_response(
    content_type: &str,
    body: impl Read,
    on_text: &mut dyn FnMut(&str),
) -> Result<String, DivisionRunError> {
    let invalid = |err| DivisionRunError::Failed(format!("invalid Division response: {err}"));
    if !content_type
        .to_ascii_lowercase()
        .contains("text/event-stream")
    {
        let value: serde_json::Value =
            serde_json::from_reader(BufReader::new(body)).map_err(invalid)?;
        check_execute_status(&value, "")?;
        let output = value["output"]
            .as_str()
            .or_else(|| {
                value
                    .pointer("/task/output")
                    .and_then(serde_json::Value::as_str)
            })
            .or_else(|| value["result"].as_str())
            .unwrap_or_default();
        let output = checked_output(output.to_string())?;
        on_text(&output);
        return Ok(output);
    }

    let mut output = String::new();
    let mut event = String::new();
    for line in BufReader::new(body).lines() {
        let line = line?;
        if let Some(name) = line.strip_prefix("event:") {
            event = name.trim().to_string();
            continue;
        }
        if line.trim().is_empty() {
            event.clear();
            continue;
        }
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        if data.trim() == "[DONE]" {
            return checked_output(output);
        }
        let value: serde_json::Value = serde_json::from_str(data).map_err(invalid)?;
        let kind = value["type"].as_str().unwrap_or(&event);
        check_execute_status(&value, kind)?;
        match kind {
            "done" | "finish" => {
                if let Some(full) = value["output"].as_str().filter(|s| !s.is_empty()) {
                    if let Some(rest) = full.strip_prefix(&output)
                        && !rest.is_empty()
                    {
                        on_text(rest);
                    }
                    output = full.to_string();
                }
                return checked_output(output);
            }
            "" | "message" | "chunk" | "delta" => {
                if let Some(text) = value["text"].as_str() {
                    output.push_str(text);
                    on_text(text);
                }
            }
            // In particular, never show or apply code from thinking events.
            _ => {}
        }
        event.clear();
    }
    Err(DivisionRunError::Failed(
        "Division stream ended before completion".to_string(),
    ))
}

pub(crate) struct Api<'a> {
    pub client: reqwest::blocking::Client,
    pub options: &'a RunOptions,
}

impl Api<'_> {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.options.api_base_url.trim_end_matches('/'))
    }

    fn create_tasks(&self) -> Result<(String, Vec<DivisionTask>, bool), DivisionRunError> {
        let response = self
            .client
            .post(self.url("/api/tasks/create"))
            .bearer_auth(&self.options.token)
            .json(&serde_json::json!({
                "projectId": self.options.project_id,
                "input": self.options.input,
                "workspacePath": self.options.workspace.to_string_lossy(),
            }))
            .send()?;
        let created: TaskCreateResponse = error_for_response(response)?.json()?;
        if let Some(error) = created.error.filter(|e| !e.is_empty()) {
            return Err(DivisionRunError::Failed(error));
        }
        Ok((
            created.session_id.unwrap_or_default(),
            normalize_tasks(&created.tasks),
            created.workflow == Some(true),
        ))
    }

    fn execute(
        &self,
        role: &str,
        input: &str,
        session_id: &str,
        workspace_markdown: &str,
        step_system_prompt: &str,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<String, DivisionRunError> {
        let mut body = serde_json::json!({
            "projectId": self.options.project_id,
            "roleSlug": role,
            "input": input,
            "stream": true,
            "workspacePath": self.options.workspace.to_string_lossy(),
        });
        if !session_id.is_empty() {
            body["sessionId"] = session_id.into();
        }
        if !workspace_markdown.is_empty() {
            body["localWorkspaceContext"] = workspace_markdown.into();
        }
        if !step_system_prompt.trim().is_empty() {
            body["stepSystemPrompt"] = step_system_prompt.trim().into();
        }
        self.stream("/api/tasks/execute", &body, on_text)
    }

    /// Asks one model directly, without a project.
    pub(crate) fn generate(
        &self,
        model_id: &str,
        input: &str,
        system_prompt: &str,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<String, DivisionRunError> {
        let body = serde_json::json!({
            // Division resolves a model ID to its provider.
            "provider": model_id,
            "input": input,
            "systemPrompt": system_prompt,
        });
        self.stream("/api/generate/stream", &body, on_text)
    }

    fn stream(
        &self,
        path: &str,
        body: &serde_json::Value,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<String, DivisionRunError> {
        let response = self
            .client
            .post(self.url(path))
            .bearer_auth(&self.options.token)
            .header("Accept", "text/event-stream, application/json")
            .json(body)
            .send()?;
        let response = error_for_response(response)?;
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        read_execute_response(&content_type, response, on_text)
    }
}

/// Runs `command` in `cwd` with a time limit, capturing its output.
pub fn run_command(command: &str, cwd: &Path) -> CommandResult {
    let mut process = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(command);
        c
    } else {
        let mut c = Command::new("sh");
        c.arg("-c").arg(command);
        c
    };
    let child = process
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(err) => {
            return CommandResult {
                command: command.to_string(),
                exit_code: None,
                output: err.to_string(),
                timed_out: false,
            };
        }
    };
    let readers: Vec<_> = [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    .map(|mut stream| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stream.read_to_end(&mut bytes);
            bytes
        })
    })
    .collect();
    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() >= COMMAND_TIMEOUT => {
                timed_out = true;
                let _ = child.kill();
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(_) => break None,
        }
    };
    let mut output = String::new();
    for reader in readers {
        if let Ok(bytes) = reader.join() {
            output.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    CommandResult {
        command: command.to_string(),
        exit_code: if timed_out {
            None
        } else {
            status.and_then(|s| s.code())
        },
        output: truncate_chars(&output, COMMAND_OUTPUT_CAP),
        timed_out,
    }
}

/// Apply only a fully parsed answer. The summary also retains any skipped edits
/// so the reviewer can distinguish the proposal from the actual files.
pub(crate) fn handle_coder_output(
    output: &str,
    options: &RunOptions,
    summary: &mut RunSummary,
    commands: &mut Vec<String>,
    observer: &mut dyn RunObserver,
) -> Result<(), DivisionRunError> {
    let parsed = try_parse_output(output).map_err(DivisionRunError::Failed)?;
    commands.extend(parsed.commands);
    if !options.apply_changes || parsed.files.is_empty() {
        return Ok(());
    }
    let results = apply_changes(&options.workspace, &parsed.files);
    let skipped = results
        .iter()
        .filter(|r| matches!(r.outcome, ApplyOutcome::Skipped(_)))
        .count();
    observer.event(RunEvent::FilesApplied(results.clone()));
    summary.applied.extend(results);
    if skipped > 0 {
        return Err(DivisionRunError::Failed(format!(
            "{skipped} file changes could not be applied"
        )));
    }
    Ok(())
}

fn refreshed_workspace(root: &Path, applied: &[ApplyResult]) -> WorkspaceContext {
    let changed = applied
        .iter()
        .filter(|r| !matches!(r.outcome, ApplyOutcome::Skipped(_)))
        .filter_map(|r| crate::apply::resolve_in_workspace(root, &r.path))
        .collect();
    collect_with_priority(root, &changed)
}

/// Runs the commands the answers proposed and returns how many were left unrun.
/// Commands can change files too, so none run on a preview or a partial result.
pub(crate) fn run_commands(
    commands: Vec<String>,
    all_steps_ok: bool,
    options: &RunOptions,
    summary: &mut RunSummary,
    observer: &mut dyn RunObserver,
) -> usize {
    let mut skipped = 0;
    for command in commands {
        let run = options.apply_changes
            && all_steps_ok
            && match options.commands {
                CommandPolicy::Run => true,
                CommandPolicy::Ask => observer.approve_command(&command),
                CommandPolicy::Skip => false,
            };
        if !run {
            skipped += 1;
            observer.event(RunEvent::CommandSkipped(command));
            continue;
        }
        observer.event(RunEvent::CommandStarted(command.clone()));
        let result = run_command(&command, &options.workspace);
        observer.event(RunEvent::CommandFinished(result.clone()));
        summary.commands.push(result);
    }
    skipped
}

/// Runs the request as a Division Project. Blocking.
pub fn run_blocking(
    options: &RunOptions,
    observer: &mut dyn RunObserver,
) -> Result<RunSummary, DivisionRunError> {
    let api = Api {
        client: api_client()?,
        options,
    };
    let mut workspace = collect_workspace(&options.workspace);
    observer.event(RunEvent::WorkspaceRead {
        paths: workspace.paths.len(),
        files: workspace.files.len(),
    });
    let mut workspace_markdown = workspace.to_markdown();

    let (session_id, tasks, from_workflow) = api.create_tasks()?;
    let mut tasks = plan_tasks(tasks, from_workflow);
    if !tasks.iter().any(|t| is_file_search_role(&t.role)) {
        tasks.insert(
            0,
            DivisionTask {
                task_id: "auto-filesearch".to_string(),
                role: "filesearch".to_string(),
                title: "ファイル読み込み".to_string(),
                ..Default::default()
            },
        );
    }
    let mut steps: Vec<PlannedStep> = tasks
        .iter()
        .map(|t| PlannedStep {
            role: t.role.clone(),
            title: t.title.clone(),
        })
        .collect();
    steps.push(PlannedStep {
        role: "reviewer".to_string(),
        title: "最終レビュー".to_string(),
    });
    let total = steps.len();
    observer.event(RunEvent::Planned {
        steps,
        from_workflow,
    });

    let mut summary = RunSummary {
        session_id: session_id.clone(),
        steps: total,
        ..Default::default()
    };
    let mut outputs: Vec<(DivisionTask, String)> = Vec::new();
    let mut failed = HashSet::<String>::new();
    let mut failures = Vec::new();
    let mut commands: Vec<String> = Vec::new();

    for (index, task) in tasks.iter().enumerate() {
        let number = index + 1;
        observer.event(RunEvent::StepStarted {
            number,
            total,
            role: task.role.clone(),
            title: task.title.clone(),
        });
        let result = if let Some(dep) = task.depends_on.iter().find(|dep| failed.contains(*dep)) {
            Err(DivisionRunError::Failed(format!(
                "prerequisite {dep} failed"
            )))
        } else if is_file_search_role(&task.role) {
            let text = format!(
                "作業フォルダの {} ファイルを読み込みました（本文つき {} ファイル）。\n",
                workspace.paths.len(),
                workspace.files.len()
            );
            observer.event(RunEvent::Text(text));
            Ok(None)
        } else if !task.output.trim().is_empty() {
            // The server already ran this step (for example image generation).
            observer.event(RunEvent::Text(task.output.clone()));
            Ok(Some(task.output.clone()))
        } else {
            let input = task_input(&options.input, task, &workspace.paths);
            let input = with_prior_context(input, &outputs);
            api.execute(
                &task.role,
                &input,
                &session_id,
                &workspace_markdown,
                &task.system_prompt,
                &mut |text| observer.event(RunEvent::Text(text.to_string())),
            )
            .and_then(|output| {
                if is_code_role(&task.role) {
                    let before = summary.applied.len();
                    let result = handle_coder_output(
                        &output,
                        options,
                        &mut summary,
                        &mut commands,
                        observer,
                    );
                    if summary.applied.len() != before {
                        workspace = refreshed_workspace(&options.workspace, &summary.applied);
                        workspace_markdown = workspace.to_markdown();
                    }
                    result?;
                }
                Ok(Some(output))
            })
        };
        let error = match result {
            Ok(Some(output)) => {
                outputs.push((task.clone(), output));
                None
            }
            Ok(None) => None,
            Err(err) => {
                failed.insert(task.task_id.clone());
                summary.failed_steps += 1;
                failures.push(format!("{} ({}): {err}", task.task_id, task.role));
                Some(err.to_string())
            }
        };
        observer.event(RunEvent::StepFinished { number, error });
    }

    let skipped_commands =
        run_commands(commands, failed.is_empty(), options, &mut summary, observer);

    // Commands such as formatters may change what the reviewer should see.
    if !summary.commands.is_empty() {
        workspace_markdown =
            refreshed_workspace(&options.workspace, &summary.applied).to_markdown();
    }

    // Final review.
    observer.event(RunEvent::StepStarted {
        number: total,
        total,
        role: "reviewer".to_string(),
        title: "最終レビュー".to_string(),
    });
    let input = review_input(
        &options.input,
        outputs.len(),
        &summary,
        &failures,
        options.apply_changes,
        skipped_commands,
    );
    let input = with_prior_context(input, &outputs);
    match api.execute(
        REVIEW_ROLE,
        &input,
        &session_id,
        &workspace_markdown,
        "",
        &mut |text| observer.event(RunEvent::Text(text.to_string())),
    ) {
        Ok(review) => {
            summary.review = review;
            observer.event(RunEvent::StepFinished {
                number: total,
                error: None,
            });
        }
        Err(err) => {
            summary.failed_steps += 1;
            observer.event(RunEvent::StepFinished {
                number: total,
                error: Some(err.to_string()),
            });
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn task(id: &str, role: &str, deps: &[&str]) -> DivisionTask {
        DivisionTask {
            task_id: id.to_string(),
            role: role.to_string(),
            title: id.to_string(),
            depends_on: deps.iter().map(ToString::to_string).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn normalizes_ids_and_index_dependencies() {
        let value = serde_json::json!([
            { "id": "a1", "role": "planner", "title": "Plan", "orderIndex": 0 },
            { "id": "b2", "role": "coder", "title": "Code", "orderIndex": 1, "dependsOn": [0, "0", "a1", 1, 9] },
            { "role": "writer", "dependsOn": ["b2"], "systemPrompt": "Be brief" },
            { "id": "a1", "role": "coder" },
        ]);
        let tasks = normalize_tasks(&value);
        assert_eq!(
            tasks.iter().map(|t| t.task_id.as_str()).collect::<Vec<_>>(),
            vec!["a1", "b2", "task-2", "a1-3"]
        );
        assert_eq!(tasks[1].depends_on, vec!["a1".to_string()]);
        assert_eq!(tasks[2].depends_on, vec!["b2".to_string()]);
        assert_eq!(tasks[2].system_prompt, "Be brief");
        assert_eq!(tasks[0].title, "Plan");
    }

    #[test]
    fn plan_drops_reviewers_and_orders_by_dependency() {
        let tasks = vec![
            task("fix", "coder", &["review"]),
            task("review", "reviewer", &["code"]),
            task("code", "coder", &["plan"]),
            task("plan", "planner", &[]),
        ];
        let planned = plan_tasks(tasks, false);
        assert_eq!(
            planned
                .iter()
                .map(|t| t.task_id.as_str())
                .collect::<Vec<_>>(),
            vec!["plan", "code", "fix"]
        );
        assert_eq!(planned[2].depends_on, vec!["code".to_string()]);
    }

    #[test]
    fn plan_keeps_reviewer_steps_of_a_project_workflow() {
        let tasks = vec![task("a", "coder", &[]), task("b", "reviewer", &["a"])];
        let planned = plan_tasks(tasks, true);
        assert_eq!(planned.len(), 2);
    }

    #[test]
    fn plan_survives_cycles() {
        let tasks = vec![task("a", "coder", &["b"]), task("b", "writer", &["a"])];
        assert_eq!(plan_tasks(tasks, false).len(), 2);
    }

    #[test]
    fn coder_input_carries_the_output_rules_and_existing_files() {
        let input = task_input(
            "Add a button",
            &task("c", "coder", &[]),
            &["src/app.ts".to_string()],
        );
        assert!(input.contains("## ユーザーの元のリクエスト\nAdd a button"));
        assert!(input.contains("- `src/app.ts`"));
        assert!(input.contains("SEARCH/REPLACE"));
        let writer = task_input(
            "Add a button",
            &task("w", "writer", &[]),
            &["src/app.ts".to_string()],
        );
        assert!(!writer.contains("src/app.ts"));
    }

    #[test]
    fn prior_context_skips_file_search_and_truncates() {
        let outputs = vec![
            (task("f", "filesearch", &[]), "files".to_string()),
            (
                task("p", "planner", &[]),
                "x".repeat(MAX_CHARS_PER_CONTEXT + 10),
            ),
        ];
        let input = with_prior_context("request".to_string(), &outputs);
        assert!(input.starts_with("## 先行タスクの出力: planner — p"));
        assert!(input.ends_with("…(長いため省略)\n\nrequest"));
        assert!(!input.contains("filesearch"));
    }

    #[test]
    fn reads_streamed_and_json_responses() {
        let sse = "event: chunk\ndata: {\"text\":\"Hel\"}\n\ndata: {\"text\":\"lo\"}\n\nevent: done\ndata: {\"output\":\"Hello!\",\"provider\":\"x\"}\n\n";
        let mut streamed = String::new();
        let output = read_execute_response(
            "text/event-stream; charset=utf-8",
            sse.as_bytes(),
            &mut |t| streamed.push_str(t),
        )
        .unwrap();
        assert_eq!(streamed, "Hello!");
        assert_eq!(output, "Hello!");

        let mut seen = String::new();
        let output = read_execute_response(
            "application/json",
            r#"{"task":{"output":"Done"}}"#.as_bytes(),
            &mut |t| seen.push_str(t),
        )
        .unwrap();
        assert_eq!((output.as_str(), seen.as_str()), ("Done", "Done"));

        let error = read_execute_response(
            "text/event-stream",
            "event: error\ndata: {\"error\":\"quota\"}\n\n".as_bytes(),
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "quota");
    }

    #[test]
    fn division_events_keep_thinking_out_of_code_and_terminal() {
        let stream = concat!(
            "data: {\"type\":\"thinking\",\"text\":\"draft\"}\n\n",
            "data: {\"type\":\"chunk\",\"text\":\"答え\"}\n\n",
            "data: {\"type\":\"done\",\"status\":\"success\"}\n\n",
        );
        let mut displayed = String::new();
        let output = read_execute_response("text/event-stream", stream.as_bytes(), &mut |s| {
            displayed.push_str(s)
        })
        .unwrap();
        assert_eq!(output, "答え");
        assert_eq!(displayed, output);
    }

    #[test]
    fn partial_or_failed_responses_never_return_applicable_output() {
        let chunk = "data: {\"type\":\"chunk\",\"text\":\"```txt:app.txt\\npartial\\n```\"}\n\n";
        for tail in [
            "",
            "data: {\"type\":\"error\",\"message\":\"quota\"}\n\n",
            "data: {\"type\":\"done\",\"status\":\"error\",\"errorMsg\":\"quota\"}\n\n",
            "data: {broken}\n\ndata: {\"type\":\"done\"}\n\n",
        ] {
            let stream = format!("{chunk}{tail}");
            let err = read_execute_response("text/event-stream", stream.as_bytes(), &mut |_| {})
                .unwrap_err();
            if tail.contains("quota") {
                assert_eq!(err.to_string(), "quota");
            }
        }
        for body in [
            r#"{"status":"error","errorMsg":"quota","output":"partial"}"#,
            "{}",
            "invalid",
        ] {
            assert!(
                read_execute_response("application/json", body.as_bytes(), &mut |_| {}).is_err()
            );
        }
    }

    #[test]
    fn command_failures_and_timeouts_fail_the_run() {
        for (exit_code, timed_out) in [(Some(1), false), (None, false), (None, true)] {
            let summary = RunSummary {
                commands: vec![CommandResult {
                    command: "test".into(),
                    exit_code,
                    output: String::new(),
                    timed_out,
                }],
                ..RunSummary::default()
            };
            assert!(!summary.succeeded());
            assert_eq!(summary.failed_commands(), 1);
        }
    }

    struct Recorder {
        events: Vec<RunEvent>,
        approve: bool,
    }

    impl RunObserver for Recorder {
        fn event(&mut self, event: RunEvent) {
            self.events.push(event);
        }

        fn approve_command(&mut self, _command: &str) -> bool {
            self.approve
        }
    }

    /// A fake Division API: answers create with a plan, and execute by role.
    fn fake_api(
        planner_output: &'static str,
    ) -> (
        String,
        std::sync::mpsc::Receiver<(String, serde_json::Value)>,
    ) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr().to_ip().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let value: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
                let path = request.url().to_string();
                let _ = tx.send((path.clone(), value.clone()));
                let sse = |text: &str| {
                    let data = serde_json::json!({ "type": "chunk", "text": text }).to_string();
                    tiny_http::Response::from_string(format!(
                        "data: {data}\n\ndata: {{\"type\":\"done\",\"status\":\"success\"}}\n\n"
                    ))
                    .with_header(
                        "Content-Type: text/event-stream"
                            .parse::<tiny_http::Header>()
                            .unwrap(),
                    )
                };
                let response = match (path.as_str(), value["roleSlug"].as_str()) {
                    ("/api/tasks/create", _) => tiny_http::Response::from_string(
                        serde_json::json!({
                            "sessionId": "s1",
                            "tasks": [
                                { "id": "t-plan", "role": "planner", "title": "Plan", "orderIndex": 0 },
                                { "id": "t-code", "role": "coder", "title": "Code", "orderIndex": 1, "dependsOn": [0] },
                                { "id": "t-review", "role": "reviewer", "title": "Review", "orderIndex": 2, "dependsOn": [1] }
                            ]
                        })
                        .to_string(),
                    )
                    .with_header("Content-Type: application/json".parse::<tiny_http::Header>().unwrap()),
                    (_, Some("planner")) => sse(planner_output),
                    (_, Some("coder")) => sse("```txt:main.txt\n<<<SEARCH\nold\n===\nnew\n>>>REPLACE\n```\n```txt:docs/added.txt\nadded\n```\n```bash\necho ran > ran.txt\n```\n"),
                    (_, Some("review")) => sse("判定: 合格"),
                    _ => tiny_http::Response::from_string("not found").with_status_code(404),
                };
                let _ = request.respond(response);
            }
        });
        (url, rx)
    }

    #[cfg(unix)]
    #[test]
    fn runs_a_project_end_to_end_against_the_api() {
        let (url, requests) = fake_api("Plan: edit main.txt");
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("main.txt"), "old\n").unwrap();
        let options = RunOptions {
            api_base_url: url,
            token: "token".to_string(),
            project_id: "p1".to_string(),
            workspace: dir.path().to_path_buf(),
            input: "Change old to new".to_string(),
            apply_changes: true,
            commands: CommandPolicy::Ask,
        };
        let mut recorder = Recorder {
            events: Vec::new(),
            approve: true,
        };
        let summary = run_blocking(&options, &mut recorder).unwrap();

        assert_eq!(
            std::fs::read_to_string(dir.path().join("main.txt")).unwrap(),
            "new\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("docs/added.txt")).unwrap(),
            "added\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("ran.txt")).unwrap(),
            "ran\n"
        );
        assert_eq!(summary.session_id, "s1");
        assert_eq!(summary.steps, 4);
        assert_eq!(summary.failed_steps, 0);
        assert_eq!(summary.review, "判定: 合格");
        assert_eq!(summary.commands.len(), 1);
        assert!(summary.commands[0].succeeded());

        let planned = recorder.events.iter().find_map(|e| match e {
            RunEvent::Planned { steps, .. } => {
                Some(steps.iter().map(|s| s.role.clone()).collect::<Vec<_>>())
            }
            _ => None,
        });
        assert_eq!(
            planned,
            Some(vec![
                "filesearch".to_string(),
                "planner".to_string(),
                "coder".to_string(),
                "reviewer".to_string()
            ])
        );

        let requests: Vec<(String, serde_json::Value)> = requests.try_iter().collect();
        let roles: Vec<&str> = requests
            .iter()
            .map(|(_, b)| b["roleSlug"].as_str().unwrap_or("create"))
            .collect();
        assert_eq!(roles, vec!["create", "planner", "coder", "review"]);
        assert_eq!(requests[0].1["projectId"], "p1");
        let coder = &requests[2].1;
        assert_eq!(coder["sessionId"], "s1");
        assert!(coder["input"].as_str().unwrap().contains("- `main.txt`"));
        let workspace = coder["localWorkspaceContext"].as_str().unwrap();
        assert!(workspace.contains("### main.txt"));
        assert!(workspace.contains("old"));
        assert!(
            coder["input"]
                .as_str()
                .unwrap()
                .contains("Plan: edit main.txt")
        );
        assert!(coder.get("chatHistory").is_none());
        let review = requests[3].1["input"].as_str().unwrap();
        assert!(review.contains("docs/added.txt: 反映済み"));
        let snapshot = requests[3].1["localWorkspaceContext"].as_str().unwrap();
        assert!(snapshot.contains("### docs/added.txt"));
        assert!(snapshot.contains("new\n"));
        assert!(!snapshot.contains("old\n"));
        assert!(review.contains("`echo ran > ran.txt` — 成功 (exit 0)"));
    }

    #[test]
    fn failed_prerequisite_blocks_coder_and_informs_review() {
        let (url, requests) = fake_api("");
        let dir = tempfile::tempdir().unwrap();
        let options = RunOptions {
            api_base_url: url,
            token: "token".into(),
            project_id: "p1".into(),
            workspace: dir.path().to_path_buf(),
            input: "Update project".into(),
            apply_changes: true,
            commands: CommandPolicy::Run,
        };
        let mut recorder = Recorder {
            events: Vec::new(),
            approve: true,
        };
        let summary = run_blocking(&options, &mut recorder).unwrap();
        assert_eq!(summary.failed_steps, 2);
        assert!(!summary.succeeded());
        assert!(summary.applied.is_empty());
        let requests: Vec<_> = requests.try_iter().collect();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[2].1["roleSlug"], "review");
        assert!(
            requests[2].1["input"]
                .as_str()
                .unwrap()
                .contains("prerequisite t-plan failed")
        );
    }

    #[test]
    fn failed_edit_blocks_commands_and_is_reported_to_reviewer() {
        let (url, requests) = fake_api("Plan: edit main.txt");
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("main.txt");
        std::fs::write(&file, "different\n").unwrap();
        let options = RunOptions {
            api_base_url: url,
            token: "token".into(),
            project_id: "p1".into(),
            workspace: dir.path().to_path_buf(),
            input: "Update project".into(),
            apply_changes: true,
            commands: CommandPolicy::Run,
        };
        let mut recorder = Recorder {
            events: Vec::new(),
            approve: true,
        };
        let summary = run_blocking(&options, &mut recorder).unwrap();
        assert_eq!(summary.failed_steps, 1);
        assert!(!summary.succeeded());
        assert_eq!(std::fs::read_to_string(file).unwrap(), "different\n");
        assert!(summary.commands.is_empty());
        assert!(!dir.path().join("ran.txt").exists());
        let review = requests.try_iter().last().unwrap().1;
        assert!(
            review["input"]
                .as_str()
                .unwrap()
                .contains("main.txt: 未反映")
        );
        assert!(
            review["input"]
                .as_str()
                .unwrap()
                .contains("未実行のコマンド")
        );
    }

    #[test]
    fn declining_a_command_keeps_successful_edits() {
        let (url, _requests) = fake_api("Plan: edit main.txt");
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("main.txt");
        std::fs::write(&file, "old\n").unwrap();
        let options = RunOptions {
            api_base_url: url,
            token: "token".into(),
            project_id: "p1".into(),
            workspace: dir.path().to_path_buf(),
            input: "Update project".into(),
            apply_changes: true,
            commands: CommandPolicy::Ask,
        };
        let mut recorder = Recorder {
            events: Vec::new(),
            approve: false,
        };
        let summary = run_blocking(&options, &mut recorder).unwrap();
        assert!(summary.succeeded());
        assert_eq!(std::fs::read_to_string(file).unwrap(), "new\n");
        assert!(summary.commands.is_empty());
        assert!(!dir.path().join("ran.txt").exists());
    }

    #[test]
    fn preview_skips_commands_even_with_automatic_approval() {
        let (url, requests) = fake_api("Plan: edit main.txt");
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("main.txt"), "old\n").unwrap();
        let options = RunOptions {
            api_base_url: url,
            token: "token".to_string(),
            project_id: "p1".to_string(),
            workspace: dir.path().to_path_buf(),
            input: "Change old to new".to_string(),
            apply_changes: false,
            commands: CommandPolicy::Run,
        };
        let mut recorder = Recorder {
            events: Vec::new(),
            approve: true,
        };
        let summary = run_blocking(&options, &mut recorder).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("main.txt")).unwrap(),
            "old\n"
        );
        assert!(!dir.path().join("ran.txt").exists());
        assert!(summary.applied.is_empty());
        assert!(summary.commands.is_empty());
        assert!(summary.succeeded());
        let review = requests.try_iter().last().unwrap().1;
        assert!(review["input"].as_str().unwrap().contains("プレビュー"));
        assert!(
            recorder
                .events
                .contains(&RunEvent::CommandSkipped("echo ran > ran.txt".to_string()))
        );
    }

    #[cfg(unix)]
    #[test]
    fn runs_commands_in_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let ok = run_command("echo hi && pwd", dir.path());
        assert!(ok.succeeded());
        assert!(ok.output.starts_with("hi\n"));
        let failed = run_command("echo oops >&2; exit 3", dir.path());
        assert_eq!(failed.exit_code, Some(3));
        assert!(failed.output.contains("oops"));
    }
}
