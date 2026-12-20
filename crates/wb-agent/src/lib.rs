//! The one agent loop used by WB Code.
//!
//! This crate does not own or load a model. It receives access to the single
//! shared `wb-llm::LocalModel` runtime and expresses different work modes as
//! prompt instructions and workflow state. Tool calls are actions, not agents
//! with separate model instances.
//!
//! Planned for Phase 3 and later. Any future inference must go through the
//! same loaded model; do not add a model loader, model provider, or model pool.

#![forbid(unsafe_code)]
