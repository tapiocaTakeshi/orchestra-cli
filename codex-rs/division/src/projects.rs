//! Division projects of the signed-in account, and the project the CLI runs as.
//!
//! The project list comes from the Division API (`GET /api/projects`). The
//! selected project is saved in `$CODEX_HOME/division_project.json`.

use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use crate::orchestrate::DivisionRunError;
use crate::orchestrate::api_client;
use crate::orchestrate::error_for_response;

const SELECTED_PROJECT_FILE: &str = "division_project.json";

/// A Division project of the signed-in account.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DivisionProject {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

impl DivisionProject {
    /// The name to show, or the ID when the project has no name.
    pub fn display_name(&self) -> &str {
        self.name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(&self.id)
    }
}

/// The project `orchestra division run` uses when none is given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectedProject {
    pub id: String,
    pub name: String,
}

/// Lists the projects of the signed-in account, most recently updated first.
pub fn list_projects_blocking(
    api_base_url: &str,
    token: &str,
) -> Result<Vec<DivisionProject>, DivisionRunError> {
    let response = api_client()?
        .get(format!(
            "{}/api/projects",
            api_base_url.trim_end_matches('/')
        ))
        .bearer_auth(token)
        .send()?;
    let response = error_for_response(response)?;
    let value: serde_json::Value = response.json()?;
    Ok(parse_projects(value))
}

/// Parses `GET /api/projects`: an array of projects, or `{ "projects": [...] }`.
fn parse_projects(value: serde_json::Value) -> Vec<DivisionProject> {
    let rows = match value {
        serde_json::Value::Array(rows) => rows,
        serde_json::Value::Object(mut object) => match object.remove("projects") {
            Some(serde_json::Value::Array(rows)) => rows,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    let mut projects: Vec<DivisionProject> = rows
        .into_iter()
        .filter_map(|row| serde_json::from_value::<DivisionProject>(row).ok())
        .filter(|project| !project.id.trim().is_empty())
        .collect();
    // ISO 8601 timestamps sort as strings; projects without one go last.
    projects.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    projects
}

/// Finds a project by exact ID, then by name (case-insensitive).
pub fn find_project<'a>(
    projects: &'a [DivisionProject],
    query: &str,
) -> Option<&'a DivisionProject> {
    let query = query.trim();
    projects
        .iter()
        .find(|project| project.id == query)
        .or_else(|| {
            projects
                .iter()
                .find(|project| project.display_name().eq_ignore_ascii_case(query))
        })
}

fn selected_project_path(codex_home: &Path) -> PathBuf {
    codex_home.join(SELECTED_PROJECT_FILE)
}

/// Reads the selected project. Returns `Ok(None)` when none is selected.
pub fn load_selected_project(codex_home: &Path) -> io::Result<Option<SelectedProject>> {
    match fs::read_to_string(selected_project_path(codex_home)) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Saves the project to use when `orchestra division run` gets none.
pub fn save_selected_project(codex_home: &Path, project: &SelectedProject) -> io::Result<()> {
    fs::create_dir_all(codex_home)?;
    let text = serde_json::to_string_pretty(project)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    fs::write(selected_project_path(codex_home), text + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn project(id: &str, name: Option<&str>, updated_at: Option<&str>) -> DivisionProject {
        DivisionProject {
            id: id.to_string(),
            name: name.map(str::to_string),
            updated_at: updated_at.map(str::to_string),
        }
    }

    #[test]
    fn parses_projects_most_recent_first_and_skips_rows_without_an_id() {
        let value = serde_json::json!([
            { "id": "old", "name": "Old", "updatedAt": "2026-01-01T00:00:00Z" },
            { "id": "", "name": "No ID" },
            { "name": "Missing ID" },
            { "id": "new", "name": "New", "updatedAt": "2026-12-01T00:00:00Z", "ownerId": "u" },
            { "id": "undated" },
        ]);
        assert_eq!(
            parse_projects(value),
            vec![
                project("new", Some("New"), Some("2026-12-01T00:00:00Z")),
                project("old", Some("Old"), Some("2026-01-01T00:00:00Z")),
                project("undated", None, None),
            ]
        );
    }

    #[test]
    fn parses_projects_wrapped_in_an_object() {
        let value = serde_json::json!({ "projects": [{ "id": "p1", "name": "One" }] });
        assert_eq!(
            parse_projects(value),
            vec![project("p1", Some("One"), None)]
        );
    }

    #[test]
    fn finds_projects_by_id_then_by_name() {
        let projects = vec![
            project("p1", Some("main project"), None),
            project("p2", Some("Second"), None),
            project("p3", None, None),
        ];
        assert_eq!(
            find_project(&projects, "p2").map(|p| &p.id),
            Some(&"p2".to_string())
        );
        assert_eq!(
            find_project(&projects, "MAIN PROJECT").map(|p| &p.id),
            Some(&"p1".to_string())
        );
        assert_eq!(
            find_project(&projects, "p3").map(DivisionProject::display_name),
            Some("p3")
        );
        assert_eq!(find_project(&projects, "missing"), None);
    }

    #[test]
    fn saves_and_loads_the_selected_project() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_selected_project(dir.path()).unwrap(), None);
        let selected = SelectedProject {
            id: "p1".to_string(),
            name: "main project".to_string(),
        };
        save_selected_project(dir.path(), &selected).unwrap();
        assert_eq!(load_selected_project(dir.path()).unwrap(), Some(selected));
    }
}
