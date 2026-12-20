#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

runtime_manifest="crates/wb-llm/Cargo.toml"
runtime_source="crates/wb-llm"
model_dependency_pattern='^[[:space:]]*(llama-cpp(-sys)?(-[0-9]+)?|llama_cpp|candle(-core|-transformers)?|ort|onnxruntime|tract-onnx|tch|burn|mistralrs)[[:space:]]*='
native_loader_pattern='LlamaBackend::init|LlamaModel::load_from_file|Candle::.*load|OrtBuilder|CModule::load|tract_onnx'

if [[ ! -f "$runtime_manifest" ]]; then
  echo "error: the single model runtime manifest is missing: $runtime_manifest" >&2
  exit 1
fi

if ! grep -Eiq '^[[:space:]]*llama-cpp-4\.workspace[[:space:]]*=[[:space:]]*true' "$runtime_manifest"; then
  echo "error: wb-llm must own the llama-cpp-4 backend dependency" >&2
  exit 1
fi

violations=0
while IFS= read -r -d '' manifest; do
  if [[ "$manifest" == "$runtime_manifest" ]]; then
    continue
  fi
  if grep -Ein "$model_dependency_pattern" "$manifest"; then
    echo "error: model runtime dependencies are only allowed in $runtime_manifest (found in $manifest)" >&2
    violations=1
  fi
done < <(find crates -mindepth 2 -maxdepth 2 -type f -name Cargo.toml -print0)

while IFS= read -r -d '' source; do
  if grep -En "$native_loader_pattern" "$source"; then
    echo "error: native model loading must stay inside $runtime_source (found in $source)" >&2
    violations=1
  fi
done < <(find crates -path "$runtime_source" -prune -o -type f -name '*.rs' -print0)

if [[ "$violations" -ne 0 ]]; then
  echo "single-model architecture check failed" >&2
  exit 1
fi

echo "single-model architecture check passed: one backend owner, no secondary model loaders"
