use modesty_rsi::TirHopRecord;
use serde_json::Value;

use crate::store::ChatMessage;

fn base(role: &str, content: String) -> ChatMessage {
    ChatMessage {
        role: role.to_string(),
        content,
        reasoning_content: None,
        tool_call_id: None,
        name: None,
        tool_calls: None,
        images: None,
        tir_hops: None,
    }
}
pub(super) fn user_message(content: String) -> ChatMessage {
    base("user", content)
}
pub(super) fn system_message(content: String) -> ChatMessage {
    base("system", content)
}
pub(super) fn assistant_message(
    content: String,
    reasoning: String,
    tool_calls: Option<Value>,
    tir_hops: Vec<TirHopRecord>,
) -> ChatMessage {
    let mut m = base("assistant", content);
    m.reasoning_content = (!reasoning.is_empty()).then_some(reasoning);
    m.tool_calls = tool_calls;
    m.tir_hops = (!tir_hops.is_empty()).then_some(tir_hops);
    m
}
pub(super) fn tool_message(
    tool_call_id: String,
    name: String,
    content: String,
    images: Option<Vec<String>>,
) -> ChatMessage {
    let mut m = base("tool", content);
    m.tool_call_id = Some(tool_call_id);
    m.name = Some(name);
    m.images = images;
    m
}
