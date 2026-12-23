//! Local GGUF inference runtime with cooperative host/device memory budgeting.

#![forbid(unsafe_code)]

mod memory;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use llama_cpp_4::chat::{ChatApplyParams, ChatTemplates};
use llama_cpp_4::fit::{FitParams, fit_params};
use llama_cpp_4::prelude::*;
use memory::{
    MIN_RUNTIME_RESERVE_BYTES, MemoryEstimate, ModelShape, available_system_memory_bytes,
    current_process_rss_bytes, estimate_memory,
};
use std::num::NonZeroU32;
use tracing::{info, warn};

const MIB: u64 = 1024 * 1024;

/// Options for loading one local GGUF model.
#[derive(Debug, Clone, Default)]
pub struct RuntimeOptions {
    /// Context window in tokens. Zero lets the runtime use model metadata or auto-fit.
    pub context_tokens: u32,
    /// CPU threads. Zero selects the process available parallelism.
    pub threads: u32,
    /// Cooperative process memory budget in bytes.
    pub memory_budget_bytes: u64,
    /// Prompt-processing batch size. Zero selects the tuned default (2048).
    pub batch_size: u32,
    /// Explicit number of model layers to offload to a supported GPU backend.
    /// Zero keeps inference on the CPU unless automatic fitting is enabled.
    pub gpu_layers: u32,
    /// Let llama.cpp fit GPU layers and, when context is automatic, the context window.
    pub gpu_layers_auto: bool,
}

impl RuntimeOptions {
    fn validate(&self) -> Result<u32> {
        ensure!(
            self.context_tokens == 0 || (128..=i32::MAX as u32).contains(&self.context_tokens),
            "context window must be auto (0) or between 128 and i32::MAX tokens"
        );
        ensure!(
            self.memory_budget_bytes == 0 || self.memory_budget_bytes >= 512 * MIB,
            "memory budget must be auto (0) or at least 512 MiB"
        );
        ensure!(
            self.batch_size == 0 || (32..=8192).contains(&self.batch_size),
            "batch size must be auto (0) or between 32 and 8192"
        );
        ensure!(
            !(self.gpu_layers_auto && self.gpu_layers > 0),
            "choose either --gpu-layers or --gpu-layers-auto, not both"
        );
        ensure!(
            self.gpu_layers <= i32::MAX as u32,
            "GPU layer count exceeds llama.cpp's supported range"
        );
        #[cfg(not(any(
            feature = "cuda",
            feature = "vulkan",
            feature = "webgpu",
            feature = "metal"
        )))]
        ensure!(
            self.gpu_layers == 0 && !self.gpu_layers_auto,
            "GPU offload was requested, but this WB Code build has no GPU backend. Rebuild with wb-llm/cuda, wb-llm/vulkan, wb-llm/webgpu, or wb-llm/metal."
        );

        let available_threads = std::thread::available_parallelism()
            .context("cannot determine available CPU parallelism")?
            .get()
            .min(i32::MAX as usize) as u32;
        let threads = if self.threads == 0 {
            available_threads.max(1)
        } else {
            self.threads.min(i32::MAX as u32)
        };
        ensure!(threads > 0, "at least one CPU thread is required");
        Ok(threads)
    }
}

/// Token sampling settings for one completion.
#[derive(Debug, Clone)]
pub struct GenerationOptions {
    /// Maximum number of new tokens.
    pub max_tokens: u32,
    /// Sampling temperature. Zero selects greedy sampling.
    pub temperature: f32,
    /// Top-k sampling limit.
    pub top_k: i32,
    /// Nucleus sampling probability.
    pub top_p: f32,
    /// Seed used by the distribution sampler.
    pub seed: u32,
}

impl Default for GenerationOptions {
    fn default() -> Self {
        Self {
            max_tokens: 0,
            temperature: 0.7,
            top_k: 40,
            top_p: 0.95,
            seed: 42,
        }
    }
}

impl GenerationOptions {
    fn validate(&self) -> Result<()> {
        // Zero means use all remaining tokens in the configured context.
        ensure!(
            self.temperature.is_finite() && (0.0..=5.0).contains(&self.temperature),
            "temperature must be between 0 and 5"
        );
        ensure!(self.top_k > 0, "top_k must be greater than zero");
        ensure!(
            self.top_p.is_finite() && self.top_p > 0.0 && self.top_p <= 1.0,
            "top_p must be in the range (0, 1]"
        );
        Ok(())
    }
}

/// Loaded model and local inference backend.
///
/// An inference context is created inside each `generate` call. This keeps its
/// borrow of the model/backend local instead of storing a self-referential
/// context beside the model that owns its lifetime.
pub struct LocalModel {
    model: LlamaModel,
    _backend: LlamaBackend,
    chat_templates: Option<ChatTemplates>,
    chat_template_source: Option<String>,
    chat_template_supports_thinking: bool,
    gpu_layers: u32,
    model_path: PathBuf,
    options: RuntimeOptions,
    threads: u32,
    memory_estimate: MemoryEstimate,
}

/// Information about the loaded model and memory projection.
#[derive(Debug, Clone)]
pub struct ModelInfo {
    /// Path from which the GGUF was loaded.
    pub path: PathBuf,
    /// Model parameter count.
    pub parameters: u64,
    /// Embedding dimensions.
    pub embedding_dimensions: i32,
    /// Transformer layers.
    pub layers: i32,
    /// Key/value attention heads.
    pub kv_heads: i32,
    /// Approximate resident weight bytes.
    pub weight_bytes: u64,
    /// Approximate KV cache bytes for the configured context.
    pub kv_cache_bytes: u64,
    /// Estimated runtime/scratch reserve.
    pub runtime_reserve_bytes: u64,
    /// Model's training context limit read from GGUF metadata.
    pub trained_context_tokens: u32,
    /// Effective context window selected for this runtime.
    pub context_tokens: u32,
    /// Configured cooperative process budget.
    pub memory_budget_bytes: u64,
    /// Process RSS immediately after loading the model, before context allocation.
    pub process_rss_bytes: u64,
    /// Effective number of transformer layers offloaded to a GPU backend.
    pub gpu_layers: u32,
    /// Effective prompt-processing batch size.
    pub batch_size: u32,
    /// Estimated host-resident model weight bytes after offload.
    pub host_weight_estimate_bytes: u64,
    /// Source of the GGUF's cached Jinja/chat template, when available.
    pub chat_template_source: Option<String>,
    /// Whether the template supports the thinking control flag.
    pub chat_template_supports_thinking: bool,
}

/// Completion statistics returned after the output stream finishes.
#[derive(Debug, Clone)]
pub struct GenerationStats {
    /// Number of prompt tokens.
    pub prompt_tokens: usize,
    /// Number of generated tokens.
    pub generated_tokens: u32,
    /// End-to-end generation-call latency, including template/tokenization/context setup.
    pub elapsed: Duration,
    /// Time spent evaluating prompt tokens.
    pub prefill_elapsed: Duration,
    /// Time spent sampling and decoding generated tokens.
    pub generation_elapsed: Duration,
    /// Prompt evaluation throughput (prompt tokens per second).
    pub prompt_tokens_per_second: f64,
    /// Generated-token throughput (generated tokens per second).
    pub tokens_per_second: f64,
    /// Highest RSS sample observed during completion.
    pub peak_process_rss_bytes: u64,
}

/// Estimate the number of conventional full-attention layers for preflight KV sizing.
///
/// Qwen35-family models use recurrent/linear attention in most blocks. Upstream
/// llama.cpp defaults to one full-attention block per four layers. GGUFs can
/// override this with a recurrent-layer array, which this binding does not
/// expose as a typed array; add a 50% margin to the scalar/default estimate.
fn estimate_kv_cache_layers(model: &LlamaModel) -> Result<u32> {
    let layers = u32::try_from(model.n_layer().max(0))
        .context("model reports an invalid transformer layer count")?;
    ensure!(layers > 0, "model has no transformer layers");

    if !model.is_hybrid() {
        return Ok(layers);
    }

    let interval = [
        "qwen35.full_attention_interval",
        "qwen35moe.full_attention_interval",
    ]
    .into_iter()
    .find_map(|key| {
        model
            .meta_val_str(key, 64)
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
            .filter(|value| *value > 0)
    })
    .unwrap_or(4);

    let full_attention_layers = layers.div_ceil(interval).max(1);
    Ok(full_attention_layers
        .saturating_add(full_attention_layers.div_ceil(2))
        .min(layers))
}

fn fallback_chat_prompt(system_message: &str, user_message: &str) -> String {
    format!("{system_message}\n\n{user_message}")
}

impl LocalModel {
    /// Load a model from path, refusing when the conservative projection
    /// exceeds the configured budget or currently available system RAM.
    ///
    /// The memory guard uses model file size, model dimensions, an F16 KV-cache
    /// estimate and RSS samples. It is not an OS-enforced hard memory limit.
    pub fn load(path: impl AsRef<Path>, options: RuntimeOptions) -> Result<Self> {
        let path = path.as_ref();
        let mut options = options;
        let threads = options.validate()?;
        let file_metadata = std::fs::metadata(path)
            .with_context(|| format!("cannot read model file {}", path.display()))?;
        ensure!(file_metadata.is_file(), "model path is not a regular file");
        ensure!(file_metadata.len() > 0, "model file is empty");

        let backend = LlamaBackend::init()
            .context("failed to initialize llama.cpp local inference backend")?;
        let baseline_rss = current_process_rss_bytes()?;
        let available_ram = available_system_memory_bytes()?;
        if options.memory_budget_bytes == 0 {
            const SYSTEM_HEADROOM_BYTES: u64 = 1024 * MIB;
            ensure!(
                available_ram > SYSTEM_HEADROOM_BYTES,
                "less than 1 GiB of system/container RAM is available; free memory before loading a local model"
            );
            options.memory_budget_bytes =
                baseline_rss.saturating_add(available_ram - SYSTEM_HEADROOM_BYTES);
            info!(
                auto_budget_bytes = options.memory_budget_bytes,
                available_ram_bytes = available_ram,
                "automatically sized the cooperative memory budget while preserving 1 GiB of system headroom"
            );
        }

        let gpu_requested = options.gpu_layers > 0 || options.gpu_layers_auto;
        let preflight_weight_bytes = if gpu_requested {
            file_metadata.len().min(512 * MIB)
        } else {
            file_metadata.len()
        };
        let minimum_preflight = baseline_rss
            .saturating_add(preflight_weight_bytes)
            .saturating_add(MIN_RUNTIME_RESERVE_BYTES);
        ensure!(
            minimum_preflight <= options.memory_budget_bytes,
            "model file plus process baseline and runtime reserve need at least {:.2} GiB; configured budget is {:.2} GiB",
            bytes_to_gib(minimum_preflight),
            bytes_to_gib(options.memory_budget_bytes)
        );
        ensure!(
            preflight_weight_bytes.saturating_add(MIN_RUNTIME_RESERVE_BYTES) <= available_ram,
            "not enough currently available system/container RAM for model loading preflight"
        );

        // Keep the fitting result alive until the model has been loaded: its
        // C parameters retain pointers into the result's tensor-split buffers.
        // Fit when the user requests GPU offload or leaves context in auto mode.
        // CPU-only runs also benefit: a 262K trained context is not allocated
        // blindly when system RAM cannot sustain its KV cache.
        let should_fit = gpu_requested || options.context_tokens == 0;
        let fit_result = if should_fit {
            let mut fit_options = FitParams::default()
                .with_n_ctx_min(2_048)
                .with_context_params(
                    LlamaContextParams::default()
                        .with_n_ctx(NonZeroU32::new(options.context_tokens)),
                );
            if !options.gpu_layers_auto {
                // Preserve exact manual settings. CPU-only auto-fit forces
                // zero GPU layers while still letting llama.cpp fit context.
                fit_options = fit_options.with_model_params(
                    LlamaModelParams::default().with_n_gpu_layers(options.gpu_layers),
                );
            }
            Some(
                fit_params(&backend, path, fit_options)
                    .context("llama.cpp could not fit the selected model/context to available device memory")?,
            )
        } else {
            None
        };
        let cpu_model_params = LlamaModelParams::default().with_n_gpu_layers(0);
        let (selected_gpu_layers, model) = if let Some(fitted) = fit_result.as_ref() {
            let selected = fitted.model_params.n_gpu_layers();
            let model = LlamaModel::load_from_file(&backend, path, &fitted.model_params)
                .with_context(|| {
                    format!("failed to load GPU-fitted GGUF model {}", path.display())
                })?;
            (selected, model)
        } else {
            let model = LlamaModel::load_from_file(&backend, path, &cpu_model_params)
                .with_context(|| format!("failed to load CPU GGUF model {}", path.display()))?;
            (0, model)
        };
        if let Some(fitted_context) = fit_result
            .as_ref()
            .and_then(|fit| fit.context_params.n_ctx().map(NonZeroU32::get))
            && options.context_tokens == 0
        {
            options.context_tokens = fitted_context;
        }

        let effective_gpu_layers = if selected_gpu_layers < 0 {
            model.n_layer().max(0) as u32
        } else {
            (selected_gpu_layers as u32).min(model.n_layer().max(0) as u32)
        };
        if gpu_requested && effective_gpu_layers == 0 {
            warn!(
                "no transformer layers were selected for GPU offload; inference will continue on CPU"
            );
        }
        info!(
            model = %path.display(),
            context_tokens = options.context_tokens,
            threads,
            gpu_layers = effective_gpu_layers,
            memory_budget_mib = options.memory_budget_bytes / MIB,
            "loading one GGUF model through the configured local backend"
        );

        let (chat_templates, chat_template_source, chat_template_supports_thinking) =
            match ChatTemplates::from_model(&model, None) {
                Ok(templates) => {
                    let source = templates.source(None).ok();
                    let supports_thinking = templates.supports_enable_thinking();
                    info!(
                        template_source = source.as_deref().unwrap_or("unknown"),
                        supports_thinking, "loaded the model-provided Jinja chat template"
                    );
                    (Some(templates), source, supports_thinking)
                }
                Err(error) => {
                    warn!(
                        %error,
                        "model has no usable chat template; agent workflow will use safe plaintext fallback"
                    );
                    (None, None, false)
                }
            };

        let trained_context_tokens = model.n_ctx_train();
        ensure!(
            (128..=i32::MAX as u32).contains(&trained_context_tokens),
            "model training context ({trained_context_tokens} tokens) is outside supported llama.cpp position limits"
        );
        if options.context_tokens == 0 {
            options.context_tokens = trained_context_tokens;
        }
        ensure!(
            options.context_tokens >= 128,
            "effective context window is below the minimum of 128 tokens"
        );
        if options.context_tokens > trained_context_tokens {
            warn!(
                requested_context = options.context_tokens,
                trained_context = trained_context_tokens,
                "context exceeds model training length; usable quality and stability depend on the model's RoPE/scaling configuration"
            );
        }

        let kv_heads = if model.n_head_kv() > 0 {
            model.n_head_kv()
        } else {
            model.n_head()
        };
        let shape = ModelShape {
            layers: model.n_layer(),
            kv_cache_layers: estimate_kv_cache_layers(&model)? as i32,
            embedding_dimensions: model.n_embd(),
            attention_heads: model.n_head(),
            kv_heads,
        };
        let weight_bytes = model.model_size().max(file_metadata.len());
        let mut memory_estimate = estimate_memory(
            baseline_rss,
            weight_bytes,
            shape,
            options.context_tokens,
            effective_gpu_layers,
        )?;

        let rss_after_load = current_process_rss_bytes()?;
        let projected_after_load = rss_after_load
            .saturating_add(memory_estimate.host_kv_cache_bytes)
            .saturating_add(memory_estimate.runtime_reserve_bytes);
        let projected_load = memory_estimate
            .projected_process_bytes
            .max(projected_after_load);
        ensure!(
            projected_load <= options.memory_budget_bytes,
            "model plus estimated KV cache would exceed the configured memory budget; choose a smaller model, shorter context, or larger budget"
        );
        let available_after_model_load = available_system_memory_bytes()?;
        let kv_and_runtime_bytes = memory_estimate
            .host_kv_cache_bytes
            .saturating_add(memory_estimate.runtime_reserve_bytes);
        ensure!(
            kv_and_runtime_bytes <= available_after_model_load,
            "estimated KV cache and runtime reserve need {:.2} GiB, but only {:.2} GiB is currently available",
            bytes_to_gib(kv_and_runtime_bytes),
            bytes_to_gib(available_after_model_load)
        );

        memory_estimate.observed_process_rss_bytes = rss_after_load;

        info!(
            model_bytes = weight_bytes,
            host_weight_estimate_bytes = memory_estimate.host_weight_bytes,
            gpu_layers = effective_gpu_layers,
            kv_cache_estimate_bytes = memory_estimate.kv_cache_bytes,
            host_kv_cache_estimate_bytes = memory_estimate.host_kv_cache_bytes,
            runtime_reserve_bytes = memory_estimate.runtime_reserve_bytes,
            projected_bytes = projected_load,
            observed_rss_bytes = rss_after_load,
            "GGUF model loaded; inference context will be allocated on generation"
        );

        Ok(Self {
            model,
            _backend: backend,
            chat_templates,
            chat_template_source,
            chat_template_supports_thinking,
            gpu_layers: effective_gpu_layers,
            model_path: path.to_path_buf(),
            options,
            threads,
            memory_estimate,
        })
    }

    /// Return metadata about the loaded model and its memory projection.
    pub fn info(&self) -> ModelInfo {
        ModelInfo {
            path: self.model_path.clone(),
            parameters: self.model.n_params(),
            embedding_dimensions: self.model.n_embd(),
            layers: self.model.n_layer(),
            kv_heads: if self.model.n_head_kv() > 0 {
                self.model.n_head_kv()
            } else {
                self.model.n_head()
            },
            trained_context_tokens: self.model.n_ctx_train(),
            context_tokens: self.options.context_tokens,
            weight_bytes: self.memory_estimate.weight_bytes,
            kv_cache_bytes: self.memory_estimate.kv_cache_bytes,
            runtime_reserve_bytes: self.memory_estimate.runtime_reserve_bytes,
            memory_budget_bytes: self.options.memory_budget_bytes,
            process_rss_bytes: self.memory_estimate.observed_process_rss_bytes,
            gpu_layers: self.gpu_layers,
            batch_size: if self.options.batch_size == 0 {
                self.options.context_tokens.min(2_048)
            } else {
                self.options.context_tokens.min(self.options.batch_size)
            },
            host_weight_estimate_bytes: self.memory_estimate.host_weight_bytes,
            chat_template_source: self.chat_template_source.clone(),
            chat_template_supports_thinking: self.chat_template_supports_thinking,
        }
    }

    /// Generate from a raw prompt. Prefer `generate_chat` for instruction
    /// workflows so the GGUF's own chat template is applied when available.
    pub fn generate<F>(
        &mut self,
        prompt: &str,
        generation: GenerationOptions,
        on_chunk: F,
    ) -> Result<GenerationStats>
    where
        F: FnMut(&str) -> Result<()>,
    {
        let request_started = Instant::now();
        generation.validate()?;
        ensure!(!prompt.trim().is_empty(), "prompt must not be empty");
        let tokens = self
            .model
            .str_to_token(prompt, AddBos::Always)
            .context("failed to tokenize prompt")?;
        self.generate_tokens(tokens, generation, on_chunk, request_started)
    }

    /// Generate from separate system and user messages. The cached GGUF Jinja
    /// template emits role markers, and its prompt-part tokenizer keeps
    /// user-provided source text out of special-token parsing.
    pub fn generate_chat<F>(
        &mut self,
        system_message: &str,
        user_message: &str,
        generation: GenerationOptions,
        on_chunk: F,
    ) -> Result<GenerationStats>
    where
        F: FnMut(&str) -> Result<()>,
    {
        let request_started = Instant::now();
        ensure!(
            !system_message.trim().is_empty() && !user_message.trim().is_empty(),
            "system and user messages must both be non-empty"
        );

        let tokens = if let Some(templates) = &self.chat_templates {
            let messages = serde_json::json!([
                {"role": "system", "content": system_message},
                {"role": "user", "content": user_message}
            ]);
            let params = ChatApplyParams::new(messages.to_string())
                .with_enable_thinking(false);
            match templates.apply(&params) {
                Ok(applied) => applied
                    .tokenize_prompt(&self.model, AddBos::Always)
                    .context("failed to tokenize model-rendered chat prompt")?,
                Err(error) => {
                    warn!(
                        %error,
                        "model chat template rejected system/user messages; using plaintext fallback"
                    );
                    let fallback = fallback_chat_prompt(system_message, user_message);
                    self.model
                        .str_to_token_with_special(&fallback, AddBos::Always, Special::Plaintext)
                        .context("failed to tokenize safe plaintext chat fallback")?
                }
            }
        } else {
            let fallback = fallback_chat_prompt(system_message, user_message);
            self.model
                .str_to_token_with_special(&fallback, AddBos::Always, Special::Plaintext)
                .context("failed to tokenize safe plaintext chat fallback")?
        };

        self.generate_tokens(tokens, generation, on_chunk, request_started)
    }

    fn generate_tokens<F>(
        &mut self,
        tokens: Vec<LlamaToken>,
        generation: GenerationOptions,
        mut on_chunk: F,
        request_started: Instant,
    ) -> Result<GenerationStats>
    where
        F: FnMut(&str) -> Result<()>,
    {
        generation.validate()?;
        ensure!(!tokens.is_empty(), "prompt produced no tokens");
        ensure!(
            tokens.len() < self.options.context_tokens as usize,
            "prompt already fills the configured context window"
        );

        let completion_capacity = self.options.context_tokens as usize - tokens.len();
        let effective_max_tokens = if generation.max_tokens == 0 {
            completion_capacity as u32
        } else {
            generation.max_tokens.min(completion_capacity as u32)
        };
        ensure!(
            effective_max_tokens > 0,
            "no context space remains for completion"
        );

        // The native context borrows the model/backend. Keep it local to this
        // call instead of placing a self-referential context in LocalModel.
        let requested_batch = if self.options.batch_size == 0 {
            2_048
        } else {
            self.options.batch_size
        };
        let n_batch = self.options.context_tokens.min(requested_batch).max(1);
        let n_ubatch = n_batch.min(512);
        let context_params = LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new(self.options.context_tokens))
            .with_n_batch(n_batch)
            .with_n_ubatch(n_ubatch)
            .with_n_threads(self.threads as i32);
        let mut context = self
            .model
            .new_context(&self._backend, context_params)
            .context("failed to allocate llama.cpp inference context")?;
        let mut peak_rss = current_process_rss_bytes()?;
        ensure!(
            peak_rss <= self.options.memory_budget_bytes,
            "process RSS exceeded the configured memory budget after allocating the inference context"
        );

        let prefill_started = Instant::now();
        let batch_capacity = n_batch as usize;
        let mut batch = LlamaBatch::new(batch_capacity, 1);
        for (chunk_index, token_chunk) in tokens.chunks(batch_capacity).enumerate() {
            batch.clear();
            for (offset, token) in token_chunk.iter().enumerate() {
                let index = chunk_index * batch_capacity + offset;
                let position =
                    i32::try_from(index).context("prompt position exceeds llama.cpp limits")?;
                batch
                    .add(*token, position, &[0], index + 1 == tokens.len())
                    .context("failed to add prompt token to llama.cpp batch")?;
            }
            context
                .decode(&mut batch)
                .context("llama.cpp failed while evaluating the prompt")?;
        }
        let prefill_rss = current_process_rss_bytes()?;
        ensure!(
            prefill_rss <= self.options.memory_budget_bytes,
            "process RSS exceeded the configured cooperative memory budget during prompt prefill"
        );
        peak_rss = peak_rss.max(prefill_rss);
        let prefill_elapsed = prefill_started.elapsed();

        let sampler = if generation.temperature == 0.0 {
            LlamaSampler::greedy()
        } else {
            LlamaSampler::chain_simple([
                LlamaSampler::top_k(generation.top_k),
                LlamaSampler::top_p(generation.top_p, 1),
                LlamaSampler::temp(generation.temperature),
                LlamaSampler::dist(generation.seed),
            ])
        };

        let first_generation_position =
            i32::try_from(tokens.len()).context("prompt is too long")?;
        let generation_started = Instant::now();
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        let mut generated_tokens = 0_u32;
        for (step, position) in (0..effective_max_tokens).zip(first_generation_position..) {
            let token = sampler.sample(&context, 0);
            if self.model.is_eog_token(token) {
                break;
            }

            let bytes = self
                .model
                .token_to_bytes(token, Special::Plaintext)
                .context("failed to decode generated token bytes")?;
            let mut chunk = String::new();
            let (decode_result, _, had_errors) =
                decoder.decode_to_string(&bytes, &mut chunk, false);
            ensure!(
                decode_result == encoding_rs::CoderResult::InputEmpty,
                "UTF-8 decoder could not consume the generated token bytes"
            );
            ensure!(!had_errors, "model emitted invalid UTF-8 token bytes");
            if !chunk.is_empty() {
                on_chunk(&chunk)?;
            }

            batch.clear();
            batch
                .add(token, position, &[0], true)
                .context("failed to add generated token to llama.cpp batch")?;
            context
                .decode(&mut batch)
                .context("llama.cpp failed while decoding a generated token")?;
            generated_tokens += 1;

            // Sampling every eight tokens keeps sysinfo overhead low while
            // catching sustained RSS growth during a completion.
            if step % 8 == 7 || step + 1 == effective_max_tokens {
                let rss = current_process_rss_bytes()?;
                peak_rss = peak_rss.max(rss);
                if rss > self.options.memory_budget_bytes {
                    warn!(
                        rss_bytes = rss,
                        budget_bytes = self.options.memory_budget_bytes,
                        "process RSS crossed the configured cooperative memory budget"
                    );
                    bail!(
                        "process RSS ({:.2} GiB) exceeded the configured budget ({:.2} GiB); generation stopped",
                        bytes_to_gib(rss),
                        bytes_to_gib(self.options.memory_budget_bytes)
                    );
                }
            }
        }

        let mut tail = String::new();
        let (decode_result, _, had_errors) = decoder.decode_to_string(&[], &mut tail, true);
        ensure!(
            decode_result == encoding_rs::CoderResult::InputEmpty,
            "UTF-8 decoder could not flush the final token bytes"
        );
        ensure!(
            !had_errors,
            "model ended with an incomplete or invalid UTF-8 sequence"
        );
        if !tail.is_empty() {
            on_chunk(&tail)?;
        }

        let generation_elapsed = generation_started.elapsed();
        let elapsed = request_started.elapsed();
        let prompt_tokens_per_second = if prefill_elapsed.as_secs_f64() > 0.0 {
            tokens.len() as f64 / prefill_elapsed.as_secs_f64()
        } else {
            0.0
        };
        let tokens_per_second = if generation_elapsed.as_secs_f64() > 0.0 {
            generated_tokens as f64 / generation_elapsed.as_secs_f64()
        } else {
            0.0
        };

        Ok(GenerationStats {
            prompt_tokens: tokens.len(),
            generated_tokens,
            elapsed,
            prefill_elapsed,
            generation_elapsed,
            prompt_tokens_per_second,
            tokens_per_second,
            peak_process_rss_bytes: peak_rss,
        })
    }
}

fn bytes_to_gib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0 * 1024.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_fallback_keeps_system_and_user_messages_separate() {
        let prompt = fallback_chat_prompt("System policy", "User source");
        assert_eq!(prompt, "System policy\n\nUser source");
    }

    #[test]
    fn runtime_options_default_to_auto_context_and_auto_memory() {
        let defaults = RuntimeOptions::default();
        assert_eq!(defaults.context_tokens, 0);
        assert_eq!(defaults.memory_budget_bytes, 0);
        assert_eq!(defaults.gpu_layers, 0);
        assert!(!defaults.gpu_layers_auto);
        assert_eq!(defaults.batch_size, 0);
        assert!(
            defaults
                .validate()
                .expect("default options should validate")
                > 0
        );
    }

    #[test]
    fn runtime_options_rejects_unsafe_batch_sizes() {
        let invalid = RuntimeOptions {
            batch_size: 16,
            ..RuntimeOptions::default()
        };
        assert!(invalid.validate().is_err());
        let maximum = RuntimeOptions {
            batch_size: 8_192,
            ..RuntimeOptions::default()
        };
        assert!(maximum.validate().is_ok());
    }

    #[test]
    fn runtime_options_reject_conflicting_gpu_modes() {
        let invalid = RuntimeOptions {
            gpu_layers: 16,
            gpu_layers_auto: true,
            ..RuntimeOptions::default()
        };
        assert!(invalid.validate().is_err());
    }

    #[cfg(not(any(
        feature = "cuda",
        feature = "vulkan",
        feature = "webgpu",
        feature = "metal"
    )))]
    #[test]
    fn runtime_options_reject_gpu_without_a_gpu_build() {
        let invalid = RuntimeOptions {
            gpu_layers: 1,
            ..RuntimeOptions::default()
        };
        assert!(invalid.validate().is_err());
        let auto = RuntimeOptions {
            gpu_layers_auto: true,
            ..RuntimeOptions::default()
        };
        assert!(auto.validate().is_err());
    }

    #[test]
    fn runtime_options_reject_contexts_below_the_minimum() {
        let invalid = RuntimeOptions {
            context_tokens: 32,
            ..RuntimeOptions::default()
        };
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn generation_options_reject_nan_temperature_and_invalid_top_p() {
        let nan_temperature = GenerationOptions {
            temperature: f32::NAN,
            ..GenerationOptions::default()
        };
        assert!(nan_temperature.validate().is_err());

        let invalid_top_p = GenerationOptions {
            top_p: 0.0,
            ..GenerationOptions::default()
        };
        assert!(invalid_top_p.validate().is_err());
    }

    #[test]
    fn zero_max_tokens_is_valid_for_fill_context_generation() {
        let options = GenerationOptions::default();
        assert_eq!(options.max_tokens, 0);
        assert!(options.validate().is_ok());
    }

    #[test]
    fn gib_display_uses_binary_units() {
        assert!((bytes_to_gib(1024 * 1024 * 1024) - 1.0).abs() < f64::EPSILON);
    }
}
