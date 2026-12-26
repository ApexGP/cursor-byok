//! Shared integration test harness, stream drivers, provider doubles, and builders.

pub mod builders;
pub mod fake_provider;
pub mod harness;
pub mod stream;
pub mod wait;

pub use builders::{
    model_parameter, read_success, text_response, text_response_with_call_id,
    text_response_with_usage, tool_call_response, usage_event, ModelFixtureBuilder,
    RunRequestBuilder,
};
pub use fake_provider::FakeProvider;
pub use harness::{prompt_assets, prompt_compiler, temp_store, user, TestHarness};
pub use stream::{
    decode_single, kv_ack, kv_error, kv_get_blob, spawn_background_acker, CollectedRun,
    CursorStreamDriver, ServerFrame,
};
pub use wait::{wait_for, wait_until};
