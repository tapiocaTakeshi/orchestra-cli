//! Division (Orchestra) multi-role orchestration for Codex.
//!
//! Stage 1 of `.division/specification.md`: the fixed role identifiers and the
//! `.division/workflow.json` model with its validation, plus Division account sign-in
//! ([`auth`]), the projects of the account ([`projects`]) and running a request as a
//! Division Project ([`orchestrate`]) or with a single model ([`models`]).

pub mod apply;
pub mod auth;
pub mod models;
pub mod orchestrate;
pub mod projects;
pub mod remote;
mod roles;
mod workflow;
pub mod workspace;

pub use roles::DivisionRole;
pub use workflow::DEFAULT_WHILE_ITERATIONS;
pub use workflow::MAX_LOOP_ITERATIONS;
pub use workflow::NodeType;
pub use workflow::WORKFLOW_FILE_NAME;
pub use workflow::WORKFLOW_VERSION;
pub use workflow::Workflow;
pub use workflow::WorkflowEdge;
pub use workflow::WorkflowError;
pub use workflow::WorkflowIssue;
pub use workflow::WorkflowNode;
pub use workflow::WorkflowNodeData;
pub use workflow::WorkflowPosition;
