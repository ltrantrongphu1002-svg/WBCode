//! WB Code command-line entry point.

#![forbid(unsafe_code)]

use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{ArgAction, Parser, Subcommand};
use serde::Serialize;
use sysinfo::System;
use tracing::{debug, info, warn};
use tracing_subscriber::EnvFilter;
use wb_core::config::{AppConfig, LoadedConfig, ResourceProfile, load_config};
use wb_llm::{GenerationOptions, LocalModel, RuntimeOptions};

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
    /// Run a local GGUF model on CPU and stream its answer.
    Run {
        /// Path to a GGUF model file.
        #[arg(long, value_name = "FILE")]
        model: PathBuf,

        /// Prompt sent to the model.
        #[arg(long)]
        prompt: String,

        /// Context window in tokens. Zero uses the GGUF model's full training context.
        #[arg(long, default_value_t = 0)]
        context_tokens: u32,

        /// Maximum new tokens. Zero fills the remaining context (until EOS or context end).
        #[arg(long, default_value_t = 0)]
        max_tokens: u32,

        /// Cooperative process memory budget in MiB. Zero uses available RAM minus 1 GiB.
        #[arg(long, default_value_t = 0)]
        memory_budget_mib: u64,

        /// CPU threads. Zero selects available parallelism.
        #[arg(long, default_value_t = 0)]
        threads: u32,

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
    /// Read or create the WB Code configuration.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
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

fn main() {
    if let Err(error) = run() {
        eprintln!("Lỗi: {error:#}");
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
        Commands::Run {
            model,
            prompt,
            context_tokens,
            max_tokens,
            memory_budget_mib,
            threads,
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
                memory_budget_bytes: memory_budget_mib
                    .checked_mul(MIB)
                    .context("memory budget in MiB is too large")?,
            },
            GenerationOptions {
                max_tokens,
                temperature,
                top_k,
                top_p,
                seed,
            },
        ),
        Commands::Config { action } => match action {
            ConfigAction::Show => show_config(&loaded),
            ConfigAction::Init { force } => {
                let path = cli.config.unwrap_or_else(|| PathBuf::from("wb.toml"));
                AppConfig::default().save_to(&path, force)?;
                println!("Đã tạo cấu hình tại: {}", path.display());
                Ok(())
            }
        },
    }
}

fn run_inference(
    model_path: PathBuf,
    prompt: String,
    runtime_options: RuntimeOptions,
    generation_options: GenerationOptions,
) -> Result<()> {
    eprintln!("Đang nạp mô hình GGUF trên CPU: {}", model_path.display());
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
        output.write_all(chunk.as_bytes())?;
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

    println!("Nguồn cấu hình: {source}");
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
                println!("Lý do: {error}");
            }
        }
    }

    let config_source = report
        .config_file
        .as_deref()
        .unwrap_or("mặc định tích hợp sẵn");
    println!("Cấu hình: {config_source}");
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
    fn zero_memory_is_not_used_to_override_known_memory() {
        assert_eq!(min_non_zero(8 * GIB, 0), 8 * GIB);
        assert_eq!(min_non_zero(0, 4 * GIB), 4 * GIB);
        assert_eq!(min_non_zero(8 * GIB, 4 * GIB), 4 * GIB);
    }
}
