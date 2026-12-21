//! Code-focused workflow coordinator for up to five logical agents.
//!
//! The workflow loads no model. It borrows one LocalModel and invokes the
//! specialized coding roles sequentially through that same model instance.

#![forbid(unsafe_code)]

mod project;

use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use project::{ProjectSnapshot, collect_project_snapshot as collect_snapshot};
pub use wb_agent::AgentRole;
use wb_agent::{AgentResult, AgentTeam, MAX_CODE_AGENTS};
use wb_llm::{GenerationOptions, LocalModel};

/// Workflow limits for the local single-model coding team.
#[derive(Debug, Clone)]
pub struct CodeWorkflowOptions {
    /// Number of roles to run, between one and five.
    pub agent_count: usize,
    /// New-token cap for each role, not for the whole workflow.
    pub max_tokens_per_agent: u32,
}

impl Default for CodeWorkflowOptions {
    fn default() -> Self {
        Self {
            agent_count: MAX_CODE_AGENTS,
            max_tokens_per_agent: 1_024,
        }
    }
}

impl CodeWorkflowOptions {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=MAX_CODE_AGENTS).contains(&self.agent_count),
            "agent count must be between 1 and {MAX_CODE_AGENTS}"
        );
        ensure!(
            (64..=32_768).contains(&self.max_tokens_per_agent),
            "per-agent output cap must be between 64 and 32768 tokens"
        );
        Ok(())
    }
}

/// Result of collecting source files from a project directory.
#[derive(Debug, Clone)]
pub struct ProjectContext {
    /// Canonical project root.
    pub root: PathBuf,
    /// Project-relative paths of the exact files included in the model snapshot.
    pub included_paths: Vec<PathBuf>,
    /// SHA-256 of the exact raw bytes for each included project file.
    pub included_fingerprints: Vec<(PathBuf, [u8; 32])>,
    /// Number of files included.
    pub files_included: usize,
    /// UTF-8 source bytes included.
    pub bytes_included: usize,
    /// True when file/count/byte limits omitted content.
    pub truncated: bool,
    /// Deterministic source snapshot used by every agent.
    pub content: String,
}

/// Run the coding workflow using the same already-loaded model for every role.
///
/// AI calls are sequential by design: all roles receive the same mutable model
/// reference. Non-AI filesystem scanning is performed once before inference.
pub fn run_code_workflow<F>(
    model: &mut LocalModel,
    project_root: impl AsRef<Path>,
    task: &str,
    options: &CodeWorkflowOptions,
    generation: &GenerationOptions,
    mut on_chunk: F,
) -> Result<CodeWorkflowResult>
where
    F: FnMut(AgentRole, &str) -> Result<()>,
{
    ensure!(!task.trim().is_empty(), "coding task must not be empty");
    ensure!(
        task.chars().count() <= 16_000,
        "coding task is too long (maximum 16000 characters)"
    );
    options.validate()?;

    let context_tokens = model.info().context_tokens as usize;
    ensure!(
        context_tokens >= 2_048,
        "the code-agent workflow requires a model context of at least 2048 tokens"
    );
    let source_budget = context_tokens.clamp(1_024, 32 * 1024);
    let snapshot: ProjectContext = collect_snapshot(project_root.as_ref(), source_budget)?.into();
    let team = AgentTeam::up_to(options.agent_count)?;
    let mut agent_generation = generation.clone();
    agent_generation.max_tokens = options.max_tokens_per_agent;

    let agent_results = team.run(
        model,
        task,
        &snapshot.content,
        &agent_generation,
        |role, chunk| on_chunk(role, chunk),
    )?;

    Ok(CodeWorkflowResult {
        snapshot,
        agent_results,
    })
}

/// Completed result from the sequential five-role-capable workflow.
#[derive(Debug, Clone)]
pub struct CodeWorkflowResult {
    /// Project snapshot shared by every role.
    pub snapshot: ProjectContext,
    /// Agent outputs in execution order.
    pub agent_results: Vec<AgentResult>,
}

impl From<ProjectSnapshot> for ProjectContext {
    fn from(snapshot: ProjectSnapshot) -> Self {
        Self {
            root: snapshot.root,
            included_paths: snapshot.included_paths,
            included_fingerprints: snapshot.included_fingerprints,
            files_included: snapshot.files_included,
            bytes_included: snapshot.bytes_included,
            truncated: snapshot.truncated,
            content: snapshot.content,
        }
    }
}
