//! Running a request with one model instead of a Division Project.
//!
//! The model list comes from the Division API (`GET /api/models`) and a run is a single
//! `POST /api/generate/stream`: no leader, roles or final review. The answer goes through
//! the same file edits, command approvals and events as a project run.
//! The chosen model is saved in `$CODEX_HOME/division_model.json`; without that file the
//! CLI runs as a Division Project.

use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use crate::orchestrate::Api;
use crate::orchestrate::CODE_OUTPUT_INSTRUCTIONS;
use crate::orchestrate::DivisionRunError;
use crate::orchestrate::RunEvent;
use crate::orchestrate::RunObserver;
use crate::orchestrate::RunOptions;
use crate::orchestrate::RunSummary;
use crate::orchestrate::api_client;
use crate::orchestrate::error_for_response;
use crate::orchestrate::handle_coder_output;
use crate::orchestrate::render_command_results;
use crate::orchestrate::run_commands;
use crate::orchestrate::truncate_chars;
use crate::workspace::collect_workspace;

const SELECTED_MODEL_FILE: &str = "division_model.json";
const MAX_HISTORY_TURNS: usize = 12;
const MAX_CHARS_PER_ANSWER: usize = 12_000;
const MAX_HISTORY_CHARS: usize = 60_000;

/// Providers whose models only make images, video or speech.
const MEDIA_PROVIDERS: &[&str] = &["bytedance", "elevenlabs", "kling", "minimax", "runway"];
/// Parts of model IDs that cannot answer a coding request in text.
const NON_TEXT_MODELS: &[&str] = &[
    "banana",
    "effort:",
    "image",
    "imagine",
    "live",
    "lyria",
    "sora",
    "transcribe",
    "tts",
    "veo-",
];

/// A model that can run a request on its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DivisionModel {
    pub id: String,
    pub name: String,
    /// The provider's display name, such as `xAI`.
    #[serde(default)]
    pub provider: String,
}

/// An earlier request of the conversation and its answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelTurn {
    pub request: String,
    pub answer: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderRow {
    #[serde(default)]
    id: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    models: Vec<ModelRow>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelRow {
    #[serde(default)]
    model_id: String,
    #[serde(default)]
    display_name: Option<String>,
}

/// Lists the text models Division offers, grouped by provider.
pub fn list_models_blocking(
    api_base_url: &str,
    token: &str,
) -> Result<Vec<DivisionModel>, DivisionRunError> {
    let response = api_client()?
        .get(format!("{}/api/models", api_base_url.trim_end_matches('/')))
        .bearer_auth(token)
        .send()?;
    let value: serde_json::Value = error_for_response(response)?.json()?;
    Ok(parse_models(&value))
}

/// Parses `GET /api/models`: `{ "providers": [{ id, displayName, models: [...] }] }`.
fn parse_models(value: &serde_json::Value) -> Vec<DivisionModel> {
    let mut models: Vec<DivisionModel> = Vec::new();
    for row in value["providers"].as_array().into_iter().flatten() {
        let Ok(provider) = ProviderRow::deserialize(row) else {
            continue;
        };
        if MEDIA_PROVIDERS.contains(&provider.id.as_str()) {
            continue;
        }
        for model in provider.models {
            let id = model.model_id.trim();
            if id.is_empty()
                || NON_TEXT_MODELS.iter().any(|part| id.contains(part))
                || models.iter().any(|known| known.id == id)
            {
                continue;
            }
            models.push(DivisionModel {
                id: id.to_string(),
                name: model
                    .display_name
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| id.to_string()),
                provider: provider.display_name.clone(),
            });
        }
    }
    models
}

/// Finds a model by ID, then by name (both case-insensitive).
pub fn find_model<'a>(models: &'a [DivisionModel], query: &str) -> Option<&'a DivisionModel> {
    let query = query.trim();
    models
        .iter()
        .find(|model| model.id.eq_ignore_ascii_case(query))
        .or_else(|| {
            models
                .iter()
                .find(|model| model.name.eq_ignore_ascii_case(query))
        })
}

fn selected_model_path(codex_home: &Path) -> PathBuf {
    codex_home.join(SELECTED_MODEL_FILE)
}

/// Reads the chosen model. `Ok(None)` means requests run as a Division Project.
pub fn load_selected_model(codex_home: &Path) -> io::Result<Option<DivisionModel>> {
    match fs::read_to_string(selected_model_path(codex_home)) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Saves the model to run requests with, or goes back to the Division Project with `None`.
pub fn save_selected_model(codex_home: &Path, model: Option<&DivisionModel>) -> io::Result<()> {
    let path = selected_model_path(codex_home);
    let Some(model) = model else {
        return match fs::remove_file(path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        };
    };
    fs::create_dir_all(codex_home)?;
    let text = serde_json::to_string_pretty(model)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    fs::write(path, text + "\n")
}

fn system_prompt() -> String {
    format!(
        "あなたは Orchestra CLI のコーディングエージェントです。ユーザーの作業フォルダの内容を参考に、依頼へ直接答えてください。\n質問には説明だけで答え、変更を頼まれたときだけコードを出力してください。\n\n{CODE_OUTPUT_INSTRUCTIONS}"
    )
}

/// The workspace, the latest turns that fit, then the request.
fn model_input(request: &str, workspace_markdown: &str, history: &[ModelTurn]) -> String {
    let mut turns = Vec::new();
    let mut total = 0;
    for turn in history.iter().rev().take(MAX_HISTORY_TURNS) {
        let text = format!(
            "### ユーザー\n{}\n\n### あなた\n{}",
            turn.request,
            truncate_chars(turn.answer.trim(), MAX_CHARS_PER_ANSWER)
        );
        total += text.chars().count();
        if total > MAX_HISTORY_CHARS {
            break;
        }
        turns.push(text);
    }
    turns.reverse();

    let mut parts = Vec::new();
    if !workspace_markdown.is_empty() {
        parts.push(workspace_markdown.to_string());
    }
    if !turns.is_empty() {
        parts.push(format!("## これまでの会話\n\n{}", turns.join("\n\n")));
    }
    parts.push(format!("## 依頼\n\n{request}"));
    parts.join("\n\n")
}

/// Runs the request with `model` alone. `options.project_id` is not used. Blocking.
///
/// [`RunSummary::answer`] holds the answer with its command results, for the next
/// request's `history`.
pub fn run_model_blocking(
    options: &RunOptions,
    model: &DivisionModel,
    history: &[ModelTurn],
    observer: &mut dyn RunObserver,
) -> Result<RunSummary, DivisionRunError> {
    let api = Api {
        client: api_client()?,
        options,
    };
    let workspace = collect_workspace(&options.workspace);
    observer.event(RunEvent::WorkspaceRead {
        paths: workspace.paths.len(),
        files: workspace.files.len(),
    });
    observer.event(RunEvent::StepStarted {
        number: 1,
        total: 1,
        role: model.name.clone(),
        title: model.id.clone(),
    });
    let mut summary = RunSummary {
        steps: 1,
        ..Default::default()
    };
    let input = model_input(&options.input, &workspace.to_markdown(), history);
    let mut commands = Vec::new();
    let result = api
        .generate(&model.id, &input, &system_prompt(), &mut |text| {
            observer.event(RunEvent::Text(text.to_string()))
        })
        .and_then(|answer| {
            summary.answer = answer;
            let answer = summary.answer.clone();
            handle_coder_output(&answer, options, &mut summary, &mut commands, observer)
        });
    let error = result.err().map(|err| err.to_string());
    if let Some(error) = &error {
        summary.failed_steps = 1;
        summary
            .answer
            .push_str(&format!("\n\n(この回答は反映できませんでした: {error})"));
    }
    let ok = error.is_none();
    observer.event(RunEvent::StepFinished { number: 1, error });

    run_commands(commands, ok, options, &mut summary, observer);
    if !summary.commands.is_empty() {
        let results = render_command_results(&summary.commands);
        summary
            .answer
            .push_str(&format!("\n\n(コマンドの実行結果)\n\n{results}"));
    }
    Ok(summary)
}

#[cfg(test)]
#[path = "models_tests.rs"]
mod tests;
