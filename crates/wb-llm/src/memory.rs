//! Cooperative memory estimates and process RSS sampling.

use anyhow::{Context, Result, bail, ensure};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, get_current_pid};

const MIB: u64 = 1024 * 1024;

/// Minimum reserve for native runtime, graph scratch buffers and allocator overhead.
pub const MIN_RUNTIME_RESERVE_BYTES: u64 = 384 * MIB;

/// Model dimensions needed for a standard-attention KV-cache estimate.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ModelShape {
    pub layers: i32,
    pub embedding_dimensions: i32,
    pub attention_heads: i32,
    pub kv_heads: i32,
}

/// Approximate process memory projection for one model and context.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MemoryEstimate {
    pub weight_bytes: u64,
    pub kv_cache_bytes: u64,
    pub runtime_reserve_bytes: u64,
    pub projected_process_bytes: u64,
    pub observed_process_rss_bytes: u64,
}

/// Estimate model weights plus an F16 K/V cache.
///
/// The cache formula assumes two tensors (K and V), two bytes per element,
/// standard attention heads and one sequence. Runtime reserve adds 20% of the
/// cache or at least 384 MiB. This is a preflight estimate, not an allocation
/// guarantee; architectures with non-standard or recurrent state may differ.
pub(crate) fn estimate_memory(
    baseline_rss_bytes: u64,
    weight_bytes: u64,
    shape: ModelShape,
    context_tokens: u32,
) -> Result<MemoryEstimate> {
    ensure!(weight_bytes > 0, "model size is zero");
    ensure!(context_tokens > 0, "context size must be greater than zero");
    ensure!(
        shape.layers > 0
            && shape.embedding_dimensions > 0
            && shape.attention_heads > 0
            && shape.kv_heads > 0,
        "model does not expose the dimensions required for KV-cache estimation"
    );
    ensure!(
        shape.embedding_dimensions % shape.attention_heads == 0,
        "model embedding size is not divisible by its attention head count"
    );
    ensure!(
        shape.kv_heads <= shape.attention_heads,
        "model reports more KV heads than attention heads"
    );

    let head_dimension = (shape.embedding_dimensions / shape.attention_heads) as u64;
    let kv_width = (shape.kv_heads as u64)
        .checked_mul(head_dimension)
        .context("KV head width overflow")?;
    let kv_cache_bytes = (shape.layers as u64)
        .checked_mul(kv_width)
        .and_then(|value| value.checked_mul(context_tokens as u64))
        .and_then(|value| value.checked_mul(2))
        .and_then(|value| value.checked_mul(2))
        .context("KV-cache estimate overflow")?;

    let runtime_reserve_bytes = MIN_RUNTIME_RESERVE_BYTES.max(kv_cache_bytes / 5);
    let projected_process_bytes = baseline_rss_bytes
        .checked_add(weight_bytes)
        .and_then(|value| value.checked_add(kv_cache_bytes))
        .and_then(|value| value.checked_add(runtime_reserve_bytes))
        .context("projected process memory overflow")?;

    Ok(MemoryEstimate {
        weight_bytes,
        kv_cache_bytes,
        runtime_reserve_bytes,
        projected_process_bytes,
        observed_process_rss_bytes: 0,
    })
}

/// Choose the largest context that fits both the cooperative process budget and
/// RAM still available after loading model weights. The estimate is monotonic
/// in context length for the standard-attention KV-cache formula used here.
pub(crate) fn select_context_tokens(
    baseline_rss_bytes: u64,
    rss_after_load_bytes: u64,
    weight_bytes: u64,
    shape: ModelShape,
    trained_context_tokens: u32,
    memory_budget_bytes: u64,
    available_after_load_bytes: u64,
) -> Result<u32> {
    ensure!(
        trained_context_tokens >= 128,
        "model training context must be at least 128 tokens"
    );

    let fits = |context_tokens: u32| -> Result<bool> {
        let estimate = estimate_memory(baseline_rss_bytes, weight_bytes, shape, context_tokens)?;
        let projected_after_load = rss_after_load_bytes
            .saturating_add(estimate.kv_cache_bytes)
            .saturating_add(estimate.runtime_reserve_bytes);
        let projected = estimate.projected_process_bytes.max(projected_after_load);
        let kv_and_reserve = estimate
            .kv_cache_bytes
            .saturating_add(estimate.runtime_reserve_bytes);
        Ok(projected <= memory_budget_bytes && kv_and_reserve <= available_after_load_bytes)
    };

    let mut low = 128u32;
    let mut high = trained_context_tokens;
    let mut best = None;
    while low <= high {
        let middle = low + (high - low) / 2;
        if fits(middle)? {
            best = Some(middle);
            low = middle.saturating_add(1);
        } else {
            high = middle - 1;
        }
    }

    best.ok_or_else(|| {
        anyhow::anyhow!(
            "even the minimum 128-token context does not fit the configured memory budget and currently available RAM"
        )
    })
}

/// Read the current process resident set size, in bytes.
pub(crate) fn current_process_rss_bytes() -> Result<u64> {
    let pid =
        get_current_pid().map_err(|error| anyhow::anyhow!("cannot get current PID: {error}"))?;
    let mut system = System::new().map_err(|error| {
        anyhow::anyhow!("cannot initialize sysinfo for process memory sampling: {error}")
    })?;
    let pids = [pid];
    let updated = system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        false,
        ProcessRefreshKind::nothing().with_memory(),
    );
    if updated == 0 {
        bail!("sysinfo could not refresh the current process RSS");
    }

    system
        .process(pid)
        .map(|process| process.memory())
        .context("sysinfo did not return the current process after refreshing it")
}

/// Return currently available system RAM, respecting detected Linux cgroup limits.
pub(crate) fn available_system_memory_bytes() -> Result<u64> {
    let mut system = System::new().map_err(|error| {
        anyhow::anyhow!("cannot initialize sysinfo for system memory sampling: {error}")
    })?;
    system.refresh_memory();

    let host_available = system.available_memory();
    let available = match system.cgroup_limits() {
        Some(limits) => min_non_zero(host_available, limits.free_memory),
        None => host_available,
    };

    ensure!(available > 0, "system reports no currently available RAM");
    Ok(available)
}

fn min_non_zero(left: u64, right: u64) -> u64 {
    match (left, right) {
        (0, value) | (value, 0) => value,
        (left_value, right_value) => left_value.min(right_value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape() -> ModelShape {
        ModelShape {
            layers: 32,
            embedding_dimensions: 4096,
            attention_heads: 32,
            kv_heads: 8,
        }
    }

    #[test]
    fn computes_gqa_f16_kv_cache_size() {
        let estimate = estimate_memory(64 * MIB, 2 * 1024 * MIB, shape(), 2048)
            .expect("valid model dimensions should estimate");
        // 32 layers * 8 KV heads * 128 dims * 2048 tokens * 2(K/V) * 2 bytes.
        assert_eq!(estimate.kv_cache_bytes, 256 * MIB);
        assert_eq!(estimate.runtime_reserve_bytes, MIN_RUNTIME_RESERVE_BYTES);
        assert_eq!(
            estimate.projected_process_bytes,
            64 * MIB + 2 * 1024 * MIB + 256 * MIB + MIN_RUNTIME_RESERVE_BYTES
        );
    }

    #[test]
    fn rejects_invalid_model_dimensions() {
        let mut invalid = shape();
        invalid.attention_heads = 0;
        assert!(estimate_memory(0, 1024 * MIB, invalid, 2048).is_err());

        invalid = shape();
        invalid.embedding_dimensions = 4095;
        assert!(estimate_memory(0, 1024 * MIB, invalid, 2048).is_err());
    }

    #[test]
    fn runtime_reserve_scales_with_long_context() {
        let estimate = estimate_memory(0, 1024 * MIB, shape(), 32_768)
            .expect("valid long context should estimate");
        assert_eq!(estimate.runtime_reserve_bytes, estimate.kv_cache_bytes / 5);
    }

    #[test]
    fn auto_context_selects_largest_context_that_fits_ram() {
        let shape = ModelShape {
            layers: 1,
            embedding_dimensions: 64,
            attention_heads: 4,
            kv_heads: 2,
        };
        let baseline = 2 * MIB;
        let rss_after_load = 4 * MIB;
        let weights = 16 * MIB;
        let available = MIN_RUNTIME_RESERVE_BYTES + 128 * 512;
        let selected = select_context_tokens(
            baseline,
            rss_after_load,
            weights,
            shape,
            4096,
            2 * 1024 * MIB,
            available,
        )
        .expect("the 512-token context should fit");
        assert_eq!(selected, 512);
    }

    #[test]
    fn auto_context_fails_when_even_minimum_does_not_fit() {
        let shape = ModelShape {
            layers: 1,
            embedding_dimensions: 64,
            attention_heads: 4,
            kv_heads: 2,
        };
        let result = select_context_tokens(
            MIB,
            2 * MIB,
            16 * MIB,
            shape,
            4096,
            64 * MIB,
            MIN_RUNTIME_RESERVE_BYTES - 1,
        );
        assert!(result.is_err());
    }

    #[test]
    fn auto_context_is_capped_by_the_training_context() {
        let shape = ModelShape {
            layers: 1,
            embedding_dimensions: 64,
            attention_heads: 4,
            kv_heads: 2,
        };
        let selected = select_context_tokens(
            MIB,
            2 * MIB,
            16 * MIB,
            shape,
            512,
            2 * 1024 * MIB,
            2 * 1024 * MIB,
        )
        .expect("training limit should fit");
        assert_eq!(selected, 512);
    }

    #[test]
    fn available_memory_is_positive_on_ci_hosts() {
        assert!(available_system_memory_bytes().expect("sysinfo should read RAM") > 0);
    }
}
