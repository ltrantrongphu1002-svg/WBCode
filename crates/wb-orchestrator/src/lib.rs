//! Single-model workflow sequencing for WB Code.
//!
//! The orchestrator coordinates one shared model, tool execution, project
//! context, and verification steps. It must not create a swarm of model-backed
//! agents, route tasks to specialist models, or load model copies. Work modes
//! are prompt instructions and state transitions over the same model.
//!
//! Planned for Phase 3 and later.

#![forbid(unsafe_code)]
