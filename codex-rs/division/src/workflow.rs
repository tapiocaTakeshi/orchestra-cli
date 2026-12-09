//! `.division/workflow.json`: the Leader's plan as a node graph (FR-030, FR-031).
//!
//! The format matches Orchestra's `divisionWorkflow.ts` and the Division API:
//! `{ version: 1, enabled, nodes: [{ id, type, data, position }], edges: [{ id, source, target }] }`.
//! A step depends on (`dependsOn`) the nodes whose edges lead into it. Loops are
//! expressed with `loop` / `loopEnd` nodes, so the edge graph itself must be acyclic.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::fmt;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use crate::roles::DivisionRole;

pub const WORKFLOW_FILE_NAME: &str = "workflow.json";
pub const WORKFLOW_VERSION: u32 = 1;
/// Upper bound for `for` counts and `while` rounds (same as Orchestra).
pub const MAX_LOOP_ITERATIONS: u32 = 10;
/// Rounds of a `while` loop when `maxIterations` is not set (same as Orchestra).
pub const DEFAULT_WHILE_ITERATIONS: u32 = 5;

/// Node kinds known to Orchestra's workflow editor (FR-031).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeType {
    Start,
    Role,
    Approval,
    End,
    Loop,
    LoopEnd,
    Parallel,
}

impl NodeType {
    pub const ALL: [NodeType; 7] = [
        NodeType::Start,
        NodeType::Role,
        NodeType::Approval,
        NodeType::End,
        NodeType::Loop,
        NodeType::LoopEnd,
        NodeType::Parallel,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            NodeType::Start => "start",
            NodeType::Role => "role",
            NodeType::Approval => "approval",
            NodeType::End => "end",
            NodeType::Loop => "loop",
            NodeType::LoopEnd => "loopEnd",
            NodeType::Parallel => "parallel",
        }
    }

    /// Parses a node type. Returns `None` for unknown types.
    pub fn parse(value: &str) -> Option<NodeType> {
        NodeType::ALL
            .into_iter()
            .find(|node_type| node_type.as_str() == value)
    }
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workflow {
    pub version: u32,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    pub nodes: Vec<WorkflowNode>,
    #[serde(default)]
    pub edges: Vec<WorkflowEdge>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowNode {
    pub id: String,
    /// Kept as text so that unknown types are reported by [`Workflow::validate`]
    /// with the node id instead of failing to parse (AC-031).
    #[serde(rename = "type")]
    pub node_type: String,
    #[serde(default)]
    pub data: WorkflowNodeData,
    #[serde(default)]
    pub position: WorkflowPosition,
}

impl WorkflowNode {
    pub fn kind(&self) -> Option<NodeType> {
        NodeType::parse(&self.node_type)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowNodeData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    /// `for` or `while` on `loop` nodes.
    #[serde(rename = "loop", default, skip_serializing_if = "Option::is_none")]
    pub loop_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_iterations: Option<u32>,
    /// Fields this crate does not know yet; kept so that saving does not drop them.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Editor coordinates. Stored as JSON numbers so integers stay integers on save.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowPosition {
    pub x: serde_json::Number,
    pub y: serde_json::Number,
}

impl Default for WorkflowPosition {
    fn default() -> Self {
        Self {
            x: serde_json::Number::from(0),
            y: serde_json::Number::from(0),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowEdge {
    pub id: String,
    pub source: String,
    pub target: String,
}

/// One problem found by [`Workflow::validate`], with its location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowIssue {
    UnsupportedVersion {
        found: u32,
    },
    DuplicateNodeId {
        node: String,
    },
    /// AC-031
    UnknownNodeType {
        node: String,
        node_type: String,
    },
    /// AC-002
    UnknownRole {
        node: String,
        role: String,
    },
    /// AC-007: an edge (`dependsOn`) refers to a node that does not exist.
    MissingDependency {
        edge: String,
        node: String,
    },
    /// AC-009: the nodes that are part of (or only reachable through) a cycle.
    Cycle {
        nodes: Vec<String>,
    },
    InvalidLoop {
        node: String,
        reason: String,
    },
}

impl fmt::Display for WorkflowIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WorkflowIssue::UnsupportedVersion { found } => {
                write!(
                    f,
                    "unsupported workflow version {found} (expected {WORKFLOW_VERSION})"
                )
            }
            WorkflowIssue::DuplicateNodeId { node } => {
                write!(f, "node `{node}`: duplicate node id")
            }
            WorkflowIssue::UnknownNodeType { node, node_type } => {
                let expected = NodeType::ALL
                    .into_iter()
                    .map(NodeType::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                write!(
                    f,
                    "node `{node}`: unknown node type `{node_type}` (expected one of: {expected})"
                )
            }
            WorkflowIssue::UnknownRole { node, role } => {
                let expected = DivisionRole::ALL
                    .into_iter()
                    .map(DivisionRole::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                write!(
                    f,
                    "node `{node}`: unknown role `{role}` (expected one of: {expected})"
                )
            }
            WorkflowIssue::MissingDependency { edge, node } => {
                write!(f, "edge `{edge}`: refers to missing node `{node}`")
            }
            WorkflowIssue::Cycle { nodes } => {
                write!(f, "dependency cycle between nodes: {}", nodes.join(", "))
            }
            WorkflowIssue::InvalidLoop { node, reason } => write!(f, "node `{node}`: {reason}"),
        }
    }
}

fn format_issues(issues: &[WorkflowIssue]) -> String {
    issues
        .iter()
        .map(|issue| format!("  - {issue}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug, thiserror::Error)]
pub enum WorkflowError {
    #[error("failed to access {}: {source}", .path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid workflow JSON: {0}")]
    Parse(#[source] serde_json::Error),
    #[error("failed to serialize workflow: {0}")]
    Serialize(#[source] serde_json::Error),
    #[error("workflow is invalid:\n{}", format_issues(.0))]
    Invalid(Vec<WorkflowIssue>),
}

impl Workflow {
    pub fn from_json_str(text: &str) -> Result<Workflow, WorkflowError> {
        serde_json::from_str(text).map_err(WorkflowError::Parse)
    }

    /// Pretty JSON (two-space indent, trailing newline), the layout Orchestra writes.
    pub fn to_json_string(&self) -> Result<String, WorkflowError> {
        let mut text = serde_json::to_string_pretty(self).map_err(WorkflowError::Serialize)?;
        text.push('\n');
        Ok(text)
    }

    pub fn load(path: &Path) -> Result<Workflow, WorkflowError> {
        let text = std::fs::read_to_string(path).map_err(|source| WorkflowError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Workflow::from_json_str(&text)
    }

    pub fn save(&self, path: &Path) -> Result<(), WorkflowError> {
        let text = self.to_json_string()?;
        std::fs::write(path, text).map_err(|source| WorkflowError::Io {
            path: path.to_path_buf(),
            source,
        })
    }

    pub fn node(&self, id: &str) -> Option<&WorkflowNode> {
        self.nodes.iter().find(|node| node.id == id)
    }

    /// The ids of the nodes that `id` waits for, in edge order without duplicates.
    pub fn depends_on(&self, id: &str) -> Vec<&str> {
        let mut sources: Vec<&str> = Vec::new();
        for edge in self.edges.iter().filter(|edge| edge.target == id) {
            if !sources.contains(&edge.source.as_str()) {
                sources.push(edge.source.as_str());
            }
        }
        sources
    }

    /// Checks the workflow before it runs (AC-002, AC-007, AC-009, AC-031).
    pub fn validate(&self) -> Result<(), WorkflowError> {
        let issues = self.issues();
        if issues.is_empty() {
            Ok(())
        } else {
            Err(WorkflowError::Invalid(issues))
        }
    }

    /// Every problem in the workflow, in a stable order.
    pub fn issues(&self) -> Vec<WorkflowIssue> {
        let mut issues = Vec::new();
        if self.version != WORKFLOW_VERSION {
            issues.push(WorkflowIssue::UnsupportedVersion {
                found: self.version,
            });
        }

        let mut ids: HashSet<&str> = HashSet::new();
        for node in &self.nodes {
            if !ids.insert(node.id.as_str()) {
                issues.push(WorkflowIssue::DuplicateNodeId {
                    node: node.id.clone(),
                });
            }
            match node.kind() {
                None => issues.push(WorkflowIssue::UnknownNodeType {
                    node: node.id.clone(),
                    node_type: node.node_type.clone(),
                }),
                Some(NodeType::Role) => {
                    let role = node.data.role.as_deref().unwrap_or_default();
                    if DivisionRole::parse(role).is_none() {
                        issues.push(WorkflowIssue::UnknownRole {
                            node: node.id.clone(),
                            role: role.to_string(),
                        });
                    }
                }
                Some(NodeType::Loop) => {
                    if let Some(reason) = loop_problem(&node.data) {
                        issues.push(WorkflowIssue::InvalidLoop {
                            node: node.id.clone(),
                            reason,
                        });
                    }
                }
                Some(_) => {}
            }
        }

        for edge in &self.edges {
            for endpoint in [&edge.source, &edge.target] {
                if !ids.contains(endpoint.as_str()) {
                    issues.push(WorkflowIssue::MissingDependency {
                        edge: edge.id.clone(),
                        node: endpoint.clone(),
                    });
                }
            }
        }

        let cycle = self.nodes_in_cycles(&ids);
        if !cycle.is_empty() {
            issues.push(WorkflowIssue::Cycle { nodes: cycle });
        }
        issues
    }

    /// Kahn's algorithm over the edges whose endpoints exist; what cannot be
    /// ordered is part of a cycle or depends on one.
    fn nodes_in_cycles(&self, ids: &HashSet<&str>) -> Vec<String> {
        let mut indegree: HashMap<&str, usize> = ids.iter().map(|id| (*id, 0)).collect();
        let mut targets: HashMap<&str, Vec<&str>> = HashMap::new();
        for edge in &self.edges {
            let (source, target) = (edge.source.as_str(), edge.target.as_str());
            if !ids.contains(source) || !ids.contains(target) {
                continue;
            }
            targets.entry(source).or_default().push(target);
            *indegree.entry(target).or_default() += 1;
        }

        let mut ready: VecDeque<&str> = indegree
            .iter()
            .filter(|(_, count)| **count == 0)
            .map(|(id, _)| *id)
            .collect();
        while let Some(id) = ready.pop_front() {
            for target in targets.get(id).into_iter().flatten() {
                if let Some(count) = indegree.get_mut(target) {
                    *count -= 1;
                    if *count == 0 {
                        ready.push_back(target);
                    }
                }
            }
        }

        let mut remaining: Vec<String> = indegree
            .into_iter()
            .filter(|(_, count)| *count > 0)
            .map(|(id, _)| id.to_string())
            .collect();
        remaining.sort();
        remaining
    }
}

fn loop_problem(data: &WorkflowNodeData) -> Option<String> {
    let in_range = |value: u32| (1..=MAX_LOOP_ITERATIONS).contains(&value);
    match data.loop_kind.as_deref() {
        // Orchestra treats a loop without a kind as `for`.
        None | Some("for") => match data.count {
            Some(count) if !in_range(count) => Some(format!(
                "`for` count {count} is outside 1..={MAX_LOOP_ITERATIONS}"
            )),
            _ => None,
        },
        Some("while") => match data.max_iterations {
            Some(max) if !in_range(max) => Some(format!(
                "`while` maxIterations {max} is outside 1..={MAX_LOOP_ITERATIONS}"
            )),
            _ => None,
        },
        Some(other) => Some(format!(
            "unknown loop kind `{other}` (expected `for` or `while`)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    /// Same shape as the `.division/workflow.json` the Leader writes: two
    /// parallel searches, an approval, and a `while` loop around coder/reviewer.
    const SAMPLE: &str = r#"{
  "version": 1,
  "enabled": true,
  "nodes": [
    { "id": "start", "type": "start", "data": {}, "position": { "x": 0, "y": 0 } },
    { "id": "step-1", "type": "role", "data": { "role": "file-searcher", "title": "Survey", "instruction": "Read the code" }, "position": { "x": 270, "y": -75 } },
    { "id": "step-2", "type": "role", "data": { "role": "searcher", "title": "Web" }, "position": { "x": 270, "y": 75 } },
    { "id": "step-3", "type": "role", "data": { "role": "writer", "title": "Spec" }, "position": { "x": 540, "y": 0 } },
    { "id": "approval-3", "type": "approval", "data": { "title": "Check the spec" }, "position": { "x": 810, "y": 0 } },
    { "id": "loop-1", "type": "loop", "data": { "loop": "while", "goal": "All Must ACs pass", "maxIterations": 3 }, "position": { "x": 1080, "y": 0 } },
    { "id": "step-4", "type": "role", "data": { "role": "coder", "title": "Build" }, "position": { "x": 1350, "y": 0 } },
    { "id": "step-5", "type": "role", "data": { "role": "reviewer", "title": "Review" }, "position": { "x": 1620, "y": 0 } },
    { "id": "loop-end-1", "type": "loopEnd", "data": {}, "position": { "x": 1890, "y": 0 } },
    { "id": "end", "type": "end", "data": {}, "position": { "x": 2160, "y": 0.5 } }
  ],
  "edges": [
    { "id": "e1", "source": "start", "target": "step-1" },
    { "id": "e2", "source": "start", "target": "step-2" },
    { "id": "e3", "source": "step-1", "target": "step-3" },
    { "id": "e4", "source": "step-2", "target": "step-3" },
    { "id": "e5", "source": "step-3", "target": "approval-3" },
    { "id": "e6", "source": "approval-3", "target": "loop-1" },
    { "id": "e7", "source": "loop-1", "target": "step-4" },
    { "id": "e8", "source": "step-4", "target": "step-5" },
    { "id": "e9", "source": "step-5", "target": "loop-end-1" },
    { "id": "e10", "source": "loop-end-1", "target": "end" }
  ]
}"#;

    fn sample() -> Workflow {
        Workflow::from_json_str(SAMPLE).expect("sample parses")
    }

    fn node_mut<'a>(workflow: &'a mut Workflow, id: &str) -> &'a mut WorkflowNode {
        workflow
            .nodes
            .iter_mut()
            .find(|node| node.id == id)
            .expect("node exists")
    }

    #[test]
    fn sample_workflow_is_valid() {
        let workflow = sample();
        assert_eq!(workflow.issues(), Vec::new());
        assert!(workflow.validate().is_ok());
    }

    #[test]
    fn depends_on_follows_incoming_edges() {
        let workflow = sample();
        assert_eq!(workflow.depends_on("step-3"), vec!["step-1", "step-2"]);
        assert_eq!(workflow.depends_on("start"), Vec::<&str>::new());
    }

    #[test]
    fn ac002_unknown_role_is_a_validation_error() {
        let mut workflow = sample();
        node_mut(&mut workflow, "step-3").data.role = Some("poet".to_string());
        assert_eq!(
            workflow.issues(),
            vec![WorkflowIssue::UnknownRole {
                node: "step-3".to_string(),
                role: "poet".to_string(),
            }]
        );
        assert!(matches!(
            workflow.validate(),
            Err(WorkflowError::Invalid(_))
        ));
    }

    #[test]
    fn ac002_role_node_without_role_is_a_validation_error() {
        let mut workflow = sample();
        node_mut(&mut workflow, "step-1").data.role = None;
        assert_eq!(
            workflow.issues(),
            vec![WorkflowIssue::UnknownRole {
                node: "step-1".to_string(),
                role: String::new(),
            }]
        );
    }

    #[test]
    fn ac007_dependency_on_missing_node_is_a_validation_error() {
        let mut workflow = sample();
        workflow.edges.push(WorkflowEdge {
            id: "e-ghost".to_string(),
            source: "step-99".to_string(),
            target: "step-4".to_string(),
        });
        assert_eq!(
            workflow.issues(),
            vec![WorkflowIssue::MissingDependency {
                edge: "e-ghost".to_string(),
                node: "step-99".to_string(),
            }]
        );
    }

    #[test]
    fn ac009_cycle_is_rejected_before_running() {
        let mut workflow = sample();
        workflow.edges.push(WorkflowEdge {
            id: "e-back".to_string(),
            source: "step-5".to_string(),
            target: "step-4".to_string(),
        });
        let issues = workflow.issues();
        let Some(WorkflowIssue::Cycle { nodes }) = issues.first() else {
            panic!("expected a cycle, got {issues:?}");
        };
        assert!(nodes.contains(&"step-4".to_string()));
        assert!(nodes.contains(&"step-5".to_string()));
        assert!(!nodes.contains(&"step-1".to_string()));
        assert!(workflow.validate().is_err());
    }

    #[test]
    fn ac009_self_dependency_is_rejected() {
        let mut workflow = sample();
        workflow.edges.push(WorkflowEdge {
            id: "e-self".to_string(),
            source: "step-2".to_string(),
            target: "step-2".to_string(),
        });
        assert!(
            workflow
                .issues()
                .iter()
                .any(|issue| matches!(issue, WorkflowIssue::Cycle { .. }))
        );
    }

    #[test]
    fn ac030_save_and_reload_is_identical() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(WORKFLOW_FILE_NAME);
        let workflow = sample();

        workflow.save(&path).expect("save");
        let reloaded = Workflow::load(&path).expect("load");
        assert_eq!(reloaded, workflow);

        // Saving again writes the same bytes.
        let first = std::fs::read_to_string(&path).expect("read");
        reloaded.save(&path).expect("save again");
        let second = std::fs::read_to_string(&path).expect("read again");
        assert_eq!(second, first);
    }

    #[test]
    fn ac030_round_trip_keeps_numbers_and_unknown_fields() {
        let text = r#"{"version":1,"enabled":false,"nodes":[{"id":"a","type":"role","data":{"role":"coder","systemPrompt":"Be brief","color":"crimson"},"position":{"x":12,"y":-3.5}}],"edges":[]}"#;
        let workflow = Workflow::from_json_str(text).expect("parse");
        let saved = workflow.to_json_string().expect("serialize");

        let original: serde_json::Value = serde_json::from_str(text).expect("json");
        let written: serde_json::Value = serde_json::from_str(&saved).expect("json");
        assert_eq!(written, original);
        assert_eq!(Workflow::from_json_str(&saved).expect("reparse"), workflow);
    }

    #[test]
    fn ac031_unknown_node_type_is_a_validation_error() {
        let mut workflow = sample();
        node_mut(&mut workflow, "approval-3").node_type = "vote".to_string();
        let issues = workflow.issues();
        assert_eq!(
            issues,
            vec![WorkflowIssue::UnknownNodeType {
                node: "approval-3".to_string(),
                node_type: "vote".to_string(),
            }]
        );
        // The message names the node so the user can find it (groundwork for AC-033).
        let message = WorkflowError::Invalid(issues).to_string();
        assert!(message.contains("approval-3"), "{message}");
        assert!(message.contains("vote"), "{message}");
    }

    #[test]
    fn ac031_every_known_node_type_is_accepted() {
        for node_type in NodeType::ALL {
            assert_eq!(NodeType::parse(node_type.as_str()), Some(node_type));
        }
        assert_eq!(NodeType::parse("for"), None);
    }

    #[test]
    fn loop_rounds_above_the_limit_are_rejected() {
        let mut workflow = sample();
        node_mut(&mut workflow, "loop-1").data.max_iterations = Some(MAX_LOOP_ITERATIONS + 1);
        assert!(matches!(
            workflow.issues().as_slice(),
            [WorkflowIssue::InvalidLoop { node, .. }] if node == "loop-1"
        ));
    }

    #[test]
    fn wrong_version_and_duplicate_ids_are_reported() {
        let mut workflow = sample();
        workflow.version = 2;
        let duplicate = workflow.nodes[1].clone();
        workflow.nodes.push(duplicate);
        assert_eq!(
            workflow.issues(),
            vec![
                WorkflowIssue::UnsupportedVersion { found: 2 },
                WorkflowIssue::DuplicateNodeId {
                    node: "step-1".to_string(),
                },
            ]
        );
    }

    #[test]
    fn malformed_json_is_a_parse_error() {
        assert!(matches!(
            Workflow::from_json_str("{ \"version\": 1, "),
            Err(WorkflowError::Parse(_))
        ));
    }
}
