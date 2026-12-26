//! Single-binary integration test entry point for `cursor-server`.

mod support;

mod checkpoint_recovery;
mod commit_message;
mod compaction;
mod connect_wire;
mod conversation_delivery;
mod cursor_trace_queue;
mod cursor_transport_lifecycle;
mod diagnostics_api;
mod error_lifecycle;
mod goal;
mod interrupt;
mod knowledge_rules;
mod local_rules_context;
mod model_defaults;
mod prefix_stability;
mod rules_skills_context;
mod subagent_variant;
mod tool_round;
