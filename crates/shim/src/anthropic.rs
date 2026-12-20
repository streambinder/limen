//! The Anthropic Messages surface: translation to and from
//! the internal completion shape.
//!
//! The endpoint is a translation layer, not a second
//! pipeline. [`translate_request`] turns an Anthropic body
//! into the OpenAI-shaped body the shared turn pipeline
//! runs: `system` becomes the leading system message, text
//! blocks become message content, `tool_use` history
//! becomes assistant tool calls, `tool_result` history
//! becomes tool messages, a base64 image block becomes an
//! `image_url` data URL part, and tools become function
//! tool definitions. The builders here shape the message
//! object, the error body, and the SSE event frames.
//!
//! What has no backend counterpart stays honest: usage
//! answers zeros, `max_tokens` is validated and not
//! enforced, sampling fields are accepted and ignored, and
//! only `end_turn` and `tool_use` stop reasons exist.

use serde_json::{Map, Value, json};

use crate::json::python_dumps;
use crate::tools::ToolCall;

/// One named validation failure: the message the client
/// reads. Every failure is a 400 `invalid_request_error`.
pub type Invalid = String;

fn invalid(message: &str) -> Invalid {
    message.to_string()
}

/// The text of a system value: a string, or text blocks
/// joined with blank lines. Anything else is invalid.
fn system_text(system: &Value) -> Result<String, Invalid> {
    match system {
        Value::Null => Ok(String::new()),
        Value::String(text) => Ok(text.clone()),
        Value::Array(blocks) => {
            let mut texts = Vec::new();
            for block in blocks {
                let Some(map) = block.as_object() else {
                    return Err(invalid("system blocks must be objects"));
                };
                if map.get("type").and_then(Value::as_str) != Some("text") {
                    return Err(invalid("system blocks must be text blocks"));
                }
                match map.get("text").and_then(Value::as_str) {
                    Some(text) if !text.is_empty() => texts.push(text.to_string()),
                    _ => return Err(invalid("system text blocks must carry text")),
                }
            }
            Ok(texts.join("\n\n"))
        }
        _ => Err(invalid("system must be a string or text blocks")),
    }
}

/// One image block as an internal `image_url` part. Only
/// base64 sources map: the image path takes bytes, never a
/// remote URL.
fn image_part(map: &Map<String, Value>) -> Result<Value, Invalid> {
    let Some(source) = map.get("source").and_then(Value::as_object) else {
        return Err(invalid("image blocks must carry a source"));
    };
    match source.get("type").and_then(Value::as_str) {
        Some("base64") => {
            let media_type = source
                .get("media_type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let data = source
                .get("data")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if media_type.is_empty() || data.is_empty() {
                return Err(invalid(
                    "base64 image sources must carry media_type and data",
                ));
            }
            Ok(json!({
                "type": "image_url",
                "image_url": {"url": format!("data:{media_type};base64,{data}")},
            }))
        }
        Some("url") => Err(invalid(
            "image URLs are not supported: send base64 image data",
        )),
        _ => Err(invalid("image source type must be base64")),
    }
}

/// The text of a tool result content: a string, or text
/// blocks joined with newlines.
fn tool_result_text(content: Option<&Value>) -> Result<String, Invalid> {
    match content {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(Value::Array(blocks)) => {
            let mut texts = Vec::new();
            for block in blocks {
                let Some(map) = block.as_object() else {
                    return Err(invalid("tool_result blocks must be objects"));
                };
                if map.get("type").and_then(Value::as_str) != Some("text") {
                    return Err(invalid("tool_result content must be text blocks"));
                }
                if let Some(text) = map.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    texts.push(text.to_string());
                }
            }
            Ok(texts.join("\n"))
        }
        _ => Err(invalid(
            "tool_result content must be a string or text blocks",
        )),
    }
}

/// Translate one Anthropic message into one or more
/// internal messages. A user message holding tool results
/// becomes one tool message per result, plus a user
/// message for any text and image beside them.
fn translate_message(message: &Value) -> Result<Vec<Value>, Invalid> {
    let Some(map) = message.as_object() else {
        return Err(invalid("messages must be objects"));
    };
    let role = map.get("role").and_then(Value::as_str).unwrap_or_default();
    if role != "user" && role != "assistant" {
        return Err(invalid("message role must be user or assistant"));
    }
    let content = map.get("content").unwrap_or(&Value::Null);
    if let Value::String(text) = content {
        return Ok(vec![json!({"role": role, "content": text})]);
    }
    let Value::Array(blocks) = content else {
        return Err(invalid("message content must be a string or blocks"));
    };
    let mut texts: Vec<String> = Vec::new();
    let mut parts: Vec<Value> = Vec::new();
    let mut calls: Vec<Value> = Vec::new();
    let mut results: Vec<Value> = Vec::new();
    for block in blocks {
        let Some(block) = block.as_object() else {
            return Err(invalid("content blocks must be objects"));
        };
        match block.get("type").and_then(Value::as_str) {
            Some("text") => match block.get("text").and_then(Value::as_str) {
                Some(text) if !text.is_empty() => {
                    texts.push(text.to_string());
                    parts.push(json!({"type": "text", "text": text}));
                }
                _ => return Err(invalid("text blocks must carry text")),
            },
            Some("image") if role == "user" => parts.push(image_part(block)?),
            Some("tool_use") if role == "assistant" => {
                let id = block.get("id").and_then(Value::as_str).unwrap_or_default();
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if id.is_empty() || name.is_empty() {
                    return Err(invalid("tool_use blocks must carry id and name"));
                }
                let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                calls.push(json!({
                    "id": id,
                    "type": "function",
                    "function": {"name": name, "arguments": python_dumps(&input)},
                }));
            }
            Some("tool_result") if role == "user" => {
                let id = block
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if id.is_empty() {
                    return Err(invalid("tool_result blocks must carry tool_use_id"));
                }
                let mut text = tool_result_text(block.get("content"))?;
                if block.get("is_error") == Some(&Value::Bool(true)) && !text.is_empty() {
                    text = format!("error: {text}");
                }
                results.push(json!({
                    "role": "tool",
                    "tool_call_id": id,
                    "content": text,
                }));
            }
            Some(other) => {
                return Err(invalid(&format!(
                    "content block type `{other}` is not supported"
                )));
            }
            None => return Err(invalid("content blocks must carry a type")),
        }
    }
    let mut out = results;
    let has_image = parts
        .iter()
        .any(|part| part.get("type").and_then(Value::as_str) == Some("image_url"));
    if has_image {
        out.push(json!({"role": role, "content": parts}));
    } else if !texts.is_empty() || calls.is_empty() && out.is_empty() {
        out.push(json!({"role": role, "content": texts.join("\n")}));
    }
    if !calls.is_empty() {
        // The tool calls ride on the assistant message the
        // prompt builder already renders; merge them into
        // the text message when one exists.
        match out.last_mut() {
            Some(Value::Object(last))
                if last.get("role").and_then(Value::as_str) == Some("assistant") =>
            {
                last.insert("tool_calls".to_string(), Value::Array(calls));
            }
            _ => out.push(json!({
                "role": "assistant",
                "content": Value::Null,
                "tool_calls": calls,
            })),
        }
    }
    Ok(out)
}

/// Translate the tools array into internal function tool
/// definitions. Entries without a name are invalid here,
/// where the OpenAI surface ignores them: an Anthropic
/// client names every tool it defines.
fn translate_tools(body: &Map<String, Value>) -> Result<Option<Value>, Invalid> {
    let Some(tools) = body.get("tools") else {
        return Ok(None);
    };
    if tools.is_null() {
        return Ok(None);
    }
    let Value::Array(items) = tools else {
        return Err(invalid("tools must be an array"));
    };
    let mut out = Vec::new();
    for item in items {
        let Some(map) = item.as_object() else {
            return Err(invalid("tools must be objects"));
        };
        let name = map.get("name").and_then(Value::as_str).unwrap_or_default();
        if name.is_empty() {
            return Err(invalid("tools must carry a name"));
        }
        out.push(json!({
            "type": "function",
            "function": {
                "name": name,
                "description": map.get("description").cloned().unwrap_or_else(|| json!("")),
                "parameters": map.get("input_schema").cloned().unwrap_or_else(|| json!({})),
            },
        }));
    }
    Ok(Some(Value::Array(out)))
}

/// Translate `tool_choice`: auto, any, tool, and none map
/// to the internal auto, required, named, and none.
fn translate_tool_choice(body: &Map<String, Value>) -> Result<Option<Value>, Invalid> {
    let Some(choice) = body.get("tool_choice") else {
        return Ok(None);
    };
    if choice.is_null() {
        return Ok(None);
    }
    let Some(map) = choice.as_object() else {
        return Err(invalid("tool_choice must be an object"));
    };
    match map.get("type").and_then(Value::as_str) {
        Some("auto") => Ok(Some(json!("auto"))),
        Some("any") => Ok(Some(json!("required"))),
        Some("none") => Ok(Some(json!("none"))),
        Some("tool") => {
            let name = map.get("name").and_then(Value::as_str).unwrap_or_default();
            if name.is_empty() {
                return Err(invalid("tool_choice tool must carry a name"));
            }
            Ok(Some(json!({
                "type": "function",
                "function": {"name": name},
            })))
        }
        _ => Err(invalid("tool_choice type must be auto, any, tool, or none")),
    }
}

/// Translate one Anthropic request body into the internal
/// body the shared pipeline runs. Model, stream, and the
/// session source fields pass through; `max_tokens` is
/// validated and dropped, sampling fields are dropped.
pub fn translate_request(body: &Map<String, Value>) -> Result<Map<String, Value>, Invalid> {
    match body.get("max_tokens") {
        Some(Value::Number(n)) if n.as_u64().is_some_and(|v| v > 0) => {}
        _ => return Err(invalid("max_tokens must be a positive integer")),
    }
    let Some(Value::Array(messages)) = body.get("messages") else {
        return Err(invalid("messages must be a non-empty array"));
    };
    if messages.is_empty() {
        return Err(invalid("messages must be a non-empty array"));
    }
    let mut internal: Vec<Value> = Vec::new();
    if let Some(system) = body.get("system") {
        let text = system_text(system)?;
        if !text.is_empty() {
            internal.push(json!({"role": "system", "content": text}));
        }
    }
    for message in messages {
        internal.extend(translate_message(message)?);
    }
    let mut out = Map::new();
    for key in ["model", "stream", "session_id", "user", "wait_reply"] {
        if let Some(value) = body.get(key) {
            out.insert(key.to_string(), value.clone());
        }
    }
    out.insert("messages".to_string(), Value::Array(internal));
    if let Some(tools) = translate_tools(body)? {
        out.insert("tools".to_string(), tools);
    }
    if let Some(choice) = translate_tool_choice(body)? {
        out.insert("tool_choice".to_string(), choice);
    }
    Ok(out)
}

/// The Anthropic error body: `{type: error, error: {...}}`
/// with a named error type.
pub fn error_body(error_type: &str, message: &str) -> Value {
    json!({
        "type": "error",
        "error": {"type": error_type, "message": message},
    })
}

/// One message object. Usage answers zeros: the backend
/// reports no token counts to report honestly.
pub fn message_object(id: &str, model: &str, content: Vec<Value>, stop_reason: &str) -> Value {
    json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": Value::Null,
        "usage": {"input_tokens": 0, "output_tokens": 0},
    })
}

/// A text answer as a message object.
pub fn text_message(id: &str, model: &str, text: &str) -> Value {
    message_object(
        id,
        model,
        vec![json!({"type": "text", "text": text})],
        "end_turn",
    )
}

/// A tool answer as a message object: one `tool_use`
/// block per call, input as the parsed arguments object.
pub fn tool_message(id: &str, model: &str, calls: &[ToolCall]) -> Value {
    let content = calls
        .iter()
        .map(|call| {
            json!({
                "type": "tool_use",
                "id": call.id,
                "name": call.name,
                "input": call.arguments,
            })
        })
        .collect();
    message_object(id, model, content, "tool_use")
}

/// One SSE event frame: `event: <name>` plus the JSON
/// payload, blank line terminated.
pub fn sse_event(name: &str, payload: &Value) -> String {
    format!("event: {name}\ndata: {}\n\n", python_dumps(payload))
}

/// The `message_start` payload: the message skeleton with
/// empty content and zero usage.
pub fn message_start(id: &str, model: &str) -> Value {
    json!({
        "type": "message_start",
        "message": message_object(id, model, Vec::new(), "end_turn"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn translates_system_and_text() {
        let out = translate_request(&body(json!({
            "model": "muse",
            "max_tokens": 100,
            "system": [{"type": "text", "text": "be terse"}],
            "messages": [{"role": "user", "content": "hi"}],
        })))
        .unwrap();
        assert_eq!(
            out["messages"],
            json!([
                {"role": "system", "content": "be terse"},
                {"role": "user", "content": "hi"},
            ])
        );
        assert!(out.get("max_tokens").is_none());
    }

    #[test]
    fn translates_tool_history() {
        let out = translate_request(&body(json!({
            "max_tokens": 100,
            "messages": [
                {"role": "user", "content": "multiply"},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "toolu_1", "name": "multiply",
                     "input": {"a": 17, "b": 23}},
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1",
                     "content": [{"type": "text", "text": "391"}]},
                ]},
            ],
        })))
        .unwrap();
        let messages = out["messages"].as_array().unwrap();
        assert_eq!(messages[1]["tool_calls"][0]["id"], "toolu_1");
        assert_eq!(
            messages[2],
            json!({"role": "tool", "tool_call_id": "toolu_1", "content": "391"})
        );
    }

    #[test]
    fn translates_image_and_tools() {
        let out = translate_request(&body(json!({
            "max_tokens": 100,
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "look"},
                {"type": "image", "source": {
                    "type": "base64", "media_type": "image/png", "data": "aGk="}},
            ]}],
            "tools": [{"name": "read", "description": "read a file",
                       "input_schema": {"type": "object"}}],
            "tool_choice": {"type": "any"},
        })))
        .unwrap();
        assert_eq!(
            out["messages"][0]["content"][1]["image_url"]["url"],
            "data:image/png;base64,aGk="
        );
        assert_eq!(out["tools"][0]["function"]["name"], "read");
        assert_eq!(out["tools"][0]["function"]["parameters"]["type"], "object");
        assert_eq!(out["tool_choice"], "required");
    }

    #[test]
    fn validation_names_each_failure() {
        let cases = [
            (
                json!({"messages": [{"role": "user", "content": "hi"}]}),
                "max_tokens",
            ),
            (json!({"max_tokens": 0, "messages": []}), "max_tokens"),
            (json!({"max_tokens": 1, "messages": []}), "messages"),
            (
                json!({"max_tokens": 1, "messages": [{"role": "system", "content": "x"}]}),
                "role",
            ),
            (
                json!({"max_tokens": 1, "messages": [{"role": "user", "content": [
                    {"type": "document", "source": {}}]}]}),
                "document",
            ),
            (
                json!({"max_tokens": 1, "messages": [{"role": "user", "content": [
                    {"type": "image", "source": {"type": "url", "url": "https://x/y.png"}}]}]}),
                "base64",
            ),
            (
                json!({"max_tokens": 1, "messages": [{"role": "user", "content": "hi"}],
                       "tool_choice": {"type": "tool"}}),
                "name",
            ),
        ];
        for (value, needle) in cases {
            let err = translate_request(&body(value)).unwrap_err();
            assert!(err.contains(needle), "{err} lacks {needle}");
        }
    }

    #[test]
    fn message_objects_and_frames() {
        let text = text_message("msg_1", "muse", "hello");
        assert_eq!(text["type"], "message");
        assert_eq!(text["stop_reason"], "end_turn");
        assert_eq!(text["usage"]["input_tokens"], 0);
        let calls = vec![ToolCall {
            id: "toolu_1".to_string(),
            name: "read".to_string(),
            arguments: json!({"path": "x"}),
        }];
        let tool = tool_message("msg_2", "muse", &calls);
        assert_eq!(tool["stop_reason"], "tool_use");
        assert_eq!(tool["content"][0]["input"]["path"], "x");
        let frame = sse_event("ping", &json!({"type": "ping"}));
        assert_eq!(frame, "event: ping\ndata: {\"type\": \"ping\"}\n\n");
        let err = error_body("invalid_request_error", "bad");
        assert_eq!(err["error"]["type"], "invalid_request_error");
    }
}
