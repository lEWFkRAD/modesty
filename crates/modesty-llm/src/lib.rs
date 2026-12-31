//! Modesty LLM wire client, provider adaptation, SSE/TIR event parsing, and transport traits.

pub mod builtin_tools;
pub mod client;
mod client_stream;
pub mod error;
pub mod events;
pub mod probe;
pub(crate) mod request;
mod running_model;
pub mod sse;
pub mod stream_helpers;
pub mod tool_adapt;
pub mod transport;
pub mod types;

pub use builtin_tools::{BuiltinBaseMutability, BuiltinTool, BuiltinToolMeta, ALL_BUILTIN_TOOLS};
pub use client::BasaltClient;
pub use error::{
    is_context_overflow_error, is_context_overflow_text, is_retryable_transient_error, LlmError,
};
pub use events::{
    AskUserResponse, BasaltStatus, GoalLogEntry, GoalState, PlanState, PlanStep, StreamEvent,
    TirEventParser, TodoItem,
};
pub use running_model::{RunningModel, USUAL_MODEL_SERVERS};
pub use stream_helpers::{
    clean_generated_session_title, decode_partial_json_string, detect_stream_repetition_loop,
    extract_live_html_draft,
};
pub use tool_adapt::{ModelFamily, ModelProfile, ProviderKind};
pub use transport::{BoxFuture, LlmTransport};
pub use types::{
    BasaltRequestOptions, ChatMessage, LlmClientConfig, ModelInfo, RouterApiKeys, ThinkingLevel,
    ToolCall, TurnCompletion,
};
