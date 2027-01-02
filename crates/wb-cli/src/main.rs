//! WB Code command-line entry point.

#![forbid(unsafe_code)]

use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use clap::{ArgAction, Parser, Subcommand};
use serde::Serialize;
use sysinfo::System;
use tracing::{debug, info, warn};
use tracing_subscriber::EnvFilter;
use wb_core::config::{AppConfig, LoadedConfig, ResourceProfile, load_config};
use wb_llm::{GenerationOptions, LocalModel, RuntimeOptions};
use wb_orchestrator::{
    AgentRole, CodeWorkflowOptions, EditOperation, ExpectedFileState, PreparedEdit, Workspace,
    propose_file_edits, run_code_workflow,
};
use wb_search::{index_project, search_local, search_web};
use wb_skills::SkillStore;

const GIB: u64 = 1024 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;
const MIN_BALANCED_MEMORY: u64 = 3 * GIB;
const MIN_POWER_AVAILABLE_MEMORY: u64 = 4 * GIB;

/// WB Code — local-first AI coding agent.
#[derive(Debug, Parser)]
#[command(
    name = "wb",
    version,
    about = "WB Code — local-first AI coding agent",
    long_about = "WB Code command-line tools. Mặc định giao tiếp bằng tiếng Việt."
)]
struct Cli {
    /// Explicit configuration file. Overrides project and user config lookup.
    #[arg(long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,

    /// Increase log verbosity (-v = debug, -vv = trace).
    #[arg(short, long, action = ArgAction::Count, global = true)]
    verbose: u8,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Inspect the runtime environment and memory limits.
    Doctor {
        /// Print the report as JSON for scripts.
        #[arg(long)]
        json: bool,
    },
    /// Benchmark one local GGUF model on this machine (does not alter model weights).
    Bench {
        /// Path to the one GGUF model file.
        #[arg(long, value_name = "FILE")]
        model: PathBuf,

        /// Stable coding prompt used for repeatable measurements.
        #[arg(
            long,
            default_value = "Write a Rust function that validates a file path safely. Include two focused unit tests and explain edge cases."
        )]
        prompt: String,

        /// Optional Jinja chat-template override.
        #[arg(long, value_name = "FILE")]
        chat_template: Option<PathBuf>,

        /// Context window in tokens. Zero chooses the largest context that fits RAM.
        #[arg(long, default_value_t = 0)]
        context_tokens: u32,

        /// Cooperative process memory budget in MiB. Zero uses available RAM minus 1 GiB.
        #[arg(long, default_value_t = 0)]
        memory_budget_mib: u64,

        /// CPU threads used for token generation. Zero chooses available parallelism.
        #[arg(long, default_value_t = 0)]
        threads: u32,

        /// CPU threads used for prompt/batch evaluation. Zero mirrors --threads.
        #[arg(long, default_value_t = 0)]
        threads_batch: u32,

        /// Warmup completions (0-5) before measured runs.
        #[arg(long, default_value_t = 1)]
        warmup: u32,

        /// Measured completions (1-20).
        #[arg(long, default_value_t = 3)]
        runs: u32,

        /// Maximum generated tokens per run.
        #[arg(long, default_value_t = 128)]
        max_tokens: u32,

        /// Sampling seed used for deterministic greedy generation.
        #[arg(long, default_value_t = 42)]
        seed: u32,

        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Run a local GGUF model on CPU and stream its answer.
    Run {
        /// Path to a GGUF model file.
        #[arg(long, value_name = "FILE")]
        model: PathBuf,

        /// Prompt sent to the model.
        #[arg(long)]
        prompt: String,

        /// Optional Jinja chat-template file overriding the GGUF metadata.
        #[arg(long, value_name = "FILE")]
        chat_template: Option<PathBuf>,

        /// Context window in tokens. Zero selects the largest context that fits RAM.
        #[arg(long, default_value_t = 0)]
        context_tokens: u32,

        /// Maximum new tokens. Zero fills the remaining context (until EOS or context end).
        #[arg(long, default_value_t = 0)]
        max_tokens: u32,

        /// Cooperative process memory budget in MiB. Zero uses available RAM minus 1 GiB.
        #[arg(long, default_value_t = 0)]
        memory_budget_mib: u64,

        /// CPU threads used for token generation. Zero selects available parallelism.
        #[arg(long, default_value_t = 0)]
        threads: u32,

        /// CPU threads used for prompt/batch evaluation. Zero mirrors --threads.
        #[arg(long, default_value_t = 0)]
        threads_batch: u32,

        /// Sampling temperature. Set to zero for greedy decoding.
        #[arg(long, default_value_t = 0.7)]
        temperature: f32,

        /// Top-k sampling limit.
        #[arg(long, default_value_t = 40)]
        top_k: i32,

        /// Nucleus sampling probability.
        #[arg(long, default_value_t = 0.95)]
        top_p: f32,

        /// Sampling seed.
        #[arg(long, default_value_t = 42)]
        seed: u32,
    },
    /// Run up to five specialized coding agents over one shared local model.
    Code {
        /// Path to the single GGUF model file.
        #[arg(long, value_name = "FILE")]
        model: PathBuf,

        /// Coding task to perform on the project.
        #[arg(long)]
        task: String,

        /// Project directory to inspect (read-only source snapshot).
        #[arg(long, default_value = ".")]
        project: PathBuf,

        /// Number of coding roles (1-5), or zero to auto-select from project size.
        #[arg(long, default_value_t = 0)]
        agents: usize,

        /// Maximum new tokens generated by each agent (default 1024).
        #[arg(long, default_value_t = 1024)]
        agent_max_tokens: u32,

        /// Generate a structured edit plan, preview it, and ask before writing files.
        #[arg(long)]
        edit: bool,

        /// Optional Jinja chat-template file overriding the GGUF metadata.
        #[arg(long, value_name = "FILE")]
        chat_template: Option<PathBuf>,

        /// Maximum new tokens used for the structured edit plan.
        #[arg(long, default_value_t = 2048)]
        edit_plan_max_tokens: u32,

        /// Context window in tokens. Zero selects the largest context that fits RAM.
        #[arg(long, default_value_t = 0)]
        context_tokens: u32,

        /// Cooperative process memory budget in MiB. Zero uses available RAM minus 1 GiB.
        #[arg(long, default_value_t = 0)]
        memory_budget_mib: u64,

        /// CPU threads used for token generation. Zero selects available parallelism.
        #[arg(long, default_value_t = 0)]
        threads: u32,

        /// CPU threads used for prompt/batch evaluation. Zero mirrors --threads.
        #[arg(long, default_value_t = 0)]
        threads_batch: u32,

        /// Sampling temperature. Set to zero for greedy decoding.
        #[arg(long, default_value_t = 0.2)]
        temperature: f32,

        /// Top-k sampling limit.
        #[arg(long, default_value_t = 40)]
        top_k: i32,

        /// Nucleus sampling probability.
        #[arg(long, default_value_t = 0.9)]
        top_p: f32,

        /// Sampling seed.
        #[arg(long, default_value_t = 42)]
        seed: u32,
    },
    /// Search the current project locally, or search the web explicitly with --web.
    Search {
        query: String,
        #[arg(long, default_value = ".")]
        project: PathBuf,
        #[arg(long)]
        web: bool,
        /// Use only cached web results. Never makes a network request.
        #[arg(long)]
        offline: bool,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Build or rebuild the bounded offline project search index.
    Index {
        #[arg(long, default_value = ".")]
        project: PathBuf,
    },
    /// Manage skills installed in the current project.
    Skills {
        #[command(subcommand)]
        action: SkillAction,
    },
    /// Read or create the WB Code configuration.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
}

#[derive(Debug, Subcommand)]
enum SkillAction {
    /// List skills discovered in .wb/skills.
    List {
        #[arg(long, default_value = ".")]
        project: PathBuf,
    },
    /// Scan a GitHub skill bundle without installing it.
    Scan {
        source: String,
        #[arg(long, default_value = ".")]
        project: PathBuf,
    },
    /// Scan and install a skill. Review findings require --allow-review.
    Install {
        source: String,
        #[arg(long, default_value = ".")]
        project: PathBuf,
        /// Explicitly permit bundles with warning-only findings after reviewing the report.
        #[arg(long)]
        allow_review: bool,
    },
    /// Print the complete SKILL.md for one installed skill.
    Show {
        name: String,
        #[arg(long, default_value = ".")]
        project: PathBuf,
    },
    /// Remove an installed skill.
    Remove {
        name: String,
        #[arg(long, default_value = ".")]
        project: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigAction {
    /// Print the active configuration.
    Show,
    /// Create a starter ./wb.toml (or the path passed to --config).
    Init {
        /// Replace an existing file. Without this flag, existing data is preserved.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Serialize)]
struct DoctorReport {
    application: &'static str,
    version: &'static str,
    operating_system: String,
    architecture: &'static str,
    logical_cpu_count: Option<usize>,
    memory: Option<MemorySnapshot>,
    memory_error: Option<String>,
    config_file: Option<String>,
    active_profile: ResourceProfile,
    suggested_profile: ResourceProfile,
    suggestion_reason: &'static str,
    inference_runtime: &'static str,
    status: &'static str,
}

#[derive(Debug, Serialize)]
struct MemorySnapshot {
    total_bytes: u64,
    available_bytes: u64,
    source: &'static str,
}

#[derive(Debug, Serialize)]
struct BenchmarkSample {
    run: u32,
    prompt_tokens: usize,
    generated_tokens: u32,
    context_creation_ms: f64,
    ttft_ms: Option<f64>,
    prefill_ms: f64,
    prefill_tokens_per_second: f64,
    decode_ms: f64,
    decode_tokens_per_second: f64,
    peak_rss_bytes: u64,
}

#[derive(Debug, Serialize)]
struct BenchmarkMachine {
    operating_system: String,
    architecture: &'static str,
    logical_cpu_count: Option<usize>,
    memory: Option<MemorySnapshot>,
    memory_error: Option<String>,
    gpu_backend: &'static str,
    peak_vram_bytes: Option<u64>,
}

#[derive(Debug, Serialize)]
struct BenchmarkReport {
    report_version: u32,
    model_path: String,
    model_sha256: String,
    prompt_sha256: String,
    model_bytes: u64,
    model_parameters: u64,
    model_layers: i32,
    trained_context_tokens: u32,
    context_tokens: u32,
    kv_cache_estimate_bytes: u64,
    runtime_reserve_bytes: u64,
    memory_budget_bytes: u64,
    cpu_threads: u32,
    cpu_threads_batch: u32,
    load_ms: f64,
    warmup_runs: u32,
    measured_runs: u32,
    max_tokens: u32,
    seed: u32,
    temperature: f32,
    machine: BenchmarkMachine,
    samples: Vec<BenchmarkSample>,
}

#[derive(Debug)]
struct BenchmarkOptions {
    model_path: PathBuf,
    prompt: String,
    runtime_options: RuntimeOptions,
    warmup_runs: u32,
    measured_runs: u32,
    max_tokens: u32,
    seed: u32,
    json: bool,
}

impl BenchmarkOptions {
    fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            (0..=5).contains(&self.warmup_runs),
            "warmup must be between 0 and 5"
        );
        anyhow::ensure!(
            (1..=20).contains(&self.measured_runs),
            "runs must be between 1 and 20"
        );
        anyhow::ensure!(
            (1..=4_096).contains(&self.max_tokens),
            "max-tokens must be between 1 and 4096"
        );
        anyhow::ensure!(
            !self.prompt.trim().is_empty(),
            "benchmark prompt must not be empty"
        );
        Ok(())
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("Lỗi: {}", sanitize_terminal_field(&format!("{error:#}")));
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let is_config_init = matches!(
        &cli.command,
        Commands::Config {
            action: ConfigAction::Init { .. }
        }
    );

    let loaded = if is_config_init {
        LoadedConfig {
            config: AppConfig::default(),
            source: None,
        }
    } else {
        load_config(cli.config.as_deref())?
    };

    init_logging(loaded.config.logging.level.as_str(), cli.verbose)?;

    match cli.command {
        Commands::Doctor { json } => run_doctor(&loaded, json),
        Commands::Bench {
            model,
            prompt,
            chat_template,
            context_tokens,
            memory_budget_mib,
            threads,
            threads_batch,
            warmup,
            runs,
            max_tokens,
            seed,
            json,
        } => run_benchmark(BenchmarkOptions {
            model_path: model,
            prompt,
            runtime_options: RuntimeOptions {
                context_tokens,
                threads,
                threads_batch,
                memory_budget_bytes: memory_budget_mib
                    .checked_mul(MIB)
                    .context("memory budget in MiB is too large")?,
                chat_template: load_chat_template(chat_template)?,
            },
            warmup_runs: warmup,
            measured_runs: runs,
            max_tokens,
            seed,
            json,
        }),
        Commands::Run {
            model,
            prompt,
            chat_template,
            context_tokens,
            max_tokens,
            memory_budget_mib,
            threads,
            threads_batch,
            temperature,
            top_k,
            top_p,
            seed,
        } => run_inference(
            model,
            prompt,
            RuntimeOptions {
                context_tokens,
                threads,
                threads_batch,
                memory_budget_bytes: memory_budget_mib
                    .checked_mul(MIB)
                    .context("memory budget in MiB is too large")?,
                chat_template: load_chat_template(chat_template)?,
            },
            GenerationOptions {
                max_tokens,
                temperature,
                top_k,
                top_p,
                seed,
            },
        ),
        Commands::Code {
            model,
            task,
            project,
            agents,
            agent_max_tokens,
            edit,
            chat_template,
            edit_plan_max_tokens,
            context_tokens,
            memory_budget_mib,
            threads,
            threads_batch,
            temperature,
            top_k,
            top_p,
            seed,
        } => run_code_task(
            model,
            project,
            task,
            CodeWorkflowOptions {
                agent_count: agents,
                max_tokens_per_agent: agent_max_tokens,
            },
            edit.then_some(edit_plan_max_tokens),
            RuntimeOptions {
                context_tokens,
                threads,
                threads_batch,
                memory_budget_bytes: memory_budget_mib
                    .checked_mul(MIB)
                    .context("memory budget in MiB is too large")?,
                chat_template: load_chat_template(chat_template)?,
            },
            GenerationOptions {
                max_tokens: agent_max_tokens,
                temperature,
                top_k,
                top_p,
                seed,
            },
        ),
        Commands::Search {
            query,
            project,
            web,
            offline,
            limit,
        } => run_search(project, &query, web, offline, limit),
        Commands::Index { project } => run_project_index(project),
        Commands::Skills { action } => run_skill_action(action),
        Commands::Config { action } => match action {
            ConfigAction::Show => show_config(&loaded),
            ConfigAction::Init { force } => {
                let path = cli.config.unwrap_or_else(|| PathBuf::from("wb.toml"));
                AppConfig::default().save_to(&path, force)?;
                println!(
                    "Đã tạo cấu hình tại: {}",
                    sanitize_terminal_field(&path.display().to_string())
                );
                Ok(())
            }
        },
    }
}

fn load_chat_template(path: Option<PathBuf>) -> Result<Option<String>> {
    let Some(path) = path else {
        return Ok(None);
    };
    let metadata = fs::metadata(&path)
        .with_context(|| format!("cannot inspect chat template {}", path.display()))?;
    anyhow::ensure!(
        metadata.is_file(),
        "chat template path must be a regular file"
    );
    const MAX_TEMPLATE_BYTES: u64 = 256 * 1024;
    anyhow::ensure!(
        metadata.len() <= MAX_TEMPLATE_BYTES,
        "chat template exceeds the 256 KiB safety limit"
    );
    let template = fs::read_to_string(&path)
        .with_context(|| format!("chat template {} must be valid UTF-8", path.display()))?;
    anyhow::ensure!(!template.trim().is_empty(), "chat template file is empty");
    anyhow::ensure!(
        !template.contains('\0'),
        "chat template must not contain NUL bytes"
    );
    Ok(Some(template))
}

fn print_skill_scan_report(report: &wb_skills::SkillScanReport) {
    println!("WB Code — Skill Security Gate");
    println!(
        "Skill: {} — {}",
        sanitize_terminal_field(&report.name),
        sanitize_terminal_field(&report.description)
    );
    println!(
        "Repository: {}",
        sanitize_terminal_field(&report.repository)
    );
    println!("Path: {}", sanitize_terminal_field(&report.source_path));
    println!(
        "Pinned revision: {}",
        sanitize_terminal_field(&report.revision)
    );
    println!(
        "Files: {} | Size: {} bytes",
        report.file_count, report.total_bytes
    );
    println!("Decision: {:?}", report.decision);
    if report.findings.is_empty() {
        println!("Findings: none detected by current static rules.");
    }
    for finding in &report.findings {
        println!(
            "[{:?}] {}:{} — {} ({})",
            finding.severity,
            sanitize_terminal_field(&finding.path),
            finding.line,
            sanitize_terminal_field(&finding.message),
            sanitize_terminal_field(&finding.rule_id)
        );
    }
    println!(
        "Disclaimer: {}",
        sanitize_terminal_field(&report.disclaimer)
    );
}

fn run_project_index(project: PathBuf) -> Result<()> {
    let info = index_project(&project)?;
    println!("WB Code — Offline project index");
    println!("Project: {}", sanitize_terminal_field(&info.project_root));
    println!(
        "Documents: {} | Indexed bytes: {}",
        info.documents, info.bytes_indexed
    );
    println!(
        "Truncated: {} | Indexed at: {}",
        info.truncated, info.indexed_at_unix
    );
    println!("Index stored under .wb/search/local-index.json");
    Ok(())
}

fn run_search(
    project: PathBuf,
    query: &str,
    include_web: bool,
    offline: bool,
    limit: usize,
) -> Result<()> {
    println!("WB Code — Local project search");
    let local = search_local(&project, query, limit)?;
    if local.is_empty() {
        println!("No local matches. Run wb index after adding files if the index is stale.");
    }
    for result in local {
        println!(
            "\n[local · score {}] {}",
            result.score,
            sanitize_terminal_field(&result.path)
        );
        println!("{}", sanitize_terminal_text(&result.excerpt));
    }

    if include_web {
        println!(
            "\nWB Code — Safe web search ({})",
            if offline {
                "offline cache only"
            } else {
                "online"
            }
        );
        let web = search_web(&project, query, offline)?;
        println!(
            "Status: {} | Cached: {} | Stale: {}",
            sanitize_terminal_field(&web.status),
            web.from_cache,
            web.stale
        );
        for result in web.results {
            println!(
                "\n[{}] {}",
                sanitize_terminal_field(&result.source),
                sanitize_terminal_field(&result.title)
            );
            println!("{}", sanitize_terminal_field(&result.url));
            println!("{}", sanitize_terminal_text(&result.snippet));
        }
    }
    Ok(())
}

fn run_skill_action(action: SkillAction) -> Result<()> {
    match action {
        SkillAction::List { project } => {
            let store = SkillStore::for_project(project)?;
            let skills = store.list()?;
            if skills.is_empty() {
                println!(
                    "Chưa có skill nào trong {}",
                    sanitize_terminal_field(&store.root().display().to_string())
                );
            }
            for skill in skills {
                println!(
                    "{} [{}]\n  {}",
                    sanitize_terminal_field(&skill.name),
                    if skill.valid { "valid" } else { "invalid" },
                    sanitize_terminal_field(&skill.description)
                );
                if let Some(warning) = skill.warning {
                    println!("  Warning: {}", sanitize_terminal_field(&warning));
                }
            }
            Ok(())
        }
        SkillAction::Scan { source, project } => {
            let store = SkillStore::for_project(project)?;
            let report = store.scan_github(&source)?;
            print_skill_scan_report(&report);
            anyhow::ensure!(
                report.decision != wb_skills::SkillDecision::Blocked,
                "Skill Security Gate đã chặn bundle này"
            );
            Ok(())
        }
        SkillAction::Install {
            source,
            project,
            allow_review,
        } => {
            let store = SkillStore::for_project(project)?;
            let installed = store.install_github(&source, None, allow_review)?;
            print_skill_scan_report(&installed.report);
            println!(
                "Đã cài skill '{}' vào {}",
                sanitize_terminal_field(&installed.metadata.name),
                sanitize_terminal_field(&store.root().display().to_string())
            );
            println!("Scripts và tài nguyên được lưu dưới dạng dữ liệu, không tự chạy.");
            Ok(())
        }
        SkillAction::Show { name, project } => {
            let store = SkillStore::for_project(project)?;
            print!("{}", sanitize_terminal_text(&store.read(&name)?));
            Ok(())
        }
        SkillAction::Remove { name, project } => {
            SkillStore::for_project(project)?.remove(&name)?;
            println!("Đã gỡ skill '{}'.", sanitize_terminal_field(&name));
            Ok(())
        }
    }
}

fn run_code_task(
    model_path: PathBuf,
    project: PathBuf,
    task: String,
    workflow_options: CodeWorkflowOptions,
    edit_plan_max_tokens: Option<u32>,
    runtime_options: RuntimeOptions,
    generation_options: GenerationOptions,
) -> Result<()> {
    workflow_options.validate()?;
    if let Some(max_tokens) = edit_plan_max_tokens {
        anyhow::ensure!(
            (128..=8_192).contains(&max_tokens),
            "edit plan token cap must be between 128 and 8192"
        );
    }
    eprintln!(
        "Đang nạp đúng một model GGUF trên CPU: {}",
        sanitize_terminal_field(&model_path.display().to_string())
    );
    let mut model = LocalModel::load(&model_path, runtime_options)?;
    let info = model.info();

    eprintln!(
        "Single model: {} tham số | {} layers | context {} tokens",
        info.parameters, info.layers, info.context_tokens
    );
    eprintln!(
        "Coding team: tối đa {} agent logic, dùng chung một model; mỗi agent tối đa {} tokens.",
        workflow_options.agent_count, workflow_options.max_tokens_per_agent
    );
    eprintln!(
        "Đang quét source read-only: {}",
        sanitize_terminal_field(&project.display().to_string())
    );

    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    let mut active_role: Option<AgentRole> = None;

    let result = run_code_workflow(
        &mut model,
        &project,
        &task,
        &workflow_options,
        &generation_options,
        |role, chunk| {
            if active_role != Some(role) {
                if active_role.is_some() {
                    writeln!(output)?;
                }
                writeln!(output, "\n\n========== {} ==========", role.name())?;
                active_role = Some(role);
            }
            write_terminal_text(&mut output, chunk)?;
            output.flush()?;
            Ok(())
        },
    )?;
    writeln!(output)?;
    drop(output);

    eprintln!(
        "Rust AST index: {} files | {} symbols | {} parse failures",
        result.snapshot.rust_index.files_indexed(),
        result.snapshot.rust_index.symbols().len(),
        result.snapshot.rust_index.parse_failures()
    );
    eprintln!(
        "Project profile: {:?} | discovered {} files | strategy: {} | recommended roles: {}",
        result.snapshot.project_profile.scale,
        result.snapshot.project_profile.discovered_files,
        result.snapshot.project_profile.context_strategy,
        result.snapshot.project_profile.recommended_roles
    );
    eprintln!(
        "Project snapshot: {} files | {} KiB{}",
        result.snapshot.files_included,
        result.snapshot.bytes_included / 1024,
        if result.snapshot.truncated {
            " | truncated to fit context budget"
        } else {
            ""
        }
    );
    eprintln!(
        "Agent Skills: {} project skills loaded into bounded context",
        result.snapshot.skills_loaded
    );
    for agent in &result.agent_results {
        eprintln!(
            "{}: {} tokens | {:.2} tokens/s | {:.2}s | peak RSS {:.2} GiB",
            agent.role.name(),
            agent.stats.generated_tokens,
            agent.stats.tokens_per_second,
            agent.stats.elapsed.as_secs_f64(),
            agent.stats.peak_process_rss_bytes as f64 / GIB as f64
        );
    }

    eprintln!(
        "Hoàn tất {} lượt agent bằng một model duy nhất.",
        result.agent_results.len()
    );

    if let Some(max_tokens) = edit_plan_max_tokens {
        review_and_apply_edits(
            &mut model,
            &project,
            &task,
            &result.snapshot,
            &result.agent_results,
            max_tokens,
        )?;
    } else {
        eprintln!(
            "Chế độ read-only. Dùng --edit để tạo preview và yêu cầu xác nhận trước khi ghi."
        );
    }
    Ok(())
}

fn review_and_apply_edits(
    model: &mut LocalModel,
    project: &Path,
    task: &str,
    snapshot: &wb_orchestrator::ProjectContext,
    agent_results: &[wb_orchestrator::AgentResult],
    max_tokens: u32,
) -> Result<()> {
    eprintln!("Đang tạo kế hoạch sửa file JSON bằng cùng model...");
    let proposal = propose_file_edits(model, task, snapshot, agent_results, max_tokens)?;
    eprintln!(
        "Edit planner: {} tokens | {:.2} tokens/s | {:.2}s",
        proposal.stats.generated_tokens,
        proposal.stats.tokens_per_second,
        proposal.stats.elapsed.as_secs_f64()
    );

    if proposal.plan.edits.is_empty() {
        println!("Không có thay đổi file nào được đề xuất.");
        return Ok(());
    }

    let workspace = Workspace::open(project)?;
    let prepared = workspace
        .preview_plan(&proposal.plan, &snapshot.file_snapshots)
        .context("kế hoạch không hợp lệ; không file nào được ghi")?;

    println!(
        "\nKẾ HOẠCH: {}",
        sanitize_terminal_field(&proposal.plan.summary)
    );
    println!("Số file: {}", prepared.len());
    for edit in &prepared {
        if !print_prepared_diff(edit)? {
            println!("Đã dừng xem diff; không có file nào bị thay đổi.");
            return Ok(());
        }
    }

    println!(
        "\nChưa có file nào bị thay đổi. Nhập chính xác APPLY để áp dụng {} chỉnh sửa; mọi đầu vào khác sẽ hủy.",
        prepared.len()
    );
    if !confirm_apply()? {
        println!("Đã hủy. Workspace không bị thay đổi.");
        return Ok(());
    }

    let mut applied = 0usize;
    for edit in &prepared {
        match workspace.apply_prepared_edit(edit) {
            Ok(result) => {
                if result.written {
                    applied += 1;
                }
            }
            Err(error) => {
                anyhow::bail!(
                    "áp dụng bị dừng sau {applied} thay đổi; file {} có thể đã thay đổi kể từ preview: {error:#}. Hãy kiểm tra workspace trước khi chạy lại",
                    edit.edit.path.display()
                );
            }
        }
    }
    println!("Đã áp dụng {applied} thay đổi file.");
    Ok(())
}

fn print_prepared_diff(prepared: &PreparedEdit) -> Result<bool> {
    let path = sanitize_terminal_field(&prepared.edit.path.display().to_string());
    let (old, operation) = match &prepared.edit.expected {
        ExpectedFileState::Exact(expected) => (
            expected.as_str(),
            if prepared.preview.operation == EditOperation::Patch {
                "PATCH"
            } else {
                "REPLACE"
            },
        ),
        ExpectedFileState::Missing => ("", "CREATE"),
    };
    let mut lines = vec![format!(
        "--- {operation} {path} ({} -> {} bytes) ---",
        prepared.preview.before_bytes, prepared.preview.after_bytes
    )];
    lines.extend(unified_diff_lines(&path, old, &prepared.edit.replacement));
    print_paginated_lines(&lines)
}

/// Build a unified diff with context and separate hunks for distant edits.
///
/// The LCS matrix is bounded to four million cells. Larger inputs use a
/// deterministic prefix/suffix fallback that remains a complete, valid hunk.
fn unified_diff_lines(path: &str, old: &str, new: &str) -> Vec<String> {
    if old == new {
        return vec!["(no textual change)".to_owned()];
    }
    let old_lines = diff_lines(old);
    let new_lines = diff_lines(new);
    let mut operations = diff_operations(&old_lines, &new_lines);

    // A final-newline-only difference does not change line text. Represent the
    // final line as a delete+insert so the unified diff remains truthful.
    if old.ends_with('\n') != new.ends_with('\n')
        && old_lines.last() == new_lines.last()
        && !old_lines.is_empty()
        && operations.last().is_some_and(|(kind, _)| *kind == ' ')
    {
        let (_, last_old) = operations.pop().unwrap_or((' ', ""));
        operations.push(('-', last_old));
        if let Some(last_new) = new_lines.last() {
            operations.push(('+', last_new));
        }
    }

    let change_positions = operations
        .iter()
        .enumerate()
        .filter_map(|(index, (kind, _))| (*kind != ' ').then_some(index))
        .collect::<Vec<_>>();
    if change_positions.is_empty() {
        return vec!["(only an empty-file newline state changed)".to_owned()];
    }

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for position in change_positions {
        let start = position.saturating_sub(3);
        let end = position.saturating_add(4).min(operations.len());
        if let Some(last) = ranges.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
            continue;
        }
        ranges.push((start, end));
    }

    let safe_path = sanitize_terminal_field(path);
    let mut output = Vec::new();
    let mut operation_cursor = 0usize;
    let mut old_before = 0usize;
    let mut new_before = 0usize;

    for (range_start, range_end) in ranges {
        while operation_cursor < range_start {
            match operations[operation_cursor].0 {
                ' ' => {
                    old_before += 1;
                    new_before += 1;
                }
                '-' => old_before += 1,
                '+' => new_before += 1,
                _ => {}
            }
            operation_cursor += 1;
        }

        let mut old_count = 0usize;
        let mut new_count = 0usize;
        for (kind, _) in &operations[range_start..range_end] {
            match kind {
                ' ' => {
                    old_count += 1;
                    new_count += 1;
                }
                '-' => old_count += 1,
                '+' => new_count += 1,
                _ => {}
            }
        }
        let old_start = if old_count == 0 {
            old_before
        } else {
            old_before + 1
        };
        let new_start = if new_count == 0 {
            new_before
        } else {
            new_before + 1
        };

        output.push(format!("--- a/{safe_path}"));
        output.push(format!("+++ b/{safe_path}"));
        output.push(format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@"
        ));

        for (kind, line) in &operations[range_start..range_end] {
            match kind {
                ' ' => {
                    output.push(format!(" {}", sanitize_terminal_text(line)));
                    let old_is_final = old_before + 1 == old_lines.len();
                    let new_is_final = new_before + 1 == new_lines.len();
                    if old_is_final && new_is_final && !old.ends_with('\n') && !new.ends_with('\n')
                    {
                        output.push("\\ No newline at end of file".to_owned());
                    } else {
                        if old_is_final && !old.ends_with('\n') {
                            output.push("\\ No newline at end of file".to_owned());
                        }
                        if new_is_final && !new.ends_with('\n') {
                            output.push("\\ No newline at end of file".to_owned());
                        }
                    }
                    old_before += 1;
                    new_before += 1;
                }
                '-' => {
                    output.push(format!("-{}", sanitize_terminal_text(line)));
                    if old_before + 1 == old_lines.len() && !old.ends_with('\n') {
                        output.push("\\ No newline at end of file".to_owned());
                    }
                    old_before += 1;
                }
                '+' => {
                    output.push(format!("+{}", sanitize_terminal_text(line)));
                    if new_before + 1 == new_lines.len() && !new.ends_with('\n') {
                        output.push("\\ No newline at end of file".to_owned());
                    }
                    new_before += 1;
                }
                _ => {}
            }
            operation_cursor += 1;
        }
    }
    output
}

fn diff_operations<'a>(old: &'a [&'a str], new: &'a [&'a str]) -> Vec<(char, &'a str)> {
    const MAX_LCS_CELLS: usize = 4_000_000;
    let rows = old.len().saturating_add(1);
    let columns = new.len().saturating_add(1);
    let cells = rows.checked_mul(columns);
    if let Some(cells) = cells.filter(|cells| *cells <= MAX_LCS_CELLS) {
        let mut lcs = vec![0u32; cells];
        for old_index in (0..old.len()).rev() {
            for new_index in (0..new.len()).rev() {
                let index = old_index * columns + new_index;
                lcs[index] = if old[old_index] == new[new_index] {
                    lcs[(old_index + 1) * columns + new_index + 1].saturating_add(1)
                } else {
                    lcs[(old_index + 1) * columns + new_index]
                        .max(lcs[old_index * columns + new_index + 1])
                };
            }
        }

        let mut operations = Vec::with_capacity(old.len().saturating_add(new.len()));
        let (mut old_index, mut new_index) = (0usize, 0usize);
        while old_index < old.len() && new_index < new.len() {
            if old[old_index] == new[new_index] {
                operations.push((' ', old[old_index]));
                old_index += 1;
                new_index += 1;
            } else if lcs[(old_index + 1) * columns + new_index]
                >= lcs[old_index * columns + new_index + 1]
            {
                operations.push(('-', old[old_index]));
                old_index += 1;
            } else {
                operations.push(('+', new[new_index]));
                new_index += 1;
            }
        }
        while old_index < old.len() {
            operations.push(('-', old[old_index]));
            old_index += 1;
        }
        while new_index < new.len() {
            operations.push(('+', new[new_index]));
            new_index += 1;
        }
        return operations;
    }

    // Bounded fallback: keep exact common prefix/suffix and replace only the
    // middle. This may be less compact, but never truncates the review.
    let prefix = old
        .iter()
        .zip(new)
        .take_while(|(left, right)| left == right)
        .count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    let old_middle_end = old.len().saturating_sub(suffix);
    let new_middle_end = new.len().saturating_sub(suffix);
    let mut operations = Vec::with_capacity(old.len().saturating_add(new.len()));
    for line in &old[..prefix] {
        operations.push((' ', *line));
    }
    for line in &old[prefix..old_middle_end] {
        operations.push(('-', *line));
    }
    for line in &new[prefix..new_middle_end] {
        operations.push(('+', *line));
    }
    for offset in 0..suffix {
        operations.push((' ', old[old_middle_end + offset]));
    }
    operations
}

fn diff_lines(value: &str) -> Vec<&str> {
    if value.is_empty() {
        Vec::new()
    } else {
        value.split_terminator('\n').collect()
    }
}

/// Convert terminal control, ANSI ESC, C1 and bidirectional formatting marks
/// into visible escapes. Newline and tab are retained only for streamed prose.
fn sanitize_terminal_text(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for character in value.chars() {
        let code = character as u32;
        let bidi_control = matches!(
            code,
            0x061C | 0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069
        );
        if (character.is_control() && character != '\n' && character != '\t') || bidi_control {
            output.push_str(&format!("\\u{{{code:04X}}}"));
        } else {
            output.push(character);
        }
    }
    output
}

/// Escape every control character when displaying paths, summaries and labels.
fn sanitize_terminal_field(value: &str) -> String {
    sanitize_terminal_text(value)
        .replace('\n', "\\n")
        .replace('\t', "\\t")
        .replace('\r', "\\r")
}

/// Print a full diff. Interactive terminals pause every page; q cancels review,
/// which prevents the caller from reaching the APPLY confirmation.
fn print_paginated_lines(lines: &[String]) -> Result<bool> {
    const PAGE_LINES: usize = 60;
    let interactive = io::stdout().is_terminal();
    for (page_index, page) in lines.chunks(PAGE_LINES).enumerate() {
        for line in page {
            println!("{line}");
        }
        if interactive && (page_index + 1) * PAGE_LINES < lines.len() {
            eprint!("--- diff tiếp theo: Enter để xem, q để hủy --- ");
            io::stderr().flush()?;
            let mut answer = String::new();
            if io::stdin().read_line(&mut answer)? == 0 || answer.trim().eq_ignore_ascii_case("q") {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn confirm_apply() -> Result<bool> {
    eprint!("Xác nhận (APPLY): ");
    io::stderr().flush()?;
    let mut answer = String::new();
    let read = io::stdin().read_line(&mut answer)?;
    Ok(read > 0 && answer.trim() == "APPLY")
}

fn run_benchmark(options: BenchmarkOptions) -> Result<()> {
    options.validate()?;
    let BenchmarkOptions {
        model_path,
        prompt,
        runtime_options,
        warmup_runs,
        measured_runs,
        max_tokens,
        seed,
        json,
    } = options;

    let prompt_sha256 = sha256_bytes(prompt.as_bytes());
    let initial_memory = collect_memory_snapshot();
    let operating_system = System::name().unwrap_or_else(|_| std::env::consts::OS.to_owned());
    let logical_cpu_count = std::thread::available_parallelism().ok().map(usize::from);
    let model_metadata = fs::metadata(&model_path)
        .with_context(|| format!("cannot inspect model file {}", model_path.display()))?;
    anyhow::ensure!(
        model_metadata.is_file(),
        "model path must be a regular file"
    );

    eprintln!("WB Code — single-model GGUF benchmark");
    eprintln!(
        "Loading one model: {}",
        sanitize_terminal_field(&model_path.display().to_string())
    );
    let load_started = Instant::now();
    let mut model = LocalModel::load(&model_path, runtime_options)?;
    let load_elapsed = load_started.elapsed();
    let info = model.info();

    let generation = GenerationOptions {
        max_tokens,
        temperature: 0.0,
        top_k: 40,
        top_p: 1.0,
        seed,
    };

    for _ in 0..warmup_runs {
        model
            .generate(&prompt, generation.clone(), |_| Ok(()))
            .context("benchmark warmup completion failed")?;
    }

    let mut samples = Vec::with_capacity(measured_runs as usize);
    for run in 1..=measured_runs {
        let stats = model
            .generate(&prompt, generation.clone(), |_| Ok(()))
            .with_context(|| format!("benchmark measured run {run} failed"))?;
        samples.push(BenchmarkSample {
            run,
            prompt_tokens: stats.prompt_tokens,
            generated_tokens: stats.generated_tokens,
            context_creation_ms: duration_ms(stats.context_creation_elapsed),
            ttft_ms: stats.time_to_first_token.map(duration_ms),
            prefill_ms: duration_ms(stats.prefill_elapsed),
            prefill_tokens_per_second: stats.prefill_tokens_per_second,
            decode_ms: duration_ms(stats.decode_elapsed),
            decode_tokens_per_second: stats.decode_tokens_per_second,
            peak_rss_bytes: stats.peak_process_rss_bytes,
        });
    }

    // Hash after timed runs so reading a multi-GiB model does not prewarm the file before measurements.
    let model_sha256 = sha256_file(&model_path)?;
    let (memory, memory_error) = initial_memory;
    let report = BenchmarkReport {
        report_version: 2,
        model_path: model_path.display().to_string(),
        model_sha256,
        prompt_sha256,
        model_bytes: model_metadata.len(),
        model_parameters: info.parameters,
        model_layers: info.layers,
        trained_context_tokens: info.trained_context_tokens,
        context_tokens: info.context_tokens,
        kv_cache_estimate_bytes: info.kv_cache_bytes,
        runtime_reserve_bytes: info.runtime_reserve_bytes,
        memory_budget_bytes: info.memory_budget_bytes,
        cpu_threads: info.cpu_threads,
        cpu_threads_batch: info.cpu_threads_batch,
        load_ms: duration_ms(load_elapsed),
        warmup_runs,
        measured_runs,
        max_tokens,
        seed,
        temperature: generation.temperature,
        machine: BenchmarkMachine {
            operating_system,
            architecture: std::env::consts::ARCH,
            logical_cpu_count,
            memory,
            memory_error,
            gpu_backend: "disabled (CPU-only build)",
            peak_vram_bytes: None,
        },
        samples,
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("WB Code — GGUF benchmark");
        println!("Model: {}", sanitize_terminal_field(&report.model_path));
        println!("SHA-256: {}", report.model_sha256);
        println!(
            "Size: {:.2} GiB | Parameters: {} | Layers: {}",
            report.model_bytes as f64 / GIB as f64,
            report.model_parameters,
            report.model_layers
        );
        println!(
            "Context: {} / {} training tokens | CPU threads: {} generation / {} prompt batch",
            report.context_tokens,
            report.trained_context_tokens,
            report.cpu_threads,
            report.cpu_threads_batch
        );
        println!(
            "Load: {:.2} ms | Estimated KV cache: {:.2} GiB",
            report.load_ms,
            report.kv_cache_estimate_bytes as f64 / GIB as f64
        );
        println!("GPU/VRAM: not measured (this build is CPU-only)");
        for sample in &report.samples {
            println!(
                "Run {}: prompt {} tokens | TTFT {} | prefill {:.2} tok/s | decode {:.2} tok/s | peak RSS {:.2} GiB",
                sample.run,
                sample.prompt_tokens,
                sample
                    .ttft_ms
                    .map(|value| format!("{value:.2} ms"))
                    .unwrap_or_else(|| "n/a".to_owned()),
                sample.prefill_tokens_per_second,
                sample.decode_tokens_per_second,
                sample.peak_rss_bytes as f64 / GIB as f64
            );
        }
        println!(
            "Seed: {} | Temperature: {} | Warmups: {} | Runs: {}",
            report.seed, report.temperature, report.warmup_runs, report.measured_runs
        );
        println!("No model weights were changed.");
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)
        .with_context(|| format!("cannot open model file {} for SHA-256", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .with_context(|| format!("failed while hashing model file {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    Ok(encode_hex(digest.iter().copied()))
}

fn encode_hex(bytes: impl IntoIterator<Item = u8>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(64);
    for byte in bytes {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

fn sha256_bytes(bytes: &[u8]) -> String {
    encode_hex(Sha256::digest(bytes).iter().copied())
}

fn duration_ms(duration: std::time::Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

fn run_inference(
    model_path: PathBuf,
    prompt: String,
    runtime_options: RuntimeOptions,
    generation_options: GenerationOptions,
) -> Result<()> {
    eprintln!(
        "Đang nạp mô hình GGUF trên CPU: {}",
        sanitize_terminal_field(&model_path.display().to_string())
    );
    let mut model = LocalModel::load(&model_path, runtime_options)?;
    let info = model.info();

    eprintln!(
        "Mô hình: {} tham số | {} layers | {} KV heads",
        info.parameters, info.layers, info.kv_heads
    );
    eprintln!(
        "Context: {} tokens (model training limit: {}) | KV cache dự kiến: {:.2} GiB",
        info.context_tokens,
        info.trained_context_tokens,
        info.kv_cache_bytes as f64 / GIB as f64
    );
    eprintln!(
        "Memory budget: {:.2} GiB (cooperative, retains 1 GiB system headroom in auto mode)",
        info.memory_budget_bytes as f64 / GIB as f64
    );
    eprintln!(
        "WB Code đang tạo câu trả lời... (max tokens: {})",
        if generation_options.max_tokens == 0 {
            "all remaining context".to_owned()
        } else {
            generation_options.max_tokens.to_string()
        }
    );

    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    let stats = model.generate(&prompt, generation_options, |chunk| {
        write_terminal_text(&mut output, chunk)?;
        output.flush()?;
        Ok(())
    })?;
    writeln!(output)?;

    eprintln!(
        "

{} tokens | {:.2} tokens/s | {:.2}s | peak RSS {:.2} GiB",
        stats.generated_tokens,
        stats.tokens_per_second,
        stats.elapsed.as_secs_f64(),
        stats.peak_process_rss_bytes as f64 / GIB as f64
    );
    Ok(())
}

fn write_terminal_text(writer: &mut impl Write, value: &str) -> std::io::Result<()> {
    let safe = sanitize_terminal_text(value);
    writer.write_all(safe.as_bytes())
}

#[cfg(test)]
mod terminal_tests {
    use super::*;

    #[test]
    fn sha256_hex_encoder_matches_the_standard_abc_vector() {
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn terminal_sanitizer_escapes_ansi_c1_and_bidi_controls() {
        let value = "\x1b[31mred\x1b[0m\u{009B}2J\u{202E}txt\nnext";
        let safe = sanitize_terminal_text(value);
        assert!(!safe.contains('\x1b'));
        assert!(!safe.contains('\u{009B}'));
        assert!(!safe.contains('\u{202E}'));
        assert!(safe.contains("\\u{001B}"));
        assert!(safe.ends_with("\nnext"));
    }

    #[test]
    fn unified_diff_shows_changes_beyond_the_old_preview_limit() {
        let old = (0..180)
            .map(|line| format!("line-{line}\n"))
            .collect::<String>();
        let new = old.replace("line-150", "changed-150");
        let diff = unified_diff_lines("src/main.rs", &old, &new);
        assert!(diff.iter().any(|line| line == "-line-150"));
        assert!(diff.iter().any(|line| line == "+changed-150"));
        assert!(diff.iter().any(|line| line.starts_with("@@ -")));
    }

    #[test]
    fn unified_diff_does_not_mark_unchanged_prefix_as_removed() {
        let old = (0..180)
            .map(|line| format!("line-{line}\n"))
            .collect::<String>();
        let new = old.replace("line-150", "changed-150");
        let diff = unified_diff_lines("src/main.rs", &old, &new);
        assert!(diff.iter().any(|line| line == "-line-150"));
        assert!(diff.iter().any(|line| line == "+changed-150"));
        assert!(diff.iter().any(|line| line == " line-149"));
        assert!(!diff.iter().any(|line| line == "-line-149"));
        assert!(!diff.iter().any(|line| line == "-line-10"));
    }

    #[test]
    fn unified_diff_splits_distant_changes_into_separate_hunks() {
        let old = (0..40)
            .map(|line| format!("line-{line}\n"))
            .collect::<String>();
        let new = old
            .replace("line-4\n", "changed-4\n")
            .replace("line-35\n", "changed-35\n");
        let diff = unified_diff_lines("src/main.rs", &old, &new);
        assert_eq!(
            diff.iter().filter(|line| line.starts_with("@@ -")).count(),
            2
        );
    }

    #[test]
    fn diff_headers_escape_newlines_in_untrusted_paths() {
        let diff = unified_diff_lines("src/a\n+++ b/evil", "old\n", "new\n");
        assert!(diff[0].contains("\\n"));
        assert!(!diff[0].contains("\n+++"));
    }
}

fn init_logging(configured_level: &str, verbosity: u8) -> Result<()> {
    let default_level = match verbosity {
        0 => configured_level,
        1 => "debug",
        _ => "trace",
    };

    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level));

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init()
        .map_err(|error| {
            anyhow::anyhow!("failed to initialize the global tracing subscriber: {error}")
        })?;

    Ok(())
}

fn show_config(loaded: &LoadedConfig) -> Result<()> {
    let source = loaded
        .source
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "mặc định tích hợp sẵn".to_owned());

    println!("Nguồn cấu hình: {}", sanitize_terminal_field(&source));
    print!("{}", loaded.config.to_toml()?);
    Ok(())
}

fn run_doctor(loaded: &LoadedConfig, json: bool) -> Result<()> {
    let (memory, memory_error) = collect_memory_snapshot();
    let logical_cpu_count = std::thread::available_parallelism().ok().map(usize::from);

    let suggested_profile = match memory.as_ref() {
        Some(snapshot)
            if snapshot.total_bytes >= 8 * GIB
                && snapshot.available_bytes >= MIN_POWER_AVAILABLE_MEMORY =>
        {
            ResourceProfile::Power
        }
        _ => ResourceProfile::Balanced,
    };

    let status = match memory.as_ref() {
        Some(snapshot)
            if snapshot.total_bytes >= MIN_BALANCED_MEMORY
                && snapshot.available_bytes >= 512 * 1024 * 1024 =>
        {
            "ok"
        }
        _ => "warning",
    };

    let report = DoctorReport {
        application: "WB Code",
        version: env!("CARGO_PKG_VERSION"),
        operating_system: System::name().unwrap_or_else(|_| std::env::consts::OS.to_owned()),
        architecture: std::env::consts::ARCH,
        logical_cpu_count,
        memory,
        memory_error,
        config_file: loaded
            .source
            .as_ref()
            .map(|path| path.display().to_string()),
        active_profile: loaded.config.profile,
        suggested_profile,
        suggestion_reason: "Heuristic dựa trên RAM phát hiện được; chưa được xác nhận bằng benchmark model.",
        inference_runtime: "GGUF CPU runtime đã tích hợp; mặc định tự dùng context theo model và RAM khả dụng.",
        status,
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_doctor_report(&report);
    }

    if status == "warning" {
        warn!("doctor detected a resource warning or incomplete system information");
    } else {
        info!("system diagnostics completed");
    }

    debug!(
        configured_profile = loaded.config.profile.as_str(),
        suggested_profile = report.suggested_profile.as_str(),
        "profile recommendation computed"
    );

    Ok(())
}

fn collect_memory_snapshot() -> (Option<MemorySnapshot>, Option<String>) {
    let mut system = match System::new() {
        Ok(system) => system,
        Err(error) => return (None, Some(error.to_string())),
    };

    system.refresh_memory();

    let host_total = system.total_memory();
    let host_available = system.available_memory();

    // sysinfo exposes cgroup limits on Linux and returns None elsewhere.
    let cgroup = system.cgroup_limits();
    let (total_bytes, available_bytes, source) = match cgroup {
        Some(limits) => (
            min_non_zero(host_total, limits.total_memory),
            min_non_zero(host_available, limits.free_memory),
            "host + Linux cgroup",
        ),
        None => (host_total, host_available, "host"),
    };

    if total_bytes == 0 {
        return (
            None,
            Some("system information provider returned zero total memory".to_owned()),
        );
    }

    (
        Some(MemorySnapshot {
            total_bytes,
            available_bytes,
            source,
        }),
        None,
    )
}

fn min_non_zero(left: u64, right: u64) -> u64 {
    match (left, right) {
        (0, value) | (value, 0) => value,
        (left_value, right_value) => left_value.min(right_value),
    }
}

fn print_doctor_report(report: &DoctorReport) {
    println!("WB Code — kiểm tra hệ thống");
    println!("Trạng thái: {}", report.status.to_uppercase());
    println!("Phiên bản: {}", report.version);
    println!(
        "Hệ điều hành: {} ({})",
        report.operating_system, report.architecture
    );

    match report.logical_cpu_count {
        Some(count) => println!("CPU logic khả dụng: {count}"),
        None => println!("CPU logic khả dụng: không xác định"),
    }

    match &report.memory {
        Some(memory) => {
            println!("RAM tổng: {}", format_gib(memory.total_bytes));
            println!("RAM khả dụng: {}", format_gib(memory.available_bytes));
            println!("Nguồn đo RAM: {}", memory.source);
        }
        None => {
            println!("RAM: không thể đọc thông tin hệ thống");
            if let Some(error) = &report.memory_error {
                println!("Lý do: {}", sanitize_terminal_field(error));
            }
        }
    }

    let config_source = report
        .config_file
        .as_deref()
        .unwrap_or("mặc định tích hợp sẵn");
    println!("Cấu hình: {}", sanitize_terminal_field(config_source));
    println!("Profile hiện tại: {}", report.active_profile.as_str());
    println!("Profile gợi ý: {}", report.suggested_profile.as_str());
    println!("Cơ sở gợi ý: {}", report.suggestion_reason);
    println!("Local inference: {}", report.inference_runtime);
}

fn format_gib(bytes: u64) -> String {
    format!("{:.2} GiB", bytes as f64 / GIB as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_doctor_json_command() {
        let cli = Cli::try_parse_from(["wb", "doctor", "--json"])
            .expect("doctor JSON command should parse");

        assert!(matches!(cli.command, Commands::Doctor { json: true }));
    }

    #[test]
    fn parses_global_config_option_after_subcommand() {
        let cli = Cli::try_parse_from(["wb", "doctor", "--config", "custom.toml"])
            .expect("global config option should parse after subcommand");

        assert_eq!(cli.config, Some(PathBuf::from("custom.toml")));
    }

    #[test]
    fn parses_config_init_force_flag() {
        let cli = Cli::try_parse_from(["wb", "config", "init", "--force"])
            .expect("config init force command should parse");

        assert!(matches!(
            cli.command,
            Commands::Config {
                action: ConfigAction::Init { force: true }
            }
        ));
    }

    #[test]
    fn parses_cpu_run_command_with_auto_resource_defaults() {
        let cli = Cli::try_parse_from(["wb", "run", "--model", "model.gguf", "--prompt", "hello"])
            .expect("run command should parse");
        assert!(matches!(
            cli.command,
            Commands::Run {
                context_tokens: 0,
                max_tokens: 0,
                memory_budget_mib: 0,
                ..
            }
        ));
    }

    #[test]
    fn parses_explicit_large_context_and_generation_limits() {
        let cli = Cli::try_parse_from([
            "wb",
            "run",
            "--model",
            "model.gguf",
            "--prompt",
            "hello",
            "--context-tokens",
            "131072",
            "--max-tokens",
            "32768",
            "--memory-budget-mib",
            "24576",
        ])
        .expect("large explicit resource settings should parse");
        assert!(matches!(
            cli.command,
            Commands::Run {
                context_tokens: 131072,
                max_tokens: 32768,
                memory_budget_mib: 24576,
                ..
            }
        ));
    }

    #[test]
    fn parses_bench_command_defaults_and_model_path() {
        let cli = Cli::try_parse_from(["wb", "bench", "--model", "models/code.gguf"])
            .expect("bench command should parse with deterministic defaults");

        assert!(matches!(
            cli.command,
            Commands::Bench {
                context_tokens: 0,
                threads_batch: 0,
                warmup: 1,
                runs: 3,
                max_tokens: 128,
                seed: 42,
                json: false,
                ..
            }
        ));
    }

    #[test]
    fn parses_distinct_prompt_batch_threads() {
        let cli = Cli::try_parse_from([
            "wb",
            "run",
            "--model",
            "model.gguf",
            "--prompt",
            "hello",
            "--threads",
            "8",
            "--threads-batch",
            "3",
        ])
        .expect("run command should accept separate prompt batch threads");
        assert!(matches!(
            cli.command,
            Commands::Run {
                threads: 8,
                threads_batch: 3,
                ..
            }
        ));
    }

    #[test]
    fn parses_explicit_five_agent_code_workflow_command() {
        let cli = Cli::try_parse_from([
            "wb",
            "code",
            "--model",
            "model.gguf",
            "--task",
            "Review this Rust project for correctness and performance.",
            "--project",
            ".",
            "--agents",
            "5",
        ])
        .expect("code team command should parse");

        assert!(matches!(
            cli.command,
            Commands::Code {
                agents: 5,
                agent_max_tokens: 1024,
                ..
            }
        ));
    }

    #[test]
    fn defaults_code_workflow_to_automatic_agent_selection() {
        let cli = Cli::try_parse_from([
            "wb",
            "code",
            "--model",
            "model.gguf",
            "--task",
            "Review this Rust project for correctness and performance.",
        ])
        .expect("code workflow should default to automatic role selection");

        assert!(matches!(
            cli.command,
            Commands::Code {
                agents: 0,
                agent_max_tokens: 1024,
                ..
            }
        ));
    }

    #[test]
    fn zero_memory_is_not_used_to_override_known_memory() {
        assert_eq!(min_non_zero(8 * GIB, 0), 8 * GIB);
        assert_eq!(min_non_zero(0, 4 * GIB), 4 * GIB);
        assert_eq!(min_non_zero(8 * GIB, 4 * GIB), 4 * GIB);
    }

    #[test]
    fn parses_opt_in_edit_preview_and_approval_options() {
        let cli = Cli::try_parse_from([
            "wb",
            "code",
            "--model",
            "model.gguf",
            "--task",
            "Add a unit test.",
            "--edit",
            "--edit-plan-max-tokens",
            "3072",
        ])
        .expect("edit preview command should parse");
        assert!(matches!(
            cli.command,
            Commands::Code {
                edit: true,
                edit_plan_max_tokens: 3072,
                ..
            }
        ));
    }

    fn valid_benchmark_options() -> BenchmarkOptions {
        BenchmarkOptions {
            model_path: PathBuf::from("model.gguf"),
            prompt: "benchmark prompt".to_owned(),
            runtime_options: RuntimeOptions::default(),
            warmup_runs: 1,
            measured_runs: 3,
            max_tokens: 128,
            seed: 42,
            json: false,
        }
    }

    #[test]
    fn benchmark_options_accept_documented_defaults() {
        assert!(valid_benchmark_options().validate().is_ok());
    }

    #[test]
    fn benchmark_options_reject_out_of_range_run_counts_and_token_limits() {
        let mut options = valid_benchmark_options();
        options.warmup_runs = 6;
        assert!(options.validate().is_err());

        options = valid_benchmark_options();
        options.measured_runs = 0;
        assert!(options.validate().is_err());

        options = valid_benchmark_options();
        options.measured_runs = 21;
        assert!(options.validate().is_err());

        options = valid_benchmark_options();
        options.max_tokens = 0;
        assert!(options.validate().is_err());

        options.max_tokens = 4_097;
        assert!(options.validate().is_err());
    }

    #[test]
    fn benchmark_options_reject_empty_prompts() {
        let mut options = valid_benchmark_options();
        options.prompt = " \n\t ".to_owned();
        assert!(options.validate().is_err());
    }
}
