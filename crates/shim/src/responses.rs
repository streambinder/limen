//! Responses API routing and translation.
//!
//! A shim-issued conversation id references one live
//! backend session. The client reuses that id, or a
//! response id from an earlier turn, instead of paying
//! session creation on every request. The store holds
//! routing data only: ids, the bound model, a token
//! hash, metadata, timestamps, and initial items held
//! until the first bound response. It holds no
//! transcript; the backend session holds the content.

use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use crate::config::CloseStrategy;
use crate::image::{ImageInput, extract_image};
use crate::json::{py_str, python_dumps};
use crate::tools::{ToolCall, ToolChoice, ToolDef};

/// The most input items one response request may carry.
pub const MAX_INPUT_ITEMS: usize = 100;

/// The most initial items one conversation may carry.
pub const MAX_INITIAL_ITEMS: usize = 20;

/// The most metadata pairs one object may carry.
pub const MAX_METADATA_PAIRS: usize = 16;

/// One named Responses error. The HTTP layer renders it
/// in the OpenAI error shape with its status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseError {
    pub status: u16,
    pub message: String,
    pub param: Option<String>,
    pub code: String,
}

impl ResponseError {
    pub fn new(status: u16, message: impl Into<String>, param: &str, code: &str) -> Self {
        ResponseError {
            status,
            message: message.into(),
            param: Some(param.to_string()),
            code: code.to_string(),
        }
    }

    pub fn bad_request(message: impl Into<String>, param: &str, code: &str) -> Self {
        Self::new(400, message, param, code)
    }

    pub fn to_value(&self) -> Value {
        json!({"error": {
            "message": self.message,
            "type": if self.status == 429 { "rate_limit_error" } else { "invalid_request_error" },
            "param": self.param,
            "code": self.code,
        }})
    }
}

/// Hash one presenting token for ownership keying. The
/// map never stores the token itself. UUIDv5 gives a
/// stable opaque digest from an existing dependency.
pub fn token_hash(token: &str) -> String {
    const NAMESPACE: Uuid = Uuid::from_u128(0x6c69_6d65_6e2d_7265_7370_6f6e_7365_7301);
    Uuid::new_v5(&NAMESPACE, token.as_bytes()).to_string()
}

/// One opaque routing id with at least 128 bits of
/// randomness from a version 4 UUID.
pub fn opaque_id(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::new_v4().simple())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// How a conversation session closes. A volatile model
/// session belongs to the conversation and closes under
/// the model purge strategy. A bound session belongs to
/// the model and only unmaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationClose {
    Purge(CloseStrategy),
    UnmapOnly,
}

/// One live conversation record.
#[derive(Clone)]
pub struct ConversationRecord {
    pub id: String,
    pub owner: String,
    pub model: String,
    pub session_id: Option<String>,
    pub close: ConversationClose,
    pub metadata: Value,
    pub created_at: u64,
    pub last_turn: Instant,
    pub initial_items: Vec<Value>,
    pub first_turn_done: bool,
    pub turn_lock: Arc<AsyncMutex<()>>,
}

impl ConversationRecord {
    pub fn object(&self) -> Value {
        json!({
            "id": self.id,
            "object": "conversation",
            "created_at": self.created_at,
            "metadata": self.metadata,
        })
    }
}

#[derive(Default)]
struct StoreState {
    conversations: HashMap<String, ConversationRecord>,
    responses: HashMap<String, String>,
    pending: HashMap<String, usize>,
    bound_locks: HashMap<String, Weak<AsyncMutex<()>>>,
}

/// The in-memory routing map. A restart drops it; ids
/// issued before the restart answer the named 404 and
/// leftover volatile sessions close through the sweep.
pub struct ConversationStore {
    state: Mutex<StoreState>,
    max_per_token: usize,
    idle_ttl: Duration,
}

impl ConversationStore {
    pub fn new(max_per_token: usize, idle_ttl: Duration) -> Self {
        ConversationStore {
            state: Mutex::new(StoreState::default()),
            max_per_token,
            idle_ttl,
        }
    }

    pub fn idle_ttl(&self) -> Duration {
        self.idle_ttl
    }

    /// Reserve one cap slot before session creation, so
    /// parallel creators cannot pass the cap together.
    /// The reservation ends on commit or cancel.
    pub fn reserve(&self, owner: &str) -> Result<(), ResponseError> {
        let mut state = self.state.lock().unwrap();
        let live = state
            .conversations
            .values()
            .filter(|record| record.owner == owner)
            .count();
        let pending = state.pending.get(owner).copied().unwrap_or(0);
        if live + pending >= self.max_per_token {
            return Err(ResponseError::new(
                429,
                format!(
                    "conversation limit reached: at most {} live conversations per token",
                    self.max_per_token
                ),
                "conversation",
                "conversation_limit",
            ));
        }
        *state.pending.entry(owner.to_string()).or_insert(0) += 1;
        Ok(())
    }

    pub fn cancel_reservation(&self, owner: &str) {
        let mut state = self.state.lock().unwrap();
        if let Some(pending) = state.pending.get_mut(owner) {
            *pending = pending.saturating_sub(1);
            if *pending == 0 {
                state.pending.remove(owner);
            }
        }
    }

    /// The shared turn lock for one bound session. Two
    /// conversations on one bound session serialize,
    /// because the transcript is shared.
    pub fn bound_lock(&self, session_key: &str) -> Arc<AsyncMutex<()>> {
        let mut state = self.state.lock().unwrap();
        if let Some(lock) = state.bound_locks.get(session_key).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(AsyncMutex::new(()));
        state
            .bound_locks
            .insert(session_key.to_string(), Arc::downgrade(&lock));
        lock
    }

    pub fn insert(&self, record: ConversationRecord) {
        let owner = record.owner.clone();
        let id = record.id.clone();
        let mut state = self.state.lock().unwrap();
        state.conversations.insert(id, record);
        drop(state);
        self.cancel_reservation(&owner);
    }

    pub fn get(&self, owner: &str, id: &str) -> Option<ConversationRecord> {
        self.state
            .lock()
            .unwrap()
            .conversations
            .get(id)
            .filter(|record| record.owner == owner)
            .cloned()
    }

    pub fn get_by_response(&self, owner: &str, response_id: &str) -> Option<ConversationRecord> {
        let state = self.state.lock().unwrap();
        let conversation_id = state.responses.get(response_id)?;
        state
            .conversations
            .get(conversation_id)
            .filter(|record| record.owner == owner)
            .cloned()
    }

    pub fn add_response(&self, response_id: &str, conversation_id: &str) {
        self.state
            .lock()
            .unwrap()
            .responses
            .insert(response_id.to_string(), conversation_id.to_string());
    }

    /// Mark one turn started or finished. The idle TTL
    /// counts from the latest mark.
    pub fn touch(&self, id: &str) {
        if let Some(record) = self.state.lock().unwrap().conversations.get_mut(id) {
            record.last_turn = Instant::now();
        }
    }

    /// Consume held initial items and the first-turn
    /// marker after a successful first turn. A failed
    /// turn leaves both for the retry.
    pub fn complete_first_turn(&self, id: &str) {
        if let Some(record) = self.state.lock().unwrap().conversations.get_mut(id) {
            record.initial_items.clear();
            record.first_turn_done = true;
            record.last_turn = Instant::now();
        }
    }

    /// Remove one conversation and every response id
    /// that chains to it. Ownership is part of the
    /// lookup, so a foreign id reads as absent.
    pub fn remove(&self, owner: &str, id: &str) -> Option<ConversationRecord> {
        let mut state = self.state.lock().unwrap();
        if state
            .conversations
            .get(id)
            .is_none_or(|record| record.owner != owner)
        {
            return None;
        }
        let record = state.conversations.remove(id)?;
        state
            .responses
            .retain(|_, conversation_id| conversation_id != id);
        Some(record)
    }

    /// Remove and return every conversation idle past
    /// the TTL whose turn lock is free. A busy record
    /// stays for the next expiry pass.
    pub fn take_expired(&self) -> Vec<ConversationRecord> {
        let mut state = self.state.lock().unwrap();
        let expired: Vec<String> = state
            .conversations
            .values()
            .filter(|record| {
                record.last_turn.elapsed() >= self.idle_ttl && record.turn_lock.try_lock().is_ok()
            })
            .map(|record| record.id.clone())
            .collect();
        let mut out = Vec::new();
        for id in expired {
            if let Some(record) = state.conversations.remove(&id) {
                state
                    .responses
                    .retain(|_, conversation_id| conversation_id != &id);
                out.push(record);
            }
        }
        out
    }

    #[cfg(test)]
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.state.lock().unwrap().conversations.len()
    }
}

/// Validate OpenAI metadata bounds: an object of at
/// most 16 string pairs, key at most 64 chars, value
/// at most 512 chars. Absent metadata is an empty
/// object.
pub fn validate_metadata(value: Option<&Value>) -> Result<Value, ResponseError> {
    let Some(value) = value else {
        return Ok(json!({}));
    };
    if value.is_null() {
        return Ok(json!({}));
    }
    let Some(map) = value.as_object() else {
        return Err(ResponseError::bad_request(
            "metadata must be an object",
            "metadata",
            "invalid_metadata",
        ));
    };
    if map.len() > MAX_METADATA_PAIRS {
        return Err(ResponseError::bad_request(
            format!("metadata carries at most {MAX_METADATA_PAIRS} pairs"),
            "metadata",
            "invalid_metadata",
        ));
    }
    for (key, item) in map {
        let Some(text) = item.as_str() else {
            return Err(ResponseError::bad_request(
                "metadata values must be strings",
                "metadata",
                "invalid_metadata",
            ));
        };
        if key.chars().count() > 64 || text.chars().count() > 512 {
            return Err(ResponseError::bad_request(
                "metadata keys carry at most 64 characters and values at most 512",
                "metadata",
                "invalid_metadata",
            ));
        }
    }
    Ok(value.clone())
}

/// One translated turn input: prompt lines plus the
/// one image the turn may carry.
#[derive(Debug, Clone, PartialEq)]
pub struct TranslatedInput {
    pub prompt: String,
    pub image: Option<ImageInput>,
}

fn content_text(content: &Value, param: &str) -> Result<(String, Vec<Value>), ResponseError> {
    match content {
        Value::String(text) => Ok((text.clone(), Vec::new())),
        Value::Array(parts) => {
            let mut texts = Vec::new();
            let mut images = Vec::new();
            for part in parts {
                let Some(map) = part.as_object() else {
                    return Err(ResponseError::bad_request(
                        "content parts must be objects",
                        param,
                        "invalid_input",
                    ));
                };
                match map.get("type").and_then(Value::as_str) {
                    Some("input_text" | "output_text" | "text") => {
                        let Some(text) = map.get("text").and_then(Value::as_str) else {
                            return Err(ResponseError::bad_request(
                                "text content parts must carry text",
                                param,
                                "invalid_input",
                            ));
                        };
                        texts.push(text.to_string());
                    }
                    Some("input_image") => {
                        if map.contains_key("file_id") {
                            return Err(ResponseError::bad_request(
                                "input_image file_id is not supported: send a base64 data URL",
                                param,
                                "unsupported_input",
                            ));
                        }
                        let url = map.get("image_url").cloned().unwrap_or(Value::Null);
                        images.push(json!({"type": "image_url", "image_url": url}));
                    }
                    Some(other) => {
                        return Err(ResponseError::bad_request(
                            format!("content part type `{other}` is not supported"),
                            param,
                            "unsupported_input",
                        ));
                    }
                    None => {
                        return Err(ResponseError::bad_request(
                            "content parts must carry a type",
                            param,
                            "invalid_input",
                        ));
                    }
                }
            }
            Ok((texts.join("\n"), images))
        }
        _ => Err(ResponseError::bad_request(
            "message content must be a string or an array of content parts",
            param,
            "invalid_input",
        )),
    }
}

/// Translate Responses input items into prompt lines.
/// Message items keep their role. A function call
/// output item renders as a labelled tool result. An
/// unsupported item type is a named 400 naming the
/// type, never silently dropped.
pub fn translate_items(items: &[Value], param: &str) -> Result<TranslatedInput, ResponseError> {
    if items.len() > MAX_INPUT_ITEMS {
        return Err(ResponseError::bad_request(
            format!("input carries at most {MAX_INPUT_ITEMS} items"),
            param,
            "invalid_input",
        ));
    }
    let mut lines: Vec<String> = Vec::new();
    let mut image_messages: Vec<Value> = Vec::new();
    for item in items {
        let Some(map) = item.as_object() else {
            return Err(ResponseError::bad_request(
                "input items must be objects",
                param,
                "invalid_input",
            ));
        };
        let item_type = map.get("type").and_then(Value::as_str);
        match item_type {
            Some("message") | None => {
                let role = map.get("role").and_then(Value::as_str).unwrap_or("user");
                if !matches!(role, "system" | "developer" | "user" | "assistant") {
                    return Err(ResponseError::bad_request(
                        format!("message role `{role}` is not supported"),
                        param,
                        "unsupported_input",
                    ));
                }
                let content = map.get("content").cloned().unwrap_or(Value::Null);
                let (text, images) = content_text(&content, param)?;
                if !images.is_empty() {
                    image_messages.push(json!({"role": role, "content": images}));
                }
                if !text.trim().is_empty() {
                    lines.push(format!("{role}: {text}"));
                } else if !images.is_empty() && role == "user" {
                    lines.push("user: Image uploaded".to_string());
                }
            }
            Some("function_call_output") => {
                let call_id = map.get("call_id").and_then(Value::as_str).unwrap_or("");
                if call_id.is_empty() {
                    return Err(ResponseError::bad_request(
                        "function_call_output must carry call_id",
                        param,
                        "invalid_input",
                    ));
                }
                let output = match map.get("output") {
                    Some(Value::String(text)) => text.clone(),
                    Some(value) => python_dumps(value),
                    None => {
                        return Err(ResponseError::bad_request(
                            "function_call_output must carry output",
                            param,
                            "invalid_input",
                        ));
                    }
                };
                lines.push(format!("tool result for {call_id}: {output}"));
            }
            Some("function_call") => {
                let name = map.get("name").and_then(Value::as_str).unwrap_or("");
                let arguments = map
                    .get("arguments")
                    .map(|value| match value {
                        Value::String(text) => text.clone(),
                        other => python_dumps(other),
                    })
                    .unwrap_or_else(|| "{}".to_string());
                lines.push(format!(
                    "assistant: {{\"tool_calls\": [{{\"name\": {}, \"arguments\": {arguments}}}]}}",
                    python_dumps(&Value::String(name.to_string()))
                ));
            }
            Some(other) => {
                return Err(ResponseError::bad_request(
                    format!("input item type `{other}` is not supported"),
                    param,
                    "unsupported_input",
                ));
            }
        }
    }
    let image = extract_image(&Value::Array(image_messages))
        .map_err(|message| ResponseError::bad_request(message, param, "invalid_image"))?;
    Ok(TranslatedInput {
        prompt: lines.join("\n\n"),
        image,
    })
}

/// Translate the `input` field: a string is one user
/// message, an array is typed items.
pub fn translate_input(value: Option<&Value>) -> Result<TranslatedInput, ResponseError> {
    match value {
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(TranslatedInput {
            prompt: format!("user: {text}"),
            image: None,
        }),
        Some(Value::Array(items)) => translate_items(items, "input"),
        _ => Err(ResponseError::bad_request(
            "input must be a non-empty string or an array of input items",
            "input",
            "invalid_input",
        )),
    }
}

/// Validate initial conversation items without sending
/// a turn. The items forward with the first bound
/// response.
pub fn validate_initial_items(value: Option<&Value>) -> Result<Vec<Value>, ResponseError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let Some(items) = value.as_array() else {
        return Err(ResponseError::bad_request(
            "items must be an array",
            "items",
            "invalid_input",
        ));
    };
    if items.len() > MAX_INITIAL_ITEMS {
        return Err(ResponseError::bad_request(
            format!("items carries at most {MAX_INITIAL_ITEMS} items"),
            "items",
            "invalid_input",
        ));
    }
    translate_items(items, "items")?;
    Ok(items.clone())
}

/// Parse Responses function tools. The flat Responses
/// shape and the nested completions shape both serve.
/// A hosted tool type is a named 400 naming the type.
pub fn parse_response_tools(body: &Map<String, Value>) -> Result<Vec<ToolDef>, ResponseError> {
    let Some(value) = body.get("tools") else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let Some(items) = value.as_array() else {
        return Err(ResponseError::bad_request(
            "tools must be an array",
            "tools",
            "invalid_tools",
        ));
    };
    let mut tools = Vec::new();
    for item in items {
        let Some(map) = item.as_object() else {
            return Err(ResponseError::bad_request(
                "tools entries must be objects",
                "tools",
                "invalid_tools",
            ));
        };
        let tool_type = map.get("type").and_then(Value::as_str).unwrap_or("");
        if tool_type != "function" {
            return Err(ResponseError::bad_request(
                format!("tool type `{tool_type}` is not supported: use function tools"),
                "tools",
                "unsupported_tool",
            ));
        }
        let nested = map.get("function").and_then(Value::as_object);
        let name = nested
            .and_then(|function| function.get("name"))
            .or_else(|| map.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if name.is_empty() {
            return Err(ResponseError::bad_request(
                "function tools must carry a name",
                "tools",
                "invalid_tools",
            ));
        }
        let description = nested
            .and_then(|function| function.get("description"))
            .or_else(|| map.get("description"))
            .map_or(String::new(), py_str);
        let parameters = nested
            .and_then(|function| function.get("parameters"))
            .or_else(|| map.get("parameters"))
            .cloned()
            .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
        tools.push(ToolDef {
            name: name.to_string(),
            description,
            parameters,
        });
    }
    Ok(tools)
}

/// Parse Responses tool choice: auto, none, required,
/// or one named function in flat or nested shape.
pub fn parse_response_tool_choice(body: &Map<String, Value>) -> Result<ToolChoice, ResponseError> {
    match body.get("tool_choice") {
        None | Some(Value::Null) => Ok(ToolChoice::Auto),
        Some(Value::String(choice)) => match choice.as_str() {
            "auto" | "required" => Ok(ToolChoice::Auto),
            "none" => Ok(ToolChoice::None),
            other => Err(ResponseError::bad_request(
                format!("tool_choice `{other}` is not supported"),
                "tool_choice",
                "invalid_tool_choice",
            )),
        },
        Some(Value::Object(map)) => {
            if map.get("type").and_then(Value::as_str) != Some("function") {
                return Err(ResponseError::bad_request(
                    "tool_choice type is not supported: use function",
                    "tool_choice",
                    "invalid_tool_choice",
                ));
            }
            let name = map
                .get("name")
                .and_then(Value::as_str)
                .or_else(|| {
                    map.get("function")
                        .and_then(Value::as_object)
                        .and_then(|function| function.get("name"))
                        .and_then(Value::as_str)
                })
                .unwrap_or("");
            if name.is_empty() {
                return Err(ResponseError::bad_request(
                    "tool_choice function must carry a name",
                    "tool_choice",
                    "invalid_tool_choice",
                ));
            }
            Ok(ToolChoice::Function(name.to_string()))
        }
        Some(_) => Err(ResponseError::bad_request(
            "tool_choice must be a string or an object",
            "tool_choice",
            "invalid_tool_choice",
        )),
    }
}

/// The tools echo in Responses flat shape.
pub fn tools_echo(tools: &[ToolDef]) -> Value {
    Value::Array(
        tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters,
                    "strict": false,
                })
            })
            .collect(),
    )
}

/// The tool choice echo in Responses shape.
pub fn tool_choice_echo(choice: &ToolChoice) -> Value {
    match choice {
        ToolChoice::Auto => json!("auto"),
        ToolChoice::None => json!("none"),
        ToolChoice::Function(name) => json!({"type": "function", "name": name}),
    }
}

/// One output message item.
pub fn message_item(text: &str) -> Value {
    json!({
        "id": opaque_id("msg"),
        "type": "message",
        "status": "completed",
        "role": "assistant",
        "content": [{
            "type": "output_text",
            "text": text,
            "annotations": [],
        }],
    })
}

/// One output function call item.
pub fn function_call_item(call: &ToolCall) -> Value {
    json!({
        "id": opaque_id("fc"),
        "type": "function_call",
        "status": "completed",
        "call_id": call.id,
        "name": call.name,
        "arguments": python_dumps(&call.arguments),
    })
}

/// Fields one response object carries beside its
/// output.
pub struct ResponseObject<'a> {
    pub id: &'a str,
    pub model: &'a str,
    pub status: &'a str,
    pub output: Vec<Value>,
    pub conversation_id: Option<&'a str>,
    pub previous_response_id: Option<&'a str>,
    pub instructions: Option<&'a str>,
    pub metadata: Value,
    pub tools: &'a [ToolDef],
    pub tool_choice: &'a ToolChoice,
    pub parallel_tool_calls: bool,
    pub store: bool,
    pub error: Option<Value>,
}

/// Build one response object. Usage reports zero token
/// counts: the backend reports none, and the docs
/// state the meaning plainly.
pub fn response_object(fields: ResponseObject<'_>) -> Value {
    json!({
        "id": fields.id,
        "object": "response",
        "created_at": now_secs(),
        "status": fields.status,
        "error": fields.error,
        "incomplete_details": Value::Null,
        "instructions": fields.instructions,
        "max_output_tokens": Value::Null,
        "model": fields.model,
        "output": fields.output,
        "parallel_tool_calls": fields.parallel_tool_calls,
        "previous_response_id": fields.previous_response_id,
        "reasoning": {"effort": Value::Null, "summary": Value::Null},
        "store": fields.store,
        "temperature": Value::Null,
        "text": {"format": {"type": "text"}},
        "tool_choice": tool_choice_echo(fields.tool_choice),
        "tools": tools_echo(fields.tools),
        "top_p": Value::Null,
        "truncation": "disabled",
        "usage": {
            "input_tokens": 0,
            "input_tokens_details": {"cached_tokens": 0},
            "output_tokens": 0,
            "output_tokens_details": {"reasoning_tokens": 0},
            "total_tokens": 0,
        },
        "metadata": fields.metadata,
        "conversation": fields.conversation_id.map(|id| json!({"id": id})),
    })
}

/// One typed streaming event frame with its sequence
/// number. Responses streaming has no `[DONE]` frame:
/// `response.completed` or `response.failed` ends it.
pub fn event_frame(sequence: u64, event: Value) -> String {
    let mut event = event;
    if let Some(map) = event.as_object_mut() {
        map.insert("sequence_number".to_string(), json!(sequence));
    }
    format!(
        "event: {}\ndata: {}\n\n",
        event["type"].as_str().unwrap_or(""),
        python_dumps(&event)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(store: &ConversationStore, owner: &str, id: &str) -> ConversationRecord {
        ConversationRecord {
            id: id.to_string(),
            owner: owner.to_string(),
            model: "work".to_string(),
            session_id: Some("session-1".to_string()),
            close: ConversationClose::Purge(CloseStrategy::Delete),
            metadata: json!({}),
            created_at: 1,
            last_turn: Instant::now(),
            initial_items: Vec::new(),
            first_turn_done: false,
            turn_lock: Arc::new(AsyncMutex::new(())),
        }
        .also(|_| {
            store.reserve(owner).unwrap();
        })
    }

    trait Also: Sized {
        fn also(self, f: impl FnOnce(&Self)) -> Self {
            f(&self);
            self
        }
    }
    impl<T> Also for T {}

    #[test]
    fn ids_are_opaque_and_unique() {
        let one = opaque_id("conv");
        let two = opaque_id("conv");
        assert!(one.starts_with("conv_"));
        assert_eq!(one.len(), 37);
        assert_ne!(one, two);
        assert_ne!(token_hash("key-one"), token_hash("key-two"));
        assert_eq!(token_hash("key-one"), token_hash("key-one"));
    }

    #[test]
    fn store_scopes_by_owner_and_caps() {
        let store = ConversationStore::new(1, Duration::from_secs(3600));
        let first = record(&store, "owner-a", "conv_a");
        store.insert(first);
        assert!(store.get("owner-a", "conv_a").is_some());
        assert!(store.get("owner-b", "conv_a").is_none());
        let error = store.reserve("owner-a").unwrap_err();
        assert_eq!(error.code, "conversation_limit");
        assert_eq!(error.status, 429);
        store.add_response("resp_a", "conv_a");
        assert_eq!(
            store.get_by_response("owner-a", "resp_a").unwrap().id,
            "conv_a"
        );
        assert!(store.get_by_response("owner-b", "resp_a").is_none());
        assert!(store.remove("owner-b", "conv_a").is_none());
        assert!(store.remove("owner-a", "conv_a").is_some());
        assert!(store.get_by_response("owner-a", "resp_a").is_none());
    }

    #[test]
    fn store_expires_idle_and_skips_busy() {
        let store = ConversationStore::new(4, Duration::ZERO);
        let idle = record(&store, "owner", "conv_idle");
        store.insert(idle);
        let busy = record(&store, "owner", "conv_busy");
        let guard = busy.turn_lock.clone().try_lock_owned().unwrap();
        store.insert(busy);
        let expired = store.take_expired();
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].id, "conv_idle");
        assert_eq!(store.len(), 1);
        drop(guard);
        assert_eq!(store.take_expired().len(), 1);
    }

    #[test]
    fn metadata_bounds() {
        assert_eq!(validate_metadata(None).unwrap(), json!({}));
        assert!(validate_metadata(Some(&json!({"a": "b"}))).is_ok());
        assert!(validate_metadata(Some(&json!({"a": 1}))).is_err());
        let many: Map<String, Value> = (0..17)
            .map(|index| (format!("k{index}"), json!("v")))
            .collect();
        assert!(validate_metadata(Some(&Value::Object(many))).is_err());
    }

    #[test]
    fn input_translation_shapes() {
        let text = translate_input(Some(&json!("hello"))).unwrap();
        assert_eq!(text.prompt, "user: hello");
        let items = translate_input(Some(&json!([
            {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "be brief"}]},
            {"type": "function_call_output", "call_id": "call_1", "output": "42"},
        ])))
        .unwrap();
        assert!(items.prompt.contains("developer: be brief"));
        assert!(items.prompt.contains("tool result for call_1: 42"));
        let error = translate_input(Some(&json!([{"type": "reasoning"}]))).unwrap_err();
        assert_eq!(error.code, "unsupported_input");
        assert!(error.message.contains("reasoning"));
        assert!(translate_input(Some(&json!(""))).is_err());
        assert!(validate_initial_items(Some(&json!([{"role": "user", "content": "hi"}]))).is_ok());
    }

    #[test]
    fn tools_flat_hosted_and_choice() {
        let mut body = Map::new();
        body.insert(
            "tools".to_string(),
            json!([{"type": "function", "name": "lookup", "description": "Look up", "parameters": {"type": "object"}}]),
        );
        let tools = parse_response_tools(&body).unwrap();
        assert_eq!(tools[0].name, "lookup");
        body.insert("tools".to_string(), json!([{"type": "web_search"}]));
        let error = parse_response_tools(&body).unwrap_err();
        assert_eq!(error.code, "unsupported_tool");
        assert!(error.message.contains("web_search"));
        body.insert(
            "tool_choice".to_string(),
            json!({"type": "function", "name": "lookup"}),
        );
        assert_eq!(
            parse_response_tool_choice(&body).unwrap(),
            ToolChoice::Function("lookup".to_string())
        );
    }

    #[test]
    fn response_object_and_event_shape() {
        let object = response_object(ResponseObject {
            id: "resp_1",
            model: "work",
            status: "completed",
            output: vec![message_item("done")],
            conversation_id: Some("conv_1"),
            previous_response_id: None,
            instructions: None,
            metadata: json!({}),
            tools: &[],
            tool_choice: &ToolChoice::Auto,
            parallel_tool_calls: true,
            store: true,
            error: None,
        });
        assert_eq!(object["object"], "response");
        assert_eq!(object["usage"]["total_tokens"], 0);
        assert_eq!(object["conversation"]["id"], "conv_1");
        let frame = event_frame(3, json!({"type": "response.created", "response": object}));
        assert!(frame.starts_with("event: response.created\n"));
        assert!(frame.contains("\"sequence_number\": 3"));
    }

    #[test]
    fn input_translation_rejects_unsupported_shapes() {
        for value in [
            json!([{"type": "message", "role": "tool", "content": "x"}]),
            json!([{"type": "message", "role": "user", "content": [{"type": "input_file"}]}]),
            json!([{"type": "message", "role": "user", "content": [{"type": "input_image", "file_id": "file_1"}]}]),
            json!([{"type": "function_call_output", "output": "x"}]),
            json!([{"type": "function_call_output", "call_id": "call_1"}]),
            json!(""),
            json!(42),
        ] {
            assert!(translate_input(Some(&value)).is_err(), "{value}");
        }
        let call = translate_input(Some(&json!([
            {"type": "function_call", "name": "lookup", "arguments": "{\"q\": 1}"}
        ])))
        .unwrap();
        assert!(call.prompt.contains("lookup"));
        assert!(validate_initial_items(Some(&json!("nope"))).is_err());
        let many: Vec<Value> = (0..21)
            .map(|_| json!({"role": "user", "content": "hi"}))
            .collect();
        assert!(validate_initial_items(Some(&Value::Array(many))).is_err());
    }

    #[test]
    fn tool_choice_and_metadata_rejections() {
        let mut body = Map::new();
        body.insert("tool_choice".to_string(), json!("sometimes"));
        assert!(parse_response_tool_choice(&body).is_err());
        body.insert("tool_choice".to_string(), json!({"type": "web_search"}));
        assert!(parse_response_tool_choice(&body).is_err());
        body.insert("tool_choice".to_string(), json!("none"));
        assert_eq!(parse_response_tool_choice(&body).unwrap(), ToolChoice::None);
        assert!(validate_metadata(Some(&json!({"k": "x".repeat(513)}))).is_err());
        let error = ResponseError::new(429, "busy", "conversation", "conversation_busy");
        assert_eq!(error.to_value()["error"]["type"], "rate_limit_error");
    }
}
