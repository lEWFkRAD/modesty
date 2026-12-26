//! Shared helpers for tool-dispatch handlers: argument extraction, outcome
//! construction, and JSON result formatting.

use anyhow::Result;
use serde::Serialize;
use serde_json::{json, Value};
use uuid::Uuid;

use modesty_effects::EffectOutcome;

fn new_audit_id() -> String {
    Uuid::new_v4().to_string()
}

/// Successful outcome with `status = "ok"`.
pub(super) fn ok_out(output: impl Into<String>) -> EffectOutcome {
    EffectOutcome {
        ok: true,
        status: "ok".to_string(),
        output: output.into(),
        audit_id: new_audit_id(),
    }
}

/// Error outcome with `status = "error"`.
pub(super) fn err_out(output: impl Into<String>) -> EffectOutcome {
    EffectOutcome {
        ok: false,
        status: "error".to_string(),
        output: output.into(),
        audit_id: new_audit_id(),
    }
}

/// Outcome with an explicit `ok`/`status` pair.
pub(super) fn status_out(ok: bool, status: &str, output: impl Into<String>) -> EffectOutcome {
    EffectOutcome {
        ok,
        status: status.to_string(),
        output: output.into(),
        audit_id: new_audit_id(),
    }
}

/// Serialize a JSON value as pretty text for a tool result body.
pub(super) fn pretty_json(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
}

/// `ok_out` carrying a pretty-printed JSON body.
pub(super) fn json_ok(v: &Value) -> EffectOutcome {
    ok_out(pretty_json(v))
}

/// Serialize any value to a JSON value, falling back to `null` on failure.
pub(super) fn to_value_null<T: Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

/// Serialize any value to a JSON value, falling back to `{}` on failure.
pub(super) fn to_value_object<T: Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or_else(|_| json!({}))
}

/// Convert a store lookup result into a pretty JSON tool outcome, naming the
/// operation in the error text (`"<label> failed: ..."`).
pub(super) fn json_result_or_err<T: Serialize>(result: Result<T>, label: &str) -> EffectOutcome {
    match result {
        Ok(v) => json_ok(&to_value_null(&v)),
        Err(e) => err_out(format!("{label} failed: {e:#}")),
    }
}

/// Convert a `Result` into a tool outcome: `ok` renders the success text, and
/// errors use the error's `Display` text.
pub(super) fn map_result<T>(result: Result<T>, ok: impl FnOnce(&T) -> String) -> EffectOutcome {
    match result {
        Ok(v) => ok_out(ok(&v)),
        Err(e) => err_out(e.to_string()),
    }
}

/// Like [`map_result`], prefixing errors with `"<label> failed: ..."`.
pub(super) fn map_result_prefixed<T>(
    result: Result<T>,
    label: &str,
    ok: impl FnOnce(&T) -> String,
) -> EffectOutcome {
    match result {
        Ok(v) => ok_out(ok(&v)),
        Err(e) => err_out(format!("{label} failed: {e}")),
    }
}

/// Extract a string argument (empty string when absent or not a string).
pub(super) fn arg_str<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Extract a trimmed string argument (empty string when absent).
pub(super) fn arg_trimmed<'a>(args: &'a Value, key: &str) -> &'a str {
    arg_str(args, key).trim()
}

/// Extract a non-empty trimmed string argument.
pub(super) fn arg_clean<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    let value = arg_trimmed(args, key);
    (!value.is_empty()).then_some(value)
}

/// Extract a non-empty trimmed string argument as an owned `String`.
pub(super) fn arg_clean_string(args: &Value, key: &str) -> Option<String> {
    arg_clean(args, key).map(str::to_string)
}

/// Extract a string argument, falling back to `default` when absent or not a
/// string.
pub(super) fn arg_str_or<'a>(args: &'a Value, key: &str, default: &'a str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or(default)
}

/// Extract an optional string argument (not trimmed).
pub(super) fn arg_opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

/// Extract an optional string argument as an owned `String`.
pub(super) fn arg_opt_string(args: &Value, key: &str) -> Option<String> {
    arg_opt_str(args, key).map(str::to_string)
}

/// First present value among `keys` (key order is precedence).
fn arg_first_value<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|key| args.get(*key))
}

/// First present string among `keys`, trimmed (empty string when none).
pub(super) fn arg_first_trimmed<'a>(args: &'a Value, keys: &[&str]) -> &'a str {
    arg_first_value(args, keys)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
}

/// First present non-empty trimmed string among `keys`.
pub(super) fn arg_first_clean<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    let value = arg_first_trimmed(args, keys);
    (!value.is_empty()).then_some(value)
}

/// Extract a boolean argument with a default.
pub(super) fn arg_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

/// Extract an optional boolean argument.
pub(super) fn arg_bool_opt(args: &Value, key: &str) -> Option<bool> {
    args.get(key).and_then(Value::as_bool)
}

/// Extract an unsigned integer argument.
pub(super) fn arg_u64(args: &Value, key: &str) -> Option<u64> {
    args.get(key).and_then(Value::as_u64)
}

/// Extract an unsigned integer argument with a default.
pub(super) fn arg_u64_or(args: &Value, key: &str, default: u64) -> u64 {
    arg_u64(args, key).unwrap_or(default)
}

/// First present unsigned integer among `keys`, or `default`.
pub(super) fn arg_first_u64(args: &Value, keys: &[&str], default: u64) -> u64 {
    arg_first_value(args, keys)
        .and_then(Value::as_u64)
        .unwrap_or(default)
}

/// Extract a signed integer argument.
pub(super) fn arg_i64(args: &Value, key: &str) -> Option<i64> {
    args.get(key).and_then(Value::as_i64)
}

/// Extract the normalized (trimmed, lowercase) `action` argument.
pub(super) fn arg_action(args: &Value) -> String {
    arg_action_or(args, "")
}

/// Like [`arg_action`], with a fallback when `action` is absent or not a string.
pub(super) fn arg_action_or(args: &Value, default: &str) -> String {
    args.get("action")
        .and_then(Value::as_str)
        .unwrap_or(default)
        .trim()
        .to_ascii_lowercase()
}

/// Extract a lowercase string argument (empty when absent).
pub(super) fn arg_lower(args: &Value, key: &str) -> String {
    arg_str(args, key).to_ascii_lowercase()
}

/// Extract a trimmed lowercase string argument with a fallback when absent.
pub(super) fn arg_lower_or(args: &Value, key: &str, default: &str) -> String {
    match args.get(key).and_then(Value::as_str) {
        Some(value) => value.trim().to_ascii_lowercase(),
        None => default.to_string(),
    }
}

/// Extract an array-of-strings argument as-is (no trimming).
pub(super) fn arg_str_vec(args: &Value, key: &str) -> Option<Vec<String>> {
    args.get(key).and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect()
    })
}

/// Extract an array of trimmed, non-empty strings; returns `None` when absent
/// or when no non-empty strings remain.
pub(super) fn arg_clean_vec(args: &Value, key: &str) -> Option<Vec<String>> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(str::trim))
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect::<Vec<String>>()
        })
        .filter(|v| !v.is_empty())
}
