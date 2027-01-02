//! Opt-in real-GGUF smoke test. No model is downloaded by this test.
use std::{env, fs};

use wb_llm::{GenerationOptions, LocalModel, RuntimeOptions};

#[test]
fn real_model_load_and_chat_are_available_when_configured() {
    let Some(model_path) = env::var_os("WB_TEST_MODEL") else {
        eprintln!(
            "SKIPPED: set WB_TEST_MODEL to an existing local GGUF to run this integration test"
        );
        return;
    };

    let chat_template = match env::var_os("WB_TEST_CHAT_TEMPLATE") {
        Some(path) => {
            let contents = fs::read_to_string(path)
                .expect("WB_TEST_CHAT_TEMPLATE must point to a UTF-8 Jinja template");
            assert!(
                contents.len() <= 256 * 1024,
                "WB_TEST_CHAT_TEMPLATE exceeds 256 KiB"
            );
            Some(contents)
        }
        None => None,
    };
    let mut model = LocalModel::load(
        model_path,
        RuntimeOptions {
            context_tokens: 512,
            threads: 0,
            threads_batch: 0,
            memory_budget_bytes: 0,
            chat_template,
        },
    )
    .expect("WB_TEST_MODEL must be a usable GGUF with chat-template metadata or an override");

    let mut output = String::new();
    let stats = model
        .generate_chat(
            "You are an integration test. Answer concisely.",
            "Reply with the word OK.",
            GenerationOptions {
                max_tokens: 8,
                temperature: 0.0,
                ..GenerationOptions::default()
            },
            |chunk| {
                output.push_str(chunk);
                Ok(())
            },
        )
        .expect("real GGUF chat completion should succeed");

    assert!(stats.prompt_tokens > 0);
    assert!(stats.generated_tokens > 0);
    assert!(!output.trim().is_empty());
}
