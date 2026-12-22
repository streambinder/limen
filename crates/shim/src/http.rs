//! The HTTP layer: the OpenAI-compatible surface in front of the
//! gadget client. Direct port of the Python `Handler`.
//!
//! Streaming answers are produced by a background task that writes
//! SSE frames (or a single failure) into a channel; the handler
//! waits for the first message before answering, so a failure before
//! any chunk is still a 502 JSON response, exactly like the Python
//! shim, which sends its headers lazily on the first chunk.

use bytes::Bytes;
use futures_core::Stream;
use http_body_util::{BodyExt, Full, StreamBody, combinators::BoxBody};
use hyper::body::{Frame, Incoming};
use hyper::{Method, Request, Response, StatusCode, header};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::client::{Adapter, Client, Operation, candidates, log_failure};
use crate::config::{ApiKey, CloseStrategy, Config, DmChannel, DmDecl, MAX_WAIT_S, ModelKind, log};
use crate::decisions::{
    DecisionError, DecisionRequest, MAX_DECISIONS_BODY_BYTES, answers_value, classifier_prompt,
    correction_prompt, parse_request, validate_reply,
};
use crate::gadget::{Gadget, SocketItem};
use crate::image::{ImageInput, extract_image};
use crate::images::{
    edit_prompt, generation_prompt, image_extension, parse_multipart, video_prompt,
};
use crate::json::{is_truthy, py_str, python_dumps};
use crate::model::{
    model_list, reachable_dm_names, reachable_names, resolve_session_source, select_omitted_dm,
    select_omitted_model,
};
use crate::prompt::{build_prompt, build_prompt_incremental, extract_text, json_fallback};
use crate::replies::{ReplyWait, reply_footer};
use crate::responses::{
    ConversationClose, ConversationRecord, ConversationStore, ResponseError, ResponseObject,
    event_frame, function_call_item, message_item, opaque_id, parse_response_tool_choice,
    parse_response_tools, response_object, token_hash, translate_input, translate_items,
    validate_initial_items, validate_metadata,
};
use crate::tools::{
    ToolCall, ToolChoice, ToolDef, parse_diagnosis, parse_tool_calls, parse_tool_choice,
    parse_tools, tool_appendix, tools_active,
};
use crate::translator::StreamTranslator;
use crate::videos::{JOB_DEADLINE_SECS, SharedJob, VideoStore, is_cancelled};
use crate::widgets::distill;

/// Slack past the reply wait bound for the hybrid drain:
/// the wait send itself may run the full bound, and its
/// outcome still has to reach the drain.
const STREAM_DRAIN_SLACK: Duration = Duration::from_secs(5);

/// The speech input bound, in characters: the OpenAI
/// speech limit, enforced before the service sees text.
const MAX_SPEECH_INPUT_CHARS: usize = 4096;

/// The image prompt bound, in characters, enforced
/// before the service sees text.
const MAX_IMAGE_PROMPT_CHARS: usize = 4000;

/// The largest image count one request may ask for.
const MAX_IMAGE_COUNT: u64 = 4;

/// The largest reference file one edit may stage.
const MAX_IMAGE_FILE_BYTES: usize = 10 * 1024 * 1024;

/// The most reference files one edit may stage.
const MAX_IMAGE_REFERENCES: usize = 4;

/// The largest multipart body one edit may send: four
/// references and one mask at the file bound, plus the
/// form overhead.
const MAX_EDIT_BODY_BYTES: usize = 52 * 1024 * 1024;

/// The largest multipart body one video create may
/// send: one reference file at the file bound, plus
/// the form overhead.
const MAX_VIDEO_BODY_BYTES: usize = 11 * 1024 * 1024;

/// The `seconds` values the videos surface accepts,
/// conveyed as requests, not guarantees.
const VIDEO_SECONDS: [&str; 5] = ["4", "8", "12", "16", "20"];

/// The `size` values the videos surface accepts,
/// conveyed as requests, not guarantees.
const VIDEO_SIZES: [&str; 6] = [
    "720x1280",
    "1280x720",
    "1024x1792",
    "1792x1024",
    "1920x1080",
    "1080x1920",
];

/// The response body type: JSON bodies and SSE streams alike.
pub type Body = BoxBody<Bytes, Infallible>;
pub type HttpResponse = Response<Body>;

/// The outcome of the key check: open when no keys are
/// configured, allowed with the matched key's scope, or denied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthOutcome {
    Open,
    Allowed(Option<HashSet<String>>),
    Denied,
}

/// Check the `Authorization: Bearer <key>` header against the
/// configured keys, in constant time. A matching key carries its
/// scope: `None` is full access, `Some` holds the model
/// names the key may use.
pub fn authorize(api_keys: &[ApiKey], authorization: Option<&str>) -> AuthOutcome {
    if api_keys.is_empty() {
        return AuthOutcome::Open;
    }
    let Some(header) = authorization else {
        return AuthOutcome::Denied;
    };
    let Some(token) = header.strip_prefix("Bearer ") else {
        return AuthOutcome::Denied;
    };
    match api_keys
        .iter()
        .find(|key| bool::from(token.as_bytes().ct_eq(key.key.as_bytes())))
    {
        Some(matched) => AuthOutcome::Allowed(matched.scope.clone()),
        None => AuthOutcome::Denied,
    }
}

/// The auth outcome plus the ownership hash of the
/// presenting token. Responses conversations key
/// ownership by this hash, never by the token itself.
/// Open mode shares one owner: no token exists to
/// separate callers.
pub fn authorize_identity(
    api_keys: &[ApiKey],
    authorization: Option<&str>,
) -> (AuthOutcome, String) {
    let outcome = authorize(api_keys, authorization);
    let owner = if api_keys.is_empty() {
        token_hash("open")
    } else {
        token_hash(
            authorization
                .and_then(|header| header.strip_prefix("Bearer "))
                .unwrap_or(""),
        )
    };
    (outcome, owner)
}

fn json_response(status: StatusCode, obj: &Value) -> HttpResponse {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(python_dumps(obj))).boxed())
        .unwrap()
}

fn not_found() -> HttpResponse {
    json_response(
        StatusCode::NOT_FOUND,
        &json!({"error": {"message": "not found"}}),
    )
}

fn unsupported_method() -> HttpResponse {
    json_response(
        StatusCode::NOT_IMPLEMENTED,
        &json!({"error": {"message": "unsupported method"}}),
    )
}

/// One named 400 in the OpenAI error shape: message,
/// type, the offending parameter, and a stable code.
fn invalid_request(message: &str, param: &str, code: &str) -> HttpResponse {
    json_response(
        StatusCode::BAD_REQUEST,
        &json!({"error": {
            "message": message,
            "type": "invalid_request_error",
            "param": param,
            "code": code,
        }}),
    )
}

/// Read one request body as a JSON object. An empty
/// body is an empty object; invalid JSON and non-object
/// bodies answer the same 400 on every endpoint.
async fn read_json_object(
    req: Request<Incoming>,
) -> Result<serde_json::Map<String, Value>, Box<HttpResponse>> {
    let body_bytes = match req.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => return Err(Box::new(error_400_invalid_json())),
    };
    let body: Value = if body_bytes.is_empty() {
        Value::Object(Default::default())
    } else {
        match serde_json::from_slice(&body_bytes) {
            Ok(body) => body,
            Err(_) => return Err(Box::new(error_400_invalid_json())),
        }
    };
    match body {
        Value::Object(map) => Ok(map),
        _ => Err(Box::new(error_400_invalid_json())),
    }
}

/// The validated fields both image endpoints share.
struct ImageFields {
    prompt: String,
    count: u64,
    size: Option<String>,
}

/// Validate the shared image fields with named 400
/// errors: `prompt` required and bounded, `n` an
/// integer 1 to 4, `size` a short string, and
/// `response_format` `b64_json` only, the default: a
/// url answer would need a retention store and a
/// serving surface these endpoints do not have.
fn validate_image_fields(
    prompt: Option<&str>,
    count: Option<&str>,
    size: Option<&str>,
    response_format: Option<&str>,
) -> Result<ImageFields, Box<HttpResponse>> {
    let prompt = match prompt {
        Some(prompt) if !prompt.trim().is_empty() => prompt,
        _ => {
            return Err(Box::new(invalid_request(
                "prompt must be a non-empty string",
                "prompt",
                "invalid_prompt",
            )));
        }
    };
    if prompt.chars().count() > MAX_IMAGE_PROMPT_CHARS {
        return Err(Box::new(invalid_request(
            &format!("prompt exceeds {MAX_IMAGE_PROMPT_CHARS} characters"),
            "prompt",
            "prompt_too_long",
        )));
    }
    let count = match count {
        None => 1,
        Some(value) => match value.trim().parse::<u64>() {
            Ok(count) if (1..=MAX_IMAGE_COUNT).contains(&count) => count,
            _ => {
                return Err(Box::new(invalid_request(
                    &format!("n must be an integer between 1 and {MAX_IMAGE_COUNT}"),
                    "n",
                    "invalid_n",
                )));
            }
        },
    };
    let size = match size {
        None => None,
        Some(size) if !size.is_empty() && size.len() <= 32 => Some(size.to_string()),
        Some(_) => {
            return Err(Box::new(invalid_request(
                "size must be a string of at most 32 characters",
                "size",
                "invalid_size",
            )));
        }
    };
    match response_format {
        None => {}
        Some(value) if value.eq_ignore_ascii_case("b64_json") => {}
        Some(value) if value.len() <= 32 => {
            return Err(Box::new(invalid_request(
                &format!("response_format `{value}` is not supported: use b64_json"),
                "response_format",
                "unsupported_response_format",
            )));
        }
        Some(_) => {
            return Err(Box::new(invalid_request(
                "response_format is not supported: use b64_json",
                "response_format",
                "unsupported_response_format",
            )));
        }
    }
    Ok(ImageFields {
        prompt: prompt.to_string(),
        count,
        size,
    })
}

/// The validated fields the videos create endpoint
/// reads from either body form.
struct VideoFields {
    prompt: String,
    seconds: String,
    size: String,
}

/// Validate the videos fields with named 400 errors:
/// `prompt` required and bounded, `seconds` in the
/// Sora set defaulting to `4`, `size` in the Sora set
/// defaulting to `720x1280`. Both values ride the
/// prompt as requests, not guarantees.
fn validate_video_fields(
    prompt: Option<&str>,
    seconds: Option<&str>,
    size: Option<&str>,
) -> Result<VideoFields, Box<HttpResponse>> {
    let prompt = match prompt {
        Some(prompt) if !prompt.trim().is_empty() => prompt,
        _ => {
            return Err(Box::new(invalid_request(
                "prompt must be a non-empty string",
                "prompt",
                "invalid_prompt",
            )));
        }
    };
    if prompt.chars().count() > MAX_IMAGE_PROMPT_CHARS {
        return Err(Box::new(invalid_request(
            &format!("prompt exceeds {MAX_IMAGE_PROMPT_CHARS} characters"),
            "prompt",
            "prompt_too_long",
        )));
    }
    let seconds = match seconds {
        None => "4".to_string(),
        Some(value) if VIDEO_SECONDS.contains(&value.trim()) => value.trim().to_string(),
        Some(_) => {
            return Err(Box::new(invalid_request(
                &format!("seconds must be one of {}", VIDEO_SECONDS.join(", ")),
                "seconds",
                "invalid_seconds",
            )));
        }
    };
    let size = match size {
        None => "720x1280".to_string(),
        Some(value) if VIDEO_SIZES.contains(&value.trim()) => value.trim().to_string(),
        Some(_) => {
            return Err(Box::new(invalid_request(
                &format!("size must be one of {}", VIDEO_SIZES.join(", ")),
                "size",
                "invalid_size",
            )));
        }
    };
    Ok(VideoFields {
        prompt: prompt.to_string(),
        seconds,
        size,
    })
}

/// One JSON string field for the shared validation: an
/// absent or null field is `None`, a string is itself,
/// and any other shape is a sentinel the validation
/// refuses by name.
fn json_string_field(value: Option<&Value>) -> Option<String> {
    match value {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => Some("\u{1}invalid-field-shape-past-every-bound".to_string()),
    }
}

/// The JSON `n` field for the shared validation: an
/// absent or null field is `None`, an unsigned integer
/// is its text, and any other shape is a sentinel.
fn json_count_field(value: Option<&Value>) -> Option<String> {
    match value {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .map(|count| count.to_string())
                .unwrap_or_else(|| "\u{1}invalid-field-shape-past-every-bound".to_string()),
        ),
    }
}

/// Read one request body under a byte bound. Past the
/// bound the answer is a named 400, never a truncated
/// body read as a form.
async fn read_bounded_body(
    req: Request<Incoming>,
    max_bytes: usize,
    param: &'static str,
) -> Result<Bytes, Box<HttpResponse>> {
    let limited = http_body_util::Limited::new(req.into_body(), max_bytes);
    match limited.collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(_) => Err(Box::new(invalid_request(
            &format!("request body exceeds {max_bytes} bytes"),
            param,
            "body_too_large",
        ))),
    }
}

fn deny() -> HttpResponse {
    json_response(
        StatusCode::FORBIDDEN,
        &json!({"error": {
            "message": "invalid api key",
            "type": "invalid_request_error",
            "code": "invalid_api_key",
        }}),
    )
}

/// The non-streaming completion object.
/// A chat completion envelope around one message and finish reason.
/// `latency_ms` is the wall time of the turn measured by the handler;
/// `usage` carries no real token counts (the gadget reports none),
/// and `cost` is 0 by decision: local compute bills nothing per call.
fn completion_envelope(model: &str, message: Value, finish_reason: &str, latency_ms: u64) -> Value {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    json!({
        "id": format!("chatcmpl-gadget-{now}"),
        "object": "chat.completion",
        "created": now,
        "model": model,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": finish_reason,
        }],
        "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0, "cost": 0},
        "latency_ms": latency_ms,
    })
}

pub fn completion_object(model: &str, content: &str, latency_ms: u64) -> Value {
    completion_envelope(
        model,
        json!({"role": "assistant", "content": content}),
        "stop",
        latency_ms,
    )
}

/// A chat completion whose message carries tool calls instead of
/// text: content is null, `finish_reason` is `tool_calls`.
pub fn tool_calls_object(model: &str, calls: &[ToolCall], latency_ms: u64) -> Value {
    completion_envelope(
        model,
        json!({
            "role": "assistant",
            "content": Value::Null,
            "tool_calls": calls.iter().map(ToolCall::to_openai).collect::<Vec<Value>>(),
        }),
        "tool_calls",
        latency_ms,
    )
}

/// The `error` (else the `status`) of a failed turn, for log lines.
fn error_or_status(result: &Value) -> String {
    if let Some(error) = result.get("error")
        && is_truthy(error)
    {
        return py_str(error);
    }
    if let Some(status) = result.get("status")
        && is_truthy(status)
    {
        return py_str(status);
    }
    "None".to_string()
}

/// The `error` of a failed turn, else the whole reply, for 502 bodies.
fn error_or_reply(result: &Value) -> String {
    if let Some(error) = result.get("error")
        && is_truthy(error)
    {
        return py_str(error);
    }
    python_dumps(result)
}

/// The finished text of a successful wait reply, with the outcome
/// logged: the `reply` field when it is non-blank, else "". Used by
/// both the non-streaming handler and the hybrid stream.
fn wait_reply_text(reply: &Value, elapsed: f32) -> String {
    let mut content = String::new();
    if let Some(Value::String(waited)) = reply.get("reply")
        && !waited.trim().is_empty()
    {
        content = waited.clone();
    }
    if is_truthy(reply.get("partial").unwrap_or(&Value::Null)) {
        log(&format!(
            "wait reply partial after {elapsed:.1}s: {}",
            py_str(reply.get("detail").unwrap_or(&Value::Null))
        ));
    } else if !content.is_empty() {
        log(&format!("wait reply after {elapsed:.1}s"));
    } else {
        log(&format!(
            "wait returned no reply: {}",
            py_str(reply.get("detail").unwrap_or(&Value::Null))
        ));
    }
    content
}

/// What the streaming background task sends the handler: an SSE
/// frame, or the single failure that becomes a 502 (only before any
/// frame was sent).
enum StreamMsg {
    Frame(Bytes),
    Fail(String),
}

/// The SSE sink: builds chunks and tracks what the Python shim kept
/// in its `state` dict (headers sent, first delta sent, appends).
struct SseSink {
    comp_id: String,
    created: u64,
    model: String,
    sent: bool,
    frames: usize,
    appends: usize,
    tx: mpsc::UnboundedSender<StreamMsg>,
    started: Instant,
}

impl SseSink {
    fn headers_sent(&self) -> bool {
        self.frames > 0
    }

    async fn send_chunk(&mut self, delta: Value, finish: Option<&str>) {
        let chunk = json!({
            "id": self.comp_id,
            "object": "chat.completion.chunk",
            "created": self.created,
            "model": self.model,
            "choices": [{
                "index": 0,
                "delta": delta,
                "finish_reason": finish,
            }],
        });
        let frame = format!("data: {}\n\n", python_dumps(&chunk));
        self.frames += 1;
        let _ = self.tx.send(StreamMsg::Frame(Bytes::from(frame)));
    }

    async fn send_delta(&mut self, text: &str) {
        let delta = if self.sent {
            json!({"content": text})
        } else {
            self.sent = true;
            json!({"role": "assistant", "content": text})
        };
        self.send_chunk(delta, None).await;
    }

    /// End the stream with an error frame plus [DONE]: a
    /// mid-stream failure after chunks reached the client
    /// never switches adapter (FR-005).
    async fn send_error(&mut self, message: &str) {
        let frame = format!(
            "data: {}\n\n",
            python_dumps(&json!({"error": {"message": message}}))
        );
        self.frames += 1;
        let _ = self.tx.send(StreamMsg::Frame(Bytes::from(frame)));
        self.frames += 1;
        let _ = self
            .tx
            .send(StreamMsg::Frame(Bytes::from("data: [DONE]\n\n")));
        log(&format!(
            "stream error after {:.1}s appends={}",
            self.started.elapsed().as_secs_f32(),
            self.appends
        ));
    }

    async fn finish(&mut self, translator: &StreamTranslator) {
        if !translator.done_text.is_empty() && translator.done_text != translator.accumulated {
            log(&format!(
                "stream done text differs: deltas_chars={} done_chars={}",
                translator.accumulated.chars().count(),
                translator.done_text.chars().count()
            ));
        }
        self.send_chunk(json!({}), Some("stop")).await;
        self.frames += 1;
        let _ = self
            .tx
            .send(StreamMsg::Frame(Bytes::from("data: [DONE]\n\n")));
        log(&format!(
            "stream ok in {:.1}s appends={} response_chars={}",
            self.started.elapsed().as_secs_f32(),
            self.appends,
            translator.accumulated.chars().count()
        ));
    }
}

/// The parameters of one streaming request, bundled so the flow
/// functions stay under clippy's argument limit.
struct StreamRequest<G: Gadget + 'static> {
    prompt: String,
    forwarded: String,
    session_id: Option<String>,
    model: String,
    cid: String,
    wait: bool,
    listen: bool,
    image: Option<ImageInput>,
    started: Instant,
    /// The volatile close guard, when the model is volatile:
    /// the flow closes the session on every exit.
    volatile: Option<VolatileGuard<G>>,
}

/// The close guard of one volatile request. The explicit
/// close runs before the response completes; the drop is
/// the backstop for a flow that ends without it, spawning
/// the close on the current runtime.
struct VolatileGuard<G: Gadget + 'static> {
    client: Client<G>,
    session_id: Option<String>,
    strategy: CloseStrategy,
}

impl<G: Gadget + 'static> VolatileGuard<G> {
    async fn close(&mut self) {
        if let Some(session_id) = self.session_id.take() {
            self.client.close_volatile(&session_id, self.strategy).await;
        }
    }
}

impl<G: Gadget + 'static> Drop for VolatileGuard<G> {
    fn drop(&mut self) {
        if let Some(session_id) = self.session_id.take()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let client = self.client.clone();
            let strategy = self.strategy;
            handle.spawn(async move {
                client.close_volatile(&session_id, strategy).await;
            });
        }
    }
}

/// One prepared Responses turn: the resolved
/// conversation, its turn lock, and the built prompt.
/// The lock guard rides with the turn, streaming
/// included, so concurrent turns on one conversation
/// serialize and delete waits for the turn.
struct PreparedResponse<G: Gadget + 'static> {
    response_id: String,
    record: Option<ConversationRecord>,
    session_id: Option<String>,
    model: String,
    prompt: String,
    image: Option<ImageInput>,
    tools: Vec<ToolDef>,
    tool_choice: ToolChoice,
    metadata: Value,
    instructions: Option<String>,
    previous_response_id: Option<String>,
    store: bool,
    stream: bool,
    parallel_tool_calls: bool,
    first_turn: bool,
    created_new: bool,
    volatile: Option<VolatileGuard<G>>,
    #[allow(dead_code)]
    lock_guard: Option<tokio::sync::OwnedMutexGuard<()>>,
    owner: String,
}

/// The turn the hybrid sender task sends: its text, its session,
/// and its image, if any.
#[derive(Clone)]
struct SendTurn {
    prompt: String,
    session_id: Option<String>,
    image: Option<ImageInput>,
    /// The events adapter of one hybrid attempt.
    adapter: Adapter,
}

enum HybridOutcome {
    Done,
    Answered,
    Fallback,
    /// The events candidate failed before the send and
    /// before any byte reached the client: the next
    /// candidate may serve.
    EventsFailed(String),
    /// The client went away mid-stream: the flow ends silently.
    Aborted,
}

/// The decision model one decisions request resolved
/// to: the name echoed in the response, the session it
/// binds to, and the prompt that precedes the
/// classifier instruction. The implicit decision model
/// carries the resolved model name and prompt.
struct ResolvedDm {
    name: String,
    channel: DmChannel,
    prompt: Option<String>,
}

impl ResolvedDm {
    fn from_decl(decl: &DmDecl) -> ResolvedDm {
        ResolvedDm {
            name: decl.name.clone(),
            channel: decl.channel.clone(),
            prompt: decl.prompt.clone(),
        }
    }
}

/// The shim: configuration, the generic client over the
/// web and gadget adapters, and the reply drop. Handlers
/// call client operations; no handler touches an adapter.
pub struct Shim<G: Gadget, R: ReplyWait> {
    pub config: Arc<Config>,
    pub client: Client<G>,
    pub replies: Arc<R>,
    /// The Responses routing map: conversation and
    /// response ids to live sessions, bounded by cap
    /// and idle TTL.
    pub conversations: Arc<ConversationStore>,
    /// The Videos job store: bounded records and
    /// finished bytes between create and download.
    pub videos: Arc<VideoStore>,
    /// Serializes classifier turns per shared session
    /// identity: `main`, a session UUID, or a title
    /// being resolved. Turns on different sessions run
    /// in parallel; turns on one session, through any
    /// decision model bound to it, serialize.
    pub dm_locks: Arc<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

// Manual Clone: the derived one would demand G: Clone and R: Clone,
// but only the Arcs need cloning.
impl<G: Gadget, R: ReplyWait> Clone for Shim<G, R> {
    fn clone(&self) -> Self {
        Shim {
            config: self.config.clone(),
            client: self.client.clone(),
            replies: self.replies.clone(),
            conversations: self.conversations.clone(),
            videos: self.videos.clone(),
            dm_locks: self.dm_locks.clone(),
        }
    }
}

impl<G: Gadget + 'static, R: ReplyWait + 'static> Shim<G, R> {
    pub fn new(config: Config, gadget: Arc<G>, replies: Arc<R>) -> Self {
        let config = Arc::new(config);
        let client = Client::new(config.clone(), gadget);
        let conversations = Arc::new(ConversationStore::new(
            config.responses_max_conversations,
            config.responses_idle_ttl,
        ));
        let shim = Shim {
            config,
            client,
            replies,
            conversations,
            videos: Arc::new(VideoStore::default()),
            dm_locks: Arc::new(std::sync::Mutex::new(HashMap::new())),
        };
        shim.spawn_conversation_expiry();
        shim
    }

    /// Close idle correlated conversations through the
    /// background queue. The pass runs beside the
    /// orphan sweep cadence, shortened for a short TTL.
    fn spawn_conversation_expiry(&self) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let shim = self.clone();
        tokio::spawn(async move {
            let interval = shim
                .conversations
                .idle_ttl()
                .min(Duration::from_secs(60))
                .max(Duration::from_millis(100));
            loop {
                tokio::time::sleep(interval).await;
                shim.expire_conversations().await;
            }
        });
    }

    /// One expiry pass: drop idle records and close
    /// their volatile sessions under the model purge
    /// strategy. Bound sessions only unmap.
    async fn expire_conversations(&self) {
        for record in self.conversations.take_expired() {
            log(&format!(
                "responses conversation expired conversation={} model={}",
                record.id, record.model
            ));
            self.close_conversation_record(&record).await;
        }
    }

    async fn close_conversation_record(&self, record: &ConversationRecord) {
        if let (ConversationClose::Purge(strategy), Some(session_id)) =
            (record.close, record.session_id.as_deref())
        {
            self.client.close_volatile(session_id, strategy).await;
        }
    }

    /// Dispatch on the raw request target, like the Python handler's
    /// exact `self.path` comparisons (query strings included).
    pub async fn handle(&self, req: Request<Incoming>) -> HttpResponse {
        let method = req.method().clone();
        let target = req
            .uri()
            .path_and_query()
            .map(|pq| pq.as_str().to_string())
            .unwrap_or_else(|| req.uri().path().to_string());
        // The videos surface reads query parameters
        // (`variant` on content); every other surface
        // keeps the exact-target match.
        let (path, query) = match target.split_once('?') {
            Some((path, query)) => (path.to_string(), query.to_string()),
            None => (target.clone(), String::new()),
        };
        match method {
            Method::GET => match target.as_str() {
                "/v1/models" => self.get_models(&req),
                "/healthz" => self.get_healthz(),
                _ => match target.strip_prefix("/v1/conversations/") {
                    Some(id) if !id.is_empty() && !id.contains('/') => {
                        self.get_conversation(&req, id).await
                    }
                    _ => self.get_videos(&req, &path, &query),
                },
            },
            Method::POST => match target.as_str() {
                "/v1/chat/completions" => self.post_completions(req).await,
                "/v1/responses" => self.post_responses(req).await,
                "/v1/conversations" => self.post_conversations(req).await,
                "/v1/audio/speech" => self.post_speech(req).await,
                "/v1/images/generations" => self.post_images(req).await,
                "/v1/images/edits" => self.post_image_edits(req).await,
                "/v1/videos" => self.post_videos(req).await,
                "/v1/decisions" => self.post_decisions(req).await,
                _ => not_found(),
            },
            Method::DELETE => match target.strip_prefix("/v1/conversations/") {
                Some(id) if !id.is_empty() && !id.contains('/') => {
                    self.delete_conversation(&req, id).await
                }
                _ => match path.strip_prefix("/v1/videos/") {
                    Some(id) if !id.is_empty() && !id.contains('/') => self.delete_video(&req, id),
                    _ => not_found(),
                },
            },
            _ => unsupported_method(),
        }
    }

    /// The token scope of one request, or the denial
    /// response. Every authenticated endpoint reads its
    /// scope here, so the key check cannot drift.
    fn auth_scope(
        &self,
        req: &Request<Incoming>,
    ) -> Result<Option<HashSet<String>>, Box<HttpResponse>> {
        match authorize(
            &self.config.api_keys,
            req.headers()
                .get(header::AUTHORIZATION)
                .and_then(|h| h.to_str().ok()),
        ) {
            AuthOutcome::Denied => Err(Box::new(deny())),
            AuthOutcome::Open => Ok(None),
            AuthOutcome::Allowed(scope) => Ok(scope),
        }
    }

    /// The token scope and ownership hash of one
    /// request, or the denial response.
    fn auth_identity(
        &self,
        req: &Request<Incoming>,
    ) -> Result<(Option<HashSet<String>>, String), Box<HttpResponse>> {
        let (outcome, owner) = authorize_identity(
            &self.config.api_keys,
            req.headers()
                .get(header::AUTHORIZATION)
                .and_then(|h| h.to_str().ok()),
        );
        match outcome {
            AuthOutcome::Denied => Err(Box::new(deny())),
            AuthOutcome::Open => Ok((None, owner)),
            AuthOutcome::Allowed(scope) => Ok((scope, owner)),
        }
    }

    /// Resolve the request model exactly as completions
    /// does: an explicit name lowercased and matched
    /// case-insensitively, an omitted model by precedence
    /// (the single reachable model of the token, then the
    /// default when the token reaches it). A real model
    /// outside the token scope is denied; an unknown name,
    /// slash forms included, is 404 `model_not_found`.
    fn resolve_model(
        &self,
        body: &serde_json::Map<String, Value>,
        scope: &Option<HashSet<String>>,
    ) -> Result<String, Box<HttpResponse>> {
        let model_raw = body
            .get("model")
            .map(|v| {
                if is_truthy(v) {
                    py_str(v)
                } else {
                    String::new()
                }
            })
            .unwrap_or_default();
        // Every exposed name is lowercase; the request
        // name is lowercased and matched case-insensitively.
        let explicit = model_raw.trim().to_ascii_lowercase();
        let reachable = reachable_names(&self.config, scope);
        if explicit.is_empty() {
            // Omitted model, by precedence: the single
            // reachable model of the token, then the
            // default when the token reaches it.
            match select_omitted_model(&reachable, self.config.default_model.as_deref()) {
                Some(model) => Ok(model),
                None => Err(Box::new(json_response(
                    StatusCode::BAD_REQUEST,
                    &json!({"error": {"message": "no model specified and the token does not resolve to one model"}}),
                ))),
            }
        } else if reachable.contains(&explicit) {
            Ok(explicit)
        } else if crate::model::exposed_names(&self.config).contains(&explicit) {
            // A real model outside the token scope.
            Err(Box::new(deny()))
        } else {
            // Unknown names, slash forms included, do not exist.
            Err(Box::new(json_response(
                StatusCode::NOT_FOUND,
                &json!({"error": {
                    "message": format!("The model `{explicit}` does not exist"),
                    "type": "invalid_request_error",
                    "param": "model",
                    "code": "model_not_found",
                }}),
            )))
        }
    }

    /// Resolve the decision model of one decisions
    /// request. With decision models declared, the
    /// `model` field names a decision model: an explicit
    /// name matched case-insensitively, or the single
    /// decision model the token reaches when omitted. A
    /// decision model outside the token scope, and an
    /// omitted field under a scope that reaches no
    /// decision model, are denied before any session
    /// starts. A model name is a named 400: models do
    /// not classify while decision models are declared.
    /// An omitted field reaching several decision models
    /// is a named 400 `model_required`; an unknown name
    /// is 404 `model_not_found`, as on completions. With
    /// no decision model declared, one implicit volatile
    /// decision model serves through model resolution
    /// exactly as completions resolves it, prompt
    /// included.
    fn resolve_dm(
        &self,
        body: &serde_json::Map<String, Value>,
        scope: &Option<HashSet<String>>,
    ) -> Result<ResolvedDm, Box<HttpResponse>> {
        if self.config.dms.is_empty() {
            let model = self.resolve_model(body, scope)?;
            let prompt = self.declared_prompt(&model);
            return Ok(ResolvedDm {
                name: model,
                channel: DmChannel::Volatile,
                prompt,
            });
        }
        let model_raw = body
            .get("model")
            .map(|v| {
                if is_truthy(v) {
                    py_str(v)
                } else {
                    String::new()
                }
            })
            .unwrap_or_default();
        // Every declared name is lowercase; the request
        // name is lowercased and matched
        // case-insensitively.
        let explicit = model_raw.trim().to_ascii_lowercase();
        let reachable = reachable_dm_names(&self.config, scope);
        let pick = |name: &str| {
            self.config
                .dms
                .iter()
                .find(|dm| dm.name == name)
                .map(ResolvedDm::from_decl)
        };
        if explicit.is_empty() {
            return match select_omitted_dm(&reachable) {
                Some(name) => Ok(pick(&name).expect("reachable decision model is declared")),
                None if reachable.is_empty() => Err(Box::new(deny())),
                None => Err(Box::new(json_response(
                    StatusCode::BAD_REQUEST,
                    &json!({"error": {
                        "message": "no model specified and the token reaches several decision models; name one in the model field",
                        "type": "invalid_request_error",
                        "param": "model",
                        "code": "model_required",
                    }}),
                ))),
            };
        }
        if reachable.contains(&explicit) {
            return Ok(pick(&explicit).expect("reachable decision model is declared"));
        }
        if self.config.dms.iter().any(|dm| dm.name == explicit) {
            // A real decision model outside the token
            // scope.
            return Err(Box::new(deny()));
        }
        if crate::model::exposed_names(&self.config).contains(&explicit) {
            // A model name while decision models are
            // declared: models do not classify.
            return Err(Box::new(json_response(
                StatusCode::BAD_REQUEST,
                &json!({"error": {
                    "message": format!("The model `{explicit}` is a model, not a decision model; name a decision model in the model field"),
                    "type": "invalid_request_error",
                    "param": "model",
                    "code": "model_not_found",
                }}),
            )));
        }
        // Unknown names, slash forms included, do not
        // exist.
        Err(Box::new(json_response(
            StatusCode::NOT_FOUND,
            &json!({"error": {
                "message": format!("The model `{explicit}` does not exist"),
                "type": "invalid_request_error",
                "param": "model",
                "code": "model_not_found",
            }}),
        )))
    }

    /// The serialization lock of one shared session
    /// identity, created on first use.
    fn dm_lock(&self, identity: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.dm_locks
            .lock()
            .unwrap()
            .entry(identity.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    fn responses_error(error: ResponseError) -> HttpResponse {
        let status = StatusCode::from_u16(error.status).unwrap_or(StatusCode::BAD_GATEWAY);
        json_response(status, &error.to_value())
    }

    fn backend_error(message: String) -> HttpResponse {
        Self::responses_error(ResponseError {
            status: 502,
            message,
            param: None,
            code: "backend_error".to_string(),
        })
    }

    fn declared_prompt(&self, model: &str) -> Option<String> {
        self.config
            .models
            .iter()
            .find(|decl| decl.name == model)
            .and_then(|decl| {
                decl.prompt
                    .clone()
                    .or_else(|| self.config.model_prompts.get(&decl.name).cloned())
            })
    }

    /// Create one correlated conversation: reserve a cap
    /// slot, resolve or start the session, then insert
    /// the routing record. A volatile model session is
    /// created once here and reused by every bound turn
    /// until delete or expiry. A bound model session is
    /// shared and only unmaps at close.
    async fn create_conversation_record(
        &self,
        owner: &str,
        model: &str,
        metadata: Value,
        initial_items: Vec<Value>,
    ) -> Result<ConversationRecord, Box<HttpResponse>> {
        self.conversations
            .reserve(owner)
            .map_err(|error| Box::new(Self::responses_error(error)))?;
        let declared = self
            .config
            .models
            .iter()
            .find(|decl| decl.name == model)
            .cloned();
        let resolved: Result<(Option<String>, ConversationClose), String> = match declared {
            Some(decl) => match decl.kind {
                ModelKind::Volatile(strategy) => self
                    .client
                    .create_correlated(model, strategy)
                    .await
                    .map(|session_id| (Some(session_id), ConversationClose::Purge(strategy))),
                ModelKind::Session(uuid) => Ok((Some(uuid), ConversationClose::UnmapOnly)),
                ModelKind::Title(title) => self
                    .client
                    .resolve_title(&title)
                    .await
                    .map(|session_id| (Some(session_id), ConversationClose::UnmapOnly)),
            },
            None => Ok((None, ConversationClose::UnmapOnly)),
        };
        let (session_id, close) = match resolved {
            Ok(resolved) => resolved,
            Err(err) => {
                self.conversations.cancel_reservation(owner);
                return Err(Box::new(Self::backend_error(err)));
            }
        };
        let turn_lock = match close {
            ConversationClose::Purge(_) => Arc::new(tokio::sync::Mutex::new(())),
            ConversationClose::UnmapOnly => self
                .conversations
                .bound_lock(session_id.as_deref().unwrap_or("main")),
        };
        let record = ConversationRecord {
            id: opaque_id("conv"),
            owner: owner.to_string(),
            model: model.to_string(),
            session_id,
            close,
            metadata,
            created_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_secs())
                .unwrap_or(0),
            last_turn: Instant::now(),
            initial_items,
            first_turn_done: false,
            turn_lock,
        };
        self.conversations.insert(record.clone());
        log(&format!(
            "responses conversation created conversation={} model={} session={}",
            record.id,
            record.model,
            record.session_id.as_deref().unwrap_or("main")
        ));
        Ok(record)
    }

    async fn post_conversations(&self, req: Request<Incoming>) -> HttpResponse {
        let (scope, owner) = match self.auth_identity(&req) {
            Ok(identity) => identity,
            Err(response) => return *response,
        };
        let body = match read_json_object(req).await {
            Ok(body) => body,
            Err(response) => return *response,
        };
        self.expire_conversations().await;
        let metadata = match validate_metadata(body.get("metadata")) {
            Ok(metadata) => metadata,
            Err(error) => return Self::responses_error(error),
        };
        let initial_items = match validate_initial_items(body.get("items")) {
            Ok(items) => items,
            Err(error) => return Self::responses_error(error),
        };
        if let Some(model) = body.get("model")
            && !model.is_null()
            && model.as_str().is_none_or(|name| name.trim().is_empty())
        {
            return Self::responses_error(ResponseError::bad_request(
                "model must be a non-empty string",
                "model",
                "invalid_model",
            ));
        }
        let model = match self.resolve_model(&body, &scope) {
            Ok(model) => model,
            Err(response) => return *response,
        };
        match self
            .create_conversation_record(&owner, &model, metadata, initial_items)
            .await
        {
            Ok(record) => json_response(StatusCode::OK, &record.object()),
            Err(response) => *response,
        }
    }

    async fn get_conversation(&self, req: &Request<Incoming>, id: &str) -> HttpResponse {
        let (_, owner) = match self.auth_identity(req) {
            Ok(identity) => identity,
            Err(response) => return *response,
        };
        self.expire_conversations().await;
        match self.conversations.get(&owner, id) {
            Some(record) => json_response(StatusCode::OK, &record.object()),
            None => Self::responses_error(ResponseError::new(
                404,
                "conversation not found",
                "conversation",
                "conversation_not_found",
            )),
        }
    }

    async fn delete_conversation(&self, req: &Request<Incoming>, id: &str) -> HttpResponse {
        let (_, owner) = match self.auth_identity(req) {
            Ok(identity) => identity,
            Err(response) => return *response,
        };
        self.expire_conversations().await;
        let Some(record) = self.conversations.get(&owner, id) else {
            return Self::responses_error(ResponseError::new(
                404,
                "conversation not found",
                "conversation",
                "conversation_not_found",
            ));
        };
        let wait = Duration::from_secs(match self.config.reply_wait_s {
            0 => MAX_WAIT_S,
            wait => wait.min(MAX_WAIT_S),
        });
        let _guard = match tokio::time::timeout(wait, record.turn_lock.clone().lock_owned()).await {
            Ok(guard) => guard,
            Err(_) => {
                return Self::responses_error(ResponseError::new(
                    429,
                    "conversation is busy with another turn",
                    "conversation",
                    "conversation_busy",
                ));
            }
        };
        let Some(record) = self.conversations.remove(&owner, id) else {
            return Self::responses_error(ResponseError::new(
                404,
                "conversation not found",
                "conversation",
                "conversation_not_found",
            ));
        };
        self.close_conversation_record(&record).await;
        log(&format!(
            "responses conversation deleted conversation={} model={}",
            record.id, record.model
        ));
        json_response(
            StatusCode::OK,
            &json!({"id": record.id, "object": "conversation", "deleted": true}),
        )
    }

    /// Prepare one Responses turn: validate the shape,
    /// resolve or create the conversation, take its turn
    /// lock, and build the prompt from the model prompt
    /// on the first turn, instructions, held initial
    /// items, new input, and the tool appendix. Only the
    /// new input forwards on a chained turn: the live
    /// session already holds the transcript.
    async fn prepare_response(
        &self,
        body: &serde_json::Map<String, Value>,
        scope: &Option<HashSet<String>>,
        owner: &str,
    ) -> Result<PreparedResponse<G>, Box<HttpResponse>> {
        self.expire_conversations().await;
        let bool_field = |name: &str, default: bool| -> Result<bool, Box<HttpResponse>> {
            match body.get(name) {
                None | Some(Value::Null) => Ok(default),
                Some(Value::Bool(value)) => Ok(*value),
                Some(_) => Err(Box::new(Self::responses_error(ResponseError::bad_request(
                    format!("{name} must be a boolean"),
                    name,
                    "invalid_request",
                )))),
            }
        };
        let store = bool_field("store", true)?;
        let stream = bool_field("stream", false)?;
        let parallel_tool_calls = bool_field("parallel_tool_calls", true)?;
        let instructions = match body.get("instructions") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => Some(text.clone()),
            Some(_) => {
                return Err(Box::new(Self::responses_error(ResponseError::bad_request(
                    "instructions must be a string",
                    "instructions",
                    "invalid_instructions",
                ))));
            }
        };
        let metadata = validate_metadata(body.get("metadata"))
            .map_err(|error| Box::new(Self::responses_error(error)))?;
        let tools =
            parse_response_tools(body).map_err(|error| Box::new(Self::responses_error(error)))?;
        let tool_choice = parse_response_tool_choice(body)
            .map_err(|error| Box::new(Self::responses_error(error)))?;
        if let ToolChoice::Function(name) = &tool_choice
            && !tools.iter().any(|tool| &tool.name == name)
        {
            return Err(Box::new(Self::responses_error(ResponseError::bad_request(
                format!("tool_choice names unknown function `{name}`"),
                "tool_choice",
                "invalid_tool_choice",
            ))));
        }
        let conversation_id = match body.get("conversation") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) if !id.trim().is_empty() => Some(id.clone()),
            Some(Value::Object(map)) => match map.get("id").and_then(Value::as_str) {
                Some(id) if !id.trim().is_empty() => Some(id.to_string()),
                _ => {
                    return Err(Box::new(Self::responses_error(ResponseError::bad_request(
                        "conversation must carry an id",
                        "conversation",
                        "invalid_conversation",
                    ))));
                }
            },
            Some(_) => {
                return Err(Box::new(Self::responses_error(ResponseError::bad_request(
                    "conversation must be an id string or an object with id",
                    "conversation",
                    "invalid_conversation",
                ))));
            }
        };
        let previous_response_id = match body.get("previous_response_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) if !id.trim().is_empty() => Some(id.clone()),
            Some(_) => {
                return Err(Box::new(Self::responses_error(ResponseError::bad_request(
                    "previous_response_id must be a non-empty string",
                    "previous_response_id",
                    "invalid_previous_response",
                ))));
            }
        };
        if conversation_id.is_some() && previous_response_id.is_some() {
            return Err(Box::new(Self::responses_error(ResponseError::bad_request(
                "conversation and previous_response_id are mutually exclusive",
                "conversation",
                "mutually_exclusive_parameters",
            ))));
        }
        if !store && (conversation_id.is_some() || previous_response_id.is_some()) {
            return Err(Box::new(Self::responses_error(ResponseError::bad_request(
                "store false cannot chain a conversation or previous response",
                "store",
                "mutually_exclusive_parameters",
            ))));
        }
        let explicit_model = match body.get("model") {
            None | Some(Value::Null) => None,
            Some(Value::String(name)) if !name.trim().is_empty() => {
                Some(name.trim().to_ascii_lowercase())
            }
            Some(_) => {
                return Err(Box::new(Self::responses_error(ResponseError::bad_request(
                    "model must be a non-empty string",
                    "model",
                    "invalid_model",
                ))));
            }
        };
        let input = translate_input(body.get("input"))
            .map_err(|error| Box::new(Self::responses_error(error)))?;

        let mut record: Option<ConversationRecord> = None;
        let mut created_new = false;
        let mut volatile: Option<VolatileGuard<G>> = None;
        let model: String;
        let session_id: Option<String>;
        if let Some(id) = &conversation_id {
            let Some(found) = self.conversations.get(owner, id) else {
                return Err(Box::new(Self::responses_error(ResponseError::new(
                    404,
                    "conversation not found",
                    "conversation",
                    "conversation_not_found",
                ))));
            };
            record = Some(found);
        } else if let Some(id) = &previous_response_id {
            let Some(found) = self.conversations.get_by_response(owner, id) else {
                return Err(Box::new(Self::responses_error(ResponseError::new(
                    404,
                    "previous response not found",
                    "previous_response_id",
                    "previous_response_not_found",
                ))));
            };
            record = Some(found);
        }
        if let Some(found) = &record {
            model = match &explicit_model {
                Some(_) => {
                    let resolved = self.resolve_model(body, scope)?;
                    if resolved != found.model {
                        return Err(Box::new(Self::responses_error(ResponseError::bad_request(
                            format!(
                                "model `{resolved}` does not match the conversation model `{}`",
                                found.model
                            ),
                            "model",
                            "model_mismatch",
                        ))));
                    }
                    resolved
                }
                None => {
                    // The bound model still has to sit in
                    // the token scope.
                    let mut check = serde_json::Map::new();
                    check.insert("model".to_string(), Value::String(found.model.clone()));
                    self.resolve_model(&check, scope)?
                }
            };
            session_id = found.session_id.clone();
        } else if store {
            model = self.resolve_model(body, scope)?;
            let created = self
                .create_conversation_record(owner, &model, metadata.clone(), Vec::new())
                .await?;
            session_id = created.session_id.clone();
            record = Some(created);
            created_new = true;
        } else {
            model = self.resolve_model(body, scope)?;
            let strategy = self
                .config
                .models
                .iter()
                .find(|decl| decl.name == model)
                .and_then(|decl| match decl.kind {
                    ModelKind::Volatile(strategy) => Some(strategy),
                    _ => None,
                })
                .unwrap_or(self.config.volatile_strategy);
            let created = self
                .client
                .create_volatile(&model, strategy)
                .await
                .map_err(|error| Box::new(Self::backend_error(error)))?;
            volatile = Some(VolatileGuard {
                client: self.client.clone(),
                session_id: Some(created.clone()),
                strategy,
            });
            session_id = Some(created);
        }

        let lock_guard = match &record {
            Some(found) => {
                let wait = Duration::from_secs(match self.config.reply_wait_s {
                    0 => MAX_WAIT_S,
                    wait => wait.min(MAX_WAIT_S),
                });
                match tokio::time::timeout(wait, found.turn_lock.clone().lock_owned()).await {
                    Ok(guard) => Some(guard),
                    Err(_) => {
                        return Err(Box::new(Self::responses_error(ResponseError::new(
                            429,
                            "conversation is busy with another turn",
                            "conversation",
                            "conversation_busy",
                        ))));
                    }
                }
            }
            None => None,
        };
        // Re-read the record under its lock: held items
        // and the first-turn marker are current here.
        if let Some(found) = &record {
            let id = found.id.clone();
            record = self.conversations.get(owner, &id);
            if record.is_none() {
                return Err(Box::new(Self::responses_error(ResponseError::new(
                    404,
                    "conversation not found",
                    "conversation",
                    "conversation_not_found",
                ))));
            }
            self.conversations.touch(&id);
        }
        let first_turn = record.as_ref().is_none_or(|found| !found.first_turn_done);
        let mut sections: Vec<String> = Vec::new();
        if first_turn && let Some(prompt) = self.declared_prompt(&model) {
            sections.push(format!("system: {prompt}"));
        }
        if let Some(text) = &instructions
            && !text.trim().is_empty()
        {
            sections.push(format!("developer: {text}"));
        }
        let mut image = input.image.clone();
        if let Some(found) = &record
            && !found.initial_items.is_empty()
        {
            let initial = translate_items(&found.initial_items, "items")
                .map_err(|error| Box::new(Self::responses_error(error)))?;
            if initial.image.is_some() && image.is_some() {
                return Err(Box::new(Self::responses_error(ResponseError::bad_request(
                    "one image per request",
                    "input",
                    "invalid_image",
                ))));
            }
            if image.is_none() {
                image = initial.image;
            }
            if !initial.prompt.is_empty() {
                sections.push(initial.prompt);
            }
        }
        if !input.prompt.is_empty() {
            sections.push(input.prompt.clone());
        }
        let mut prompt = sections.join("\n\n");
        if prompt.trim().is_empty() {
            if image.is_some() {
                prompt = "user: Image uploaded".to_string();
            } else {
                return Err(Box::new(Self::responses_error(ResponseError::bad_request(
                    "input carries no message content",
                    "input",
                    "invalid_input",
                ))));
            }
        }
        if tools_active(&tools, &tool_choice) {
            prompt.push_str("\n\n");
            prompt.push_str(&tool_appendix(&tools, &tool_choice));
        }
        Ok(PreparedResponse {
            response_id: opaque_id("resp"),
            record,
            session_id,
            model,
            prompt,
            image,
            tools,
            tool_choice,
            metadata,
            instructions,
            previous_response_id,
            store,
            stream,
            parallel_tool_calls,
            first_turn,
            created_new,
            volatile,
            lock_guard,
            owner: owner.to_string(),
        })
    }

    fn response_value(
        prepared: &PreparedResponse<G>,
        status: &str,
        output: Vec<Value>,
        error: Option<Value>,
    ) -> Value {
        response_object(ResponseObject {
            id: &prepared.response_id,
            model: &prepared.model,
            status,
            output,
            conversation_id: prepared.record.as_ref().map(|record| record.id.as_str()),
            previous_response_id: prepared.previous_response_id.as_deref(),
            instructions: prepared.instructions.as_deref(),
            metadata: prepared.metadata.clone(),
            tools: &prepared.tools,
            tool_choice: &prepared.tool_choice,
            parallel_tool_calls: prepared.parallel_tool_calls,
            store: prepared.store,
            error,
        })
    }

    /// Drop the routing entry when the backend session
    /// is gone, so the next chained turn answers the
    /// named 404 instead of failing on a dead session.
    fn drop_dead_conversation(&self, prepared: &PreparedResponse<G>, message: &str) {
        let dead = [
            "status 404",
            "status 409",
            "archived",
            "deleted",
            "session unavailable",
        ]
        .iter()
        .any(|marker| message.to_ascii_lowercase().contains(marker));
        if dead && let Some(record) = &prepared.record {
            self.conversations.remove(&prepared.owner, &record.id);
            log(&format!(
                "responses conversation dropped conversation={} model={}; session unavailable",
                record.id, record.model
            ));
        }
    }

    /// A conversation created by a stored response
    /// whose first turn failed has no client handle:
    /// the error carries no conversation id. Close it
    /// instead of holding a cap slot until expiry. An
    /// explicit conversation stays for the retry.
    async fn discard_new_conversation(&self, prepared: &PreparedResponse<G>) {
        if prepared.created_new
            && let Some(record) = &prepared.record
            && let Some(removed) = self.conversations.remove(&prepared.owner, &record.id)
        {
            self.close_conversation_record(&removed).await;
        }
    }

    fn finish_response_success(&self, prepared: &PreparedResponse<G>) {
        if let Some(record) = &prepared.record {
            if prepared.first_turn {
                self.conversations.complete_first_turn(&record.id);
            } else {
                self.conversations.touch(&record.id);
            }
            self.conversations
                .add_response(&prepared.response_id, &record.id);
            if record.close == ConversationClose::UnmapOnly {
                self.client.mark_seen(&record.session_id);
            }
        }
    }

    async fn post_responses(&self, req: Request<Incoming>) -> HttpResponse {
        let started = Instant::now();
        let (scope, owner) = match self.auth_identity(&req) {
            Ok(identity) => identity,
            Err(response) => return *response,
        };
        let body = match read_json_object(req).await {
            Ok(body) => body,
            Err(response) => return *response,
        };
        let mut prepared = match self.prepare_response(&body, &scope, &owner).await {
            Ok(prepared) => prepared,
            Err(response) => return *response,
        };
        log(&format!(
            "responses model={} conversation={} session={} prompt_chars={} stream={} store={}",
            prepared.model,
            prepared
                .record
                .as_ref()
                .map(|record| record.id.as_str())
                .unwrap_or("-"),
            prepared.session_id.as_deref().unwrap_or("main"),
            prepared.prompt.chars().count(),
            prepared.stream,
            prepared.store,
        ));
        if prepared.stream {
            return self.stream_response_api(prepared, started).await;
        }
        let wait_s = match self.config.reply_wait_s {
            0 => MAX_WAIT_S,
            wait => wait.min(MAX_WAIT_S),
        };
        let outcome = self
            .ask_turn_result(
                prepared.prompt.clone(),
                prepared.session_id.clone(),
                Some(wait_s),
                started,
                prepared.image.clone(),
            )
            .await;
        let content = match outcome {
            Ok(content) => content,
            Err(message) => {
                self.drop_dead_conversation(&prepared, &message);
                self.discard_new_conversation(&prepared).await;
                if let Some(guard) = &mut prepared.volatile {
                    guard.close().await;
                }
                return Self::backend_error(message);
            }
        };
        let output = if tools_active(&prepared.tools, &prepared.tool_choice) {
            let (calls, content) = self
                .tool_calls_with_retry(
                    content,
                    prepared.session_id.clone(),
                    &prepared.tools,
                    started,
                )
                .await;
            match calls {
                Some(calls) => calls.iter().map(function_call_item).collect(),
                None => vec![message_item(&content)],
            }
        } else {
            vec![message_item(&content)]
        };
        self.finish_response_success(&prepared);
        if let Some(guard) = &mut prepared.volatile {
            guard.close().await;
        }
        log(&format!(
            "responses ok in {:.1}s model={} conversation={}",
            started.elapsed().as_secs_f32(),
            prepared.model,
            prepared
                .record
                .as_ref()
                .map(|record| record.id.as_str())
                .unwrap_or("-"),
        ));
        json_response(
            StatusCode::OK,
            &Self::response_value(&prepared, "completed", output, None),
        )
    }

    /// Streaming Responses: typed events with sequence
    /// numbers. Live deltas ride the turn events
    /// subscription while the wait send runs; a tool
    /// turn buffers, so tool JSON never leaks as text.
    /// A failure after the first event ends the stream
    /// with `response.failed`.
    async fn stream_response_api(
        &self,
        prepared: PreparedResponse<G>,
        started: Instant,
    ) -> HttpResponse {
        let (tx, mut rx) = mpsc::unbounded_channel::<StreamMsg>();
        let (abort_tx, abort_rx) = watch::channel(false);
        let shim = self.clone();
        tokio::spawn(async move {
            shim.run_responses_stream(prepared, started, tx, abort_rx)
                .await;
        });
        match rx.recv().await {
            Some(StreamMsg::Frame(first)) => {
                let body = StreamBody::new(FrameStream {
                    rx,
                    first: Some(first),
                    abort: abort_tx,
                });
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .header(header::CACHE_CONTROL, "no-cache")
                    .header("X-Accel-Buffering", "no")
                    .header(header::CONNECTION, "close")
                    .body(body.boxed())
                    .unwrap()
            }
            Some(StreamMsg::Fail(message)) => Self::backend_error(message),
            None => Self::backend_error("musegadget unreachable: stream ended".to_string()),
        }
    }

    async fn run_responses_stream(
        &self,
        mut prepared: PreparedResponse<G>,
        started: Instant,
        tx: mpsc::UnboundedSender<StreamMsg>,
        mut abort: watch::Receiver<bool>,
    ) {
        let tools_on = tools_active(&prepared.tools, &prepared.tool_choice);
        let mut sequence = 0u64;
        let mut send_event = |event: Value| {
            let frame = event_frame(sequence, event);
            sequence += 1;
            let _ = tx.send(StreamMsg::Frame(Bytes::from(frame)));
        };
        send_event(json!({
            "type": "response.created",
            "response": Self::response_value(&prepared, "in_progress", Vec::new(), None),
        }));
        send_event(json!({
            "type": "response.in_progress",
            "response": Self::response_value(&prepared, "in_progress", Vec::new(), None),
        }));
        let message_id = opaque_id("msg");
        if !tools_on {
            send_event(json!({
                "type": "response.output_item.added",
                "output_index": 0,
                "item": {
                    "id": message_id,
                    "type": "message",
                    "status": "in_progress",
                    "role": "assistant",
                    "content": [],
                },
            }));
            send_event(json!({
                "type": "response.content_part.added",
                "item_id": message_id,
                "output_index": 0,
                "content_index": 0,
                "part": {"type": "output_text", "text": "", "annotations": []},
            }));
        }

        // Subscribe before the send, in registry order,
        // so live deltas land while the wait runs.
        let (ready_tx, ready_rx) = watch::channel(false);
        let (stop_tx, stop_rx) = watch::channel(false);
        let mut events_rx = None;
        for candidate in candidates(Operation::TurnEvents, prepared.session_id.is_none()) {
            if candidate.adapter == Adapter::Web && !self.client.web_configured() {
                continue;
            }
            if let Some(rx) = self.client.events(
                candidate.adapter,
                prepared.session_id.as_deref(),
                Some(ready_tx.clone()),
                Some(stop_rx.clone()),
            ) {
                events_rx = Some(rx);
                break;
            }
        }
        if events_rx.is_some() {
            let mut ready = ready_rx;
            let _ = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if *ready.borrow() {
                        break;
                    }
                    if ready.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await;
        }

        let wait_s = match self.config.reply_wait_s {
            0 => MAX_WAIT_S,
            wait => wait.min(MAX_WAIT_S),
        };
        let shim = self.clone();
        let prompt = prepared.prompt.clone();
        let session_id = prepared.session_id.clone();
        let image = prepared.image.clone();
        let mut sender = tokio::spawn(async move {
            shim.ask_turn_result(prompt, session_id, Some(wait_s), started, image)
                .await
        });
        let mut translator = StreamTranslator::new();
        let bound = self.stream_bound() + STREAM_DRAIN_SLACK;
        let deadline = tokio::time::sleep(bound);
        tokio::pin!(deadline);
        let outcome: Result<String, String> = loop {
            tokio::select! {
                result = &mut sender => {
                    break match result {
                        Ok(outcome) => outcome,
                        Err(_) => Err("musegadget unreachable: send task ended".to_string()),
                    };
                }
                item = async {
                    match &mut events_rx {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match item {
                        Some(Ok(SocketItem::Event(event))) => {
                            let delta = translator.feed(&event);
                            if !tools_on && !delta.is_empty() {
                                send_event(json!({
                                    "type": "response.output_text.delta",
                                    "item_id": message_id,
                                    "output_index": 0,
                                    "content_index": 0,
                                    "delta": delta,
                                }));
                            }
                        }
                        Some(Ok(SocketItem::Result(_))) | None => {
                            events_rx = None;
                        }
                        Some(Err(_)) => {
                            // The wait send still decides the
                            // outcome; deltas already sent stand.
                            events_rx = None;
                        }
                    }
                }
                _ = &mut deadline => {
                    sender.abort();
                    break Err(format!(
                        "stream timed out after {}s without a reply",
                        bound.as_secs()
                    ));
                }
                _ = abort.changed() => {
                    sender.abort();
                    let _ = stop_tx.send(true);
                    self.client.cancel(prepared.session_id.as_deref());
                    if let Some(guard) = &mut prepared.volatile {
                        guard.close().await;
                    }
                    return;
                }
            }
        };
        let _ = stop_tx.send(true);
        let content = match outcome {
            Ok(content) => content,
            Err(message) => {
                self.drop_dead_conversation(&prepared, &message);
                self.discard_new_conversation(&prepared).await;
                let error = json!({"code": "backend_error", "message": message});
                send_event(json!({
                    "type": "response.failed",
                    "response": Self::response_value(
                        &prepared,
                        "failed",
                        Vec::new(),
                        Some(error),
                    ),
                }));
                if let Some(guard) = &mut prepared.volatile {
                    guard.close().await;
                }
                return;
            }
        };
        let output: Vec<Value> = if tools_on {
            let (calls, content) = self
                .tool_calls_with_retry(
                    content,
                    prepared.session_id.clone(),
                    &prepared.tools,
                    started,
                )
                .await;
            match calls {
                Some(calls) => {
                    let items: Vec<Value> = calls.iter().map(function_call_item).collect();
                    for (index, item) in items.iter().enumerate() {
                        send_event(json!({
                            "type": "response.output_item.added",
                            "output_index": index,
                            "item": item,
                        }));
                        send_event(json!({
                            "type": "response.output_item.done",
                            "output_index": index,
                            "item": item,
                        }));
                    }
                    items
                }
                None => {
                    let item = json!({
                        "id": message_id,
                        "type": "message",
                        "status": "completed",
                        "role": "assistant",
                        "content": [{
                            "type": "output_text",
                            "text": content,
                            "annotations": [],
                        }],
                    });
                    send_event(json!({
                        "type": "response.output_item.added",
                        "output_index": 0,
                        "item": item,
                    }));
                    send_event(json!({
                        "type": "response.output_item.done",
                        "output_index": 0,
                        "item": item,
                    }));
                    vec![item]
                }
            }
        } else {
            let mut text = translator.accumulated.clone();
            if text.is_empty() {
                text = content.clone();
                if !text.is_empty() {
                    send_event(json!({
                        "type": "response.output_text.delta",
                        "item_id": message_id,
                        "output_index": 0,
                        "content_index": 0,
                        "delta": text,
                    }));
                }
            } else if content.starts_with(&text) && content.len() > text.len() {
                let suffix = content[text.len()..].to_string();
                send_event(json!({
                    "type": "response.output_text.delta",
                    "item_id": message_id,
                    "output_index": 0,
                    "content_index": 0,
                    "delta": suffix,
                }));
                text = content.clone();
            }
            let item = json!({
                "id": message_id,
                "type": "message",
                "status": "completed",
                "role": "assistant",
                "content": [{
                    "type": "output_text",
                    "text": text,
                    "annotations": [],
                }],
            });
            send_event(json!({
                "type": "response.output_text.done",
                "item_id": message_id,
                "output_index": 0,
                "content_index": 0,
                "text": text,
            }));
            send_event(json!({
                "type": "response.content_part.done",
                "item_id": message_id,
                "output_index": 0,
                "content_index": 0,
                "part": {"type": "output_text", "text": text, "annotations": []},
            }));
            send_event(json!({
                "type": "response.output_item.done",
                "output_index": 0,
                "item": item,
            }));
            vec![item]
        };
        self.finish_response_success(&prepared);
        send_event(json!({
            "type": "response.completed",
            "response": Self::response_value(&prepared, "completed", output, None),
        }));
        if let Some(guard) = &mut prepared.volatile {
            guard.close().await;
        }
        log(&format!(
            "responses stream ok in {:.1}s model={} conversation={}",
            started.elapsed().as_secs_f32(),
            prepared.model,
            prepared
                .record
                .as_ref()
                .map(|record| record.id.as_str())
                .unwrap_or("-"),
        ));
    }

    /// The audio speech endpoint: OpenAI shape in, raw
    /// audio bytes out. Auth and model resolution match
    /// completions exactly. The model choice starts no
    /// session and changes nothing: the speak text reaches
    /// no chat, so volatile, title, and session models all
    /// serve identically. `voice` and `speed` are accepted
    /// and ignored: the backend speaks with the configured
    /// Muse voice at its own pace.
    async fn post_speech(&self, req: Request<Incoming>) -> HttpResponse {
        let scope = match self.auth_scope(&req) {
            Ok(scope) => scope,
            Err(response) => return *response,
        };
        let body = match read_json_object(req).await {
            Ok(body) => body,
            Err(response) => return *response,
        };
        let body = &body;
        let input = match body.get("input").and_then(Value::as_str) {
            Some(input) if !input.trim().is_empty() => input,
            _ => {
                return invalid_request(
                    "input must be a non-empty string",
                    "input",
                    "invalid_input",
                );
            }
        };
        if input.chars().count() > MAX_SPEECH_INPUT_CHARS {
            return invalid_request(
                &format!("input exceeds {MAX_SPEECH_INPUT_CHARS} characters"),
                "input",
                "input_too_long",
            );
        }
        // mp3 is the default; pcm maps to the gadget pcm16
        // stream. Every other OpenAI format is a named 400:
        // the backend produces these two only.
        let format = match body.get("response_format") {
            None | Some(Value::Null) => "mp3",
            Some(Value::String(value)) if value.eq_ignore_ascii_case("mp3") => "mp3",
            Some(Value::String(value)) if value.eq_ignore_ascii_case("pcm") => "pcm16",
            Some(Value::String(value)) if value.len() <= 32 => {
                return invalid_request(
                    &format!("response_format `{value}` is not supported: use mp3 or pcm"),
                    "response_format",
                    "unsupported_response_format",
                );
            }
            Some(_) => {
                return invalid_request(
                    "response_format is not supported: use mp3 or pcm",
                    "response_format",
                    "unsupported_response_format",
                );
            }
        };
        let model = match self.resolve_model(body, &scope) {
            Ok(model) => model,
            Err(response) => return *response,
        };
        match self.client.speak(input, format).await {
            Ok(audio) => {
                log(&format!(
                    "speech model={model} format={format} input_chars={} audio_bytes={}",
                    input.chars().count(),
                    audio.bytes.len(),
                ));
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, audio.content_type)
                    .body(Full::new(Bytes::from(audio.bytes)).boxed())
                    .unwrap()
            }
            Err(err) => json_response(StatusCode::BAD_GATEWAY, &json!({"error": {"message": err}})),
        }
    }

    /// The images generations endpoint: OpenAI shape in,
    /// a `data` array of `b64_json` images out. Auth and
    /// model resolution match completions exactly.
    /// Generation always runs in a fresh volatile session,
    /// deleted after the harvest, whatever channel the
    /// model binds to: the bound session never sees a
    /// generation turn. `n` and `size` are conveyed in
    /// the prompt as requests, not guarantees. `url` is a
    /// named 400: no retention store stands behind this
    /// surface. `quality`, `style`, `background`,
    /// `output_format`, `moderation`, and `user` are
    /// accepted and ignored.
    async fn post_images(&self, req: Request<Incoming>) -> HttpResponse {
        let started = Instant::now();
        let scope = match self.auth_scope(&req) {
            Ok(scope) => scope,
            Err(response) => return *response,
        };
        let body = match read_json_object(req).await {
            Ok(body) => body,
            Err(response) => return *response,
        };
        let fields = match validate_image_fields(
            body.get("prompt").and_then(Value::as_str),
            json_count_field(body.get("n")).as_deref(),
            json_string_field(body.get("size")).as_deref(),
            json_string_field(body.get("response_format")).as_deref(),
        ) {
            Ok(fields) => fields,
            Err(response) => return *response,
        };
        let model = match self.resolve_model(&body, &scope) {
            Ok(model) => model,
            Err(response) => return *response,
        };
        let instruction = self.with_model_prompt(
            &model,
            generation_prompt(&fields.prompt, fields.count, fields.size.as_deref()),
        );
        self.run_image_turn("images", &model, instruction, &fields, &[], started)
            .await
    }

    /// The images edits endpoint: OpenAI multipart shape
    /// in, a `data` array of `b64_json` images out. Auth
    /// and model resolution match generations exactly.
    /// Each reference and the mask stage through the web
    /// adapter under a unique path and delete after the
    /// request; the edit always runs in a fresh volatile
    /// session, deleted after the harvest. `n`, `size`,
    /// and the mask are conveyed in the prompt as
    /// requests, not guarantees. `url` is a named 400, as
    /// on generations. `quality`, `background`,
    /// `output_format`, `input_fidelity`, `moderation`,
    /// and `user` are accepted and ignored.
    async fn post_image_edits(&self, req: Request<Incoming>) -> HttpResponse {
        let started = Instant::now();
        let scope = match self.auth_scope(&req) {
            Ok(scope) => scope,
            Err(response) => return *response,
        };
        let content_type = req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let body = match read_bounded_body(req, MAX_EDIT_BODY_BYTES, "image").await {
            Ok(body) => body,
            Err(response) => return *response,
        };
        let form = match parse_multipart(
            &content_type,
            body,
            MAX_IMAGE_FILE_BYTES,
            MAX_EDIT_BODY_BYTES,
        )
        .await
        {
            Ok(form) => form,
            Err(err) => {
                return invalid_request(&err.message, err.param, err.code);
            }
        };
        let text_field = |name: &str| {
            form.iter()
                .find(|field| field.name == name && field.filename.is_none())
                .and_then(|field| field.text())
        };
        let references: Vec<&crate::images::MultipartField> = form
            .iter()
            .filter(|field| field.name == "image" || field.name == "image[]")
            .collect();
        let masks: Vec<&crate::images::MultipartField> =
            form.iter().filter(|field| field.name == "mask").collect();
        if references.is_empty() || references.len() > MAX_IMAGE_REFERENCES {
            return invalid_request(
                &format!("image must carry 1 to {MAX_IMAGE_REFERENCES} files"),
                "image",
                "invalid_image",
            );
        }
        if masks.len() > 1 {
            return invalid_request("mask must carry at most one file", "mask", "invalid_mask");
        }
        // Every file validates before anything stages:
        // supported format by magic bytes, file bound.
        let mut files: Vec<(&[u8], &'static str, bool)> = Vec::new();
        for (field, is_mask) in references
            .iter()
            .map(|field| (*field, false))
            .chain(masks.iter().map(|field| (*field, true)))
        {
            let param = if is_mask { "mask" } else { "image" };
            if field.data.len() > MAX_IMAGE_FILE_BYTES {
                return invalid_request(
                    &format!("{param} file exceeds {MAX_IMAGE_FILE_BYTES} bytes"),
                    param,
                    "image_too_large",
                );
            }
            match image_extension(&field.data) {
                Some(extension) => files.push((&field.data, extension, is_mask)),
                None => {
                    return invalid_request(
                        &format!("{param} file must be a PNG, JPEG, GIF, or WebP image"),
                        param,
                        "invalid_image",
                    );
                }
            }
        }
        let fields = match validate_image_fields(
            text_field("prompt"),
            text_field("n"),
            text_field("size"),
            text_field("response_format"),
        ) {
            Ok(fields) => fields,
            Err(response) => return *response,
        };
        let mut model_body = serde_json::Map::new();
        if let Some(model) = text_field("model") {
            model_body.insert("model".to_string(), Value::String(model.to_string()));
        }
        let model = match self.resolve_model(&model_body, &scope) {
            Ok(model) => model,
            Err(response) => return *response,
        };
        // Stage every file before the session starts. A
        // staging failure deletes what staged and sends
        // no turn: the missing web credential fails here
        // with its explicit error.
        let mut staged: Vec<String> = Vec::new();
        let mut mask_path: Option<String> = None;
        for (bytes, extension, is_mask) in &files {
            match self.client.stage_reference(bytes, extension).await {
                Ok(path) => {
                    if *is_mask {
                        mask_path = Some(path.clone());
                    }
                    staged.push(path);
                }
                Err(err) => {
                    for path in &staged {
                        self.client.delete_staged(path).await;
                    }
                    return json_response(
                        StatusCode::BAD_GATEWAY,
                        &json!({"error": {"message": err}}),
                    );
                }
            }
        }
        let reference_paths: Vec<String> = staged
            .iter()
            .filter(|path| Some(*path) != mask_path.as_ref())
            .cloned()
            .collect();
        let instruction = self.with_model_prompt(
            &model,
            edit_prompt(
                &fields.prompt,
                fields.count,
                fields.size.as_deref(),
                &reference_paths,
                mask_path.as_deref(),
            ),
        );
        let response = self
            .run_image_turn(
                "image edits",
                &model,
                instruction,
                &fields,
                &staged,
                started,
            )
            .await;
        for path in &staged {
            self.client.delete_staged(path).await;
        }
        response
    }

    /// The classifier decisions endpoint: the Decisions
    /// shape in, typed answers with probabilities out.
    /// The `model` field names a declared decision
    /// model, authorized against token scope; with no
    /// decision model declared, one implicit volatile
    /// decision model serves through model resolution.
    /// A volatile decision model runs each request in a
    /// fresh session deleted after it. A main, UUID, or
    /// title decision model runs in that shared session:
    /// turns serialize per session identity, held
    /// through correction turns, and the session is
    /// never deleted. A shared session keeps the state
    /// in its transcript; the operator chose that
    /// isolation trade.
    /// One turn answers the whole batch. A reply that
    /// does not validate gets at most two correction
    /// turns for the failed questions only, then a named
    /// 502 with no partial answers. One deadline bounds
    /// the whole request. `session_id` and `user` are
    /// accepted and ignored.
    async fn post_decisions(&self, req: Request<Incoming>) -> HttpResponse {
        let started = Instant::now();
        let scope = match self.auth_scope(&req) {
            Ok(scope) => scope,
            Err(response) => return *response,
        };
        let bytes = match read_bounded_body(req, MAX_DECISIONS_BODY_BYTES, "body").await {
            Ok(bytes) => bytes,
            Err(response) => return *response,
        };
        let body: Value = if bytes.is_empty() {
            Value::Object(Default::default())
        } else {
            match serde_json::from_slice(&bytes) {
                Ok(body) => body,
                Err(_) => return Self::decision_error(Self::invalid_json_error()),
            }
        };
        let Value::Object(body) = body else {
            return Self::decision_error(Self::invalid_json_error());
        };
        // Validation completes before any session starts,
        // so a malformed request costs no turn.
        let request = match parse_request(&body) {
            Ok(request) => request,
            Err(error) => return Self::decision_error(error),
        };
        // Authorization completes before any session
        // starts too: a denied token starts nothing.
        let resolved = match self.resolve_dm(&body, &scope) {
            Ok(resolved) => resolved,
            Err(response) => return *response,
        };
        let model = resolved.name.clone();
        let (noul, choice, score) = request.counts();
        let instruction = Self::with_prompt(resolved.prompt.clone(), classifier_prompt(&request));
        let deadline = started + self.config.decisions_timeout;
        let timeout = || {
            log(&format!(
                "decisions timeout model={model} noul={noul} choice={choice} \
                 score={score} in {:.1}s",
                started.elapsed().as_secs_f32(),
            ));
            Self::decision_error(Self::decisions_timeout_error())
        };
        // Resolve the decision model session. Volatile
        // creation and title resolution run on their own
        // task under the deadline. A volatile start that
        // lands past the deadline deletes through a
        // watcher and no turn is sent. Without a web
        // credential both fail with the explicit
        // missing-credential error: the gadget credential
        // cannot create or resolve sessions. Main and a
        // configured UUID need no lifecycle call, so the
        // gadget candidate serves them. Shared sessions
        // serialize on the lock of their session
        // identity, so two decision models bound to one
        // session serialize and different sessions run
        // in parallel.
        let acquire = |identity: String| {
            let lock = self.dm_lock(&identity);
            async move { tokio::time::timeout_at(deadline.into(), lock.lock_owned()).await }
        };
        let mut guard: Option<VolatileGuard<G>> = None;
        let mut dm_guard: Option<tokio::sync::OwnedMutexGuard<()>> = None;
        let session_id: Option<String> = match &resolved.channel {
            DmChannel::Volatile => {
                let client = self.client.clone();
                let create_model = model.clone();
                let mut create =
                    tokio::spawn(async move { client.create_decisions(&create_model).await });
                match tokio::time::timeout_at(deadline.into(), &mut create).await {
                    Ok(Ok(Ok(session_id))) => {
                        guard = Some(VolatileGuard {
                            client: self.client.clone(),
                            session_id: Some(session_id.clone()),
                            strategy: CloseStrategy::Delete,
                        });
                        Some(session_id)
                    }
                    Ok(Ok(Err(message))) => {
                        return Self::decision_error(Self::decisions_backend_error(message));
                    }
                    Ok(Err(_)) => {
                        return Self::decision_error(Self::decisions_backend_error(
                            "classifier session creation failed".to_string(),
                        ));
                    }
                    Err(_) => {
                        let client = self.client.clone();
                        tokio::spawn(async move {
                            if let Ok(Ok(session_id)) = create.await {
                                client
                                    .close_volatile(&session_id, CloseStrategy::Delete)
                                    .await;
                            }
                        });
                        return timeout();
                    }
                }
            }
            DmChannel::Main => {
                match acquire("main".to_string()).await {
                    Ok(guard) => dm_guard = Some(guard),
                    Err(_) => return timeout(),
                }
                None
            }
            DmChannel::Session(uuid) => {
                match acquire(uuid.clone()).await {
                    Ok(guard) => dm_guard = Some(guard),
                    Err(_) => return timeout(),
                }
                Some(uuid.clone())
            }
            DmChannel::Title(title) => {
                // Resolution serializes per title, so
                // concurrent first requests create one
                // session; the turn then serializes on
                // the resolved session identity, shared
                // with any decision model bound to that
                // session by UUID.
                let resolve_guard = match acquire(format!("title:{title}")).await {
                    Ok(guard) => guard,
                    Err(_) => return timeout(),
                };
                let client = self.client.clone();
                let title = title.clone();
                let mut resolve = tokio::spawn(async move { client.resolve_title(&title).await });
                let session_id = match tokio::time::timeout_at(deadline.into(), &mut resolve).await
                {
                    Ok(Ok(Ok(session_id))) => session_id,
                    Ok(Ok(Err(message))) => {
                        return Self::decision_error(Self::decisions_backend_error(message));
                    }
                    Ok(Err(_)) => {
                        return Self::decision_error(Self::decisions_backend_error(
                            "classifier session resolution failed".to_string(),
                        ));
                    }
                    Err(_) => return timeout(),
                };
                drop(resolve_guard);
                match acquire(session_id.clone()).await {
                    Ok(guard) => dm_guard = Some(guard),
                    Err(_) => return timeout(),
                }
                Some(session_id)
            }
        };
        let outcome = tokio::time::timeout_at(
            deadline.into(),
            self.run_decisions(session_id.as_deref(), instruction, &request, started),
        )
        .await;
        if let Some(guard) = &mut guard {
            guard.close().await;
        }
        drop(dm_guard);
        let latency_ms = started.elapsed().as_millis() as u64;
        match outcome {
            Ok(Ok((answers, corrections))) => {
                log(&format!(
                    "decisions model={model} noul={noul} choice={choice} \
                     score={score} corrections={corrections} in {:.1}s",
                    started.elapsed().as_secs_f32(),
                ));
                json_response(
                    StatusCode::OK,
                    &json!({
                        "id": opaque_id("dec"),
                        "model": model,
                        "answers": answers,
                        "usage": {
                            "prompt_tokens": 0,
                            "completion_tokens": 0,
                            "input_tokens": 0,
                            "output_tokens": 0,
                            "total_tokens": 0,
                            "cost": 0,
                        },
                        "latency_ms": latency_ms,
                    }),
                )
            }
            Ok(Err((error, corrections))) => {
                log(&format!(
                    "decisions failed model={model} noul={noul} choice={choice} \
                     score={score} corrections={corrections} code={} in {:.1}s",
                    error.code,
                    started.elapsed().as_secs_f32(),
                ));
                Self::decision_error(error)
            }
            Err(_) => {
                log(&format!(
                    "decisions timeout model={model} noul={noul} choice={choice} \
                     score={score} in {:.1}s",
                    started.elapsed().as_secs_f32(),
                ));
                Self::decision_error(Self::decisions_timeout_error())
            }
        }
    }

    /// One decision run inside its deadline, in the
    /// channel session the handler resolved: send the
    /// batch turn, validate, and correct the failed
    /// questions at most twice. The handler owns the
    /// volatile delete and the shared-channel lock.
    async fn run_decisions(
        &self,
        session_id: Option<&str>,
        instruction: String,
        request: &DecisionRequest,
        started: Instant,
    ) -> Result<(Value, usize), (DecisionError, usize)> {
        let backend = |message: String, corrections: usize| {
            (Self::decisions_backend_error(message), corrections)
        };
        let mut answers: HashMap<String, crate::decisions::Answer> = HashMap::new();
        let mut pending: Vec<&crate::decisions::Question> = request.questions.iter().collect();
        let mut prompt = instruction;
        for corrections in 0..=2usize {
            // The turn wait never outlives the deadline.
            let remaining =
                (started + self.config.decisions_timeout).saturating_duration_since(Instant::now());
            let wait_s = match self.config.reply_wait_s {
                0 => MAX_WAIT_S,
                wait => wait.min(MAX_WAIT_S),
            }
            .min(remaining.as_secs().saturating_add(1).max(1));
            let content = match self
                .ask_turn_result(
                    prompt,
                    session_id.map(str::to_string),
                    Some(wait_s),
                    started,
                    None,
                )
                .await
            {
                Ok(content) => content,
                Err(message) => return Err(backend(message, corrections)),
            };
            let validation = validate_reply(&content, &pending);
            answers.extend(validation.answers);
            if validation.defects.is_empty() {
                return Ok((answers_value(request, &answers), corrections));
            }
            if corrections == 2 {
                break;
            }
            pending = request
                .questions
                .iter()
                .filter(|question| {
                    validation
                        .defects
                        .iter()
                        .any(|(alias, _)| *alias == question.alias)
                })
                .collect();
            prompt = correction_prompt(request, &validation.defects);
        }
        Err((
            DecisionError {
                status: 502,
                message: "classifier output did not validate after two \
                          correction turns"
                    .to_string(),
                param: None,
                code: "classifier_invalid_output",
            },
            2,
        ))
    }

    /// The backend failure of the decisions surface:
    /// a named 502 carrying the backend message, the
    /// explicit missing-credential error included.
    fn decisions_backend_error(message: String) -> DecisionError {
        DecisionError {
            status: 502,
            message,
            param: None,
            code: "backend_error",
        }
    }

    /// The deadline error of the decisions surface.
    fn decisions_timeout_error() -> DecisionError {
        DecisionError {
            status: 504,
            message: "classifier request timed out".to_string(),
            param: None,
            code: "classifier_timeout",
        }
    }

    /// One decisions error in the OpenAI error shape.
    fn decision_error(error: DecisionError) -> HttpResponse {
        let status = StatusCode::from_u16(error.status).unwrap_or(StatusCode::BAD_GATEWAY);
        json_response(status, &error.to_value())
    }

    /// The invalid-JSON error of the decisions surface,
    /// in the same named shape as its other errors.
    fn invalid_json_error() -> DecisionError {
        DecisionError {
            status: 400,
            message: "invalid JSON body".to_string(),
            param: None,
            code: "invalid_json",
        }
    }

    /// A declared model prompt precedes the image
    /// instruction, as on completions.
    fn with_model_prompt(&self, model: &str, instruction: String) -> String {
        Self::with_prompt(self.declared_prompt(model), instruction)
    }

    /// A declared prompt precedes the instruction as a
    /// system line. No prompt leaves it unchanged.
    fn with_prompt(prompt: Option<String>, instruction: String) -> String {
        match prompt {
            Some(custom) => format!("system: {custom}\n\n{instruction}"),
            None => instruction,
        }
    }

    /// One image turn in a fresh volatile session,
    /// deleted after the harvest on every exit, whatever
    /// channel the model binds to. The harvest excludes
    /// the staged reference paths of an edit. Without a
    /// web credential creation fails explicitly and no
    /// turn is sent: the harvest needs the web adapter.
    async fn run_image_turn(
        &self,
        label: &str,
        model: &str,
        instruction: String,
        fields: &ImageFields,
        exclude: &[String],
        started: Instant,
    ) -> HttpResponse {
        let session_id = match self
            .client
            .create_volatile(model, CloseStrategy::Delete)
            .await
        {
            Ok(session_id) => session_id,
            Err(err) => {
                return json_response(StatusCode::BAD_GATEWAY, &json!({"error": {"message": err}}));
            }
        };
        let mut guard = VolatileGuard {
            client: self.client.clone(),
            session_id: Some(session_id.clone()),
            strategy: CloseStrategy::Delete,
        };
        let wait_s = match self.config.reply_wait_s {
            0 => MAX_WAIT_S,
            wait => wait.min(MAX_WAIT_S),
        };
        let turn = self
            .ask_turn_content(
                instruction,
                Some(session_id.clone()),
                Some(wait_s),
                started,
                None,
            )
            .await;
        let outcome = match turn {
            Ok(_) => {
                self.client
                    .harvest_images_excluding(&session_id, fields.count as usize, exclude)
                    .await
            }
            Err(response) => {
                guard.close().await;
                return *response;
            }
        };
        guard.close().await;
        match outcome {
            Ok(images) => {
                use base64::Engine;
                let total: usize = images.iter().map(Vec::len).sum();
                log(&format!(
                    "{label} model={model} n={} size={} prompt_chars={} \
                     images={} bytes={total} in {:.1}s",
                    fields.count,
                    fields.size.as_deref().unwrap_or("-"),
                    fields.prompt.chars().count(),
                    images.len(),
                    started.elapsed().as_secs_f32(),
                ));
                let created = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                json_response(
                    StatusCode::OK,
                    &json!({
                        "created": created,
                        "data": images.iter().map(|bytes| json!({
                            "b64_json": base64::engine::general_purpose::STANDARD
                                .encode(bytes),
                        })).collect::<Vec<Value>>(),
                    }),
                )
            }
            Err(err) => json_response(StatusCode::BAD_GATEWAY, &json!({"error": {"message": err}})),
        }
    }

    /// The videos create endpoint: the Sora async job
    /// form. Multipart is the Sora form; a JSON body
    /// carries the same fields minus the reference
    /// file. Auth and model resolution match
    /// completions exactly. The job records queued,
    /// the generation runs on a spawned task in a
    /// fresh volatile session deleted after the
    /// harvest, and the answer is the job object.
    /// `seconds` and `size` ride the prompt as
    /// requests, not guarantees. Without a web
    /// credential create fails explicitly before a
    /// record exists.
    async fn post_videos(&self, req: Request<Incoming>) -> HttpResponse {
        let (scope, owner) = match self.auth_identity(&req) {
            Ok(identity) => identity,
            Err(response) => return *response,
        };
        let content_type = req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        // One field set from either body form. The
        // reference file rides multipart only.
        let model_field: Option<String>;
        let prompt_field: Option<String>;
        let seconds_field: Option<String>;
        let size_field: Option<String>;
        let mut reference: Option<(Vec<u8>, &'static str)> = None;
        if content_type.starts_with("multipart/form-data") {
            let body = match read_bounded_body(req, MAX_VIDEO_BODY_BYTES, "input_reference").await {
                Ok(body) => body,
                Err(response) => return *response,
            };
            let form = match parse_multipart(
                &content_type,
                body,
                MAX_IMAGE_FILE_BYTES,
                MAX_VIDEO_BODY_BYTES,
            )
            .await
            {
                Ok(form) => form,
                Err(err) => {
                    // The multipart parser names image
                    // parameters; this surface names its
                    // own file field.
                    let param = if err.param == "image" {
                        "input_reference"
                    } else {
                        err.param
                    };
                    return invalid_request(&err.message, param, err.code);
                }
            };
            let text_field = |name: &str| {
                form.iter()
                    .find(|field| field.name == name && field.filename.is_none())
                    .and_then(|field| field.text())
                    .map(str::to_string)
            };
            model_field = text_field("model");
            prompt_field = text_field("prompt");
            seconds_field = text_field("seconds");
            size_field = text_field("size");
            let references: Vec<&crate::images::MultipartField> = form
                .iter()
                .filter(|field| field.name == "input_reference")
                .collect();
            if references.len() > 1 {
                return invalid_request(
                    "input_reference must carry at most one file",
                    "input_reference",
                    "invalid_input_reference",
                );
            }
            if let Some(field) = references.first() {
                if field.filename.is_none() {
                    return invalid_request(
                        "input_reference must be an image file",
                        "input_reference",
                        "invalid_input_reference",
                    );
                }
                if field.data.len() > MAX_IMAGE_FILE_BYTES {
                    return invalid_request(
                        &format!("input_reference file exceeds {MAX_IMAGE_FILE_BYTES} bytes"),
                        "input_reference",
                        "input_reference_too_large",
                    );
                }
                match image_extension(&field.data) {
                    Some(extension) => reference = Some((field.data.clone(), extension)),
                    None => {
                        return invalid_request(
                            "input_reference file must be a PNG, JPEG, GIF, or WebP image",
                            "input_reference",
                            "invalid_input_reference",
                        );
                    }
                }
            }
        } else {
            let body = match read_json_object(req).await {
                Ok(body) => body,
                Err(response) => return *response,
            };
            if body
                .get("input_reference")
                .is_some_and(|value| !value.is_null())
            {
                return invalid_request(
                    "input_reference rides the multipart form, not JSON",
                    "input_reference",
                    "invalid_input_reference",
                );
            }
            model_field = json_string_field(body.get("model"));
            prompt_field = match body.get("prompt") {
                None | Some(Value::Null) => None,
                Some(Value::String(text)) => Some(text.clone()),
                Some(_) => {
                    return invalid_request(
                        "prompt must be a non-empty string",
                        "prompt",
                        "invalid_prompt",
                    );
                }
            };
            seconds_field = match body.get("seconds") {
                None | Some(Value::Null) => None,
                Some(Value::String(text)) => Some(text.clone()),
                Some(value) => Some(
                    value
                        .as_u64()
                        .map(|seconds| seconds.to_string())
                        .unwrap_or_else(|| "\u{1}invalid".to_string()),
                ),
            };
            size_field = json_string_field(body.get("size"));
        }
        let fields = match validate_video_fields(
            prompt_field.as_deref(),
            seconds_field.as_deref(),
            size_field.as_deref(),
        ) {
            Ok(fields) => fields,
            Err(response) => return *response,
        };
        let mut model_body = serde_json::Map::new();
        if let Some(model) = model_field {
            model_body.insert("model".to_string(), Value::String(model));
        }
        let model = match self.resolve_model(&model_body, &scope) {
            Ok(model) => model,
            Err(response) => return *response,
        };
        if let Err(err) = self.client.require_web(Operation::MediaHarvest) {
            return json_response(StatusCode::BAD_GATEWAY, &json!({"error": {"message": err}}));
        }
        let job = match self.videos.create(
            &owner,
            &model,
            &fields.prompt,
            &fields.seconds,
            &fields.size,
        ) {
            Ok(job) => job,
            Err(error) => return Self::responses_error(error),
        };
        let object = job.lock().unwrap().object();
        log(&format!(
            "videos job created job={} model={model} seconds={} size={} prompt_chars={}",
            object["id"].as_str().unwrap_or_default(),
            fields.seconds,
            fields.size,
            fields.prompt.chars().count(),
        ));
        let shim = self.clone();
        tokio::spawn(async move {
            shim.run_video_job(job, fields, reference).await;
        });
        json_response(StatusCode::OK, &object)
    }

    /// One video job on its task: stage the reference,
    /// run one turn in a fresh volatile session,
    /// harvest the video to the job deadline, store
    /// the bytes, and delete the session and the
    /// staged file on every exit. Client delete marks
    /// the job cancelled; the task stops at its next
    /// check and still closes the session.
    async fn run_video_job(
        &self,
        job: SharedJob,
        fields: VideoFields,
        reference: Option<(Vec<u8>, &'static str)>,
    ) {
        let started = Instant::now();
        let deadline = started + Duration::from_secs(JOB_DEADLINE_SECS);
        let (job_id, model) = {
            let job = job.lock().unwrap();
            (job.id.clone(), job.model.clone())
        };
        self.videos.mark_in_progress(&job);
        let mut staged: Option<String> = None;
        let outcome = self
            .video_job_inner(&job, &model, &fields, reference, deadline, &mut staged)
            .await;
        if let Some(path) = &staged {
            self.client.delete_staged(path).await;
        }
        match outcome {
            Ok((bytes, mime)) => {
                let total = bytes.len();
                if self.videos.complete(&job, bytes, mime) {
                    log(&format!(
                        "videos job completed job={job_id} model={model} bytes={total} in {:.1}s",
                        started.elapsed().as_secs_f32(),
                    ));
                } else if !is_cancelled(&job) {
                    self.videos.fail(
                        &job,
                        "video_too_large",
                        "the finished video does not fit the job store".to_string(),
                    );
                    log(&format!(
                        "videos job failed job={job_id} model={model} code=video_too_large"
                    ));
                }
            }
            Err((code, message)) => {
                if !is_cancelled(&job) {
                    self.videos.fail(&job, code, message);
                    log(&format!(
                        "videos job failed job={job_id} model={model} code={code} in {:.1}s",
                        started.elapsed().as_secs_f32(),
                    ));
                }
            }
        }
    }

    async fn video_job_inner(
        &self,
        job: &SharedJob,
        model: &str,
        fields: &VideoFields,
        reference: Option<(Vec<u8>, &'static str)>,
        deadline: Instant,
        staged: &mut Option<String>,
    ) -> Result<(Vec<u8>, String), (&'static str, String)> {
        if let Some((bytes, extension)) = &reference {
            let path = self
                .client
                .stage_reference(bytes, extension)
                .await
                .map_err(|err| ("video_generation_failed", err))?;
            *staged = Some(path);
        }
        if is_cancelled(job) {
            return Err(("video_generation_failed", "job deleted".to_string()));
        }
        let session_id = self
            .client
            .create_volatile(model, CloseStrategy::Delete)
            .await
            .map_err(|err| ("video_generation_failed", err))?;
        *job.lock().unwrap().session_id.lock().unwrap() = Some(session_id.clone());
        let mut guard = VolatileGuard {
            client: self.client.clone(),
            session_id: Some(session_id.clone()),
            strategy: CloseStrategy::Delete,
        };
        let instruction = self.with_model_prompt(
            model,
            video_prompt(
                &fields.prompt,
                &fields.seconds,
                &fields.size,
                staged.as_deref(),
            ),
        );
        let wait_s = match self.config.reply_wait_s {
            0 => MAX_WAIT_S,
            wait => wait.min(MAX_WAIT_S),
        };
        let remaining = deadline.saturating_duration_since(Instant::now()).as_secs();
        let turn_started = Instant::now();
        let turn = self
            .ask_turn_result(
                instruction,
                Some(session_id.clone()),
                Some(wait_s.min(remaining.max(1))),
                turn_started,
                None,
            )
            .await;
        // A turn that fails inside the wait bound is a
        // refusal and fails the job. A turn that runs
        // past the wait bound may still finish: the
        // harvest keeps polling history to the job
        // deadline.
        if let Err(message) = turn
            && turn_started.elapsed() < Duration::from_secs(wait_s.min(remaining.max(1)))
        {
            guard.close().await;
            return Err(("video_generation_failed", message));
        }
        if is_cancelled(job) {
            guard.close().await;
            return Err(("video_generation_failed", "job deleted".to_string()));
        }
        let exclude: Vec<String> = staged.iter().cloned().collect();
        let cancelled = job.lock().unwrap().cancelled.clone();
        let outcome = self
            .client
            .harvest_video(&session_id, deadline, &exclude, &cancelled)
            .await;
        guard.close().await;
        outcome.map_err(|message| {
            let code = if message.contains("exceeds") {
                "video_too_large"
            } else if message.contains("before the job deadline") {
                "video_timeout"
            } else {
                "video_generation_failed"
            };
            (code, message)
        })
    }

    /// The videos read surface: list, poll, and
    /// content, scoped to the presenting token.
    /// Another token's job and an unknown id answer
    /// the same 404 `video_not_found`.
    fn get_videos(&self, req: &Request<Incoming>, path: &str, query: &str) -> HttpResponse {
        if path != "/v1/videos" && !path.starts_with("/v1/videos/") {
            return not_found();
        }
        let (_scope, owner) = match self.auth_identity(req) {
            Ok(identity) => identity,
            Err(response) => return *response,
        };
        if path == "/v1/videos" {
            let data: Vec<Value> = self
                .videos
                .list(&owner)
                .iter()
                .map(|job| job.lock().unwrap().object())
                .collect();
            return json_response(StatusCode::OK, &json!({"object": "list", "data": data}));
        }
        let rest = path.strip_prefix("/v1/videos/").unwrap_or_default();
        let (id, content) = match rest.strip_suffix("/content") {
            Some(id) => (id, true),
            None => (rest, false),
        };
        if id.is_empty() || id.contains('/') {
            return not_found();
        }
        let Some(job) = self.videos.get(&owner, id) else {
            return Self::video_not_found();
        };
        if !content {
            return json_response(StatusCode::OK, &job.lock().unwrap().object());
        }
        let variant = query
            .split('&')
            .find_map(|pair| pair.strip_prefix("variant="))
            .unwrap_or("video");
        if variant != "video" {
            return invalid_request(
                &format!("variant `{variant}` is not supported: use video"),
                "variant",
                "unsupported_variant",
            );
        }
        let job = job.lock().unwrap();
        match (&job.content, &job.error) {
            (Some((bytes, mime)), _) => Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime.clone())
                .header(header::CONTENT_LENGTH, bytes.len().to_string())
                .body(Full::new(Bytes::from(bytes.clone())).boxed())
                .unwrap(),
            (None, Some((_, message))) => Self::responses_error(ResponseError {
                status: 409,
                message: format!("video job failed: {message}"),
                param: None,
                code: "video_failed".to_string(),
            }),
            (None, None) => Self::responses_error(ResponseError {
                status: 409,
                message: "video job is not completed yet".to_string(),
                param: None,
                code: "video_not_ready".to_string(),
            }),
        }
    }

    /// Delete one video job: the record and its bytes
    /// leave at once, a running turn cancels best
    /// effort, and the job task still closes the
    /// volatile session.
    fn delete_video(&self, req: &Request<Incoming>, id: &str) -> HttpResponse {
        let (_scope, owner) = match self.auth_identity(req) {
            Ok(identity) => identity,
            Err(response) => return *response,
        };
        let Some(job) = self.videos.remove(&owner, id) else {
            return Self::video_not_found();
        };
        let (job_id, session_id) = {
            let job = job.lock().unwrap();
            job.cancelled
                .store(true, std::sync::atomic::Ordering::SeqCst);
            (job.id.clone(), job.session_id.lock().unwrap().clone())
        };
        self.client.cancel(session_id.as_deref());
        log(&format!("videos job deleted job={job_id}"));
        json_response(
            StatusCode::OK,
            &json!({"id": job_id, "object": "video", "deleted": true}),
        )
    }

    fn video_not_found() -> HttpResponse {
        Self::responses_error(ResponseError::new(
            404,
            "video not found",
            "id",
            "video_not_found",
        ))
    }

    fn get_models(&self, req: &Request<Incoming>) -> HttpResponse {
        let scope = match self.auth_scope(req) {
            Ok(scope) => scope,
            Err(response) => return *response,
        };
        // The default model plus the declared models,
        // flat and lowercase, filtered by token scope.
        let names = reachable_names(&self.config, &scope);
        json_response(
            StatusCode::OK,
            &json!({"object": "list", "data": model_list(&names, self.config.context_window)}),
        )
    }

    fn get_healthz(&self) -> HttpResponse {
        let ok = std::path::Path::new(&self.config.socket_path).exists();
        json_response(
            if ok {
                StatusCode::OK
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            },
            &json!({"ok": ok, "socket": self.config.socket_path}),
        )
    }

    async fn post_completions(&self, req: Request<Incoming>) -> HttpResponse {
        let started = Instant::now();
        let scope = match self.auth_scope(&req) {
            Ok(scope) => scope,
            Err(response) => return *response,
        };
        let session_header = req
            .headers()
            .get("X-Session-Id")
            .and_then(|h| h.to_str().ok())
            .map(str::to_string);
        let body = match read_json_object(req).await {
            Ok(body) => body,
            Err(response) => return *response,
        };
        let body = &body;
        let listen_only = body.get("listen_only") == Some(&Value::Bool(true));
        if listen_only && !is_truthy(body.get("stream").unwrap_or(&Value::Null)) {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({"error": {"message": "listen_only requires stream"}}),
            );
        }
        let tools = parse_tools(body);
        let tool_choice = parse_tool_choice(body);
        let tools_on = tools_active(&tools, &tool_choice);
        let messages = body.get("messages").unwrap_or(&Value::Null);
        // The Muse keeps the session history, so the shim sends
        // only the new tail: everything after the last assistant
        // message. No state is kept: the tail is the part of the
        // request the Muse has not seen yet.
        let mut prompt = build_prompt_incremental(messages);
        // The image rides with this turn: one per request, format
        // and size enforced here, before the service ever sees it.
        // It validates first, so a bad image reports its own error
        // even when the turn has no text yet.
        let image = if listen_only {
            None
        } else {
            match extract_image(messages) {
                Ok(image) => image,
                Err(message) => {
                    return json_response(
                        StatusCode::BAD_REQUEST,
                        &json!({"error": {"message": message}}),
                    );
                }
            }
        };
        // A tail that renders empty (for example an empty tool
        // result) falls back to the full history, as before, so
        // the turn still reaches the Muse.
        if prompt.is_empty() && !listen_only && image.is_none() {
            prompt = build_prompt(messages);
        }
        // An image-only turn still needs words for the service, so
        // the shim supplies the minimal text itself.
        if prompt.is_empty() && !listen_only {
            if image.is_some() {
                prompt = "user: Image uploaded".to_string();
            } else {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    &json!({"error": {"message": "no message content"}}),
                );
            }
        }
        if tools_on {
            prompt.push_str("\n\n");
            prompt.push_str(&tool_appendix(&tools, &tool_choice));
        }
        let model = match self.resolve_model(body, &scope) {
            Ok(model) => model,
            Err(response) => return *response,
        };
        // The session source is the X-Session-Id header, then the
        // session_id body field, then the user body field. It
        // routes the default model only: a declared model owns
        // its session.
        let session_source: Option<String> =
            session_header.filter(|h| !h.is_empty()).or_else(|| {
                [body.get("session_id"), body.get("user")]
                    .into_iter()
                    .flatten()
                    .find(|v| is_truthy(v))
                    .map(py_str)
            });
        let declared = self
            .config
            .models
            .iter()
            .find(|decl| decl.name == model)
            .cloned();
        let mut volatile: Option<VolatileGuard<G>> = None;
        let (session_id, custom_prompt) = if let Some(decl) = declared {
            if listen_only && matches!(decl.kind, ModelKind::Volatile(_)) {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    &json!({"error": {"message": "listen_only needs a session model"}}),
                );
            }
            let resolved = match &decl.kind {
                ModelKind::Session(uuid) => Ok(uuid.clone()),
                ModelKind::Title(title) => self.client.resolve_title(title).await,
                ModelKind::Volatile(strategy) => {
                    // The created session is empty, so the turn
                    // carries the full request history, not the
                    // incremental tail.
                    prompt = build_prompt(messages);
                    if prompt.is_empty() && image.is_some() {
                        prompt = "user: Image uploaded".to_string();
                    }
                    if tools_on {
                        prompt.push_str("\n\n");
                        prompt.push_str(&tool_appendix(&tools, &tool_choice));
                    }
                    match self.client.create_volatile(&decl.name, *strategy).await {
                        Ok(session_id) => {
                            volatile = Some(VolatileGuard {
                                client: self.client.clone(),
                                session_id: Some(session_id.clone()),
                                strategy: *strategy,
                            });
                            Ok(session_id)
                        }
                        Err(err) => Err(err),
                    }
                }
            };
            match resolved {
                Ok(session_id) => {
                    let custom = decl
                        .prompt
                        .clone()
                        .or_else(|| self.config.model_prompts.get(&decl.name).cloned());
                    (Some(session_id), custom)
                }
                Err(err) => {
                    return json_response(
                        StatusCode::BAD_GATEWAY,
                        &json!({"error": {"message": err}}),
                    );
                }
            }
        } else {
            // The default model: the session source picks
            // the session, or the main chat when there is
            // none.
            (
                session_source.as_deref().and_then(resolve_session_source),
                None,
            )
        };
        // The session for the mark_seen call: cloned before the
        // turn moves the resolved id away. A volatile session
        // closes with the request, so nothing is marked.
        let mark_session = if volatile.is_some() {
            None
        } else {
            session_id.clone()
        };
        // A declared model may carry its own prompt: the
        // per-model prompt key first, then the JSON prompt
        // map. It goes first, as a system line, ahead of
        // the request's own messages and of the tools
        // appendix.
        if let Some(custom) = &custom_prompt {
            prompt = format!("system: {custom}\n\n{prompt}");
        }
        let cid = Uuid::new_v4().simple().to_string();
        let wait = !listen_only
            && self.config.reply_wait_s > 0
            && body.get("wait_reply") != Some(&Value::Bool(false));
        let forwarded = if wait {
            format!("{prompt}{}", reply_footer(&self.config.replies_dir, &cid))
        } else {
            prompt.clone()
        };
        log(&format!(
            "chat model={} session={} prompt_chars={} wait={} image={}",
            model,
            session_id.as_deref().unwrap_or("main"),
            prompt.chars().count(),
            if wait { "True" } else { "False" },
            if image.is_some() { "True" } else { "False" },
        ));
        if is_truthy(body.get("stream").unwrap_or(&Value::Null)) {
            if tools_on && wait {
                let response = self
                    .stream_tools_once(prompt, session_id, model, &tools, started, image)
                    .await;
                if let Some(guard) = &mut volatile {
                    guard.close().await;
                }
                return response;
            }
            return self
                .stream_response(StreamRequest {
                    prompt,
                    forwarded,
                    session_id,
                    model,
                    cid,
                    wait,
                    listen: listen_only,
                    image,
                    started,
                    volatile,
                })
                .await;
        }
        let retry_session = session_id.clone();
        let content = if wait {
            match self
                .ask_turn_content(
                    prompt,
                    session_id,
                    Some(std::cmp::min(self.config.reply_wait_s, MAX_WAIT_S)),
                    started,
                    image,
                )
                .await
            {
                Ok(content) => content,
                Err(response) => {
                    if let Some(guard) = &mut volatile {
                        guard.close().await;
                    }
                    return *response;
                }
            }
        } else {
            match self
                .ask_turn_content(forwarded, session_id, None, started, image)
                .await
            {
                Ok(content) => content,
                Err(response) => {
                    if let Some(guard) = &mut volatile {
                        guard.close().await;
                    }
                    return *response;
                }
            }
        };
        let elapsed = started.elapsed().as_secs_f32();
        // The same elapsed the log line reports, in whole
        // milliseconds, exposed on the response.
        let latency_ms = (elapsed * 1000.0) as u64;
        if tools_on {
            let (calls, content) = self
                .tool_calls_with_retry(content, retry_session, &tools, started)
                .await;
            self.client.mark_seen(&mark_session);
            if let Some(guard) = &mut volatile {
                guard.close().await;
            }
            if let Some(calls) = calls {
                log(&format!(
                    "chat ok in {elapsed:.1}s tool_calls={}",
                    calls.len()
                ));
                return json_response(
                    StatusCode::OK,
                    &tool_calls_object(&model, &calls, latency_ms),
                );
            }
            log(&format!(
                "chat ok in {elapsed:.1}s response_chars={}",
                content.chars().count()
            ));
            return json_response(
                StatusCode::OK,
                &completion_object(&model, &content, latency_ms),
            );
        }
        self.client.mark_seen(&mark_session);
        if let Some(guard) = &mut volatile {
            guard.close().await;
        }
        log(&format!(
            "chat ok in {elapsed:.1}s response_chars={}",
            content.chars().count()
        ));
        json_response(
            StatusCode::OK,
            &completion_object(&model, &content, latency_ms),
        )
    }

    /// One turn and its reply text through the client send
    /// operation: the wait path when `wait_s` is set, the
    /// plain send otherwise. Errors become the 502 response
    /// the non-streaming handler returns (boxed: the response
    /// is large for a `Result` error variant).
    async fn ask_turn_content(
        &self,
        prompt: String,
        session_id: Option<String>,
        wait_s: Option<u64>,
        started: Instant,
        image: Option<ImageInput>,
    ) -> Result<String, Box<HttpResponse>> {
        self.ask_turn_result(prompt, session_id, wait_s, started, image)
            .await
            .map_err(|message| {
                Box::new(json_response(
                    StatusCode::BAD_GATEWAY,
                    &json!({"error": {"message": message}}),
                ))
            })
    }

    /// One turn and its reply text, with the failure as
    /// a message. Responses handlers read the message to
    /// drop a routing entry whose session is gone.
    async fn ask_turn_result(
        &self,
        prompt: String,
        session_id: Option<String>,
        wait_s: Option<u64>,
        started: Instant,
        image: Option<ImageInput>,
    ) -> Result<String, String> {
        let reply = self
            .client
            .send_turn(prompt, session_id, wait_s, image)
            .await;
        let elapsed = started.elapsed().as_secs_f32();
        let reply = match reply {
            Ok(reply) => reply,
            Err(e) => {
                log(&format!("chat failed after {elapsed:.1}s: {e}"));
                return Err(format!("musegadget unreachable: {e}"));
            }
        };
        if !is_truthy(reply.get("ok").unwrap_or(&Value::Null)) {
            log(&format!(
                "chat not ok after {elapsed:.1}s: {}",
                error_or_status(&reply)
            ));
            return Err(format!("Muse turn failed: {}", error_or_reply(&reply)));
        }
        let mut content = if wait_s.is_some() {
            wait_reply_text(&reply, elapsed)
        } else {
            String::new()
        };
        if content.is_empty() {
            content = extract_text(reply.get("response").unwrap_or(&Value::Null));
        }
        if content.is_empty() {
            content = json_fallback(reply.get("response").unwrap_or(&Value::Null));
        }
        let content = distill(&content, reply.get("widgets").unwrap_or(&Value::Null));
        Ok(content)
    }

    /// The correction turn sent when a reply does not parse as tool
    /// calls: it names what is broken in the reply, so the Muse can
    /// fix that defect instead of re-emitting the same JSON, tells
    /// it not to send the same reply again, and, when the reply
    /// used a tool the request does not define, names that tool
    /// with the tools that are available. When the Muse already
    /// re-sent the identical reply once, the hint says so outright.
    /// The session already holds the tool appendix and the failed
    /// reply, so the hint stays short.
    fn tool_call_retry_hint(content: &str, tools: &[ToolDef], repeated: bool) -> String {
        let diagnosis = parse_diagnosis(content, tools);
        let repeat_note = if repeated {
            " You sent the identical reply again; it is still invalid, so you must change it."
        } else {
            " Do not send the same reply again: it was rejected for the reason above."
        };
        format!(
            "Your previous reply was not valid tool_calls JSON: {diagnosis}.{repeat_note} Reply again with ONLY a corrected JSON object {{\"tool_calls\": [{{\"name\": \"<tool>\", \"arguments\": {{...}}}}]}} and nothing else.",
        )
    }

    /// Parse tool calls from a turn's reply; when the reply looks
    /// like an attempted tool call but does not parse, send up to
    /// two correction turns and parse their replies instead.
    /// Returns the calls, if any, and the text to fall back to. A
    /// plain-text answer is not a failed tool call: it returns at
    /// once, with no retry. A failed correction never fails the
    /// turn: the latest reply stays plain text, as before.
    async fn tool_calls_with_retry(
        &self,
        content: String,
        session_id: Option<String>,
        tools: &[ToolDef],
        started: Instant,
    ) -> (Option<Vec<ToolCall>>, String) {
        if let Some(calls) = parse_tool_calls(&content, tools) {
            return (Some(calls), content);
        }
        if !content.contains("\"tool_calls\"") {
            return (None, content);
        }
        let mut failed = content;
        let mut previous: Option<String> = None;
        for attempt in 1..=2 {
            let repeated = previous.as_ref().is_some_and(|p| *p == failed);
            log(&format!(
                "tool_calls parse failed; asking the Muse to retry (attempt {attempt} of 2)"
            ));
            let retry = self
                .ask_turn_content(
                    Self::tool_call_retry_hint(&failed, tools, repeated),
                    session_id.clone(),
                    Some(std::cmp::min(self.config.reply_wait_s, MAX_WAIT_S)),
                    started,
                    None,
                )
                .await;
            match retry {
                Ok(reply_content) => {
                    if let Some(calls) = parse_tool_calls(&reply_content, tools) {
                        return (Some(calls), reply_content);
                    }
                    previous = Some(std::mem::replace(&mut failed, reply_content));
                }
                Err(_) => {
                    log("tool_calls retry failed; returning text");
                    return (None, failed);
                }
            }
        }
        log("tool_calls retry failed; returning text");
        (None, failed)
    }

    /// A streaming request with tools, answered as one buffered SSE
    /// chunk: the reply is parsed for tool calls (or text) after the
    /// wait path returns, then emitted as a single event plus
    /// [DONE]. Live deltas would leak the tool_calls JSON as text,
    /// so a tool turn never streams incrementally.
    async fn stream_tools_once(
        &self,
        prompt: String,
        session_id: Option<String>,
        model: String,
        tools: &[ToolDef],
        started: Instant,
        image: Option<ImageInput>,
    ) -> HttpResponse {
        let retry_session = session_id.clone();
        let mark_session = session_id.clone();
        let content = match self
            .ask_turn_content(
                prompt,
                session_id,
                Some(std::cmp::min(self.config.reply_wait_s, MAX_WAIT_S)),
                started,
                image,
            )
            .await
        {
            Ok(content) => content,
            Err(response) => return *response,
        };
        let elapsed = started.elapsed().as_secs_f32();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let (calls, content) = self
            .tool_calls_with_retry(content, retry_session, tools, started)
            .await;
        self.client.mark_seen(&mark_session);
        let (delta, finish) = match calls {
            Some(calls) => {
                log(&format!(
                    "stream tool_calls={} in {elapsed:.1}s",
                    calls.len()
                ));
                (
                    json!({
                        "role": "assistant",
                        "content": Value::Null,
                        "tool_calls": calls.iter().map(ToolCall::to_openai).collect::<Vec<Value>>(),
                    }),
                    "tool_calls",
                )
            }
            None => (json!({"role": "assistant", "content": content}), "stop"),
        };
        let chunk = json!({
            "id": format!("chatcmpl-gadget-{now}"),
            "object": "chat.completion.chunk",
            "created": now,
            "model": model,
            "choices": [{
                "index": 0,
                "delta": delta,
                "finish_reason": finish,
            }],
        });
        let body = format!("data: {}\n\ndata: [DONE]\n\n", python_dumps(&chunk));
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "no-cache")
            .header("X-Accel-Buffering", "no")
            .header(header::CONNECTION, "close")
            .body(Full::new(Bytes::from(body)).boxed())
            .unwrap()
    }

    /// Start the streaming flow in the background and answer from its
    /// first message: an SSE stream, or a 502 when it failed before
    /// any chunk.
    async fn stream_response(&self, request: StreamRequest<G>) -> HttpResponse {
        let (tx, mut rx) = mpsc::unbounded_channel::<StreamMsg>();
        // The abort signal: the response body sends it when the
        // client goes away, and the flow stops waiting on it. The
        // sender is also dropped when this handler ends before the
        // first frame, which reads as an abort too.
        let (abort_tx, abort_rx) = watch::channel(false);
        let shim = self.clone();
        tokio::spawn(async move {
            shim.run_stream_flow(request, tx, abort_rx).await;
        });
        match rx.recv().await {
            Some(StreamMsg::Frame(first)) => {
                let body = StreamBody::new(FrameStream {
                    rx,
                    first: Some(first),
                    abort: abort_tx,
                });
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .header(header::CACHE_CONTROL, "no-cache")
                    .header("X-Accel-Buffering", "no")
                    .header(header::CONNECTION, "close")
                    .body(body.boxed())
                    .unwrap()
            }
            Some(StreamMsg::Fail(message)) => json_response(
                StatusCode::BAD_GATEWAY,
                &json!({"error": {"message": message}}),
            ),
            None => json_response(
                StatusCode::BAD_GATEWAY,
                &json!({"error": {"message": "musegadget unreachable: stream ended"}}),
            ),
        }
    }

    /// Finish a stream: mark the session seen (best-effort) and send
    /// the closing chunk plus [DONE]. Listen-only flows use the plain
    /// finish: no turn was sent, so nothing is marked.
    async fn finish_stream(
        &self,
        sink: &mut SseSink,
        translator: &StreamTranslator,
        session_id: &Option<String>,
    ) {
        self.client.mark_seen(session_id);
        sink.finish(translator).await;
    }

    /// The overall bound for one streaming drain: the reply
    /// wait bound, so a dead or archived session ends the
    /// stream with an error instead of hanging on global
    /// subscription noise. A zero reply wait disables the
    /// wait path, not the bound.
    fn stream_bound(&self) -> Duration {
        let secs = if self.config.reply_wait_s == 0 {
            MAX_WAIT_S
        } else {
            std::cmp::min(self.config.reply_wait_s, MAX_WAIT_S)
        };
        Duration::from_secs(secs)
    }

    /// The streaming flow wrapper: run the flow, then close
    /// the volatile session when the model is volatile, on
    /// success, failure, and client disconnect alike.
    async fn run_stream_flow(
        &self,
        mut request: StreamRequest<G>,
        tx: mpsc::UnboundedSender<StreamMsg>,
        abort: watch::Receiver<bool>,
    ) {
        let mut volatile = request.volatile.take();
        self.run_stream_flow_inner(request, tx, abort).await;
        if let Some(guard) = &mut volatile {
            guard.close().await;
        }
    }

    /// The streaming flow: listen-only, hybrid, or legacy, then the
    /// reply-drop fallback. Emits SSE frames (or one failure) on `tx`.
    /// `abort` fires when the client goes away: the flow then stops
    /// waiting and ends silently, without a finish frame.
    async fn run_stream_flow_inner(
        &self,
        request: StreamRequest<G>,
        tx: mpsc::UnboundedSender<StreamMsg>,
        abort: watch::Receiver<bool>,
    ) {
        let StreamRequest {
            prompt,
            forwarded,
            session_id,
            model,
            cid,
            wait,
            listen,
            image,
            started,
            volatile: _,
        } = request;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut sink = SseSink {
            comp_id: format!("chatcmpl-gadget-{now}"),
            created: now,
            model,
            sent: false,
            frames: 0,
            appends: 0,
            tx: tx.clone(),
            started,
        };
        let mut translator = StreamTranslator::with_follow(listen);
        if listen {
            // Turn events in registry order: a candidate that
            // fails before the first byte logs and the next
            // candidate serves.
            let mut last_error: Option<String> = None;
            for candidate in candidates(Operation::TurnEvents, session_id.is_none()) {
                if candidate.adapter == Adapter::Web && !self.client.web_configured() {
                    continue;
                }
                let (stop_tx, stop_rx) = watch::channel(false);
                let Some(rx) = self.client.events(
                    candidate.adapter,
                    session_id.as_deref(),
                    None,
                    Some(stop_rx),
                ) else {
                    log_failure(
                        Operation::TurnEvents,
                        candidate.adapter,
                        "client unavailable",
                    );
                    continue;
                };
                let (result, error, was_aborted) = drain(
                    rx,
                    &mut translator,
                    &mut sink,
                    started,
                    abort.clone(),
                    candidate.adapter == Adapter::Web,
                    self.stream_bound(),
                )
                .await;
                let _ = stop_tx.send(true);
                if was_aborted {
                    self.client.cancel(session_id.as_deref());
                    return;
                }
                if let Some(error) = &error
                    && !sink.headers_sent()
                {
                    log_failure(Operation::TurnEvents, candidate.adapter, error);
                    last_error = Some(error.clone());
                    translator = StreamTranslator::with_follow(listen);
                    sink.appends = 0;
                    continue;
                }
                if drain_outcome(&result, error, &mut sink, &tx).await {
                    return;
                }
                sink.finish(&translator).await;
                return;
            }
            let detail = last_error.unwrap_or_else(|| "no events candidate".to_string());
            let _ = tx.send(StreamMsg::Fail(format!("musegadget unreachable: {detail}")));
            return;
        }
        if wait {
            match self
                .stream_hybrid(
                    SendTurn {
                        prompt: prompt.clone(),
                        session_id: session_id.clone(),
                        image: image.clone(),
                        adapter: Adapter::Gadget,
                    },
                    &mut translator,
                    &mut sink,
                    started,
                    &tx,
                    abort.clone(),
                )
                .await
            {
                HybridOutcome::Done => {
                    self.finish_stream(&mut sink, &translator, &session_id)
                        .await;
                    return;
                }
                HybridOutcome::Answered => return,
                HybridOutcome::Aborted => {
                    self.client.cancel(session_id.as_deref());
                    return;
                }
                HybridOutcome::Fallback | HybridOutcome::EventsFailed(_) => {
                    translator = StreamTranslator::new();
                    sink.appends = 0;
                }
            }
        }
        let rx = self
            .client
            .legacy_stream(&forwarded, session_id.as_deref(), image.as_ref());
        let (result, error, was_aborted) = drain(
            rx,
            &mut translator,
            &mut sink,
            started,
            abort.clone(),
            false,
            self.stream_bound(),
        )
        .await;
        if was_aborted {
            self.client.cancel(session_id.as_deref());
            return;
        }
        if let Some(error) = &error
            && !error.starts_with("stream timed out")
            && !sink.headers_sent()
            && !wait
            && self.client.web_configured()
        {
            // The gadget candidate is down before the first
            // byte: degrade to the hybrid flow, whose send
            // falls back to the web adapter.
            log_failure(Operation::TurnSend, Adapter::Gadget, error);
            translator = StreamTranslator::new();
            sink.appends = 0;
            match self
                .stream_hybrid(
                    SendTurn {
                        prompt,
                        session_id: session_id.clone(),
                        image: image.clone(),
                        adapter: Adapter::Gadget,
                    },
                    &mut translator,
                    &mut sink,
                    started,
                    &tx,
                    abort,
                )
                .await
            {
                HybridOutcome::Done => {
                    self.finish_stream(&mut sink, &translator, &session_id)
                        .await;
                }
                HybridOutcome::Aborted => {
                    self.client.cancel(session_id.as_deref());
                }
                _ => {}
            }
            return;
        }
        if drain_outcome(&result, error, &mut sink, &tx).await {
            return;
        }
        if translator.accumulated.is_empty() {
            let mut content = String::new();
            if wait {
                content = self
                    .replies
                    .wait_for_reply(cid, Duration::from_secs(self.config.reply_wait_s))
                    .await;
                if !content.is_empty() {
                    log(&format!(
                        "stream fell back to the reply drop after {:.1}s",
                        started.elapsed().as_secs_f32()
                    ));
                }
            }
            if content.is_empty()
                && let Some(result) = &result
            {
                content = extract_text(result.get("response").unwrap_or(&Value::Null));
            }
            if !content.is_empty() {
                translator.accumulated = content.clone();
                sink.send_delta(&content).await;
            }
        }
        self.finish_stream(&mut sink, &translator, &session_id)
            .await;
    }

    /// The hybrid path: drain the turn events subscription
    /// while a worker sends the turn with `wait`. Events
    /// candidates run in registry order; a candidate that
    /// fails before the send and before the first byte logs
    /// and the next candidate serves. Returns `Done` when
    /// the stream is complete, `Answered` when the 502 was
    /// already sent, `Fallback` when the wait send was
    /// rejected and the legacy path must run.
    async fn stream_hybrid(
        &self,
        turn: SendTurn,
        translator: &mut StreamTranslator,
        sink: &mut SseSink,
        started: Instant,
        tx: &mpsc::UnboundedSender<StreamMsg>,
        abort: watch::Receiver<bool>,
    ) -> HybridOutcome {
        let mut last_error: Option<String> = None;
        for candidate in candidates(Operation::TurnEvents, turn.session_id.is_none()) {
            if candidate.adapter == Adapter::Web && !self.client.web_configured() {
                continue;
            }
            let outcome = self
                .stream_hybrid_on(
                    SendTurn {
                        adapter: candidate.adapter,
                        ..turn.clone()
                    },
                    translator,
                    sink,
                    started,
                    tx,
                    abort.clone(),
                )
                .await;
            match outcome {
                HybridOutcome::EventsFailed(error) => {
                    log_failure(Operation::TurnEvents, candidate.adapter, &error);
                    last_error = Some(error);
                    *translator = StreamTranslator::new();
                    sink.appends = 0;
                }
                other => return other,
            }
        }
        let detail = last_error.unwrap_or_else(|| "no events candidate".to_string());
        let _ = tx.send(StreamMsg::Fail(format!("musegadget unreachable: {detail}")));
        HybridOutcome::Answered
    }

    /// One hybrid attempt on one events adapter.
    async fn stream_hybrid_on(
        &self,
        turn: SendTurn,
        translator: &mut StreamTranslator,
        sink: &mut SseSink,
        started: Instant,
        tx: &mpsc::UnboundedSender<StreamMsg>,
        abort: watch::Receiver<bool>,
    ) -> HybridOutcome {
        let SendTurn {
            prompt,
            session_id,
            image,
            adapter,
        } = turn;
        let (ready_tx, ready_rx) = watch::channel(false);
        let (stop_tx, stop_rx) = watch::channel(false);
        let slot: Arc<std::sync::Mutex<HybridSlot>> =
            Arc::new(std::sync::Mutex::new(HybridSlot::default()));
        let client = self.client.clone();
        let sender_session = session_id.clone();
        let wait_s = std::cmp::min(self.config.reply_wait_s, MAX_WAIT_S);
        let slot_sender = slot.clone();
        let ready_rx_sender = ready_rx;
        let stop_rx_sender = stop_rx.clone();
        let stop_tx_sender = stop_tx.clone();
        let mut abort_sender = abort.clone();
        let mut sender = tokio::spawn(async move {
            // Wait for the subscription to open, polling every 100ms,
            // and give up without sending once the drain ends.
            loop {
                if *ready_rx_sender.borrow() {
                    break;
                }
                if *stop_rx_sender.borrow() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            slot_sender.lock().unwrap().sent = true;
            // The wait send ends with the client: on abort the send
            // future is dropped instead of holding the turn until
            // the timeout.
            let outcome = tokio::select! {
                outcome = client.send_turn(prompt, sender_session, Some(wait_s), image)
                    => Some(outcome),
                _ = abort_sender.changed() => None,
            };
            let Some(outcome) = outcome else {
                return;
            };
            let mut slot = slot_sender.lock().unwrap();
            match outcome {
                Ok(reply) => slot.reply = Some(reply),
                Err(e) => slot.error = Some(e),
            }
            let _ = stop_tx_sender.send(true);
        });
        let Some(rx) = self.client.events(
            adapter,
            session_id.as_deref(),
            Some(ready_tx),
            Some(stop_rx),
        ) else {
            let _ = stop_tx.send(true);
            let _ = sender.await;
            return HybridOutcome::EventsFailed("client unavailable".to_string());
        };
        let (_result, error, was_aborted) = drain(
            rx,
            translator,
            sink,
            started,
            abort,
            false,
            self.stream_bound() + STREAM_DRAIN_SLACK,
        )
        .await;
        let _ = stop_tx.send(true);
        // The sender ends with the drain: a wait send the
        // service never answers must not hold the stream
        // past the drain bound.
        if tokio::time::timeout(STREAM_DRAIN_SLACK, &mut sender)
            .await
            .is_err()
        {
            sender.abort();
            log("stream sender aborted after the drain bound");
        }
        if was_aborted {
            return HybridOutcome::Aborted;
        }
        let (reply, slot_error, sent) = {
            let slot = slot.lock().unwrap();
            (slot.reply.clone(), slot.error.clone(), slot.sent)
        };
        if let Some(error) = &error
            && !sent
            && !sink.headers_sent()
        {
            return HybridOutcome::EventsFailed(error.clone());
        }
        if let Some(reply) = reply {
            if is_truthy(reply.get("ok").unwrap_or(&Value::Null)) {
                if !translator.accumulated.is_empty() {
                    if let Some(Value::String(waited)) = reply.get("reply")
                        && !waited.trim().is_empty()
                        && waited != &translator.accumulated
                    {
                        log(&format!(
                            "stream wait text differs: deltas_chars={} wait_chars={}",
                            translator.accumulated.chars().count(),
                            waited.chars().count()
                        ));
                    }
                    return HybridOutcome::Done;
                }
                let elapsed = started.elapsed().as_secs_f32();
                let mut content = wait_reply_text(&reply, elapsed);
                if content.is_empty() {
                    content = extract_text(reply.get("response").unwrap_or(&Value::Null));
                }
                let content = distill(&content, reply.get("widgets").unwrap_or(&Value::Null));
                if !content.is_empty() {
                    translator.accumulated = content.clone();
                    sink.send_delta(&content).await;
                }
                return HybridOutcome::Done;
            }
            let status = reply.get("status").and_then(Value::as_u64);
            if matches!(status, Some(404 | 409)) {
                // The session is gone or archived: the turn
                // never landed, and the drop path would
                // re-send into the same dead session and wait
                // on a subscription that never answers. Fail
                // now instead. A statusless rejection (the
                // per-session wait lock) keeps the drop path.
                log(&format!(
                    "stream wait rejected ({}); session unavailable",
                    error_or_status(&reply)
                ));
                if !translator.accumulated.is_empty() {
                    return HybridOutcome::Done;
                }
                if sink.headers_sent() {
                    sink.send_error(&format!("Muse turn failed: {}", error_or_reply(&reply)))
                        .await;
                } else {
                    let _ = tx.send(StreamMsg::Fail(format!(
                        "Muse turn failed: {}",
                        error_or_reply(&reply)
                    )));
                }
                return HybridOutcome::Answered;
            }
            log(&format!(
                "stream wait rejected ({}); falling back to the drop path",
                error_or_status(&reply)
            ));
            return HybridOutcome::Fallback;
        }
        if let Some(error) = error
            && !sink.headers_sent()
        {
            let _ = tx.send(StreamMsg::Fail(format!("musegadget unreachable: {error}")));
            return HybridOutcome::Answered;
        }
        if !sink.headers_sent() {
            let detail = slot_error.unwrap_or_else(|| "send failed".to_string());
            let _ = tx.send(StreamMsg::Fail(format!("musegadget unreachable: {detail}")));
            return HybridOutcome::Answered;
        }
        if let Some(error) = slot_error {
            // Chunks reached the client and the send then
            // failed: end with an error, no adapter switch.
            sink.send_error(&format!("musegadget unreachable: {error}"))
                .await;
            return HybridOutcome::Answered;
        }
        HybridOutcome::Done
    }
}

#[derive(Default)]
struct HybridSlot {
    reply: Option<Value>,
    error: Option<String>,
    /// The sender started the send: an events failure after
    /// this point never falls back to another candidate.
    sent: bool,
}

fn error_400_invalid_json() -> HttpResponse {
    json_response(
        StatusCode::BAD_REQUEST,
        &json!({"error": {"message": "invalid JSON body"}}),
    )
}

/// Drain one events stream into the translator, forwarding
/// live deltas. Returns the final result line, if any, the
/// stream error, if the stream failed, and whether the
/// client went away: on abort the drain stops at once, so
/// the subscription closes with the receiver instead of
/// being drained until the timeout. `stop_on_finish` ends
/// the drain when a reply finished: a web subscription
/// stays open after the reply, a gadget subscription
/// closes itself. `bound` caps the whole drain: a dead or
/// archived session keeps the subscription open on global
/// noise events, and without the cap the stream hangs
/// until the client goes away.
async fn drain(
    mut rx: mpsc::UnboundedReceiver<Result<SocketItem, String>>,
    translator: &mut StreamTranslator,
    sink: &mut SseSink,
    started: Instant,
    mut abort: watch::Receiver<bool>,
    stop_on_finish: bool,
    bound: Duration,
) -> (Option<Value>, Option<String>, bool) {
    let mut result = None;
    let deadline = tokio::time::sleep(bound);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => {
                let error = format!(
                    "stream timed out after {}s without a reply",
                    bound.as_secs()
                );
                log(&format!(
                    "stream failed after {:.1}s: {error}",
                    started.elapsed().as_secs_f32()
                ));
                return (result, Some(error), false);
            }
            item = rx.recv() => {
                match item {
                    None => break,
                    Some(Err(e)) => {
                        log(&format!(
                            "stream failed after {:.1}s: {e}",
                            started.elapsed().as_secs_f32()
                        ));
                        return (result, Some(e), false);
                    }
                    Some(Ok(SocketItem::Result(value))) => {
                        result = Some(value);
                        break;
                    }
                    Some(Ok(SocketItem::Event(event))) => {
                        let name = py_str(event.get("event").unwrap_or(&Value::Null));
                        if name == "delta.text_append" {
                            sink.appends += 1;
                        } else {
                            log(&format!("stream event {name}"));
                        }
                        let delta = translator.feed(&event);
                        if !delta.is_empty() {
                            sink.send_delta(&delta).await;
                        }
                        if stop_on_finish
                            && translator.finished
                            && !translator.accumulated.is_empty()
                        {
                            break;
                        }
                    }
                }
            }
            _ = abort.changed() => {
                return (result, None, true);
            }
        }
    }
    (result, None, false)
}

/// Handle a drained stream's outcome: a stream error before
/// any chunk is a 502; after chunks it ends the stream with
/// an error frame and no adapter switch. A failed turn is a
/// 502 before any chunk (or a finish once chunks went out).
/// Returns true when the caller must stop; the result stays
/// with the caller for the receipt fallback.
async fn drain_outcome(
    result: &Option<Value>,
    error: Option<String>,
    sink: &mut SseSink,
    tx: &mpsc::UnboundedSender<StreamMsg>,
) -> bool {
    if let Some(error) = error {
        if sink.headers_sent() {
            sink.send_error(&format!("musegadget unreachable: {error}"))
                .await;
        } else {
            let _ = tx.send(StreamMsg::Fail(format!("musegadget unreachable: {error}")));
        }
        return true;
    }
    if let Some(result) = result
        && fail_turn(result, sink, tx).await
    {
        return true;
    }
    false
}

/// A failed turn: log it, and send the 502 when no chunk went out
/// yet. Returns true when the caller must stop (the 502 was sent).
async fn fail_turn(result: &Value, sink: &SseSink, tx: &mpsc::UnboundedSender<StreamMsg>) -> bool {
    if is_truthy(result.get("ok").unwrap_or(&Value::Null)) {
        return false;
    }
    log(&format!("stream turn not ok: {}", error_or_status(result)));
    if !sink.headers_sent() {
        let _ = tx.send(StreamMsg::Fail(format!(
            "Muse turn failed: {}",
            error_or_reply(result)
        )));
        return true;
    }
    false
}

/// The SSE body: the first frame the handler already received, then
/// the rest of the channel until it closes. Dropping the body signals
/// the abort: the client went away, so the flow stops waiting.
struct FrameStream {
    rx: mpsc::UnboundedReceiver<StreamMsg>,
    first: Option<Bytes>,
    abort: watch::Sender<bool>,
}

impl Drop for FrameStream {
    fn drop(&mut self) {
        let _ = self.abort.send(true);
    }
}

impl Stream for FrameStream {
    type Item = Result<Frame<Bytes>, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(first) = self.first.take() {
            return Poll::Ready(Some(Ok(Frame::data(first))));
        }
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(StreamMsg::Frame(bytes))) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
            Poll::Ready(Some(StreamMsg::Fail(_))) => Poll::Ready(None),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, DmDecl, ModelDecl};
    use crate::gadget::fake::{FakeGadget, io_error};
    use crate::gadget::{GadgetError, SocketItem};
    use crate::noise::tests::{
        FakeFrame, NoiseResponder, RecordedNoiseRequest, json_responder, start_fake_noise,
    };
    use crate::replies::fake::FakeReplyWait;
    use crate::server::bind_and_serve;
    use crate::test_utils::event;
    use std::sync::Arc;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    /// A fake thread id: the session UUID the cancel names.
    const THREAD_ID: &str = "12345678-1234-1234-1234-1234567890ab";

    fn ev(item: Value) -> Result<SocketItem, GadgetError> {
        Ok(SocketItem::Event(item))
    }

    fn res(item: Value) -> Result<SocketItem, GadgetError> {
        Ok(SocketItem::Result(item))
    }

    struct TestServer<G: Gadget, R: ReplyWait> {
        port: u16,
        #[allow(dead_code)]
        shim: Shim<G, R>,
    }

    async fn serve_with<G: Gadget + 'static, R: ReplyWait + 'static>(
        config: Config,
        gadget: Arc<G>,
        replies: Arc<R>,
    ) -> TestServer<G, R> {
        let mut shim = Shim::new(config, gadget, replies);
        shim.client.retry_backoff = backon::ExponentialBuilder::new()
            .with_min_delay(Duration::from_millis(10))
            .with_max_delay(Duration::from_millis(10))
            .with_max_times(4);
        shim.client.rate_limit_backoff = backon::ExponentialBuilder::new()
            .with_min_delay(Duration::from_millis(10))
            .with_max_delay(Duration::from_millis(10))
            .with_max_times(4);
        shim.client.background_retry_backoff = backon::ExponentialBuilder::new()
            .with_min_delay(Duration::from_millis(10))
            .with_max_delay(Duration::from_millis(10))
            .with_max_times(4);
        shim.client.background_rate_limit_backoff = backon::ExponentialBuilder::new()
            .with_min_delay(Duration::from_millis(10))
            .with_max_delay(Duration::from_millis(10))
            .with_max_times(4);
        serve_shim(shim).await
    }

    async fn serve_shim<G: Gadget + 'static, R: ReplyWait + 'static>(
        shim: Shim<G, R>,
    ) -> TestServer<G, R> {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
        let port = bind_and_serve(shim.clone(), addr).await.unwrap().port();
        TestServer { port, shim }
    }

    /// A shim with a web cookie, the tunnel pointed at the
    /// fake Noise server, and a short mark window.
    fn shim_with_web_noise(
        config: Config,
        gadget: Arc<FakeGadget>,
        gateway_url: &str,
    ) -> Shim<FakeGadget, FakeReplyWait> {
        let mut shim = Shim::new(config, gadget, Arc::new(FakeReplyWait::new()));
        shim.client.noise_gateway_url = gateway_url.to_string();
        shim.client.mark_window = Duration::from_millis(300);
        shim.client.retry_backoff = backon::ExponentialBuilder::new()
            .with_min_delay(Duration::from_millis(10))
            .with_max_delay(Duration::from_millis(10))
            .with_max_times(4);
        shim.client.rate_limit_backoff = backon::ExponentialBuilder::new()
            .with_min_delay(Duration::from_millis(10))
            .with_max_delay(Duration::from_millis(10))
            .with_max_times(4);
        shim.client.background_retry_backoff = backon::ExponentialBuilder::new()
            .with_min_delay(Duration::from_millis(10))
            .with_max_delay(Duration::from_millis(10))
            .with_max_times(4);
        shim.client.background_rate_limit_backoff = backon::ExponentialBuilder::new()
            .with_min_delay(Duration::from_millis(10))
            .with_max_delay(Duration::from_millis(10))
            .with_max_times(4);
        shim
    }

    /// Wait up to `timeout` for the fake Noise server to
    /// record at least `count` requests.
    async fn wait_for_noise(
        recorded: &Arc<Mutex<Vec<RecordedNoiseRequest>>>,
        count: usize,
        timeout: Duration,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if recorded.lock().unwrap().len() >= count {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    fn turn_body(thread: &str) -> String {
        format!(
            r#"{{"messages": [{{"role": "user", "content": "hi"}}], "wait_reply": false, "model": "muse", "session_id": "{thread}"}}"#
        )
    }

    /// A raw HTTP/1.1 request over a plain socket, like the Python
    /// tests' `http.client`: returns (status, content-type, body).
    async fn http_request(
        port: u16,
        method: &str,
        path: &str,
        body: Option<&str>,
        headers: &[(&str, &str)],
    ) -> (u16, Option<String>, Vec<u8>) {
        http_request_bytes(port, method, path, body.map(str::as_bytes), headers).await
    }

    async fn http_request_bytes(
        port: u16,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        headers: &[(&str, &str)],
    ) -> (u16, Option<String>, Vec<u8>) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let mut request = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
        if let Some(body) = body {
            request.push_str(&format!("Content-Length: {}\r\n", body.len()));
            if !headers
                .iter()
                .any(|(key, _)| key.eq_ignore_ascii_case("content-type"))
            {
                request.push_str("Content-Type: application/json\r\n");
            }
        }
        for (key, value) in headers {
            request.push_str(&format!("{key}: {value}\r\n"));
        }
        request.push_str("\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        if let Some(body) = body {
            stream.write_all(body).await.unwrap();
        }
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 65536];
        // Read until the header block is complete.
        let header_end = loop {
            let n = stream.read(&mut chunk).await.unwrap();
            if n == 0 {
                break 0;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
                break pos + 4;
            }
        };
        if header_end == 0 {
            return (0, None, buf);
        }
        let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let mut lines = header_text.lines();
        let status_line = lines.next().unwrap_or("");
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let mut content_type = None;
        let mut content_length: Option<usize> = None;
        let mut chunked = false;
        for line in lines {
            if let Some((key, value)) = line.split_once(':') {
                match key.trim().to_ascii_lowercase().as_str() {
                    "content-type" => content_type = Some(value.trim().to_string()),
                    "content-length" => content_length = value.trim().parse().ok(),
                    "transfer-encoding" => chunked = value.to_ascii_lowercase().contains("chunked"),
                    _ => {}
                }
            }
        }
        let mut body = buf[header_end..].to_vec();
        if chunked {
            // De-chunk: read until the terminating 0-chunk.
            loop {
                while !body_contains_chunk_end(&body) {
                    let n = stream.read(&mut chunk).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&chunk[..n]);
                }
                match dechunk(&body) {
                    Some((decoded, _)) => return (status, content_type, decoded),
                    None => {
                        let n = stream.read(&mut chunk).await.unwrap();
                        if n == 0 {
                            return (status, content_type, body);
                        }
                        body.extend_from_slice(&chunk[..n]);
                    }
                }
            }
        } else if let Some(len) = content_length {
            while body.len() < len {
                let n = stream.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&chunk[..n]);
            }
            body.truncate(len);
            (status, content_type, body)
        } else {
            // Close-delimited: read until EOF.
            loop {
                let n = stream.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&chunk[..n]);
            }
            (status, content_type, body)
        }
    }

    fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }

    fn body_contains_chunk_end(body: &[u8]) -> bool {
        find_subslice(body, b"\r\n0\r\n\r\n").is_some()
            || body.ends_with(b"\r\n0\r\n\r\n")
            || find_subslice(body, b"\n0\n\n").is_some()
    }

    fn dechunk(body: &[u8]) -> Option<(Vec<u8>, usize)> {
        let mut out = Vec::new();
        let mut pos = 0;
        loop {
            let line_end = find_subslice(&body[pos..], b"\r\n").map(|i| pos + i)?;
            let size_line = std::str::from_utf8(&body[pos..line_end]).ok()?;
            let size = usize::from_str_radix(size_line.trim(), 16).ok()?;
            if size == 0 {
                return Some((out, line_end + 4));
            }
            let start = line_end + 2;
            if body.len() < start + size + 2 {
                return None;
            }
            out.extend_from_slice(&body[start..start + size]);
            pos = start + size + 2;
        }
    }

    fn json_body(raw: &[u8]) -> Value {
        serde_json::from_slice(raw).unwrap()
    }

    fn config_open() -> Config {
        Config {
            api_keys: vec![],
            ..Config::test_default()
        }
    }

    async fn post(
        port: u16,
        body: &str,
        headers: &[(&str, &str)],
    ) -> (u16, Option<String>, Vec<u8>) {
        http_request(port, "POST", "/v1/chat/completions", Some(body), headers).await
    }

    fn api_key(key: &str) -> ApiKey {
        ApiKey {
            key: key.to_string(),
            scope: None,
        }
    }

    fn scoped_key(key: &str, models: &[&str]) -> ApiKey {
        ApiKey {
            key: key.to_string(),
            scope: Some(models.iter().map(|s| s.to_string()).collect()),
        }
    }

    /// One key scoped to the declared `alice` model, with
    /// a second declared model `bob` beside the default.
    fn config_scoped() -> Config {
        Config {
            api_keys: vec![scoped_key("scoped", &["alice"])],
            models: vec![
                decl(
                    "alice",
                    ModelKind::Session("12345678-1234-1234-1234-1234567890ab".to_string()),
                ),
                decl(
                    "bob",
                    ModelKind::Session("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string()),
                ),
            ],
            ..config_open()
        }
    }

    /// Serve a fake gadget with the scoped config and post a completion.
    async fn scoped_post(body: &str, headers: &[(&str, &str)]) -> (u16, Vec<u8>) {
        let gadget = gadget_with_reply(json!({"ok": true, "response": "plain answer"}));
        let server = serve_with(config_scoped(), gadget, Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = post(server.port, body, headers).await;
        (status, raw)
    }

    fn assert_denied(raw: &[u8]) {
        assert_eq!(json_body(raw)["error"]["code"], "invalid_api_key");
    }

    #[test]
    fn authorize_outcomes() {
        assert_eq!(authorize(&[], None), AuthOutcome::Open);
        assert_eq!(authorize(&[], Some("Bearer whatever")), AuthOutcome::Open);
        let keys = vec![api_key("k1"), api_key("k2")];
        assert_eq!(authorize(&keys, None), AuthOutcome::Denied);
        assert_eq!(authorize(&keys, Some("Token k1")), AuthOutcome::Denied);
        assert_eq!(authorize(&keys, Some("Bearer wrong")), AuthOutcome::Denied);
        assert_eq!(
            authorize(&keys, Some("Bearer k2")),
            AuthOutcome::Allowed(None)
        );
        let scoped = vec![scoped_key("s1", &["alice"])];
        assert_eq!(
            authorize(&scoped, Some("Bearer s1")),
            AuthOutcome::Allowed(Some(HashSet::from(["alice".to_string()])))
        );
    }

    #[test]
    fn completion_object_shape() {
        let obj = completion_object("model-x", "body", 42);
        assert_eq!(obj["object"], "chat.completion");
        assert_eq!(obj["model"], "model-x");
        assert_eq!(
            obj["choices"][0]["message"],
            json!({"role": "assistant", "content": "body"})
        );
        assert_eq!(obj["choices"][0]["finish_reason"], "stop");
        assert_eq!(obj["usage"]["total_tokens"], 0);
        assert_eq!(obj["usage"]["cost"], 0);
        assert_eq!(obj["latency_ms"], 42);
    }

    #[test]
    fn tool_calls_object_shape() {
        let obj = tool_calls_object("model-x", &[], 7);
        assert_eq!(obj["object"], "chat.completion");
        assert_eq!(obj["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(obj["usage"]["total_tokens"], 0);
        assert_eq!(obj["usage"]["cost"], 0);
        assert_eq!(obj["latency_ms"], 7);
    }

    #[tokio::test]
    async fn get_models_open() {
        let gadget = Arc::new(FakeGadget::new());
        let server = serve_with(config_open(), gadget, Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = http_request(server.port, "GET", "/v1/models", None, &[]).await;
        assert_eq!(status, 200);
        let body = json_body(&raw);
        let ids: Vec<&str> = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["muse"]);
    }

    #[tokio::test]
    async fn get_models_lists_default_and_declared_flat() {
        let config = Config {
            models: vec![
                decl("guest", ModelKind::Volatile(CloseStrategy::Delete)),
                decl("scratch", ModelKind::Volatile(CloseStrategy::Archive)),
            ],
            ..config_open()
        };
        let gadget = Arc::new(FakeGadget::new());
        let server = serve_with(config, gadget, Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = http_request(server.port, "GET", "/v1/models", None, &[]).await;
        assert_eq!(status, 200);
        let body = json_body(&raw);
        let ids: Vec<&str> = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["muse", "guest", "scratch"]);
    }

    #[tokio::test]
    async fn get_models_auth() {
        let config = Config {
            api_keys: vec![api_key("k1"), api_key("k2")],
            ..config_open()
        };
        let gadget = Arc::new(FakeGadget::new());
        let server = serve_with(config, gadget, Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = http_request(server.port, "GET", "/v1/models", None, &[]).await;
        assert_eq!(status, 403);
        assert_eq!(json_body(&raw)["error"]["code"], "invalid_api_key");
        let (status, _, _) = http_request(
            server.port,
            "GET",
            "/v1/models",
            None,
            &[("Authorization", "Bearer wrong")],
        )
        .await;
        assert_eq!(status, 403);
        let (status, _, _) = http_request(
            server.port,
            "GET",
            "/v1/models",
            None,
            &[("Authorization", "Bearer k2")],
        )
        .await;
        assert_eq!(status, 200);
    }

    #[tokio::test]
    async fn get_models_scoped_lists_only_its_model() {
        let gadget = Arc::new(FakeGadget::new());
        let server = serve_with(config_scoped(), gadget, Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = http_request(
            server.port,
            "GET",
            "/v1/models",
            None,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 200);
        let body = json_body(&raw);
        let ids: Vec<&str> = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["alice"]);
    }

    #[tokio::test]
    async fn healthz_reflects_socket_presence() {
        let dir = std::env::temp_dir().join(format!("limen-shim-healthz-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("present.sock");
        std::fs::write(&sock, "").unwrap();
        let config = Config {
            socket_path: sock.to_string_lossy().to_string(),
            ..config_open()
        };
        let gadget = Arc::new(FakeGadget::new());
        let server = serve_with(config, gadget, Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = http_request(server.port, "GET", "/healthz", None, &[]).await;
        assert_eq!(status, 200);
        assert_eq!(
            json_body(&raw),
            json!({"ok": true, "socket": sock.to_string_lossy()})
        );
        let config = Config {
            socket_path: dir.join("absent.sock").to_string_lossy().to_string(),
            ..config_open()
        };
        let server = serve_with(
            config,
            Arc::new(FakeGadget::new()),
            Arc::new(FakeReplyWait::new()),
        )
        .await;
        let (status, _, raw) = http_request(server.port, "GET", "/healthz", None, &[]).await;
        assert_eq!(status, 503);
        assert_eq!(json_body(&raw)["ok"], false);
    }

    #[tokio::test]
    async fn unknown_paths_are_404() {
        let gadget = Arc::new(FakeGadget::new());
        let server = serve_with(config_open(), gadget, Arc::new(FakeReplyWait::new())).await;
        assert_eq!(
            http_request(server.port, "GET", "/nope", None, &[]).await.0,
            404
        );
        assert_eq!(
            http_request(server.port, "POST", "/nope", Some("{}"), &[])
                .await
                .0,
            404
        );
    }

    #[tokio::test]
    async fn post_invalid_json_is_400() {
        let gadget = Arc::new(FakeGadget::new());
        let (status, _, raw) = completion_case(gadget, "{not json").await;
        assert_eq!(status, 400);
        assert_error_contains(&raw, "invalid JSON");
    }

    #[tokio::test]
    async fn post_without_content_is_400() {
        let gadget = Arc::new(FakeGadget::new());
        let server = serve_with(config_open(), gadget, Arc::new(FakeReplyWait::new())).await;
        let (status, _, _) = post(server.port, r#"{"messages": []}"#, &[]).await;
        assert_eq!(status, 400);
    }

    #[tokio::test]
    async fn post_denied_without_key() {
        let config = Config {
            api_keys: vec![api_key("k1")],
            ..config_open()
        };
        let gadget = Arc::new(FakeGadget::new());
        let server = serve_with(config, gadget, Arc::new(FakeReplyWait::new())).await;
        let (status, _, _) = post(server.port, r#"{"messages": [{"content": "hi"}]}"#, &[]).await;
        assert_eq!(status, 403);
    }

    #[tokio::test]
    async fn post_scoped_key_to_its_model_succeeds() {
        let gadget = gadget_with_reply(json!({"ok": true, "response": "plain answer"}));
        let server = serve_with(
            config_scoped(),
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
        )
        .await;
        let (status, _, raw) = post(
            server.port,
            r#"{"messages": [{"role": "user", "content": "hi"}], "wait_reply": false, "model": "alice"}"#,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(
            json_body(&raw)["choices"][0]["message"]["content"],
            "plain answer"
        );
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].1,
            Some("12345678-1234-1234-1234-1234567890ab".to_string())
        );
    }

    #[tokio::test]
    async fn post_scoped_key_prefixed_address_is_404() {
        let (status, raw) = scoped_post(
            r#"{"messages": [{"role": "user", "content": "hi"}], "wait_reply": false, "model": "muse/alice"}"#,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 404, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(json_body(&raw)["error"]["code"], "model_not_found");
    }

    #[tokio::test]
    async fn post_scoped_key_to_other_model_is_403() {
        let (status, raw) = scoped_post(
            r#"{"messages": [{"role": "user", "content": "hi"}], "wait_reply": false, "model": "bob"}"#,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 403);
        assert_denied(&raw);
    }

    #[tokio::test]
    async fn post_scoped_key_uuid_address_is_404() {
        let (status, raw) = scoped_post(
            r#"{"messages": [{"role": "user", "content": "hi"}], "wait_reply": false, "model": "muse/aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"}"#,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 404);
        assert_eq!(json_body(&raw)["error"]["code"], "model_not_found");
    }

    #[tokio::test]
    async fn post_scoped_key_default_model_is_403() {
        let (status, raw) = scoped_post(
            r#"{"messages": [{"role": "user", "content": "hi"}], "wait_reply": false, "model": "muse"}"#,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 403);
        assert_denied(&raw);
    }

    #[tokio::test]
    async fn post_scoped_key_main_address_is_404() {
        let (status, _) = scoped_post(
            r#"{"messages": [{"role": "user", "content": "hi"}], "wait_reply": false, "model": "muse/main"}"#,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 404);
    }

    #[tokio::test]
    async fn post_scoped_key_label_source_is_403() {
        // The default model sits outside the scope, with
        // or without a session source.
        let (status, raw) = scoped_post(
            r#"{"messages": [{"role": "user", "content": "hi"}], "wait_reply": false, "model": "muse"}"#,
            &[
                ("Authorization", "Bearer scoped"),
                ("X-Session-Id", "alice"),
            ],
        )
        .await;
        assert_eq!(status, 403);
        assert_denied(&raw);
    }

    #[tokio::test]
    async fn post_scoped_key_model_wins_over_source() {
        let (status, _) = scoped_post(
            r#"{"messages": [{"role": "user", "content": "hi"}], "wait_reply": false, "model": "alice"}"#,
            &[
                ("Authorization", "Bearer scoped"),
                ("X-Session-Id", "bob"),
            ],
        )
        .await;
        assert_eq!(status, 200);
    }

    #[tokio::test]
    async fn post_full_key_reaches_any_model() {
        let config = Config {
            api_keys: vec![api_key("full")],
            ..config_scoped()
        };
        let gadget = gadget_with_reply(json!({"ok": true, "response": "plain answer"}));
        let server = serve_with(config, gadget, Arc::new(FakeReplyWait::new())).await;
        let (status, _, _) = post(
            server.port,
            r#"{"messages": [{"role": "user", "content": "hi"}], "wait_reply": false, "model": "bob"}"#,
            &[("Authorization", "Bearer full")],
        )
        .await;
        assert_eq!(status, 200);
    }

    /// A fake gadget whose speak op answers fixed audio
    /// bytes, with the content type of the format asked.
    fn gadget_with_speech(content_type: &str) -> Arc<FakeGadget> {
        let gadget = FakeGadget::new();
        gadget.raw_replies.lock().unwrap().push_back(Ok(json!({
            "ok": true,
            "audio_base64": "YXVkaW8tYnl0ZXM=",
            "content_type": content_type,
        })));
        Arc::new(gadget)
    }

    async fn speech_post(
        config: Config,
        gadget: Arc<FakeGadget>,
        body: &str,
        headers: &[(&str, &str)],
    ) -> (u16, Option<String>, Vec<u8>) {
        let server = serve_with(config, gadget, Arc::new(FakeReplyWait::new())).await;
        http_request(server.port, "POST", "/v1/audio/speech", Some(body), headers).await
    }

    #[tokio::test]
    async fn post_speech_returns_mp3_bytes() {
        let gadget = gadget_with_speech("audio/mpeg");
        let (status, content_type, raw) = speech_post(
            config_open(),
            gadget.clone(),
            r#"{"model": "Muse", "input": "hello", "voice": "alloy", "speed": 1.5}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(content_type.as_deref(), Some("audio/mpeg"));
        assert_eq!(raw, b"audio-bytes");
        // Voice and speed are accepted and ignored: the
        // socket op carries text and format only, and no
        // turn is sent, so no session starts.
        assert_eq!(
            gadget.raw_sent.lock().unwrap().as_slice(),
            [json!({"op": "speak", "text": "hello", "format": "mp3"})]
        );
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn post_speech_pcm_maps_to_pcm16() {
        let gadget = gadget_with_speech("audio/L16;rate=24000;channels=1");
        let (status, content_type, raw) = speech_post(
            config_open(),
            gadget.clone(),
            r#"{"model": "muse", "input": "hello", "response_format": "pcm"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(
            content_type.as_deref(),
            Some("audio/L16;rate=24000;channels=1")
        );
        assert_eq!(
            gadget.raw_sent.lock().unwrap().as_slice(),
            [json!({"op": "speak", "text": "hello", "format": "pcm16"})]
        );
    }

    #[tokio::test]
    async fn post_speech_denied_without_key() {
        let gadget = gadget_with_speech("audio/mpeg");
        let (status, _, raw) = speech_post(
            config_scoped(),
            gadget.clone(),
            r#"{"model": "alice", "input": "hello"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 403);
        assert_denied(&raw);
        assert!(gadget.raw_sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn post_speech_scoped_key_to_other_model_is_403() {
        let gadget = gadget_with_speech("audio/mpeg");
        let (status, _, raw) = speech_post(
            config_scoped(),
            gadget.clone(),
            r#"{"model": "bob", "input": "hello"}"#,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 403);
        assert_denied(&raw);
        assert!(gadget.raw_sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn post_speech_unknown_model_is_404() {
        let gadget = gadget_with_speech("audio/mpeg");
        let (status, _, raw) = speech_post(
            config_open(),
            gadget.clone(),
            r#"{"model": "nope", "input": "hello"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 404);
        assert_eq!(json_body(&raw)["error"]["code"], "model_not_found");
        assert!(gadget.raw_sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn post_speech_omitted_model_single_reachable() {
        // The scoped key reaches exactly one model: the
        // omitted model resolves to it, as in completions.
        let gadget = gadget_with_speech("audio/mpeg");
        let (status, _, raw) = speech_post(
            config_scoped(),
            gadget.clone(),
            r#"{"input": "hello"}"#,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(raw, b"audio-bytes");
    }

    #[tokio::test]
    async fn post_speech_omitted_model_default() {
        let gadget = gadget_with_speech("audio/mpeg");
        let (status, _, raw) =
            speech_post(config_open(), gadget.clone(), r#"{"input": "hello"}"#, &[]).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(raw, b"audio-bytes");
    }

    #[tokio::test]
    async fn post_speech_unsupported_format_is_named_400() {
        for body in [
            r#"{"model": "muse", "input": "hello", "response_format": "opus"}"#,
            r#"{"model": "muse", "input": "hello", "response_format": "wav"}"#,
            r#"{"model": "muse", "input": "hello", "response_format": 7}"#,
        ] {
            let gadget = gadget_with_speech("audio/mpeg");
            let (status, _, raw) = speech_post(config_open(), gadget.clone(), body, &[]).await;
            assert_eq!(status, 400, "{body}");
            let error = &json_body(&raw)["error"];
            assert_eq!(error["code"], "unsupported_response_format");
            assert_eq!(error["param"], "response_format");
            assert_eq!(error["type"], "invalid_request_error");
            assert!(gadget.raw_sent.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn post_speech_input_required_and_bounded() {
        for body in [
            r#"{"model": "muse"}"#,
            r#"{"model": "muse", "input": ""}"#,
            r#"{"model": "muse", "input": "   "}"#,
            r#"{"model": "muse", "input": 7}"#,
        ] {
            let gadget = gadget_with_speech("audio/mpeg");
            let (status, _, raw) = speech_post(config_open(), gadget.clone(), body, &[]).await;
            assert_eq!(status, 400, "{body}");
            assert_eq!(json_body(&raw)["error"]["code"], "invalid_input");
            assert_eq!(json_body(&raw)["error"]["param"], "input");
            assert!(gadget.raw_sent.lock().unwrap().is_empty());
        }
        let long = format!(
            r#"{{"model": "muse", "input": "{}"}}"#,
            "a".repeat(MAX_SPEECH_INPUT_CHARS + 1)
        );
        let gadget = gadget_with_speech("audio/mpeg");
        let (status, _, raw) = speech_post(config_open(), gadget.clone(), &long, &[]).await;
        assert_eq!(status, 400);
        assert_eq!(json_body(&raw)["error"]["code"], "input_too_long");
        assert!(gadget.raw_sent.lock().unwrap().is_empty());
        // Exactly at the bound speaks.
        let at_bound = format!(
            r#"{{"model": "muse", "input": "{}"}}"#,
            "a".repeat(MAX_SPEECH_INPUT_CHARS)
        );
        let gadget = gadget_with_speech("audio/mpeg");
        let (status, _, _) = speech_post(config_open(), gadget, &at_bound, &[]).await;
        assert_eq!(status, 200);
    }

    #[tokio::test]
    async fn post_speech_backend_failure_is_502() {
        let gadget = FakeGadget::new();
        gadget.raw_replies.lock().unwrap().push_back(Ok(json!({
            "ok": false, "status": 403, "error": "speak refused with status 403",
        })));
        let (status, _, raw) = speech_post(
            config_open(),
            Arc::new(gadget),
            r#"{"model": "muse", "input": "hello"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 502);
        assert!(
            json_body(&raw)["error"]["message"]
                .as_str()
                .unwrap()
                .contains("speak refused"),
            "{}",
            String::from_utf8_lossy(&raw)
        );
    }

    /// A tunnel responder for one image generation: the
    /// lifecycle routes, a history carrying one media
    /// reference in the proven shapes, and `fs.read`
    /// paging the image in two pages by offset. With
    /// `with_image` false the history carries no
    /// reference.
    fn images_responder(with_image: bool) -> NoiseResponder {
        Arc::new(move |_, path, body| {
            let (status, reply) = if path == "/session/start" {
                (200, json!({"session_id": VOLATILE_ID}))
            } else if path.starts_with("/chat/history") {
                let events = if with_image {
                    json!([
                        {"event_name": "message.user", "seq": 1,
                         "payload": {"content": "draw"}},
                        {"event_name": "delta.presentation", "seq": 2,
                         "payload": {"resources": [
                             {"path": "sandbox://workspace/blob:\
                                       11111111-2222-3333-4444-555555555555",
                              "mime": "image/webp", "width": 64,
                              "height": 64, "byte_len": 11},
                             {"path": "workspace/blob:\
                                       11111111-2222-3333-4444-555555555555"},
                         ]}},
                    ])
                } else {
                    json!([{"event_name": "message.assistant", "seq": 1,
                            "payload": {"content": "no image"}}])
                };
                (200, json!({"chat_events": events}))
            } else if path == "/fs/read" {
                // Two pages by offset: "image-" then "bytes".
                if body["offset"].as_u64().unwrap_or(0) == 0 {
                    (
                        200,
                        json!({"data_base64": "aW1hZ2Ut", "eof": false,
                                 "len": 6, "offset": 0, "read_only": true}),
                    )
                } else {
                    (
                        200,
                        json!({"data_base64": "Ynl0ZXM=", "eof": true,
                                 "len": 5, "offset": 6, "read_only": true}),
                    )
                }
            } else if path == "/session/delete" {
                (200, json!({"deleted": true}))
            } else {
                (200, json!({"ok": true}))
            };
            vec![FakeFrame::Response(
                status,
                serde_json::to_vec(&reply).unwrap(),
                true,
            )]
        })
    }

    /// Serve the images world: fake web gateway, fake
    /// Noise tunnel, a gadget answering the generation
    /// turn. The harvest poll is shortened so the
    /// no-image case fails fast.
    async fn images_server(
        config: Config,
        with_image: bool,
    ) -> (
        TestServer<FakeGadget, FakeReplyWait>,
        Arc<Mutex<Vec<RecordedNoiseRequest>>>,
        Arc<FakeGadget>,
    ) {
        let (gateway_url, recorded) = start_fake_noise(images_responder(with_image)).await;
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "Here it is."}));
        let mut shim = shim_with_web_noise(config, gadget.clone(), &gateway_url);
        shim.client.harvest_poll_bound = Duration::from_millis(300);
        shim.client.harvest_poll_interval = Duration::from_millis(10);
        (serve_shim(shim).await, recorded, gadget)
    }

    async fn images_post(
        port: u16,
        body: &str,
        headers: &[(&str, &str)],
    ) -> (u16, Option<String>, Vec<u8>) {
        http_request(port, "POST", "/v1/images/generations", Some(body), headers).await
    }

    #[tokio::test]
    async fn post_images_returns_b64_and_deletes_session() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (server, recorded, gadget) = images_server(config_with_web(&base), true).await;
        let (status, _, raw) = images_post(
            server.port,
            r#"{"prompt": "a red bicycle", "n": 2, "size": "1024x1024",
                "quality": "high", "style": "vivid"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        let body = json_body(&raw);
        assert!(body["created"].is_u64());
        let data = body["data"].as_array().unwrap();
        // One reference harvested, at most n: the count is
        // a request, not a guarantee.
        assert_eq!(data.len(), 1);
        assert_eq!(data[0]["b64_json"], "aW1hZ2UtYnl0ZXM=");
        // Start, rename, history, two fs.read pages, delete:
        // the volatile session never survives the request.
        let paths = noise_paths(&recorded);
        assert_eq!(paths.first().map(String::as_str), Some("/session/start"));
        assert_eq!(paths.get(1).map(String::as_str), Some("/session/rename"));
        assert!(
            paths.iter().any(|path| path.starts_with("/chat/history")),
            "{paths:?}"
        );
        assert_eq!(
            paths.iter().filter(|path| *path == "/fs/read").count(),
            2,
            "{paths:?}"
        );
        assert!(wait_for_path(&recorded, "/session/delete", Duration::from_secs(15)).await);
        let paths = noise_paths(&recorded);
        assert_eq!(paths.last().map(String::as_str), Some("/session/delete"));
        // The turn ran in the volatile session and carried
        // the count, the size, and the prompt.
        let asks = gadget.ask_calls.lock().unwrap();
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].1.as_deref(), Some(VOLATILE_ID));
        assert!(asks[0].0.contains("exactly 2 images"), "{}", asks[0].0);
        assert!(asks[0].0.contains("1024x1024"), "{}", asks[0].0);
        assert!(asks[0].0.contains("a red bicycle"), "{}", asks[0].0);
    }

    #[tokio::test]
    async fn post_images_auth_scope_and_omitted_model() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let config = Config {
            api_keys: vec![scoped_key("scoped", &["alice"])],
            models: vec![
                decl("alice", ModelKind::Session(THREAD_ID.to_string())),
                decl(
                    "bob",
                    ModelKind::Session("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string()),
                ),
            ],
            ..config_with_web(&base)
        };
        let (server, recorded, gadget) = images_server(config, true).await;
        // No key: the completions denial.
        let (status, _, raw) = images_post(server.port, r#"{"prompt": "x"}"#, &[]).await;
        assert_eq!(status, 403);
        assert_denied(&raw);
        // A model outside the scope: denied. Unknown: 404.
        let (status, _, raw) = images_post(
            server.port,
            r#"{"model": "bob", "prompt": "x"}"#,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 403);
        assert_denied(&raw);
        let (status, _, raw) = images_post(
            server.port,
            r#"{"model": "nope", "prompt": "x"}"#,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 404);
        assert_eq!(json_body(&raw)["error"]["code"], "model_not_found");
        assert!(recorded.lock().unwrap().is_empty());
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
        // Omitted model under a single-model scope serves,
        // in a volatile session, not the bound session.
        let (status, _, raw) = images_post(
            server.port,
            r#"{"prompt": "x"}"#,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        let asks = gadget.ask_calls.lock().unwrap();
        assert_eq!(asks[0].1.as_deref(), Some(VOLATILE_ID));
    }

    #[tokio::test]
    async fn post_images_field_errors_are_named_400() {
        let cases: [(&str, &str, &str); 9] = [
            (r#"{}"#, "invalid_prompt", "prompt"),
            (r#"{"prompt": ""}"#, "invalid_prompt", "prompt"),
            (r#"{"prompt": 7}"#, "invalid_prompt", "prompt"),
            (r#"{"prompt": "x", "n": 0}"#, "invalid_n", "n"),
            (r#"{"prompt": "x", "n": 5}"#, "invalid_n", "n"),
            (r#"{"prompt": "x", "n": 1.5}"#, "invalid_n", "n"),
            (r#"{"prompt": "x", "size": 7}"#, "invalid_size", "size"),
            (
                r#"{"prompt": "x", "response_format": "url"}"#,
                "unsupported_response_format",
                "response_format",
            ),
            (
                r#"{"prompt": "x", "response_format": "png"}"#,
                "unsupported_response_format",
                "response_format",
            ),
        ];
        for (body, code, param) in cases {
            let gadget = Arc::new(FakeGadget::new());
            let server = serve_with(
                config_open(),
                gadget.clone(),
                Arc::new(FakeReplyWait::new()),
            )
            .await;
            let (status, _, raw) = images_post(server.port, body, &[]).await;
            assert_eq!(status, 400, "{body}");
            let error = &json_body(&raw)["error"];
            assert_eq!(error["code"], code, "{body}");
            assert_eq!(error["param"], param, "{body}");
            assert_eq!(error["type"], "invalid_request_error", "{body}");
            assert!(gadget.ask_calls.lock().unwrap().is_empty(), "{body}");
        }
        // Past the prompt bound, named; the bound itself
        // is exact in the module constant.
        let long = format!(
            r#"{{"prompt": "{}"}}"#,
            "a".repeat(MAX_IMAGE_PROMPT_CHARS + 1)
        );
        let gadget = Arc::new(FakeGadget::new());
        let server = serve_with(
            config_open(),
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
        )
        .await;
        let (status, _, raw) = images_post(server.port, &long, &[]).await;
        assert_eq!(status, 400);
        assert_eq!(json_body(&raw)["error"]["code"], "prompt_too_long");
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn post_images_no_image_is_502_and_still_deletes() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (server, recorded, _) = images_server(config_with_web(&base), false).await;
        let (status, _, raw) = images_post(server.port, r#"{"prompt": "x"}"#, &[]).await;
        assert_eq!(status, 502);
        assert!(
            json_body(&raw)["error"]["message"]
                .as_str()
                .unwrap()
                .contains("produced no image"),
            "{}",
            String::from_utf8_lossy(&raw)
        );
        assert!(wait_for_path(&recorded, "/session/delete", Duration::from_secs(15)).await);
        assert_eq!(
            noise_paths(&recorded).last().map(String::as_str),
            Some("/session/delete")
        );
    }

    #[tokio::test]
    async fn post_images_without_web_credential_fails_explicitly() {
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "never"}));
        let server = serve_with(
            config_open(),
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
        )
        .await;
        let (status, _, raw) = images_post(server.port, r#"{"prompt": "x"}"#, &[]).await;
        assert_eq!(status, 502);
        assert!(
            json_body(&raw)["error"]["message"]
                .as_str()
                .unwrap()
                .contains("web credential not configured"),
            "{}",
            String::from_utf8_lossy(&raw)
        );
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
    }

    /// A tunnel responder for one image edit: chunked
    /// `fs.write` staging with a size ledger, `fs.stat`,
    /// the lifecycle routes, a history carrying the
    /// staged reference beside the edited
    /// `imagine_media` result, `fs.read` paging, and
    /// `fs.delete`. With `with_image` false the history
    /// carries only the staged reference.
    fn edits_responder(with_image: bool) -> NoiseResponder {
        let sizes: Arc<Mutex<std::collections::HashMap<String, u64>>> =
            Arc::new(Mutex::new(std::collections::HashMap::new()));
        Arc::new(move |_, path, body| {
            let (status, reply) = if path == "/fs/write" {
                let encoded = body["data_base64"].as_str().unwrap_or_default();
                let padding = encoded.bytes().rev().take_while(|b| *b == b'=').count();
                let written = (encoded.len() / 4 * 3).saturating_sub(padding) as u64;
                let staged_path = body["path"].as_str().unwrap_or_default().to_string();
                let mut sizes = sizes.lock().unwrap();
                if body["overwrite"] == json!(true) {
                    sizes.insert(staged_path.clone(), written);
                } else {
                    *sizes.entry(staged_path.clone()).or_default() += written;
                }
                (
                    200,
                    json!({"path": staged_path, "bytes_written": written,
                           "append": body["append"]}),
                )
            } else if path == "/fs/stat" {
                let staged_path = body["path"].as_str().unwrap_or_default();
                let size = sizes.lock().unwrap().get(staged_path).copied().unwrap_or(0);
                (
                    200,
                    json!({"path": staged_path, "kind": "file", "size": size,
                           "modified_ms": 1, "read_only": false}),
                )
            } else if path == "/session/start" {
                (200, json!({"session_id": VOLATILE_ID}))
            } else if path.starts_with("/chat/history") {
                let staged: Vec<Value> = sizes
                    .lock()
                    .unwrap()
                    .keys()
                    .map(|staged_path| json!({"path": format!("sandbox://{staged_path}")}))
                    .collect();
                let mut resources = staged;
                if with_image {
                    resources.push(json!({
                        "path": "workspace/imagine_media/edit-1.webp",
                        "mime_type": "image/webp", "width": 64,
                        "height": 64, "size_bytes": 11,
                    }));
                }
                (
                    200,
                    json!({"chat_events": [
                        {"event_name": "delta.presentation", "seq": 1,
                         "payload": {"resources": resources}},
                    ]}),
                )
            } else if path == "/fs/read" {
                if body["offset"].as_u64().unwrap_or(0) == 0 {
                    (
                        200,
                        json!({"data_base64": "ZWRpdGVkLQ==", "eof": false,
                                 "len": 7, "offset": 0, "read_only": true}),
                    )
                } else {
                    (
                        200,
                        json!({"data_base64": "Ynl0ZXM=", "eof": true,
                                 "len": 5, "offset": 7, "read_only": true}),
                    )
                }
            } else if path == "/session/delete" {
                (200, json!({"deleted": true}))
            } else if path == "/fs/delete" {
                (200, json!({"path": body["path"]}))
            } else {
                (200, json!({"ok": true}))
            };
            vec![FakeFrame::Response(
                status,
                serde_json::to_vec(&reply).unwrap(),
                true,
            )]
        })
    }

    /// Serve the edits world: fake web gateway, fake
    /// Noise tunnel, a gadget answering the edit turn.
    /// The harvest poll and the upload chunk shrink so
    /// the no-image case fails fast and staging chunks.
    async fn edits_server(
        config: Config,
        with_image: bool,
    ) -> (
        TestServer<FakeGadget, FakeReplyWait>,
        Arc<Mutex<Vec<RecordedNoiseRequest>>>,
        Arc<FakeGadget>,
    ) {
        let (gateway_url, recorded) = start_fake_noise(edits_responder(with_image)).await;
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "Edited."}));
        let mut shim = shim_with_web_noise(config, gadget.clone(), &gateway_url);
        shim.client.harvest_poll_bound = Duration::from_millis(300);
        shim.client.harvest_poll_interval = Duration::from_millis(10);
        shim.client.upload_chunk_bytes = 8;
        (serve_shim(shim).await, recorded, gadget)
    }

    /// One multipart form body: text fields and file
    /// fields under one boundary.
    fn multipart_body(parts: &[(&str, Option<&str>, &[u8])]) -> Vec<u8> {
        let mut body = Vec::new();
        for (name, filename, data) in parts {
            body.extend_from_slice(b"--BOUNDARY\r\nContent-Disposition: form-data; ");
            body.extend_from_slice(format!("name=\"{name}\"").as_bytes());
            if let Some(filename) = filename {
                body.extend_from_slice(format!("; filename=\"{filename}\"").as_bytes());
            }
            body.extend_from_slice(b"\r\n\r\n");
            body.extend_from_slice(data);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(b"--BOUNDARY--\r\n");
        body
    }

    const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\nreference-bytes-here";

    async fn edits_post(
        port: u16,
        body: &[u8],
        headers: &[(&str, &str)],
    ) -> (u16, Option<String>, Vec<u8>) {
        let mut all_headers = vec![("Content-Type", "multipart/form-data; boundary=BOUNDARY")];
        all_headers.extend_from_slice(headers);
        http_request_bytes(port, "POST", "/v1/images/edits", Some(body), &all_headers).await
    }

    #[tokio::test]
    async fn post_image_edits_stages_harvests_and_deletes() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (server, recorded, gadget) = edits_server(config_with_web(&base), true).await;
        let body = multipart_body(&[
            ("prompt", None, b"make it blue"),
            ("n", None, b"2"),
            ("size", None, b"1024x1024"),
            ("quality", None, b"high"),
            ("background", None, b"opaque"),
            ("output_format", None, b"png"),
            ("input_fidelity", None, b"high"),
            ("moderation", None, b"auto"),
            ("user", None, b"someone"),
            ("response_format", None, b"b64_json"),
            ("image", Some("ref.png"), PNG_BYTES),
            ("mask", Some("mask.png"), PNG_BYTES),
        ]);
        let (status, _, raw) = edits_post(server.port, &body, &[]).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        let answer = json_body(&raw);
        assert!(answer["created"].is_u64());
        let data = answer["data"].as_array().unwrap();
        assert_eq!(data.len(), 1);
        assert_eq!(data[0]["b64_json"], "ZWRpdGVkLWJ5dGVz");
        // Staging chunks, stat, session, history, read
        // pages, session delete, staged deletes: nothing
        // survives the request.
        let paths = noise_paths(&recorded);
        assert_eq!(paths.first().map(String::as_str), Some("/fs/write"));
        assert!(paths.iter().any(|path| path == "/fs/stat"), "{paths:?}");
        assert!(
            paths.iter().filter(|path| *path == "/fs/write").count() > 2,
            "{paths:?}"
        );
        assert_eq!(
            paths.iter().filter(|path| *path == "/fs/delete").count(),
            2,
            "{paths:?}"
        );
        assert_eq!(
            paths
                .iter()
                .filter(|path| *path == "/session/delete")
                .count(),
            1,
            "{paths:?}"
        );
        // The first chunk overwrites, the rest append,
        // and every chunk carries the proven fields.
        let writes: Vec<Value> = recorded
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.path == "/fs/write")
            .map(|request| request.body.clone())
            .collect();
        assert_eq!(writes[0]["overwrite"], true);
        assert_eq!(writes[0]["append"], false);
        assert_eq!(writes[0]["create_parent"], true);
        assert_eq!(writes[1]["overwrite"], false);
        assert_eq!(writes[1]["append"], true);
        assert_eq!(writes[1]["offset"], 8);
        // The turn ran in the volatile session and cited
        // the reference, the mask, the count, and the size.
        let asks = gadget.ask_calls.lock().unwrap();
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].1.as_deref(), Some(VOLATILE_ID));
        assert!(
            asks[0].0.contains("exactly 2 edited images"),
            "{}",
            asks[0].0
        );
        assert!(asks[0].0.contains("1024x1024"), "{}", asks[0].0);
        assert!(
            asks[0].0.contains("sandbox://workspace/user/files/"),
            "{}",
            asks[0].0
        );
        assert!(
            asks[0].0.contains("mask image is sandbox://"),
            "{}",
            asks[0].0
        );
        assert!(asks[0].0.contains("make it blue"), "{}", asks[0].0);
    }

    #[tokio::test]
    async fn post_image_edits_auth_scope_and_omitted_model() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let config = Config {
            api_keys: vec![scoped_key("scoped", &["alice"])],
            models: vec![
                decl("alice", ModelKind::Session(THREAD_ID.to_string())),
                decl(
                    "bob",
                    ModelKind::Session("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string()),
                ),
            ],
            ..config_with_web(&base)
        };
        let (server, recorded, gadget) = edits_server(config, true).await;
        let form = |model: Option<&str>| {
            let mut parts: Vec<(&str, Option<&str>, &[u8])> =
                vec![("prompt", None, b"x"), ("image", Some("r.png"), PNG_BYTES)];
            if let Some(model) = model {
                parts.push(("model", None, model.as_bytes()));
            }
            multipart_body(&parts)
        };
        // No key: the generations denial.
        let (status, _, raw) = edits_post(server.port, &form(None), &[]).await;
        assert_eq!(status, 403);
        assert_denied(&raw);
        // A model outside the scope: denied. Unknown: 404.
        let (status, _, _) = edits_post(
            server.port,
            &form(Some("bob")),
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 403);
        let (status, _, raw) = edits_post(
            server.port,
            &form(Some("nope")),
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 404);
        assert_eq!(json_body(&raw)["error"]["code"], "model_not_found");
        assert!(recorded.lock().unwrap().is_empty());
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
        // Omitted model under a single-model scope serves,
        // in a volatile session, not the bound session.
        let (status, _, raw) = edits_post(
            server.port,
            &form(None),
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        let asks = gadget.ask_calls.lock().unwrap();
        assert_eq!(asks[0].1.as_deref(), Some(VOLATILE_ID));
    }

    #[tokio::test]
    async fn post_image_edits_field_and_file_errors_are_named_400() {
        // One file past the file bound, magic intact.
        let mut oversized = PNG_BYTES.to_vec();
        oversized.resize(MAX_IMAGE_FILE_BYTES + 1, 0);
        let long_prompt = vec![b'x'; MAX_IMAGE_PROMPT_CHARS + 1];
        let cases: Vec<(Vec<u8>, &str, &str)> = vec![
            (
                multipart_body(&[("image", Some("r.png"), PNG_BYTES)]),
                "invalid_prompt",
                "prompt",
            ),
            (
                multipart_body(&[("prompt", None, b"x")]),
                "invalid_image",
                "image",
            ),
            (
                multipart_body(&[
                    ("prompt", None, b"x"),
                    ("image", Some("r.txt"), b"plain text"),
                ]),
                "invalid_image",
                "image",
            ),
            (
                multipart_body(&[
                    ("prompt", None, b"x"),
                    ("image", Some("r.png"), PNG_BYTES),
                    ("mask", Some("m.txt"), b"plain text"),
                ]),
                "invalid_image",
                "mask",
            ),
            (
                multipart_body(&[
                    ("prompt", None, b"x"),
                    ("n", None, b"0"),
                    ("image", Some("r.png"), PNG_BYTES),
                ]),
                "invalid_n",
                "n",
            ),
            (
                multipart_body(&[
                    ("prompt", None, b"x"),
                    ("response_format", None, b"url"),
                    ("image", Some("r.png"), PNG_BYTES),
                ]),
                "unsupported_response_format",
                "response_format",
            ),
            (
                multipart_body(&[
                    ("prompt", None, b"x"),
                    ("image", Some("a.png"), PNG_BYTES),
                    ("image", Some("b.png"), PNG_BYTES),
                    ("image", Some("c.png"), PNG_BYTES),
                    ("image", Some("d.png"), PNG_BYTES),
                    ("image", Some("e.png"), PNG_BYTES),
                ]),
                "invalid_image",
                "image",
            ),
            (
                multipart_body(&[
                    ("prompt", None, b"x"),
                    ("image", Some("r.png"), PNG_BYTES),
                    ("mask", Some("a.png"), PNG_BYTES),
                    ("mask", Some("b.png"), PNG_BYTES),
                ]),
                "invalid_mask",
                "mask",
            ),
            (
                multipart_body(&[
                    ("prompt", None, b"x"),
                    ("n", None, b"5"),
                    ("image", Some("r.png"), PNG_BYTES),
                ]),
                "invalid_n",
                "n",
            ),
            (
                multipart_body(&[
                    ("prompt", None, &long_prompt),
                    ("image", Some("r.png"), PNG_BYTES),
                ]),
                "prompt_too_long",
                "prompt",
            ),
            (
                multipart_body(&[
                    ("prompt", Some("p.txt"), b"x"),
                    ("image", Some("r.png"), PNG_BYTES),
                ]),
                "invalid_prompt",
                "prompt",
            ),
            (
                multipart_body(&[
                    ("prompt", None, b"\xff\xfe"),
                    ("image", Some("r.png"), PNG_BYTES),
                ]),
                "invalid_prompt",
                "prompt",
            ),
            (
                multipart_body(&[
                    ("prompt", None, b"x"),
                    ("image[]", Some("r.txt"), b"plain text"),
                ]),
                "invalid_image",
                "image",
            ),
            (
                multipart_body(&[("prompt", None, b"x"), ("image", Some("r.png"), &oversized)]),
                "image_too_large",
                "image",
            ),
            (
                multipart_body(&[
                    ("prompt", None, b"x"),
                    ("image", Some("r.png"), PNG_BYTES),
                    ("mask", Some("m.png"), &oversized),
                ]),
                "image_too_large",
                "mask",
            ),
        ];
        for (body, code, param) in cases {
            let gadget = Arc::new(FakeGadget::new());
            let server = serve_with(
                config_open(),
                gadget.clone(),
                Arc::new(FakeReplyWait::new()),
            )
            .await;
            let (status, _, raw) = edits_post(server.port, &body, &[]).await;
            assert_eq!(status, 400, "{code}");
            let error = &json_body(&raw)["error"];
            assert_eq!(error["code"], code);
            assert_eq!(error["param"], param);
            assert_eq!(error["type"], "invalid_request_error");
            assert!(gadget.ask_calls.lock().unwrap().is_empty(), "{code}");
        }
        // A non-multipart body is the named 400.
        let gadget = Arc::new(FakeGadget::new());
        let server = serve_with(
            config_open(),
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
        )
        .await;
        let (status, _, raw) =
            http_request(server.port, "POST", "/v1/images/edits", Some("{}"), &[]).await;
        assert_eq!(status, 400);
        assert_eq!(json_body(&raw)["error"]["code"], "invalid_multipart");
    }

    #[tokio::test]
    async fn post_image_edits_no_image_is_502_and_still_deletes() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (server, recorded, _) = edits_server(config_with_web(&base), false).await;
        let body = multipart_body(&[("prompt", None, b"x"), ("image", Some("r.png"), PNG_BYTES)]);
        let (status, _, raw) = edits_post(server.port, &body, &[]).await;
        assert_eq!(status, 502);
        assert!(
            json_body(&raw)["error"]["message"]
                .as_str()
                .unwrap()
                .contains("produced no image"),
            "{}",
            String::from_utf8_lossy(&raw)
        );
        assert!(wait_for_path(&recorded, "/session/delete", Duration::from_secs(15)).await);
        let paths = noise_paths(&recorded);
        assert!(
            paths.iter().any(|path| path == "/session/delete"),
            "{paths:?}"
        );
        assert!(paths.iter().any(|path| path == "/fs/delete"), "{paths:?}");
    }

    #[tokio::test]
    async fn post_image_edits_without_web_credential_fails_explicitly() {
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "never"}));
        let server = serve_with(
            config_open(),
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
        )
        .await;
        let body = multipart_body(&[("prompt", None, b"x"), ("image", Some("r.png"), PNG_BYTES)]);
        let (status, _, raw) = edits_post(server.port, &body, &[]).await;
        assert_eq!(status, 502);
        assert!(
            json_body(&raw)["error"]["message"]
                .as_str()
                .unwrap()
                .contains("web credential not configured"),
            "{}",
            String::from_utf8_lossy(&raw)
        );
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
    }

    fn gadget_with_reply(reply: Value) -> Arc<FakeGadget> {
        Arc::new(FakeGadget::new().with_ask_replies(vec![Ok(reply)]))
    }

    /// A tunnel responder for one video job: lifecycle
    /// routes, staging, a history carrying the widget
    /// video entry beside an audio entry, `fs.read`
    /// paging, and deletes. With `with_video` false the
    /// history carries audio only.
    fn videos_responder(with_video: bool) -> NoiseResponder {
        let sizes: Arc<Mutex<std::collections::HashMap<String, u64>>> =
            Arc::new(Mutex::new(std::collections::HashMap::new()));
        Arc::new(move |_, path, body| {
            let (status, reply) = if path == "/session/start" {
                (200, json!({"session_id": VOLATILE_ID}))
            } else if path == "/fs/write" {
                let encoded = body["data_base64"].as_str().unwrap_or_default();
                let padding = encoded.bytes().rev().take_while(|b| *b == b'=').count();
                let written = (encoded.len() / 4 * 3).saturating_sub(padding) as u64;
                let staged_path = body["path"].as_str().unwrap_or_default().to_string();
                let mut sizes = sizes.lock().unwrap();
                if body["overwrite"] == json!(true) {
                    sizes.insert(staged_path.clone(), written);
                } else {
                    *sizes.entry(staged_path.clone()).or_default() += written;
                }
                (
                    200,
                    json!({"path": staged_path, "bytes_written": written,
                           "append": body["append"]}),
                )
            } else if path == "/fs/stat" {
                let staged_path = body["path"].as_str().unwrap_or_default();
                let size = sizes.lock().unwrap().get(staged_path).copied().unwrap_or(0);
                (
                    200,
                    json!({"path": staged_path, "kind": "file", "size": size,
                           "modified_ms": 1, "read_only": false}),
                )
            } else if path.starts_with("/chat/history") {
                let widget = if with_video {
                    json!({"data": {
                        "videos": [{
                            "path": "sandbox://workspace/video-projects/proj-1/clip-1.mp4",
                            "mime": "video/mp4", "label": "clip",
                            "size": 11, "duration": 4.0,
                        }],
                        "audios": [{
                            "path": "sandbox://workspace/video-projects/proj-1/voice.mp4",
                            "mime": "audio/mp4",
                        }],
                    }})
                } else {
                    json!({"data": {"audios": [{
                        "path": "sandbox://workspace/video-projects/proj-1/voice.mp4",
                        "mime": "audio/mp4",
                    }]}})
                };
                (
                    200,
                    json!({"chat_events": [
                        {"event_name": "message.assistant", "seq": 1,
                         "payload": {"content": "Done.", "widget": widget}},
                    ]}),
                )
            } else if path == "/fs/read" {
                // Two pages by offset: "video-" then "bytes".
                if body["offset"].as_u64().unwrap_or(0) == 0 {
                    (
                        200,
                        json!({"data_base64": "dmlkZW8t", "eof": false,
                               "len": 6, "offset": 0, "read_only": true}),
                    )
                } else {
                    (
                        200,
                        json!({"data_base64": "Ynl0ZXM=", "eof": true,
                               "len": 5, "offset": 6, "read_only": true}),
                    )
                }
            } else if path == "/session/delete" {
                (200, json!({"deleted": true}))
            } else {
                (200, json!({"ok": true}))
            };
            vec![FakeFrame::Response(
                status,
                serde_json::to_vec(&reply).unwrap(),
                true,
            )]
        })
    }

    /// Serve the videos world. The video poll interval
    /// shrinks so the no-video case fails fast against
    /// a shortened deadline through the poll loop: the
    /// deadline itself stays the job constant, so the
    /// no-video test deletes the job instead of waiting
    /// it out.
    async fn videos_server(
        config: Config,
        with_video: bool,
    ) -> (
        TestServer<FakeGadget, FakeReplyWait>,
        Arc<Mutex<Vec<RecordedNoiseRequest>>>,
        Arc<FakeGadget>,
    ) {
        let (gateway_url, recorded) = start_fake_noise(videos_responder(with_video)).await;
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "Generating."}));
        let mut shim = shim_with_web_noise(config, gadget.clone(), &gateway_url);
        shim.client.video_poll_interval = Duration::from_millis(10);
        shim.client.upload_chunk_bytes = 8;
        (serve_shim(shim).await, recorded, gadget)
    }

    async fn videos_post(
        port: u16,
        body: &[u8],
        headers: &[(&str, &str)],
    ) -> (u16, Option<String>, Vec<u8>) {
        let mut all_headers = vec![("Content-Type", "multipart/form-data; boundary=BOUNDARY")];
        all_headers.extend_from_slice(headers);
        http_request_bytes(port, "POST", "/v1/videos", Some(body), &all_headers).await
    }

    /// Poll one job until it leaves the active states.
    async fn videos_poll_done(port: u16, id: &str, headers: &[(&str, &str)]) -> Value {
        for _ in 0..200 {
            let (status, _, raw) =
                http_request(port, "GET", &format!("/v1/videos/{id}"), None, headers).await;
            assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
            let job = json_body(&raw);
            if job["status"] == "completed" || job["status"] == "failed" {
                return job;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("job {id} never finished");
    }

    #[tokio::test]
    async fn post_videos_create_poll_download_delete() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (server, recorded, gadget) = videos_server(config_with_web(&base), true).await;
        let body = multipart_body(&[
            ("prompt", None, b"a paper boat"),
            ("seconds", None, b"8"),
            ("size", None, b"1280x720"),
            ("unknown_field", None, b"ignored"),
            ("input_reference", Some("ref.png"), PNG_BYTES),
        ]);
        let (status, _, raw) = videos_post(server.port, &body, &[]).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        let job = json_body(&raw);
        assert_eq!(job["object"], "video");
        assert_eq!(job["status"], "queued");
        assert_eq!(job["progress"], 0);
        assert_eq!(job["seconds"], "8");
        assert_eq!(job["size"], "1280x720");
        assert_eq!(job["prompt"], "a paper boat");
        assert_eq!(job["error"], Value::Null);
        let id = job["id"].as_str().unwrap().to_string();
        let done = videos_poll_done(server.port, &id, &[]).await;
        assert_eq!(done["status"], "completed", "{done}");
        assert_eq!(done["progress"], 100);
        assert!(done["completed_at"].is_u64());
        // Content downloads the harvested bytes.
        let (status, content_type, raw) = http_request(
            server.port,
            "GET",
            &format!("/v1/videos/{id}/content"),
            None,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(content_type.as_deref(), Some("video/mp4"));
        assert_eq!(raw, b"video-bytes");
        // A variant this surface does not serve is a
        // named 400.
        let (status, _, raw) = http_request(
            server.port,
            "GET",
            &format!("/v1/videos/{id}/content?variant=thumbnail"),
            None,
            &[],
        )
        .await;
        assert_eq!(status, 400);
        assert_eq!(json_body(&raw)["error"]["code"], "unsupported_variant");
        // List carries the job; delete removes it.
        let (status, _, raw) = http_request(server.port, "GET", "/v1/videos", None, &[]).await;
        assert_eq!(status, 200);
        assert_eq!(json_body(&raw)["data"].as_array().unwrap().len(), 1);
        let (status, _, raw) = http_request(
            server.port,
            "DELETE",
            &format!("/v1/videos/{id}"),
            None,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(json_body(&raw)["deleted"], true);
        let (status, _, raw) =
            http_request(server.port, "GET", &format!("/v1/videos/{id}"), None, &[]).await;
        assert_eq!(status, 404);
        assert_eq!(json_body(&raw)["error"]["code"], "video_not_found");
        // Staging, session, history, read pages, session
        // delete, staged delete: nothing survives.
        assert!(wait_for_path(&recorded, "/session/delete", Duration::from_secs(15)).await);
        let paths = noise_paths(&recorded);
        assert!(paths.iter().any(|path| path == "/fs/write"), "{paths:?}");
        assert!(paths.iter().any(|path| path == "/fs/delete"), "{paths:?}");
        assert_eq!(
            paths.iter().filter(|path| *path == "/fs/read").count(),
            2,
            "{paths:?}"
        );
        // The turn ran in the volatile session and
        // carried the duration, the size, the staged
        // reference, and the prompt.
        let asks = gadget.ask_calls.lock().unwrap();
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].1.as_deref(), Some(VOLATILE_ID));
        assert!(asks[0].0.contains("8 seconds"), "{}", asks[0].0);
        assert!(asks[0].0.contains("1280x720"), "{}", asks[0].0);
        assert!(
            asks[0].0.contains("sandbox://workspace/user/files/"),
            "{}",
            asks[0].0
        );
        assert!(asks[0].0.contains("a paper boat"), "{}", asks[0].0);
    }

    #[tokio::test]
    async fn post_videos_json_form_and_defaults() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (server, _, _) = videos_server(config_with_web(&base), true).await;
        let (status, _, raw) = http_request(
            server.port,
            "POST",
            "/v1/videos",
            Some(r#"{"prompt": "a boat", "seconds": 12}"#),
            &[],
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        let job = json_body(&raw);
        assert_eq!(job["seconds"], "12");
        assert_eq!(job["size"], "720x1280");
        let id = job["id"].as_str().unwrap().to_string();
        let done = videos_poll_done(server.port, &id, &[]).await;
        assert_eq!(done["status"], "completed", "{done}");
    }

    #[tokio::test]
    async fn post_videos_auth_scope_and_ownership() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let config = Config {
            api_keys: vec![
                scoped_key("scoped", &["alice"]),
                scoped_key("other", &["alice"]),
            ],
            models: vec![
                decl("alice", ModelKind::Session(THREAD_ID.to_string())),
                decl(
                    "bob",
                    ModelKind::Session("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string()),
                ),
            ],
            ..config_with_web(&base)
        };
        let (server, recorded, gadget) = videos_server(config, true).await;
        let form = |model: Option<&str>| {
            let mut parts: Vec<(&str, Option<&str>, &[u8])> = vec![("prompt", None, b"x")];
            if let Some(model) = model {
                parts.push(("model", None, model.as_bytes()));
            }
            multipart_body(&parts)
        };
        // No key: the completions denial, on create and
        // on read alike.
        let (status, _, raw) = videos_post(server.port, &form(None), &[]).await;
        assert_eq!(status, 403);
        assert_denied(&raw);
        let (status, _, _) = http_request(server.port, "GET", "/v1/videos", None, &[]).await;
        assert_eq!(status, 403);
        // A model outside the scope: denied. Unknown: 404.
        let (status, _, _) = videos_post(
            server.port,
            &form(Some("bob")),
            &[("Authorization", concat!("Bearer ", "scoped"))],
        )
        .await;
        assert_eq!(status, 403);
        let (status, _, raw) = videos_post(
            server.port,
            &form(Some("nope")),
            &[("Authorization", concat!("Bearer ", "scoped"))],
        )
        .await;
        assert_eq!(status, 404, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(json_body(&raw)["error"]["code"], "model_not_found");
        assert!(recorded.lock().unwrap().is_empty());
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
        // Omitted model under a single-model scope
        // serves, in a volatile session.
        let (status, _, raw) = videos_post(
            server.port,
            &form(None),
            &[("Authorization", concat!("Bearer ", "scoped"))],
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        let id = json_body(&raw)["id"].as_str().unwrap().to_string();
        let done = videos_poll_done(
            server.port,
            &id,
            &[("Authorization", concat!("Bearer ", "scoped"))],
        )
        .await;
        assert_eq!(done["status"], "completed", "{done}");
        assert_eq!(done["model"], "alice");
        {
            let asks = gadget.ask_calls.lock().unwrap();
            assert_eq!(asks[0].1.as_deref(), Some(VOLATILE_ID));
        }
        // Another token sees the job as not found on
        // poll, content, and delete alike.
        for (method, path) in [
            ("GET", format!("/v1/videos/{id}")),
            ("GET", format!("/v1/videos/{id}/content")),
            ("DELETE", format!("/v1/videos/{id}")),
        ] {
            let (status, _, raw) = http_request(
                server.port,
                method,
                &path,
                None,
                &[("Authorization", concat!("Bearer ", "other"))],
            )
            .await;
            assert_eq!(status, 404, "{method} {path}");
            assert_eq!(json_body(&raw)["error"]["code"], "video_not_found");
        }
    }

    #[tokio::test]
    async fn post_videos_field_errors_are_named_400() {
        let cases: Vec<(Vec<u8>, &str, &str)> = vec![
            (multipart_body(&[]), "invalid_prompt", "prompt"),
            (
                multipart_body(&[("prompt", None, b"")]),
                "invalid_prompt",
                "prompt",
            ),
            (
                multipart_body(&[("prompt", Some("p.txt"), b"x")]),
                "invalid_prompt",
                "prompt",
            ),
            (
                multipart_body(&[("prompt", None, b"x"), ("seconds", None, b"5")]),
                "invalid_seconds",
                "seconds",
            ),
            (
                multipart_body(&[("prompt", None, b"x"), ("size", None, b"640x480")]),
                "invalid_size",
                "size",
            ),
            (
                multipart_body(&[
                    ("prompt", None, b"x"),
                    ("input_reference", Some("r.txt"), b"plain text"),
                ]),
                "invalid_input_reference",
                "input_reference",
            ),
            (
                multipart_body(&[
                    ("prompt", None, b"x"),
                    ("input_reference", Some("a.png"), PNG_BYTES),
                    ("input_reference", Some("b.png"), PNG_BYTES),
                ]),
                "invalid_input_reference",
                "input_reference",
            ),
            (
                multipart_body(&[("prompt", None, b"x"), ("input_reference", None, b"x")]),
                "invalid_input_reference",
                "input_reference",
            ),
        ];
        for (body, code, param) in cases {
            let gadget = Arc::new(FakeGadget::new());
            let server = serve_with(
                config_open(),
                gadget.clone(),
                Arc::new(FakeReplyWait::new()),
            )
            .await;
            let (status, _, raw) = videos_post(server.port, &body, &[]).await;
            assert_eq!(status, 400, "{}", String::from_utf8_lossy(&raw));
            let error = &json_body(&raw)["error"];
            assert_eq!(error["code"], code);
            assert_eq!(error["param"], param);
            assert!(gadget.ask_calls.lock().unwrap().is_empty());
        }
        // JSON shapes: bad seconds, a reference in JSON,
        // a non-string prompt.
        for (body, code, param) in [
            (
                r#"{"prompt": "x", "seconds": 5}"#,
                "invalid_seconds",
                "seconds",
            ),
            (
                r#"{"prompt": "x", "input_reference": "ref.png"}"#,
                "invalid_input_reference",
                "input_reference",
            ),
            (r#"{"prompt": 7}"#, "invalid_prompt", "prompt"),
            (r#"{"prompt": "x", "size": 7}"#, "invalid_size", "size"),
        ] {
            let gadget = Arc::new(FakeGadget::new());
            let server = serve_with(
                config_open(),
                gadget.clone(),
                Arc::new(FakeReplyWait::new()),
            )
            .await;
            let (status, _, raw) =
                http_request(server.port, "POST", "/v1/videos", Some(body), &[]).await;
            assert_eq!(status, 400, "{body}");
            let error = &json_body(&raw)["error"];
            assert_eq!(error["code"], code, "{body}");
            assert_eq!(error["param"], param, "{body}");
            assert!(gadget.ask_calls.lock().unwrap().is_empty(), "{body}");
        }
    }

    #[tokio::test]
    async fn post_videos_without_web_credential_fails_explicitly() {
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "never"}));
        let server = serve_with(
            config_open(),
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
        )
        .await;
        let body = multipart_body(&[("prompt", None, b"x")]);
        let (status, _, raw) = videos_post(server.port, &body, &[]).await;
        assert_eq!(status, 502);
        assert!(
            json_body(&raw)["error"]["message"]
                .as_str()
                .unwrap()
                .contains("web credential not configured"),
            "{}",
            String::from_utf8_lossy(&raw)
        );
        // No record exists and no turn was sent.
        let (status, _, raw) = http_request(server.port, "GET", "/v1/videos", None, &[]).await;
        assert_eq!(status, 200);
        assert!(json_body(&raw)["data"].as_array().unwrap().is_empty());
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn post_videos_content_not_ready_and_delete_running() {
        // Audio-only history: the job stays running in
        // the harvest poll, content answers not-ready,
        // and delete removes it while the task closes
        // the session.
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (server, recorded, _) = videos_server(config_with_web(&base), false).await;
        let body = multipart_body(&[("prompt", None, b"x")]);
        let (status, _, raw) = videos_post(server.port, &body, &[]).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        let id = json_body(&raw)["id"].as_str().unwrap().to_string();
        // Wait for the harvest poll to start.
        let deadline = Instant::now() + Duration::from_secs(15);
        while !noise_paths(&recorded)
            .iter()
            .any(|path| path.starts_with("/chat/history"))
        {
            assert!(Instant::now() < deadline, "harvest poll never started");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (status, _, raw) = http_request(
            server.port,
            "GET",
            &format!("/v1/videos/{id}/content"),
            None,
            &[],
        )
        .await;
        assert_eq!(status, 409);
        assert_eq!(json_body(&raw)["error"]["code"], "video_not_ready");
        let (status, _, _) = http_request(
            server.port,
            "DELETE",
            &format!("/v1/videos/{id}"),
            None,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        let (status, _, _) =
            http_request(server.port, "GET", &format!("/v1/videos/{id}"), None, &[]).await;
        assert_eq!(status, 404);
    }

    #[tokio::test]
    async fn post_completion_uses_response_text() {
        let gadget = gadget_with_reply(json!({"ok": true, "response": "plain answer"}));
        let server = serve_with(
            config_open(),
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
        )
        .await;
        let (status, _, raw) = post(
            server.port,
            r#"{"messages": [{"role": "user", "content": "hi"}], "wait_reply": false, "model": "muse"}"#,
            &[("X-Session-Id", "My Session!")],
        )
        .await;
        assert_eq!(status, 200);
        let body = json_body(&raw);
        assert_eq!(body["model"], "muse");
        assert_eq!(body["choices"][0]["message"]["content"], "plain answer");
        assert!(body["latency_ms"].is_u64());
        assert_eq!(body["usage"]["cost"], 0);
        assert_eq!(body["usage"]["total_tokens"], 0);
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(
            *calls,
            vec![(
                "user: hi".to_string(),
                // A non-UUID session value is a label: it maps to a
                // UUIDv5, it is never sent to the service as-is.
                Some("b9eefe92-a71c-59eb-9df6-eecaa52cefac".to_string()),
                None,
                None
            )]
        );
    }

    #[tokio::test]
    async fn post_completion_uses_wait_reply_text() {
        // Non-streaming takes the reply from the service wait path: no
        // footer in the prompt and no reply drop involved. The wait
        // reply already joins a turn's replies with empty lines, and
        // the shim passes that text through.
        let gadget = gadget_with_reply(json!({
            "ok": true, "reply": "First\n\nSecond", "response": "receipt"
        }));
        let replies = Arc::new(FakeReplyWait::panicking());
        let (status, _, raw) = completion_case_with_replies(
            gadget.clone(),
            replies,
            r#"{"messages": [{"role": "user", "content": "hi"}], "model": "muse", "user": "bob"}"#,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(
            json_body(&raw)["choices"][0]["message"]["content"],
            "First\n\nSecond"
        );
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].1,
            Some("c834fa79-2b77-5509-94c2-8da870713b64".to_string())
        );
        assert!(!calls[0].0.contains("[limen]"));
        assert_eq!(calls[0].2, Some(30));
    }

    #[tokio::test]
    async fn post_main_session_source_is_main_chat() {
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "hi", "response": "r"}));
        let (status, _, _) = completion_case_with_headers(
            gadget.clone(),
            r#"{"messages": [{"role": "user", "content": "hi"}], "model": "muse"}"#,
            &[("X-Session-Id", "main")],
        )
        .await;
        assert_eq!(status, 200);
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1, None);
    }

    #[tokio::test]
    async fn post_completion_distills_option_widgets_to_text() {
        let gadget = gadget_with_reply(json!({
            "ok": true,
            "reply": "Pick one: [[hatch_widget:widget-1]]",
            "widgets": [{"id": "widget-1", "kind": "option",
                         "options": ["Yes, repair it", "Wait, talk first"]}],
            "response": "receipt",
        }));
        let (status, _, raw) = completion_case(
            gadget,
            r#"{"messages": [{"role": "user", "content": "hi"}], "model": "muse"}"#,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(
            json_body(&raw)["choices"][0]["message"]["content"],
            "Pick one: 1) Yes, repair it\n2) Wait, talk first"
        );
    }

    #[tokio::test]
    async fn post_completion_accepts_partial_wait_reply() {
        let gadget = gadget_with_reply(json!({
            "ok": true,
            "reply": "partial text",
            "partial": true,
            "detail": "no answer within 30 seconds",
            "response": "receipt",
        }));
        let (status, _, raw) = completion_case(
            gadget,
            r#"{"messages": [{"role": "user", "content": "hi"}], "model": "muse"}"#,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(
            json_body(&raw)["choices"][0]["message"]["content"],
            "partial text"
        );
    }

    /// Wait until the fake gadget records a mark_seen op for the
    /// thread, or give up after a second. The shim sends it on a
    /// detached task, so the test polls instead of assuming order.
    async fn wait_for_mark_seen(gadget: &FakeGadget, thread_id: &str) -> bool {
        for _ in 0..100 {
            let found = {
                let sent = gadget.raw_sent.lock().unwrap();
                sent.iter().any(|v| {
                    v.get("op").and_then(Value::as_str) == Some("mark_seen")
                        && v.get("thread_id").and_then(Value::as_str) == Some(thread_id)
                })
            };
            if found {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }

    /// No mark_seen op at all reached the fake gadget.
    fn no_mark_seen(gadget: &FakeGadget) -> bool {
        !gadget
            .raw_sent
            .lock()
            .unwrap()
            .iter()
            .any(|v| v.get("op").and_then(Value::as_str) == Some("mark_seen"))
    }

    /// Post a plain non-streaming turn for the thread; returns what
    /// `completion_case` returns.
    async fn post_plain_turn(
        gadget: Arc<FakeGadget>,
        thread: &str,
    ) -> (u16, Option<String>, Vec<u8>) {
        post_plain_turn_with_config(gadget, config_open(), thread).await
    }

    /// Post a plain non-streaming turn for the thread with a given
    /// config; returns what `completion_case` returns.
    async fn post_plain_turn_with_config(
        gadget: Arc<FakeGadget>,
        config: Config,
        thread: &str,
    ) -> (u16, Option<String>, Vec<u8>) {
        completion_case_with_config(
            gadget,
            config,
            &format!(
                r#"{{"messages": [{{"role": "user", "content": "hi"}}], "wait_reply": false, "model": "muse", "session_id": "{thread}"}}"#
            ),
        )
        .await
    }

    /// A plain turn whose mark_seen reply is `reply`: the turn
    /// still goes out with 200 and the mark_seen op is sent. The
    /// log line goes to stderr, so this proves the path is taken,
    /// not the text of the line.
    async fn post_turn_with_mark_seen_reply(reply: Value) {
        let thread = "12345678-1234-1234-1234-1234567890ab";
        let mut gadget = FakeGadget::new().with_ask_replies(vec![Ok(json!({
            "ok": true,
            "response": "plain answer"
        }))]);
        gadget.raw_replies = std::sync::Mutex::new(vec![Ok(reply)].into());
        let gadget = Arc::new(gadget);
        let (status, _, _) = post_plain_turn(gadget.clone(), thread).await;
        assert_eq!(status, 200);
        assert!(wait_for_mark_seen(&gadget, thread).await);
    }

    /// A gadget whose turn replies "World" in two live deltas
    /// ("Wor", "ld") with a finished wait text: the hybrid
    /// streaming shape.
    fn hybrid_world_gadget() -> Arc<FakeGadget> {
        Arc::new(
            FakeGadget::new()
                .with_ask_replies(vec![Ok(json!({
                    "ok": true,
                    "reply": "World",
                    "response": "receipt"
                }))])
                .with_listen_items(vec![
                    ev(event("message.user", "n1", "")),
                    ev(event("delta.text_append", "a1", "Wor")),
                    ev(event("delta.text_append", "a1", "ld")),
                    ev(event("delta.message_done", "a1", "World")),
                ]),
        )
    }

    /// Serve a fake gadget, post a streaming completion with the
    /// given body, and expect a 200 SSE response.
    async fn stream_post_ok(gadget: Arc<FakeGadget>, replies: Arc<FakeReplyWait>, body: &str) {
        let server = serve_with(config_open(), gadget, replies).await;
        let (status, content_type, _) = post(server.port, body, &[]).await;
        assert_eq!(status, 200);
        assert_eq!(content_type.as_deref(), Some("text/event-stream"));
    }

    #[tokio::test]
    async fn post_completion_marks_non_main_session_seen() {
        let thread = "12345678-1234-1234-1234-1234567890ab";
        let gadget = gadget_with_reply(json!({"ok": true, "response": "plain answer"}));
        let (status, _, raw) = post_plain_turn(gadget.clone(), thread).await;
        assert_eq!(status, 200);
        assert_eq!(
            json_body(&raw)["choices"][0]["message"]["content"],
            "plain answer"
        );
        assert!(wait_for_mark_seen(&gadget, thread).await);
    }

    #[tokio::test]
    async fn post_completion_skips_mark_seen_for_main() {
        let gadget = gadget_with_reply(json!({"ok": true, "response": "plain answer"}));
        let (status, _, _) = completion_case(
            gadget.clone(),
            r#"{"messages": [{"role": "user", "content": "hi"}], "wait_reply": false, "model": "muse"}"#,
        )
        .await;
        assert_eq!(status, 200);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(no_mark_seen(&gadget), "main chat must not be marked seen");
    }

    #[tokio::test]
    async fn post_completion_marks_session_seen_via_tunnel() {
        // With a web cookie, the mark rides the Noise tunnel:
        // the fake Noise server records the seen exchange with
        // no body, no seen call reaches the plain-HTTPS
        // gateway, and no mark_seen op reaches the gadget.
        let thread = THREAD_ID;
        let (base, requests) = start_fake_web_gateway(200, b"{\"ok\": true}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(json_responder(200, json!({"ok": true}))).await;
        let gadget = gadget_with_reply(json!({"ok": true, "response": "plain answer"}));
        let server = serve_shim(shim_with_web_noise(
            config_with_web(&base),
            gadget.clone(),
            &gateway_url,
        ))
        .await;
        let (status, _, raw) = post(server.port, &turn_body(thread), &[]).await;
        assert_eq!(status, 200);
        assert_eq!(
            json_body(&raw)["choices"][0]["message"]["content"],
            "plain answer"
        );
        assert!(wait_for_noise(&recorded, 1, Duration::from_secs(5)).await);
        let request = recorded.lock().unwrap().first().unwrap().clone();
        assert_eq!(request.verb, "POST");
        assert_eq!(request.path, format!("/api/chat/{thread}/seen"));
        assert_eq!(request.body, Value::Null);
        assert!(
            requests
                .lock()
                .unwrap()
                .iter()
                .all(|req| !req.path.contains("/seen")),
            "no plain-HTTPS seen call"
        );
        assert!(
            no_mark_seen(&gadget),
            "tunnel mark_seen must not reach the gadget"
        );
    }

    #[tokio::test]
    async fn post_completion_mark_seen_tunnel_failure_is_ignored() {
        // A failing tunnel mark never fails the turn, and no
        // mark_seen op falls back to the gadget.
        let (base, _) = start_fake_web_gateway(200, b"{\"ok\": true}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(json_responder(500, json!({"error": "boom"}))).await;
        let gadget = gadget_with_reply(json!({"ok": true, "response": "plain answer"}));
        let server = serve_shim(shim_with_web_noise(
            config_with_web(&base),
            gadget.clone(),
            &gateway_url,
        ))
        .await;
        let (status, _, _) = post(server.port, &turn_body(THREAD_ID), &[]).await;
        assert_eq!(status, 200);
        assert!(wait_for_noise(&recorded, 1, Duration::from_secs(5)).await);
        assert!(
            no_mark_seen(&gadget),
            "tunnel mark_seen must not reach the gadget"
        );
    }

    #[tokio::test]
    async fn post_completion_mark_seen_tunnel_miss_is_ignored() {
        // A 403 from the tunnel exchange is a best-effort
        // miss: the turn still goes out, and no mark_seen op
        // falls back to the gadget.
        let (base, _) = start_fake_web_gateway(200, b"{\"ok\": true}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(json_responder(403, json!({"error": "no scope"}))).await;
        let gadget = gadget_with_reply(json!({"ok": true, "response": "plain answer"}));
        let server = serve_shim(shim_with_web_noise(
            config_with_web(&base),
            gadget.clone(),
            &gateway_url,
        ))
        .await;
        let (status, _, _) = post(server.port, &turn_body(THREAD_ID), &[]).await;
        assert_eq!(status, 200);
        assert!(wait_for_noise(&recorded, 1, Duration::from_secs(5)).await);
        assert!(
            no_mark_seen(&gadget),
            "tunnel mark_seen must not reach the gadget"
        );
    }

    #[tokio::test]
    async fn post_completion_skips_mark_seen_for_main_via_web() {
        // The main chat is never marked, even with a web
        // cookie: no tunnel opens and no gadget op is sent.
        let (base, _) = start_fake_web_gateway(200, b"{\"ok\": true}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(json_responder(200, json!({"ok": true}))).await;
        let gadget = gadget_with_reply(json!({"ok": true, "response": "plain answer"}));
        let server = serve_shim(shim_with_web_noise(
            config_with_web(&base),
            gadget.clone(),
            &gateway_url,
        ))
        .await;
        let (status, _, _) = post(
            server.port,
            r#"{"messages": [{"role": "user", "content": "hi"}], "wait_reply": false, "model": "muse"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            recorded.lock().unwrap().is_empty(),
            "main chat must not be marked seen"
        );
        assert!(no_mark_seen(&gadget), "main chat must not be marked seen");
    }

    #[tokio::test]
    async fn post_completion_mark_seen_web_client_build_failure_is_ignored() {
        // A web cookie with an unusable base never fails the turn,
        // and no mark_seen op falls back to the gadget.
        let thread = THREAD_ID;
        let gadget = gadget_with_reply(json!({"ok": true, "response": "plain answer"}));
        let config = Config {
            api_keys: vec![],
            web_cookie: Some("hatch_sess=test-seed".to_string()),
            web_api_base: "http://[::1".to_string(),
            ..config_open()
        };
        let (status, _, _) = post_plain_turn_with_config(gadget.clone(), config, thread).await;
        assert_eq!(status, 200);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            no_mark_seen(&gadget),
            "tunnel mark_seen must not reach the gadget"
        );
    }

    #[tokio::test]
    async fn mark_seen_burst_coalesces_per_session() {
        // Three turns in one session inside the window: the
        // first mark sends at once, the rest collapse into
        // one trailing mark. Two tunnel connects, not three.
        let (base, _) = start_fake_web_gateway(200, b"{\"ok\": true}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(json_responder(200, json!({"ok": true}))).await;
        let gadget = gadget_with_reply(json!({"ok": true, "response": "plain answer"}));
        let server = serve_shim(shim_with_web_noise(
            config_with_web(&base),
            gadget,
            &gateway_url,
        ))
        .await;
        for _ in 0..3 {
            let (status, _, _) = post(server.port, &turn_body(THREAD_ID), &[]).await;
            assert_eq!(status, 200);
        }
        assert!(wait_for_noise(&recorded, 2, Duration::from_secs(5)).await);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(recorded.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn mark_seen_sessions_coalesce_independently() {
        // A second session marks at once even while the first
        // session sits in its window; the first session still
        // gets its trailing mark.
        let other = "87654321-4321-4321-4321-ba0987654321";
        let (base, _) = start_fake_web_gateway(200, b"{\"ok\": true}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(json_responder(200, json!({"ok": true}))).await;
        let gadget = gadget_with_reply(json!({"ok": true, "response": "plain answer"}));
        let server = serve_shim(shim_with_web_noise(
            config_with_web(&base),
            gadget,
            &gateway_url,
        ))
        .await;
        for thread in [THREAD_ID, other, THREAD_ID] {
            let (status, _, _) = post(server.port, &turn_body(thread), &[]).await;
            assert_eq!(status, 200);
        }
        assert!(wait_for_noise(&recorded, 3, Duration::from_secs(5)).await);
        let paths: Vec<String> = recorded
            .lock()
            .unwrap()
            .iter()
            .map(|req| req.path.clone())
            .collect();
        assert_eq!(
            paths
                .iter()
                .filter(|path| *path == &format!("/api/chat/{THREAD_ID}/seen"))
                .count(),
            2
        );
        assert_eq!(
            paths
                .iter()
                .filter(|path| *path == &format!("/api/chat/{other}/seen"))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn post_completion_mark_seen_failure_is_ignored() {
        // A failing mark_seen (the service answers 403, or the socket
        // fails) never fails the turn: the response still goes out.
        let thread = "12345678-1234-1234-1234-1234567890ab";
        let mut gadget = FakeGadget::new().with_ask_replies(vec![Ok(json!({
            "ok": true,
            "response": "plain answer"
        }))]);
        gadget.raw_replies = std::sync::Mutex::new(vec![Err(io_error("socket down"))].into());
        let gadget = Arc::new(gadget);
        let (status, _, _) = post_plain_turn(gadget.clone(), thread).await;
        assert_eq!(status, 200);
        assert!(wait_for_mark_seen(&gadget, thread).await);
    }

    #[tokio::test]
    async fn post_completion_mark_seen_ok_false_is_ignored() {
        // The service answers ok false (for example a 403 from the
        // gateway): the turn still goes out, and the failure is only
        // logged.
        post_turn_with_mark_seen_reply(json!({"ok": false, "error": "scope denied"})).await;
    }

    #[tokio::test]
    async fn post_completion_mark_seen_gateway_reply_is_ignored() {
        // The service answers with the gateway reply shape
        // (ok, status, response) instead of an "error" string:
        // the turn still goes out, and the failure is only logged.
        post_turn_with_mark_seen_reply(
            json!({"ok": false, "status": 403, "response": "scope denied"}),
        )
        .await;
        // Let the detached mark_seen task run the reply through
        // the cause extraction before the test ends.
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    #[tokio::test]
    async fn stream_completion_marks_session_seen() {
        // Hybrid: deltas stream live, the finished wait text closes
        // the stream, and the session is marked seen at the finish.
        let thread = "12345678-1234-1234-1234-1234567890ab";
        let gadget = hybrid_world_gadget();
        stream_post_ok(
            gadget.clone(),
            Arc::new(FakeReplyWait::panicking()),
            &format!(
                r#"{{"messages": [{{"role": "user", "content": "hi"}}], "stream": true, "model": "muse", "session_id": "{thread}"}}"#
            ),
        )
        .await;
        assert!(wait_for_mark_seen(&gadget, thread).await);
    }

    #[tokio::test]
    async fn stream_tools_marks_session_seen() {
        let thread = "12345678-1234-1234-1234-1234567890ab";
        let gadget = gadget_with_reply(json!({
            "ok": true,
            "reply": r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17, "b": 23}}]}"#,
            "response": "receipt",
        }));
        let (status, _, raw) = post(
            serve_with(config_open(), gadget.clone(), Arc::new(FakeReplyWait::new()))
                .await
                .port,
            &format!(
                r#"{{"messages": [{{"role": "user", "content": "what is 17 times 23?"}}], "model": "muse", "session_id": "{thread}", "stream": true,
                    "tools": [{{"type": "function", "function": {{"name": "multiply", "description": "Multiply"}}}}]}}"#
            ),
            &[],
        )
        .await;
        assert_eq!(status, 200);
        let body = String::from_utf8(raw).unwrap();
        assert!(body.contains("\"tool_calls\""));
        assert!(wait_for_mark_seen(&gadget, thread).await);
    }

    #[tokio::test]
    async fn stream_listen_only_skips_mark_seen() {
        // Listen-only observes a turn started elsewhere: no turn
        // was sent, so nothing is marked.
        let thread = "12345678-1234-1234-1234-1234567890ab";
        let gadget = Arc::new(FakeGadget::new().with_listen_items(vec![ev(event(
            "message.user",
            "n1",
            "",
        ))]));
        stream_post_ok(
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
            &format!(
                r#"{{"messages": [{{"role": "user", "content": "hi"}}], "stream": true, "model": "muse", "session_id": "{thread}", "listen_only": true}}"#
            ),
        )
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(no_mark_seen(&gadget), "listen-only must not mark seen");
    }

    /// A config with the auto-mark-read opt-out set.
    fn config_no_mark_read() -> Config {
        Config {
            auto_mark_read: false,
            ..config_open()
        }
    }

    #[tokio::test]
    async fn post_completion_auto_mark_read_off_skips_gadget_mark() {
        // SHIM_AUTO_MARK_READ=false: the turn answers as today
        // and no mark_seen op reaches the gadget socket.
        let thread = "12345678-1234-1234-1234-1234567890ab";
        let gadget = gadget_with_reply(json!({"ok": true, "response": "plain answer"}));
        let (status, _, raw) =
            post_plain_turn_with_config(gadget.clone(), config_no_mark_read(), thread).await;
        assert_eq!(status, 200);
        assert_eq!(
            json_body(&raw)["choices"][0]["message"]["content"],
            "plain answer"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            no_mark_seen(&gadget),
            "opt-out must not mark seen on the gadget channel"
        );
    }

    #[tokio::test]
    async fn post_completion_auto_mark_read_off_skips_web_mark() {
        // The opt-out covers the web channel too: derivation may
        // run, but no tunnel opens and no gadget op is sent.
        let (base, _) = start_fake_web_gateway(200, b"{\"ok\": true}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(json_responder(200, json!({"ok": true}))).await;
        let gadget = gadget_with_reply(json!({"ok": true, "response": "plain answer"}));
        let config = Config {
            auto_mark_read: false,
            ..config_with_web(&base)
        };
        let server = serve_shim(shim_with_web_noise(config, gadget.clone(), &gateway_url)).await;
        let (status, _, raw) = post(server.port, &turn_body(THREAD_ID), &[]).await;
        assert_eq!(status, 200);
        assert_eq!(
            json_body(&raw)["choices"][0]["message"]["content"],
            "plain answer"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            recorded.lock().unwrap().is_empty(),
            "opt-out must not open the tunnel"
        );
        assert!(
            no_mark_seen(&gadget),
            "opt-out must not mark seen on the gadget channel"
        );
    }

    #[tokio::test]
    async fn post_tools_auto_mark_read_off_skips_mark() {
        // The tool-calls completion path inherits the gate.
        let thread = "12345678-1234-1234-1234-1234567890ab";
        let gadget = gadget_with_reply(json!({
            "ok": true,
            "reply": r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17, "b": 23}}]}"#,
            "response": "receipt",
        }));
        let (status, _, raw) = completion_case_with_config(
            gadget.clone(),
            config_no_mark_read(),
            &format!(
                r#"{{"messages": [{{"role": "user", "content": "what is 17 times 23?"}}], "model": "muse", "session_id": "{thread}",
                    "tools": [{{"type": "function", "function": {{"name": "multiply", "description": "Multiply"}}}}]}}"#
            ),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(json_body(&raw)["choices"][0]["finish_reason"], "tool_calls");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            no_mark_seen(&gadget),
            "opt-out must not mark seen after a tool-calls turn"
        );
    }

    #[tokio::test]
    async fn stream_completion_auto_mark_read_off_skips_mark() {
        // The streaming finish inherits the gate: the stream
        // closes as today and nothing is marked.
        let thread = "12345678-1234-1234-1234-1234567890ab";
        let gadget = hybrid_world_gadget();
        let server = serve_with(
            config_no_mark_read(),
            gadget.clone(),
            Arc::new(FakeReplyWait::panicking()),
        )
        .await;
        let (status, content_type, _) = post(
            server.port,
            &format!(
                r#"{{"messages": [{{"role": "user", "content": "hi"}}], "stream": true, "model": "muse", "session_id": "{thread}"}}"#
            ),
            &[],
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(content_type.as_deref(), Some("text/event-stream"));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            no_mark_seen(&gadget),
            "opt-out must not mark seen after a streaming turn"
        );
    }

    const TOOLS_BODY: &str = r#"{"messages": [{"role": "user", "content": "what is 17 times 23?"}], "model": "muse",
        "tools": [{"type": "function", "function": {"name": "multiply", "description": "Multiply two numbers",
        "parameters": {"type": "object", "properties": {"a": {"type": "number"}, "b": {"type": "number"}}}}}]}"#;

    #[tokio::test]
    async fn post_tools_returns_tool_calls() {
        let gadget = gadget_with_reply(json!({
            "ok": true,
            "reply": r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17, "b": 23}}]}"#,
            "response": "receipt",
        }));
        let (status, _, raw) = completion_case(gadget.clone(), TOOLS_BODY).await;
        assert_eq!(status, 200);
        let body = json_body(&raw);
        assert_eq!(body["choices"][0]["finish_reason"], "tool_calls");
        assert!(body["choices"][0]["message"]["content"].is_null());
        let calls = body["choices"][0]["message"]["tool_calls"]
            .as_array()
            .unwrap();
        assert_eq!(calls.len(), 1);
        assert!(
            calls[0]["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("call_"))
        );
        assert_eq!(calls[0]["type"], "function");
        assert_eq!(calls[0]["function"]["name"], "multiply");
        assert_eq!(calls[0]["function"]["arguments"], "{\"a\": 17, \"b\": 23}");
        let prompt = gadget.ask_calls.lock().unwrap()[0].0.clone();
        assert!(prompt.contains("You have these tools available"));
        assert!(prompt.contains("multiply"));
    }

    #[tokio::test]
    async fn post_tools_returns_text_when_no_call() {
        let gadget = gadget_with_reply(json!({
            "ok": true,
            "reply": "391",
            "response": "receipt",
        }));
        let (status, _, raw) = completion_case(gadget, TOOLS_BODY).await;
        assert_eq!(status, 200);
        let body = json_body(&raw);
        assert_eq!(body["choices"][0]["finish_reason"], "stop");
        assert_eq!(body["choices"][0]["message"]["content"], "391");
        assert!(body["choices"][0]["message"]["tool_calls"].is_null());
    }

    #[tokio::test]
    async fn post_tools_choice_none_skips_appendix() {
        let gadget = gadget_with_reply(json!({
            "ok": true,
            "reply": "391",
            "response": "receipt",
        }));
        let (status, _, raw) = completion_case(
            gadget.clone(),
            r#"{"messages": [{"role": "user", "content": "what is 17 times 23?"}], "model": "muse",
                "tool_choice": "none",
                "tools": [{"type": "function", "function": {"name": "multiply", "description": "Multiply"}}]}"#,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(json_body(&raw)["choices"][0]["message"]["content"], "391");
        let prompt = gadget.ask_calls.lock().unwrap()[0].0.clone();
        assert!(!prompt.contains("You have these tools available"));
    }

    #[tokio::test]
    async fn post_tool_history_renders_in_prompt() {
        // The tail is the tool result: the earlier user question
        // and the assistant call that named the tool are already
        // in the session history, so they are not re-sent.
        let gadget = gadget_with_reply(json!({
            "ok": true,
            "reply": "The product is 391.",
            "response": "receipt",
        }));
        let (status, _, _) = completion_case(
            gadget.clone(),
            r#"{"messages": [
                {"role": "user", "content": "what is 17 times 23?"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "call_1", "type": "function",
                     "function": {"name": "multiply", "arguments": "{\"a\": 17, \"b\": 23}"}}
                ]},
                {"role": "tool", "tool_call_id": "call_1", "content": "391"}
            ], "model": "muse",
            "tools": [{"type": "function", "function": {"name": "multiply", "description": "Multiply"}}]}"#,
        )
        .await;
        assert_eq!(status, 200);
        let prompt = gadget.ask_calls.lock().unwrap()[0].0.clone();
        assert!(prompt.contains("tool multiply: 391"));
        assert!(!prompt.contains("what is 17 times 23?"));
    }

    #[tokio::test]
    async fn post_completion_sends_only_new_tail() {
        // Two turns on one server: the second request carries the
        // first turn's messages again, but only the new user
        // message is sent to the service.
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![
            Ok(json!({"ok": true, "reply": "first answer", "response": "receipt"})),
            Ok(json!({"ok": true, "reply": "second answer", "response": "receipt"})),
        ]));
        let replies = Arc::new(FakeReplyWait::panicking());
        let server = serve_with(config_open(), gadget.clone(), replies).await;
        let (status, _, _) = post(
            server.port,
            r#"{"messages": [{"role": "user", "content": "first question"}], "model": "muse"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        let (status, _, _) = post(
            server.port,
            r#"{"messages": [
                {"role": "user", "content": "first question"},
                {"role": "assistant", "content": "first answer"},
                {"role": "user", "content": "second question"}], "model": "muse"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "user: first question");
        assert_eq!(calls[1].0, "user: second question");
    }

    #[tokio::test]
    async fn post_completion_tail_keeps_all_tool_results() {
        // A turn that answers several tool calls sends every
        // result, not just the last message.
        let gadget = gadget_with_reply(json!({
            "ok": true,
            "reply": "done",
            "response": "receipt",
        }));
        let (status, _, _) = completion_case(
            gadget.clone(),
            r#"{"messages": [
                {"role": "user", "content": "multiply and grep"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "call_1", "type": "function",
                     "function": {"name": "multiply", "arguments": "{\"a\": 17, \"b\": 23}"}},
                    {"id": "call_2", "type": "function",
                     "function": {"name": "grep", "arguments": "{\"pattern\": \"x\"}"}}
                ]},
                {"role": "tool", "tool_call_id": "call_1", "content": "391"},
                {"role": "tool", "tool_call_id": "call_2", "content": "match"}
            ], "model": "muse",
            "tools": [{"type": "function", "function": {"name": "multiply", "description": "Multiply"}}]}"#,
        )
        .await;
        assert_eq!(status, 200);
        let prompt = gadget.ask_calls.lock().unwrap()[0].0.clone();
        assert!(prompt.contains("tool multiply: 391"));
        assert!(prompt.contains("tool grep: match"));
        assert!(!prompt.contains("multiply and grep"));
    }

    #[tokio::test]
    async fn post_completion_empty_tail_falls_back_to_history() {
        // A tail that renders empty (an empty tool result) falls
        // back to the full history instead of failing the turn.
        let gadget = gadget_with_reply(json!({
            "ok": true,
            "reply": "done",
            "response": "receipt",
        }));
        let (status, _, _) = completion_case(
            gadget.clone(),
            r#"{"messages": [
                {"role": "user", "content": "run the silent command"},
                {"role": "assistant", "content": "running it"},
                {"role": "tool", "tool_call_id": "call_1", "content": ""}
            ], "model": "muse"}"#,
        )
        .await;
        assert_eq!(status, 200);
        let prompt = gadget.ask_calls.lock().unwrap()[0].0.clone();
        assert!(prompt.contains("run the silent command"));
    }

    #[tokio::test]
    async fn post_stream_tools_single_chunk() {
        let gadget = gadget_with_reply(json!({
            "ok": true,
            "reply": r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17, "b": 23}}]}"#,
            "response": "receipt",
        }));
        let (status, content_type, raw) = post(
            serve_with(
                config_open(),
                gadget,
                Arc::new(FakeReplyWait::new()),
            )
            .await
            .port,
            r#"{"messages": [{"role": "user", "content": "what is 17 times 23?"}], "model": "muse", "stream": true,
                "tools": [{"type": "function", "function": {"name": "multiply", "description": "Multiply"}}]}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(content_type.as_deref(), Some("text/event-stream"));
        let body = String::from_utf8(raw).unwrap();
        assert!(body.contains("\"tool_calls\""));
        assert!(body.contains("\"finish_reason\": \"tool_calls\""));
        assert!(body.ends_with("data: [DONE]\n\n"));
    }

    /// A malformed but repairable tool reply parses without a
    /// second turn: one bad escape and one missing brace.
    #[tokio::test]
    async fn post_stream_tools_repairs_malformed_reply() {
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![Ok(json!({
            "ok": true,
            "reply": r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17, "b": 23, "note": "item (\d+)"}]}"#,
            "response": "receipt",
        }))]));
        let (status, _, raw) = stream_case_with_replies(
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
            r#", "tools": [{"type": "function", "function": {"name": "multiply", "description": "Multiply"}}]"#,
        )
        .await;
        assert_eq!(status, 200);
        let body = String::from_utf8(raw).unwrap();
        assert!(body.contains("\"tool_calls\""));
        assert!(body.contains("\"finish_reason\": \"tool_calls\""));
        assert_eq!(gadget.ask_calls.lock().unwrap().len(), 1);
    }

    /// An unparsable tool reply triggers one correction turn, and
    /// the corrected reply becomes the tool call.
    #[tokio::test]
    async fn post_stream_tools_retries_unparsable_reply() {
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![
            Ok(json!({"ok": true, "reply": r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17"#, "response": "receipt"})),
            Ok(json!({
                "ok": true,
                "reply": r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17, "b": 23}}]}"#,
                "response": "receipt",
            })),
        ]));
        let (status, _, raw) = stream_case_with_replies(
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
            r#", "tools": [{"type": "function", "function": {"name": "multiply", "description": "Multiply"}}]"#,
        )
        .await;
        assert_eq!(status, 200);
        let body = String::from_utf8(raw).unwrap();
        assert!(body.contains("\"tool_calls\""));
        assert!(body.contains("\"finish_reason\": \"tool_calls\""));
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert!(calls[1].0.contains("not valid tool_calls JSON"));
    }

    /// The same retry, on the non-streaming path.
    #[tokio::test]
    async fn post_tools_retries_unparsable_reply() {
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![
            Ok(json!({"ok": true, "reply": r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17"#, "response": "receipt"})),
            Ok(json!({
                "ok": true,
                "reply": r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17, "b": 23}}]}"#,
                "response": "receipt",
            })),
        ]));
        let (status, _, raw) = completion_case_with_replies(
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
            TOOLS_BODY,
        )
        .await;
        assert_eq!(status, 200);
        let body = json_body(&raw);
        assert_eq!(body["choices"][0]["finish_reason"], "tool_calls");
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert!(calls[1].0.contains("not valid tool_calls JSON"));
        // The first reply was cut off mid-value, so the hint names
        // that defect instead of asking for the same reply again.
        assert!(calls[1].0.contains("cut off"));
    }

    /// When both correction turns fail to parse, the latest reply
    /// stays plain text and the turn still succeeds.
    #[tokio::test]
    async fn post_tools_returns_text_when_retry_fails() {
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![
            Ok(json!({"ok": true, "reply": r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17"#, "response": "receipt"})),
            Ok(json!({"ok": true, "reply": r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 18"#, "response": "receipt"})),
            Ok(json!({"ok": true, "reply": r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 19"#, "response": "receipt"})),
        ]));
        let (status, _, raw) = completion_case_with_replies(
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
            TOOLS_BODY,
        )
        .await;
        assert_eq!(status, 200);
        let body = json_body(&raw);
        assert_eq!(body["choices"][0]["finish_reason"], "stop");
        assert_eq!(
            body["choices"][0]["message"]["content"],
            r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 19"#
        );
        assert_eq!(gadget.ask_calls.lock().unwrap().len(), 3);
    }

    /// The second correction turn recovers a reply the first one
    /// did not: two retries before giving up.
    #[tokio::test]
    async fn post_tools_succeeds_on_second_retry() {
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![
            Ok(json!({"ok": true, "reply": r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17"#, "response": "receipt"})),
            Ok(json!({"ok": true, "reply": r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 18"#, "response": "receipt"})),
            Ok(json!({
                "ok": true,
                "reply": r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17, "b": 23}}]}"#,
                "response": "receipt",
            })),
        ]));
        let (status, _, raw) = completion_case_with_replies(
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
            TOOLS_BODY,
        )
        .await;
        assert_eq!(status, 200);
        let body = json_body(&raw);
        assert_eq!(body["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(gadget.ask_calls.lock().unwrap().len(), 3);
    }

    /// When the first correction re-sends the identical reply, the
    /// second hint says so outright instead of repeating the same
    /// diagnosis.
    #[tokio::test]
    async fn post_tools_second_hint_names_identical_reply() {
        let bad = r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17"#;
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![
            Ok(json!({"ok": true, "reply": bad, "response": "receipt"})),
            Ok(json!({"ok": true, "reply": bad, "response": "receipt"})),
            Ok(json!({
                "ok": true,
                "reply": r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17, "b": 23}}]}"#,
                "response": "receipt",
            })),
        ]));
        let (status, _, raw) = completion_case_with_replies(
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
            TOOLS_BODY,
        )
        .await;
        assert_eq!(status, 200);
        let body = json_body(&raw);
        assert_eq!(body["choices"][0]["finish_reason"], "tool_calls");
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert!(calls[1].0.contains("Do not send the same reply again"));
        assert!(calls[2].0.contains("identical reply again"));
    }

    /// When a reply parses but names a tool the request does not
    /// define, the hint names that tool with the tools available.
    #[tokio::test]
    async fn post_tools_hint_names_unknown_tool() {
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![
            Ok(json!({"ok": true, "reply": r#"{"tool_calls": [{"name": "muse.write", "arguments": {"path": "/tmp/work/out.txt", "content": "hi"}}]}"#, "response": "receipt"})),
            Ok(json!({
                "ok": true,
                "reply": r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17, "b": 23}}]}"#,
                "response": "receipt",
            })),
        ]));
        let (status, _, raw) = completion_case_with_replies(
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
            TOOLS_BODY,
        )
        .await;
        assert_eq!(status, 200);
        let body = json_body(&raw);
        assert_eq!(body["choices"][0]["finish_reason"], "tool_calls");
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert!(calls[1].0.contains("tool \"muse.write\" is not available"));
        assert!(calls[1].0.contains("available tools are: multiply"));
    }

    #[tokio::test]
    async fn post_completion_falls_back_when_wait_empty() {
        let gadget = gadget_with_reply(json!({
            "ok": true,
            "reply": null,
            "detail": "no answer within 30 seconds",
            "response": {"choices": [{"message": {"content": "nested"}}]},
        }));
        let replies = Arc::new(FakeReplyWait::panicking());
        let server = serve_with(config_open(), gadget, replies).await;
        let (status, _, raw) = post(
            server.port,
            r#"{"messages": [{"role": "user", "content": "hi"}], "model": "muse"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(
            json_body(&raw)["choices"][0]["message"]["content"],
            "nested"
        );
    }

    #[tokio::test]
    async fn post_model_muse_with_header_keeps_header_session() {
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "text", "response": "r"}));
        let (status, _, raw) = completion_case_with_headers(
            gadget.clone(),
            r#"{"messages": [{"role": "user", "content": "hi"}], "model": "muse"}"#,
            &[("X-Session-Id", "sess-9")],
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(json_body(&raw)["model"], "muse");
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(
            *calls,
            vec![(
                "user: hi".to_string(),
                Some("22322fab-9225-5897-ab91-a496539de9ba".to_string()),
                Some(30),
                None
            )]
        );
    }

    #[tokio::test]
    async fn post_header_wins_over_body_session_fields() {
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "text", "response": "r"}));
        let (status, _, _) = completion_case_with_headers(
            gadget.clone(),
            r#"{"messages": [{"role": "user", "content": "hi"}], "model": "muse", "session_id": "sess-body", "user": "bob"}"#,
            &[("X-Session-Id", "sess-header")],
        )
        .await;
        assert_eq!(status, 200);
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(
            *calls,
            vec![(
                "user: hi".to_string(),
                Some("d4b4130c-d402-5b42-977f-1ac4057cbb47".to_string()),
                Some(30),
                None
            )]
        );
    }

    #[tokio::test]
    async fn post_session_header_wins_over_body_field() {
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "text", "response": "r"}));
        let server = serve_with(
            config_open(),
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
        )
        .await;
        let (status, _, _) = post(
            server.port,
            r#"{"messages": [{"role": "user", "content": "hi"}], "model": "muse", "session_id": "12345678-1234-1234-1234-1234567890ab"}"#,
            &[("X-Session-Id", "sess-9")],
        )
        .await;
        assert_eq!(status, 200);
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(
            *calls,
            vec![(
                "user: hi".to_string(),
                // The header label maps to its UUIDv5 and
                // wins over the body session field.
                Some("22322fab-9225-5897-ab91-a496539de9ba".to_string()),
                Some(30),
                None
            )]
        );
    }

    #[tokio::test]
    async fn post_bare_model_without_header_goes_to_main() {
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "text", "response": "r"}));
        let (status, _, _) = completion_case(
            gadget.clone(),
            r#"{"messages": [{"role": "user", "content": "hi"}], "model": "muse"}"#,
        )
        .await;
        assert_eq!(status, 200);
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(*calls, vec![("user: hi".to_string(), None, Some(30), None)]);
    }

    #[tokio::test]
    async fn post_completion_forwards_image_to_gadget() {
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "saw it", "response": "r"}));
        let (status, _, raw) = completion_case(
            gadget.clone(),
            r#"{"messages": [{"role": "user", "content": [{"type": "text", "text": "look"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,aGk="}}]}], "model": "muse"}"#,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(
            json_body(&raw)["choices"][0]["message"]["content"],
            "saw it"
        );
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].3,
            Some(ImageInput {
                mime_type: "image/png".to_string(),
                data_base64: "aGk=".to_string(),
                filename: "image.png".to_string(),
            })
        );
    }

    #[tokio::test]
    async fn post_completion_prepends_model_prompt() {
        let mut alice = decl(
            "alice",
            ModelKind::Session("12345678-1234-1234-1234-1234567890ab".to_string()),
        );
        alice.prompt = Some("Answer only the request.".to_string());
        let config = Config {
            models: vec![alice],
            model_prompts: std::collections::HashMap::from([(
                "alice".to_string(),
                "The map prompt loses.".to_string(),
            )]),
            ..config_open()
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "hi", "response": "r"}));
        let (status, _, raw) = completion_case_with_config(
            gadget.clone(),
            config,
            r#"{"messages": [{"role": "user", "content": "hi"}], "model": "Alice"}"#,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(json_body(&raw)["model"], "alice");
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "system: Answer only the request.\n\nuser: hi");
        assert_eq!(
            calls[0].1,
            Some("12345678-1234-1234-1234-1234567890ab".to_string())
        );
    }

    #[tokio::test]
    async fn post_completion_json_prompt_map_still_applies() {
        let config = Config {
            models: vec![decl(
                "alice",
                ModelKind::Session("12345678-1234-1234-1234-1234567890ab".to_string()),
            )],
            model_prompts: std::collections::HashMap::from([(
                "alice".to_string(),
                "You are talking to Alice, who likes short answers.".to_string(),
            )]),
            ..config_open()
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "hi", "response": "r"}));
        let (status, _, _) = completion_case_with_config(
            gadget.clone(),
            config,
            r#"{"messages": [{"role": "user", "content": "hi"}], "model": "alice"}"#,
        )
        .await;
        assert_eq!(status, 200);
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(
            calls[0].0,
            "system: You are talking to Alice, who likes short answers.\n\nuser: hi"
        );
    }

    #[tokio::test]
    async fn post_image_validation_is_400() {
        let gadget = Arc::new(FakeGadget::new());
        let (status, _, raw) = completion_case(
            gadget.clone(),
            r#"{"messages": [{"role": "user", "content": [{"type": "text", "text": "look"}, {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}]}], "model": "muse"}"#,
        )
        .await;
        assert_eq!(status, 400);
        assert_error_contains(&raw, "base64 data URLs");
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
        let (status, _, raw) = completion_case(
            gadget.clone(),
            r#"{"messages": [{"role": "user", "content": [{"type": "text", "text": "look"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,aGk="}}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,aGk="}}]}], "model": "muse"}"#,
        )
        .await;
        assert_eq!(status, 400);
        assert_error_contains(&raw, "one image per request");
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn post_image_without_text_sends_placeholder() {
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "saw it", "response": "r"}));
        let (status, _, raw) = completion_case(
            gadget.clone(),
            r#"{"messages": [{"role": "user", "content": [{"type": "image_url", "image_url": {"url": "data:image/png;base64,aGk="}}]}], "model": "muse"}"#,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(
            json_body(&raw)["choices"][0]["message"]["content"],
            "saw it"
        );
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "user: Image uploaded");
        assert_eq!(
            calls[0].3,
            Some(ImageInput {
                mime_type: "image/png".to_string(),
                data_base64: "aGk=".to_string(),
                filename: "image.png".to_string(),
            })
        );
    }

    #[tokio::test]
    async fn post_omitted_model_uses_default() {
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "main answer"}));
        let (status, _, raw) = completion_case(
            gadget.clone(),
            r#"{"messages": [{"role": "user", "content": "hi"}]}"#,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(json_body(&raw)["model"], "muse");
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(calls[0].1, None);
    }

    #[tokio::test]
    async fn post_omitted_model_single_model_token() {
        let config = Config {
            api_keys: vec![scoped_key("scoped", &["alice"])],
            models: vec![
                decl(
                    "alice",
                    ModelKind::Session("12345678-1234-1234-1234-1234567890ab".to_string()),
                ),
                decl(
                    "bob",
                    ModelKind::Session("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string()),
                ),
            ],
            ..config_open()
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "hi alice"}));
        let server = serve_with(config, gadget.clone(), Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = post(
            server.port,
            r#"{"messages": [{"role": "user", "content": "hi"}]}"#,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(json_body(&raw)["model"], "alice");
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(
            calls[0].1,
            Some("12345678-1234-1234-1234-1234567890ab".to_string())
        );
    }

    #[tokio::test]
    async fn post_omitted_model_multi_scope_without_default_is_400() {
        let config = Config {
            api_keys: vec![scoped_key("scoped", &["alice", "bob"])],
            models: vec![
                decl(
                    "alice",
                    ModelKind::Session("12345678-1234-1234-1234-1234567890ab".to_string()),
                ),
                decl(
                    "bob",
                    ModelKind::Session("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string()),
                ),
            ],
            ..config_open()
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "hi"}));
        let server = serve_with(config, gadget.clone(), Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = post(
            server.port,
            r#"{"messages": [{"role": "user", "content": "hi"}]}"#,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 400);
        assert_error_contains(&raw, "does not resolve to one model");
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
        // A scope including the default resolves to it.
        let config = Config {
            api_keys: vec![scoped_key("scoped", &["alice", "muse"])],
            models: vec![decl(
                "alice",
                ModelKind::Session("12345678-1234-1234-1234-1234567890ab".to_string()),
            )],
            ..config_open()
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "main answer"}));
        let server = serve_with(config, gadget, Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = post(
            server.port,
            r#"{"messages": [{"role": "user", "content": "hi"}]}"#,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(json_body(&raw)["model"], "muse");
    }

    #[tokio::test]
    async fn post_unknown_model_is_404() {
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "text"}));
        let (status, _, raw) = completion_case(
            gadget.clone(),
            r#"{"messages": [{"role": "user", "content": "hi"}], "model": "nope"}"#,
        )
        .await;
        assert_eq!(status, 404);
        assert_eq!(json_body(&raw)["error"]["code"], "model_not_found");
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn post_prefixed_model_is_404() {
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "text"}));
        let (status, _, raw) = completion_case(
            gadget.clone(),
            r#"{"messages": [{"role": "user", "content": "hi"}], "model": "muse/not-a-uuid"}"#,
        )
        .await;
        assert_eq!(status, 404);
        assert_eq!(json_body(&raw)["error"]["code"], "model_not_found");
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn post_completion_unextractable_response_is_json_dumped() {
        let gadget = gadget_with_reply(json!({"ok": true, "response": null}));
        let (status, _, raw) = completion_case(gadget, r#"{"messages": [{"role": "user", "content": "hi"}], "model": "muse", "wait_reply": false}"#).await;
        assert_eq!(status, 200);
        assert_eq!(json_body(&raw)["choices"][0]["message"]["content"], "null");
    }

    #[tokio::test]
    async fn post_completion_socket_failure_is_502() {
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![Err(io_error("no socket"))]));
        let (status, _, raw) = completion_case(
            gadget,
            r#"{"messages": [{"role": "user", "content": "hi"}], "model": "muse"}"#,
        )
        .await;
        assert_eq!(status, 502);
        assert_error_contains(&raw, "unreachable");
    }

    #[tokio::test]
    async fn post_completion_failed_turn_is_502() {
        let gadget = gadget_with_reply(json!({"ok": false, "error": "bad turn"}));
        let (status, _, raw) = completion_case(
            gadget,
            r#"{"messages": [{"role": "user", "content": "hi"}], "model": "muse"}"#,
        )
        .await;
        assert_eq!(status, 502);
        assert_error_contains(&raw, "bad turn");
    }

    fn stream_body(extra: &str) -> String {
        format!(
            r#"{{"messages": [{{"role": "user", "content": "hi"}}], "stream": true, "model": "muse"{extra}}}"#
        )
    }

    /// Serve a fake gadget with default replies and post a streaming
    /// completion; returns what `post` returns.
    async fn stream_case(gadget: Arc<FakeGadget>, extra: &str) -> (u16, Option<String>, Vec<u8>) {
        let server = serve_with(config_open(), gadget, Arc::new(FakeReplyWait::new())).await;
        post(server.port, &stream_body(extra), &[]).await
    }

    /// The same, with scripted replies (e.g. a panicking drop).
    async fn stream_case_with_replies(
        gadget: Arc<FakeGadget>,
        replies: Arc<FakeReplyWait>,
        extra: &str,
    ) -> (u16, Option<String>, Vec<u8>) {
        let server = serve_with(config_open(), gadget, replies).await;
        post(server.port, &stream_body(extra), &[]).await
    }

    /// Serve a fake gadget with default replies and post a completion;
    /// returns what `post` returns.
    async fn completion_case(
        gadget: Arc<FakeGadget>,
        body: &str,
    ) -> (u16, Option<String>, Vec<u8>) {
        completion_case_with_config(gadget, config_open(), body).await
    }

    /// Serve a fake gadget with a given config and post a completion.
    async fn completion_case_with_config(
        gadget: Arc<FakeGadget>,
        config: Config,
        body: &str,
    ) -> (u16, Option<String>, Vec<u8>) {
        let server = serve_with(config, gadget, Arc::new(FakeReplyWait::new())).await;
        post(server.port, body, &[]).await
    }

    /// Serve a fake gadget with scripted replies and post a completion.
    async fn completion_case_with_replies(
        gadget: Arc<FakeGadget>,
        replies: Arc<FakeReplyWait>,
        body: &str,
    ) -> (u16, Option<String>, Vec<u8>) {
        let server = serve_with(config_open(), gadget, replies).await;
        post(server.port, body, &[]).await
    }

    /// Serve a fake gadget and post a completion with extra headers.
    async fn completion_case_with_headers(
        gadget: Arc<FakeGadget>,
        body: &str,
        headers: &[(&str, &str)],
    ) -> (u16, Option<String>, Vec<u8>) {
        let server = serve_with(config_open(), gadget, Arc::new(FakeReplyWait::new())).await;
        post(server.port, body, headers).await
    }

    /// Assert an error body names the expected failure.
    fn assert_error_contains(raw: &[u8], needle: &str) {
        let body = json_body(raw);
        let message = body["error"]["message"].as_str().unwrap();
        assert!(
            message.contains(needle),
            "error {message:?} lacks {needle:?}"
        );
    }

    #[tokio::test]
    async fn stream_completion_emits_sse_deltas() {
        // Hybrid: deltas stream live from the subscription and the
        // finished wait text is the closing confirmation only, never
        // re-emitted.
        let gadget = hybrid_world_gadget();
        let replies = Arc::new(FakeReplyWait::panicking());
        let server = serve_with(config_open(), gadget.clone(), replies).await;
        let (status, content_type, raw) = post(server.port, &stream_body(""), &[]).await;
        assert_eq!(status, 200);
        assert_eq!(content_type.as_deref(), Some("text/event-stream"));
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains(r#""content": "Wor""#));
        assert!(text.contains(r#""content": "ld""#));
        assert!(!text.contains(r#""content": "World""#));
        assert!(text.contains(r#""finish_reason": "stop""#));
        assert!(text.contains("data: [DONE]"));
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1, None);
        assert!(!calls[0].0.contains("[limen]"));
        assert_eq!(calls[0].2, Some(30));
    }

    #[tokio::test]
    async fn stream_two_replies_join_with_blank_line() {
        let gadget = Arc::new(
            FakeGadget::new()
                .with_ask_replies(vec![Ok(json!({
                    "ok": true, "reply": "First\n\nSecond", "response": "receipt"
                }))])
                .with_listen_items(vec![
                    ev(event("message.user", "n1", "")),
                    ev(event("delta.message_start", "s1", "")),
                    ev(event("delta.text_append", "a1", "First")),
                    ev(event("delta.message_done", "a1", "First")),
                    ev(event("delta.message_start", "s2", "")),
                    ev(event("delta.text_append", "a2", "Second")),
                    ev(event("delta.message_done", "a2", "Second")),
                ]),
        );
        let replies = Arc::new(FakeReplyWait::panicking());
        let (status, content_type, raw) =
            stream_case_with_replies(gadget.clone(), replies, "").await;
        assert_eq!(status, 200);
        assert_eq!(content_type.as_deref(), Some("text/event-stream"));
        // The two replies arrive as separate deltas; joined, they
        // are the wait text, never one chunk.
        let text = String::from_utf8_lossy(&raw);
        let mut contents = String::new();
        for line in text.lines() {
            let Some(data) = line.strip_prefix("data: ") else {
                continue;
            };
            if data == "[DONE]" {
                continue;
            }
            let chunk: Value = serde_json::from_str(data).unwrap();
            if let Some(content) = chunk["choices"][0]["delta"]["content"].as_str() {
                contents.push_str(content);
            }
        }
        assert_eq!(contents, "First\n\nSecond");
        assert!(text.contains("data: [DONE]"));
    }

    #[tokio::test]
    async fn stream_hybrid_emits_wait_text_when_no_deltas() {
        let gadget = Arc::new(
            FakeGadget::new()
                .with_ask_replies(vec![Ok(json!({
                    "ok": true, "reply": "waited full text", "response": "receipt"
                }))])
                .with_listen_items(vec![ev(event("message.user", "n1", ""))]),
        );
        let (status, _, raw) =
            stream_case_with_replies(gadget.clone(), Arc::new(FakeReplyWait::panicking()), "")
                .await;
        assert_eq!(status, 200);
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains(r#""content": "waited full text""#));
        assert!(text.contains(r#""finish_reason": "stop""#));
        assert!(text.contains("data: [DONE]"));
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1, None);
        assert!(!calls[0].0.contains("[limen]"));
        assert_eq!(calls[0].2, Some(30));
    }

    #[tokio::test]
    async fn stream_hybrid_accepts_partial_wait_reply() {
        let gadget = Arc::new(
            FakeGadget::new()
                .with_ask_replies(vec![Ok(json!({
                    "ok": true,
                    "reply": "partial text",
                    "partial": true,
                    "detail": "no answer within 30 seconds",
                    "response": "receipt",
                }))])
                .with_listen_items(vec![ev(event("message.user", "n1", ""))]),
        );
        let (status, _, raw) =
            stream_case_with_replies(gadget, Arc::new(FakeReplyWait::panicking()), "").await;
        assert_eq!(status, 200);
        assert!(String::from_utf8_lossy(&raw).contains(r#""content": "partial text""#));
    }

    #[tokio::test]
    async fn stream_result_failure_before_headers_is_502() {
        // The wait send is rejected, so the legacy path runs and its
        // failing result still answers 502 before any chunk.
        let gadget = Arc::new(
            FakeGadget::new()
                .with_ask_replies(vec![Ok(json!({"ok": false, "error": "wait rejected"}))])
                .with_listen_items(vec![ev(event("message.user", "n1", ""))])
                .with_stream_items(vec![res(json!({"ok": false, "error": "nope"}))]),
        );
        let (status, _, raw) = stream_case(gadget, "").await;
        assert_eq!(status, 502);
        assert_error_contains(&raw, "nope");
    }

    #[tokio::test]
    async fn stream_wait_rejected_dead_session_is_502_without_resend() {
        // The wait send is rejected with a dead-session
        // status: the turn never landed, so the request
        // fails at once and the legacy drop path never
        // re-sends into the same session.
        let gadget = Arc::new(
            FakeGadget::new()
                .with_ask_replies(vec![Ok(json!({"ok": false, "status": 409}))])
                .with_listen_items(vec![ev(event("message.user", "n1", ""))]),
        );
        let started = Instant::now();
        let (status, _, raw) = stream_case(gadget.clone(), "").await;
        assert_eq!(status, 502);
        assert_error_contains(&raw, "409");
        assert!(gadget.stream_calls.lock().unwrap().is_empty());
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn stream_drop_path_dead_session_times_out_502() {
        // The wait lock rejection keeps the drop path, but
        // the legacy subscription never answers: the drain
        // bound ends the stream with a 502 instead of
        // hanging on subscription noise.
        let mut gadget = FakeGadget::new()
            .with_ask_replies(vec![Ok(json!({"ok": false, "error": "wait locked"}))])
            .with_listen_items(vec![ev(event("message.user", "n1", ""))])
            .with_stream_items(vec![ev(event("message.user", "n1", ""))]);
        gadget.stream_hold = true;
        let config = Config {
            reply_wait_s: 1,
            ..config_open()
        };
        let server = serve_with(config, Arc::new(gadget), Arc::new(FakeReplyWait::new())).await;
        let started = Instant::now();
        let (status, _, raw) = post(server.port, &stream_body(""), &[]).await;
        assert_eq!(status, 502);
        assert_error_contains(&raw, "timed out");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn stream_legacy_dead_session_times_out_502() {
        // No-wait streaming on a dead session: the legacy
        // subscription stays open and silent, and the drain
        // bound answers 502.
        let mut gadget =
            FakeGadget::new().with_stream_items(vec![ev(event("message.user", "n1", ""))]);
        gadget.stream_hold = true;
        let config = Config {
            reply_wait_s: 1,
            ..config_open()
        };
        let server = serve_with(config, Arc::new(gadget), Arc::new(FakeReplyWait::new())).await;
        let started = Instant::now();
        let (status, _, raw) =
            post(server.port, &stream_body(r#", "wait_reply": false"#), &[]).await;
        assert_eq!(status, 502);
        assert_error_contains(&raw, "timed out");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn stream_hybrid_wait_text_differs_keeps_streamed_text() {
        let gadget = Arc::new(
            FakeGadget::new()
                .with_ask_replies(vec![Ok(json!({
                    "ok": true, "reply": "different", "response": "receipt"
                }))])
                .with_listen_items(vec![
                    ev(event("message.user", "n1", "")),
                    ev(event("delta.text_append", "a1", "abc")),
                    ev(event("delta.message_done", "a1", "abc")),
                ]),
        );
        let (status, _, raw) = stream_case(gadget, "").await;
        assert_eq!(status, 200);
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains(r#""content": "abc""#));
        assert!(!text.contains(r#""content": "different""#));
        assert!(text.contains("data: [DONE]"));
    }

    #[tokio::test]
    async fn stream_hybrid_empty_wait_falls_back_to_receipt() {
        let gadget = Arc::new(
            FakeGadget::new()
                .with_ask_replies(vec![Ok(json!({
                    "ok": true,
                    "reply": null,
                    "detail": "no answer within 30 seconds",
                    "response": "receipt text",
                }))])
                .with_listen_items(vec![ev(event("message.user", "n1", ""))]),
        );
        let (status, _, raw) = stream_case(gadget, "").await;
        assert_eq!(status, 200);
        assert!(String::from_utf8_lossy(&raw).contains(r#""content": "receipt text""#));
    }

    #[tokio::test]
    async fn stream_hybrid_send_failure_after_deltas_finishes() {
        // Deltas streamed but the wait send failed: the stream still
        // finishes with what streamed instead of failing the request.
        let gadget = Arc::new(
            FakeGadget::new()
                .with_ask_replies(vec![Err(io_error("down"))])
                .with_listen_items(vec![
                    ev(event("message.user", "n1", "")),
                    ev(event("delta.text_append", "a1", "abc")),
                    ev(event("delta.message_done", "a1", "abc")),
                ]),
        );
        let (status, _, raw) = stream_case(gadget.clone(), "").await;
        assert_eq!(status, 200);
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains(r#""content": "abc""#));
        assert!(text.contains("data: [DONE]"));
        assert_eq!(gadget.ask_calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn stream_hybrid_subscription_never_opens_is_502() {
        // The subscription never opens, so the sender gives up without
        // sending and the request fails instead of hanging.
        let mut gadget = FakeGadget::new().with_ask_replies(vec![Ok(json!({
            "ok": true, "reply": "never sent"
        }))]);
        gadget.listen_sets_ready = false;
        let gadget = Arc::new(gadget);
        let server = serve_with(
            config_open(),
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
        )
        .await;
        let (status, _, raw) = post(server.port, &stream_body(""), &[]).await;
        assert_eq!(status, 502);
        assert_error_contains(&raw, "unreachable");
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn stream_socket_failure_before_headers_is_502() {
        let gadget = Arc::new(
            FakeGadget::new()
                .with_ask_replies(vec![Err(io_error("down"))])
                .with_listen_items(vec![Err(io_error("down"))]),
        );
        let (status, _, raw) = stream_case(gadget, "").await;
        assert_eq!(status, 502);
        assert_error_contains(&raw, "unreachable");
    }

    #[tokio::test]
    async fn stream_falls_back_to_reply_drop() {
        // The wait send is rejected (concurrent wait on the same
        // session), so the legacy path runs: send without wait,
        // subscription, drop.
        let gadget = Arc::new(
            FakeGadget::new()
                .with_ask_replies(vec![Ok(json!({"ok": false, "error": "wait locked"}))])
                .with_listen_items(vec![ev(event("message.user", "n1", ""))])
                .with_stream_items(vec![
                    ev(event("message.user", "n1", "")),
                    res(json!({"ok": true})),
                ]),
        );
        let replies = Arc::new(FakeReplyWait::with_text("fallback text"));
        let server = serve_with(config_open(), gadget.clone(), replies).await;
        let (status, _, raw) = post(server.port, &stream_body(""), &[]).await;
        assert_eq!(status, 200);
        assert!(String::from_utf8_lossy(&raw).contains(r#""content": "fallback text""#));
        let calls = gadget.ask_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1, None);
        assert!(!calls[0].0.contains("[limen]"));
        assert_eq!(calls[0].2, Some(30));
        let stream_calls = gadget.stream_calls.lock().unwrap();
        assert_eq!(stream_calls.len(), 1);
        assert!(stream_calls[0].0.contains("[limen]"));
    }

    #[tokio::test]
    async fn stream_no_drop_and_no_result_text() {
        let gadget = Arc::new(FakeGadget::new().with_stream_items(vec![
            ev(event("message.user", "n1", "")),
            res(json!({"ok": true})),
        ]));
        let server = serve_with(config_open(), gadget, Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) =
            post(server.port, &stream_body(r#", "wait_reply": false"#), &[]).await;
        assert_eq!(status, 200);
        assert!(String::from_utf8_lossy(&raw).contains("data: [DONE]"));
    }

    #[tokio::test]
    async fn stream_done_text_mismatch_still_completes() {
        let gadget = Arc::new(
            FakeGadget::new()
                .with_ask_replies(vec![Ok(json!({
                    "ok": true, "reply": "abc", "response": "receipt"
                }))])
                .with_listen_items(vec![
                    ev(event("message.user", "n1", "")),
                    ev(event("delta.text_append", "a1", "abc")),
                    ev(event("delta.message_done", "a1", "abX")),
                ]),
        );
        let (status, _, raw) =
            stream_case_with_replies(gadget, Arc::new(FakeReplyWait::panicking()), "").await;
        assert_eq!(status, 200);
        assert!(String::from_utf8_lossy(&raw).contains(r#""content": "abc""#));
    }

    #[tokio::test]
    async fn stream_failure_after_headers_still_finishes() {
        // The wait send is rejected, so the legacy path runs; its late
        // result failure still finishes the stream with what streamed.
        let gadget = Arc::new(
            FakeGadget::new()
                .with_ask_replies(vec![Ok(json!({"ok": false, "error": "wait rejected"}))])
                .with_listen_items(vec![ev(event("message.user", "n1", ""))])
                .with_stream_items(vec![
                    ev(event("message.user", "n1", "")),
                    ev(event("delta.text_append", "a1", "partial")),
                    res(json!({"ok": false, "error": "late failure"})),
                ]),
        );
        let (status, _, raw) = stream_case(gadget, "").await;
        assert_eq!(status, 200);
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains(r#""content": "partial""#));
        assert!(text.contains("data: [DONE]"));
    }

    #[tokio::test]
    async fn stream_extracts_result_text_when_no_deltas() {
        let gadget = Arc::new(FakeGadget::new().with_stream_items(vec![
            ev(event("message.user", "n1", "")),
            res(json!({"ok": true, "response": "whole reply"})),
        ]));
        let server = serve_with(config_open(), gadget, Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) =
            post(server.port, &stream_body(r#", "wait_reply": false"#), &[]).await;
        assert_eq!(status, 200);
        assert!(String::from_utf8_lossy(&raw).contains(r#""content": "whole reply""#));
    }

    #[tokio::test]
    async fn stream_uses_resolved_session_from_model() {
        let gadget = Arc::new(FakeGadget::new().with_stream_items(vec![
            ev(event("message.user", "n1", "")),
            ev(event("delta.text_append", "a1", "hi")),
            res(json!({"ok": true})),
        ]));
        let (status, _, raw) = stream_case(
            gadget.clone(),
            r#", "wait_reply": false, "model": "muse", "session_id": "12345678-1234-1234-1234-1234567890ab""#,
        )
        .await;
        assert_eq!(status, 200);
        let stream_calls = gadget.stream_calls.lock().unwrap();
        assert_eq!(
            *stream_calls,
            vec![(
                "user: hi".to_string(),
                Some("12345678-1234-1234-1234-1234567890ab".to_string()),
                None
            )]
        );
        assert!(String::from_utf8_lossy(&raw).contains(r#""content": "hi""#));
    }

    #[tokio::test]
    async fn stream_legacy_socket_failure_is_502() {
        // wait_reply False skips the hybrid; the legacy socket failure
        // is a 502.
        let gadget = Arc::new(FakeGadget::new().with_stream_items(vec![Err(io_error("down"))]));
        let server = serve_with(config_open(), gadget, Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) =
            post(server.port, &stream_body(r#", "wait_reply": false"#), &[]).await;
        assert_eq!(status, 502);
        assert_error_contains(&raw, "unreachable");
    }

    #[tokio::test]
    async fn stream_listen_socket_failure_is_502() {
        // Pre-first-byte failures retry on the shared
        // policy; script one failure per attempt.
        let gadget = Arc::new(FakeGadget::new().with_listen_scripts(vec![
            vec![Err(io_error("down"))],
            vec![Err(io_error("down"))],
            vec![Err(io_error("down"))],
            vec![Err(io_error("down"))],
            vec![Err(io_error("down"))],
        ]));
        let (status, _, raw) = completion_case(
            gadget,
            r#"{"stream": true, "listen_only": true, "model": "muse", "session_id": "sess-1"}"#,
        )
        .await;
        assert_eq!(status, 502);
        assert_error_contains(&raw, "unreachable");
    }

    #[tokio::test]
    async fn stream_listen_result_failure_is_502() {
        let gadget = Arc::new(
            FakeGadget::new().with_listen_items(vec![res(json!({"ok": false, "error": "nope"}))]),
        );
        let (status, _, raw) = completion_case(
            gadget,
            r#"{"stream": true, "listen_only": true, "model": "muse", "session_id": "sess-1"}"#,
        )
        .await;
        assert_eq!(status, 502);
        assert_error_contains(&raw, "nope");
    }

    #[tokio::test]
    async fn stream_listen_only_observes_live_turn_without_drop() {
        let gadget = Arc::new(FakeGadget::new().with_listen_items(vec![
            ev(event("message.user", "n0", "")),
            ev(event("delta.text_append", "a0", "old")),
            ev(event("message.user", "n1", "")),
            ev(event("delta.text_append", "a1", "live")),
            ev(event("delta.message_done", "a1", "live")),
            res(json!({"ok": true})),
        ]));
        let replies = Arc::new(FakeReplyWait::panicking());
        let server = serve_with(config_open(), gadget, replies).await;
        let (status, _, raw) = post(
            server.port,
            r#"{"stream": true, "listen_only": true, "model": "muse", "session_id": "sess-1"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains(r#""content": "live""#));
        assert!(text.contains("data: [DONE]"));
    }

    #[tokio::test]
    async fn stream_response_disables_proxy_buffering() {
        let gadget = Arc::new(FakeGadget::new().with_listen_items(vec![
            ev(event("message.user", "n1", "")),
            ev(event("delta.text_append", "a1", "live")),
            ev(event("delta.message_done", "a1", "live")),
            res(json!({"ok": true})),
        ]));
        let server = serve_with(config_open(), gadget, Arc::new(FakeReplyWait::new())).await;
        let mut stream = TcpStream::connect(("127.0.0.1", server.port))
            .await
            .unwrap();
        let body =
            r#"{"stream": true, "listen_only": true, "model": "muse", "session_id": "sess-1"}"#;
        let request = format!(
            "POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        // Read the header block only.
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 65536];
        let header_end = loop {
            let n = stream.read(&mut chunk).await.unwrap();
            if n == 0 {
                break 0;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
        assert!(header_text.contains("HTTP/1.1 200"));
        assert!(
            header_text
                .to_ascii_lowercase()
                .contains("x-accel-buffering: no")
        );
        // Drain the rest; the first read may already hold body bytes.
        let mut rest = buf[header_end..].to_vec();
        loop {
            let n = stream.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            rest.extend_from_slice(&chunk[..n]);
        }
        let text = String::from_utf8_lossy(&rest);
        assert!(text.contains(r#""content": "live""#));
    }

    /// An abort signal that fires after 50ms, for tests that prove
    /// a wait ends promptly when the client goes away.
    fn abort_after_50ms() -> watch::Receiver<bool> {
        let (abort_tx, abort_rx) = watch::channel(false);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = abort_tx.send(true);
        });
        abort_rx
    }

    #[tokio::test]
    async fn drain_stops_when_client_aborts() {
        let (sink_tx, _sink_rx) = mpsc::unbounded_channel::<StreamMsg>();
        let mut sink = SseSink {
            comp_id: "test".to_string(),
            created: 0,
            model: "muse".to_string(),
            sent: false,
            frames: 0,
            appends: 0,
            tx: sink_tx,
            started: Instant::now(),
        };
        let (item_tx, item_rx) = mpsc::unbounded_channel::<Result<SocketItem, String>>();
        item_tx
            .send(Ok(SocketItem::Event(event("message.user", "n1", ""))))
            .unwrap();
        item_tx
            .send(Ok(SocketItem::Event(event(
                "delta.text_append",
                "a1",
                "Hi",
            ))))
            .unwrap();
        // No more items: without the abort the drain would block.
        let abort_rx = abort_after_50ms();
        let mut translator = StreamTranslator::new();
        let started = Instant::now();
        let (result, error, was_aborted) = drain(
            item_rx,
            &mut translator,
            &mut sink,
            started,
            abort_rx,
            false,
            Duration::from_secs(30),
        )
        .await;
        assert!(was_aborted);
        assert!(result.is_none());
        assert!(error.is_none());
        assert_eq!(translator.accumulated, "Hi");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn frame_stream_drop_signals_abort() {
        let (_tx, rx) = mpsc::unbounded_channel::<StreamMsg>();
        let (abort_tx, abort_rx) = watch::channel(false);
        {
            let _stream = FrameStream {
                rx,
                first: None,
                abort: abort_tx,
            };
        }
        assert!(*abort_rx.borrow());
    }

    #[tokio::test]
    async fn stream_hybrid_abort_stops_wait() {
        // The wait send hangs for 30s and the subscription stays
        // open; the abort ends the hybrid path promptly instead.
        let mut gadget = FakeGadget::new();
        gadget.listen_hold = true;
        *gadget.ask_sleep.lock().unwrap() = Duration::from_secs(30);
        gadget.listen_items =
            std::sync::Mutex::new(vec![ev(event("message.user", "n1", ""))].into());
        let gadget = Arc::new(gadget);
        let shim = Shim::new(config_open(), gadget, Arc::new(FakeReplyWait::new()));
        let (tx, _rx) = mpsc::unbounded_channel::<StreamMsg>();
        let abort_rx = abort_after_50ms();
        let mut translator = StreamTranslator::new();
        let mut sink = SseSink {
            comp_id: "test".to_string(),
            created: 0,
            model: "muse".to_string(),
            sent: false,
            frames: 0,
            appends: 0,
            tx: tx.clone(),
            started: Instant::now(),
        };
        let started = Instant::now();
        let outcome = shim
            .stream_hybrid(
                SendTurn {
                    prompt: "hi".to_string(),
                    session_id: None,
                    image: None,
                    adapter: Adapter::Gadget,
                },
                &mut translator,
                &mut sink,
                started,
                &tx,
                abort_rx,
            )
            .await;
        assert!(matches!(outcome, HybridOutcome::Aborted));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// One recorded request to the fake web gateway: method
    /// and path.
    #[derive(Debug)]
    struct FakeWebRequest {
        method: String,
        path: String,
    }

    /// A minimal fake web gateway: it records every request and
    /// answers each with the canned status and body. Raw TCP,
    /// not hyper: the shim is the only HTTP client here.
    async fn start_fake_web_gateway(
        status: u16,
        body: Vec<u8>,
    ) -> (String, Arc<Mutex<Vec<FakeWebRequest>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests: Arc<Mutex<Vec<FakeWebRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let recorded = recorded.clone();
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let mut head = Vec::new();
                    loop {
                        let Ok(n) = stream.read(&mut buf).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        head.extend_from_slice(&buf[..n]);
                        if find_subslice(&head, b"\r\n\r\n").is_some() {
                            break;
                        }
                    }
                    let text = String::from_utf8_lossy(&head).to_string();
                    let mut lines = text.lines();
                    let (method, path) = lines
                        .next()
                        .and_then(|line| {
                            let mut parts = line.split_whitespace();
                            Some((parts.next()?, parts.next()?))
                        })
                        .unwrap_or(("", ""));
                    recorded.lock().unwrap().push(FakeWebRequest {
                        method: method.to_string(),
                        path: path.to_string(),
                    });
                    // The cookie derivation routes always
                    // answer, so the credential derives; every
                    // other path gets the canned answer.
                    let (status, body) = match path {
                        "/api/auth/check" => (200, br#"{"access_token": "access-1"}"#.to_vec()),
                        "/api/session" => (200, br#"{"vm_id": "vm-1"}"#.to_vec()),
                        "/api/hatch/token" => (200, br#"{"token": "test-web-token"}"#.to_vec()),
                        _ => (status, body),
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                });
            }
        });
        (format!("http://127.0.0.1:{}", addr.port()), requests)
    }

    /// A config with a web cookie pointed at the fake
    /// gateway for both derivation and web operations.
    fn config_with_web(base: &str) -> Config {
        let port = base.rsplit(':').next().unwrap_or("0");
        Config {
            api_keys: vec![],
            web_cookie: Some("hatch_sess=test-seed".to_string()),
            web_api_base: base.to_string(),
            web_cookie_base: base.to_string(),
            state_dir: std::env::temp_dir()
                .join(format!("limen-http-test-{}-{port}", std::process::id())),
            ..config_open()
        }
    }

    /// A config with the web base pointed at the fake gateway
    /// but no web cookie: the cookie gate, not the base,
    /// decides.
    fn config_with_web_base(base: &str) -> Config {
        Config {
            api_keys: vec![],
            web_api_base: base.to_string(),
            ..config_open()
        }
    }

    /// Run the streaming flow with a hanging gadget wait and an
    /// abort after 50ms, through the hybrid path: returns the
    /// elapsed time. The flow ends promptly when the abort stops
    /// the wait; the cancel, if any, runs in a spawned task.
    async fn aborted_flow_elapsed(config: Config, session_id: Option<String>) -> Duration {
        let mut gadget = FakeGadget::new();
        gadget.listen_hold = true;
        *gadget.ask_sleep.lock().unwrap() = Duration::from_secs(30);
        gadget.listen_items =
            std::sync::Mutex::new(vec![ev(event("message.user", "n1", ""))].into());
        let gadget = Arc::new(gadget);
        let shim = Shim::new(config, gadget, Arc::new(FakeReplyWait::new()));
        let (tx, _rx) = mpsc::unbounded_channel::<StreamMsg>();
        let started = Instant::now();
        shim.run_stream_flow(
            StreamRequest {
                prompt: "hi".to_string(),
                forwarded: "hi".to_string(),
                session_id,
                model: "muse".to_string(),
                cid: "cid".to_string(),
                wait: true,
                listen: false,
                image: None,
                started,
                volatile: None,
            },
            tx,
            abort_after_50ms(),
        )
        .await;
        started.elapsed()
    }

    /// Wait up to `timeout` for the fake gateway to record at
    /// least `count` requests; false when the wait runs out.
    async fn wait_for_recorded(
        requests: &Arc<Mutex<Vec<FakeWebRequest>>>,
        count: usize,
        timeout: Duration,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if requests.lock().unwrap().len() >= count {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    #[tokio::test]
    async fn abort_with_web_cookie_attempts_web_cancel() {
        // The cancel path derives the credential first: the
        // fake gateway records the derivation calls, which
        // proves the abort path ran the cancel. The tunnel
        // exchange itself is covered by the `cancel_turn` tests
        // in `noise.rs`.
        let (base, requests) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let elapsed =
            aborted_flow_elapsed(config_with_web(&base), Some(THREAD_ID.to_string())).await;
        assert!(elapsed < Duration::from_secs(5));
        assert!(wait_for_recorded(&requests, 3, Duration::from_secs(5)).await);
        let recorded = requests.lock().unwrap();
        assert_eq!(recorded[0].method, "POST");
        assert_eq!(recorded[0].path, "/api/auth/check");
        assert_eq!(recorded[1].path, "/api/session");
        assert_eq!(recorded[2].path, "/api/hatch/token");
    }

    #[tokio::test]
    async fn abort_without_web_cookie_attempts_no_web_cancel() {
        let (base, requests) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let elapsed =
            aborted_flow_elapsed(config_with_web_base(&base), Some(THREAD_ID.to_string())).await;
        assert!(elapsed < Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn abort_with_web_cookie_ignores_cancel_failure() {
        // The tunnel connect fails (the real gateway is not
        // reachable from the test): the cancel is ignored, and
        // the flow still ends promptly instead of hanging on
        // the disconnect.
        let (base, requests) = start_fake_web_gateway(403, b"{}".to_vec()).await;
        let elapsed =
            aborted_flow_elapsed(config_with_web(&base), Some(THREAD_ID.to_string())).await;
        assert!(elapsed < Duration::from_secs(5));
        assert!(wait_for_recorded(&requests, 1, Duration::from_secs(5)).await);
    }

    #[tokio::test]
    async fn abort_main_session_attempts_no_web_cancel() {
        // The main session has no thread id the shim can
        // address, so an abort there cancels nothing even with
        // a web cookie configured.
        let (base, requests) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let elapsed = aborted_flow_elapsed(config_with_web(&base), None).await;
        assert!(elapsed < Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(500)).await;
        // Only the startup derivation may appear: no cancel
        // path runs for the main session.
        assert!(
            requests.lock().unwrap().len() <= 3,
            "main session abort must not cancel"
        );
    }

    #[tokio::test]
    async fn listen_only_without_stream_is_400() {
        let gadget = Arc::new(FakeGadget::new());
        let server = serve_with(config_open(), gadget, Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = post(server.port, r#"{"listen_only": true}"#, &[]).await;
        assert_eq!(status, 400);
        assert!(String::from_utf8_lossy(&raw).contains("listen_only requires stream"));
    }

    // -- cycle 007: generic client routing --------------------------------

    /// A tunnel responder for one web turn with live deltas:
    /// subscribe answers delta rows, history answers the
    /// baseline then the reply, every other path answers ok.
    fn web_turn_responder(subscribe_status: u16) -> NoiseResponder {
        let rows = [
            json!({"event_name": "delta.message_start", "session_id": THREAD_ID,
                   "payload": {}}),
            json!({"event_name": "delta.text_append", "session_id": THREAD_ID,
                   "payload": {"text": "Hello "}}),
            json!({"event_name": "delta.text_append", "session_id": THREAD_ID,
                   "payload": {"text": "world"}}),
            json!({"event_name": "delta.message_done", "session_id": THREAD_ID,
                   "payload": {"display_text": "Hello world"}}),
        ]
        .iter()
        .map(|row| format!("{row}\n"))
        .collect::<String>()
        .into_bytes();
        let histories = [
            json!({"chat_events": [
                {"event_name": "message.user", "seq": 5,
                 "payload": {"display_text": "hi", "status": "completed"}},
            ]}),
            json!({"chat_events": [
                {"event_name": "message.user", "seq": 5,
                 "payload": {"display_text": "hi", "status": "completed"}},
                {"event_name": "message.assistant", "seq": 6,
                 "payload": {"display_text": "Hello world", "status": "completed"}},
            ]}),
        ];
        let count = Arc::new(Mutex::new(0usize));
        Arc::new(move |_, path, _| {
            if path == "/chat/subscribe" {
                if subscribe_status == 200 {
                    vec![FakeFrame::Response(200, rows.clone(), true)]
                } else {
                    vec![FakeFrame::Response(
                        subscribe_status,
                        b"{\"error\": \"not_found\"}".to_vec(),
                        true,
                    )]
                }
            } else if path.starts_with("/chat/history") {
                let mut n = count.lock().unwrap();
                let index = (*n).min(histories.len() - 1);
                *n += 1;
                vec![FakeFrame::Response(
                    200,
                    serde_json::to_vec(&histories[index]).unwrap(),
                    true,
                )]
            } else {
                vec![FakeFrame::Response(200, b"{\"ok\": true}".to_vec(), true)]
            }
        })
    }

    fn thread_stream_body() -> String {
        format!(
            r#"{{"messages": [{{"role": "user", "content": "hi"}}], "stream": true, "model": "muse", "session_id": "{THREAD_ID}"}}"#
        )
    }

    #[tokio::test]
    async fn stream_thread_deltas_arrive_via_web_subscription() {
        // Both credentials: the gadget sends, the web
        // subscription streams the side session live.
        let (base, _) = start_fake_web_gateway(200, b"{\"ok\": true}".to_vec()).await;
        let (gateway_url, recorded) = start_fake_noise(web_turn_responder(200)).await;
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "Hello world"}));
        let server = serve_shim(shim_with_web_noise(
            config_with_web(&base),
            gadget.clone(),
            &gateway_url,
        ))
        .await;
        let (status, _, raw) = post(server.port, &thread_stream_body(), &[]).await;
        assert_eq!(status, 200);
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains(r#""content": "Hello ""#), "{text}");
        assert!(text.contains(r#""content": "world""#), "{text}");
        assert!(text.contains("[DONE]"), "{text}");
        assert_eq!(gadget.ask_calls.lock().unwrap().len(), 1);
        let requests = recorded.lock().unwrap().clone();
        let subscribe = requests
            .iter()
            .find(|request| request.path == "/chat/subscribe")
            .expect("web subscription opened");
        assert_eq!(subscribe.body["session_id"], json!(THREAD_ID));
    }

    #[tokio::test]
    async fn stream_thread_events_failure_falls_back_to_wait_text() {
        // The web subscription refuses the session before the
        // send: the gadget events candidate serves and the
        // wait text becomes the reply.
        let (base, _) = start_fake_web_gateway(200, b"{\"ok\": true}".to_vec()).await;
        let (gateway_url, _) = start_fake_noise(web_turn_responder(404)).await;
        let mut gadget = FakeGadget::new();
        gadget.ask_replies = Mutex::new(vec![Ok(json!({"ok": true, "reply": "wait text"}))].into());
        gadget.listen_items = Mutex::new(vec![ev(event("message.user", "n1", ""))].into());
        let gadget = Arc::new(gadget);
        let server = serve_shim(shim_with_web_noise(
            config_with_web(&base),
            gadget.clone(),
            &gateway_url,
        ))
        .await;
        let (status, _, raw) = post(server.port, &thread_stream_body(), &[]).await;
        assert_eq!(status, 200);
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains(r#""content": "wait text""#), "{text}");
        assert!(text.contains("[DONE]"), "{text}");
    }

    #[tokio::test]
    async fn web_only_streaming_turn_streams_deltas() {
        // No gadget: the send falls back to the web adapter
        // and the subscription streams the deltas.
        let (base, _) = start_fake_web_gateway(200, b"{\"ok\": true}".to_vec()).await;
        let (gateway_url, recorded) = start_fake_noise(web_turn_responder(200)).await;
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![Err(io_error("no socket"))]));
        let server = serve_shim(shim_with_web_noise(
            config_with_web(&base),
            gadget,
            &gateway_url,
        ))
        .await;
        let (status, _, raw) = post(server.port, &thread_stream_body(), &[]).await;
        assert_eq!(status, 200);
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains(r#""content": "Hello ""#), "{text}");
        assert!(text.contains("[DONE]"), "{text}");
        let requests = recorded.lock().unwrap().clone();
        assert!(
            requests
                .iter()
                .any(|request| request.path == "/chat/stream"),
            "web send ran"
        );
    }

    #[tokio::test]
    async fn web_only_non_streaming_turn_collects_reply() {
        let (base, _) = start_fake_web_gateway(200, b"{\"ok\": true}".to_vec()).await;
        let (gateway_url, _) = start_fake_noise(web_turn_responder(200)).await;
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![Err(io_error("no socket"))]));
        let server = serve_shim(shim_with_web_noise(
            config_with_web(&base),
            gadget,
            &gateway_url,
        ))
        .await;
        let body = format!(
            r#"{{"messages": [{{"role": "user", "content": "hi"}}], "model": "muse", "session_id": "{THREAD_ID}"}}"#
        );
        let (status, _, raw) = post(server.port, &body, &[]).await;
        assert_eq!(status, 200);
        assert_eq!(
            json_body(&raw)["choices"][0]["message"]["content"],
            "Hello world"
        );
    }

    #[tokio::test]
    async fn rejected_turn_never_falls_back_to_web() {
        // A gadget reply with ok false may already be
        // delivered: no second send goes to the web adapter.
        let (base, _) = start_fake_web_gateway(200, b"{\"ok\": true}".to_vec()).await;
        let (gateway_url, recorded) = start_fake_noise(web_turn_responder(200)).await;
        let gadget = gadget_with_reply(json!({"ok": false, "error": "bad turn"}));
        let server = serve_shim(shim_with_web_noise(
            config_with_web(&base),
            gadget,
            &gateway_url,
        ))
        .await;
        let body = format!(
            r#"{{"messages": [{{"role": "user", "content": "hi"}}], "model": "muse", "session_id": "{THREAD_ID}"}}"#
        );
        let (status, _, _) = post(server.port, &body, &[]).await;
        assert_eq!(status, 502);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            recorded
                .lock()
                .unwrap()
                .iter()
                .all(|request| request.path != "/chat/stream"),
            "no web send after a rejected turn"
        );
    }

    #[tokio::test]
    async fn stream_mid_stream_failure_ends_with_error_frame() {
        // Chunks reached the client, then the events stream
        // fails: the stream ends with an error frame and no
        // adapter switch.
        let gadget = Arc::new(FakeGadget::new().with_stream_items(vec![
            ev(event("message.user", "n1", "")),
            ev(event("delta.text_append", "a1", "Hi")),
            Err(io_error("down")),
        ]));
        let (status, _, raw) = stream_case(gadget, r#", "wait_reply": false"#).await;
        assert_eq!(status, 200);
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains(r#""content": "Hi""#), "{text}");
        assert!(text.contains(r#""error""#), "{text}");
        assert!(text.contains("[DONE]"), "{text}");
    }

    // -- declared models (cycle 008) --------------------------------------

    const VOLATILE_ID: &str = "cccccccc-cccc-cccc-cccc-cccccccccccc";

    fn decl(name: &str, kind: ModelKind) -> ModelDecl {
        ModelDecl {
            name: name.to_string(),
            kind,
            prompt: None,
        }
    }

    fn dm_decl(name: &str, channel: DmChannel) -> DmDecl {
        DmDecl {
            name: name.to_string(),
            channel,
            prompt: None,
        }
    }

    /// A tunnel responder for the session lifecycle routes:
    /// start answers the volatile id, list answers the
    /// scripted sessions, archive and delete answer the
    /// close status, everything else answers ok.
    fn lifecycle_responder(sessions: Value, close_status: u16) -> NoiseResponder {
        Arc::new(move |_, path, _| {
            let (status, body) = match path {
                "/session/start" => (200, json!({"session_id": VOLATILE_ID})),
                "/api/session/list" => (200, sessions.clone()),
                "/session/archive" | "/session/delete" => {
                    (close_status, json!({"archived": true, "deleted": true}))
                }
                _ => (200, json!({"ok": true})),
            };
            vec![FakeFrame::Response(
                status,
                serde_json::to_vec(&body).unwrap(),
                true,
            )]
        })
    }

    /// Wait up to `timeout` for one recorded Noise path.
    async fn wait_for_path(
        recorded: &Arc<Mutex<Vec<RecordedNoiseRequest>>>,
        path: &str,
        timeout: Duration,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if noise_paths(recorded).iter().any(|seen| seen == path) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn noise_paths(recorded: &Arc<Mutex<Vec<RecordedNoiseRequest>>>) -> Vec<String> {
        recorded
            .lock()
            .unwrap()
            .iter()
            .map(|request| request.path.clone())
            .collect()
    }

    #[tokio::test]
    async fn volatile_model_creates_runs_and_archives() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(lifecycle_responder(json!({"sessions": []}), 200)).await;
        let config = Config {
            models: vec![decl("scratch", ModelKind::Volatile(CloseStrategy::Archive))],
            ..config_with_web(&base)
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "fresh answer"}));
        let server = serve_shim(shim_with_web_noise(config, gadget.clone(), &gateway_url)).await;
        let (status, _, raw) = post(
            server.port,
            r#"{"model": "scratch", "messages": [
                {"role": "user", "content": "first"},
                {"role": "assistant", "content": "earlier"},
                {"role": "user", "content": "second"}]}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(
            json_body(&raw)["choices"][0]["message"]["content"],
            "fresh answer"
        );
        // Start, rename, archive: the close runs in the
        // background after the response.
        assert!(wait_for_noise(&recorded, 3, Duration::from_secs(5)).await);
        assert_eq!(
            noise_paths(&recorded),
            ["/session/start", "/session/rename", "/session/archive"]
        );
        let rename = recorded.lock().unwrap()[1].clone();
        assert_eq!(rename.body["session_id"], VOLATILE_ID);
        assert!(
            rename.body["title"]
                .as_str()
                .unwrap()
                .starts_with("limen-volatile-scratch-")
        );
        // The turn ran in the created session with the full
        // history, not the incremental tail.
        let asks = gadget.ask_calls.lock().unwrap();
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].1.as_deref(), Some(VOLATILE_ID));
        assert!(asks[0].0.contains("first"), "{}", asks[0].0);
        assert!(asks[0].0.contains("earlier"), "{}", asks[0].0);
        assert!(asks[0].0.contains("second"), "{}", asks[0].0);
    }

    #[tokio::test]
    async fn volatile_delete_model_deletes() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(lifecycle_responder(json!({"sessions": []}), 200)).await;
        let config = Config {
            models: vec![decl("scratch", ModelKind::Volatile(CloseStrategy::Delete))],
            ..config_with_web(&base)
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "gone"}));
        let server = serve_shim(shim_with_web_noise(config, gadget, &gateway_url)).await;
        let (status, _, _) = post(
            server.port,
            r#"{"model": "scratch", "messages": [{"role": "user", "content": "hi"}]}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        assert!(wait_for_noise(&recorded, 3, Duration::from_secs(5)).await);
        assert_eq!(
            noise_paths(&recorded),
            ["/session/start", "/session/rename", "/session/delete"]
        );
    }

    #[tokio::test]
    async fn volatile_close_failure_keeps_the_reply() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(lifecycle_responder(json!({"sessions": []}), 500)).await;
        let config = Config {
            models: vec![decl("scratch", ModelKind::Volatile(CloseStrategy::Archive))],
            ..config_with_web(&base)
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "still here"}));
        let server = serve_shim(shim_with_web_noise(config, gadget, &gateway_url)).await;
        let (status, _, raw) = post(
            server.port,
            r#"{"model": "scratch", "messages": [{"role": "user", "content": "hi"}]}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(
            json_body(&raw)["choices"][0]["message"]["content"],
            "still here"
        );
        assert!(wait_for_noise(&recorded, 3, Duration::from_secs(5)).await);
        assert!(noise_paths(&recorded).contains(&"/session/archive".to_string()));
    }

    #[tokio::test]
    async fn volatile_turn_failure_still_closes() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(lifecycle_responder(json!({"sessions": []}), 200)).await;
        let config = Config {
            models: vec![decl("scratch", ModelKind::Volatile(CloseStrategy::Archive))],
            ..config_with_web(&base)
        };
        let gadget = gadget_with_reply(json!({"ok": false, "error": "refused"}));
        let server = serve_shim(shim_with_web_noise(config, gadget, &gateway_url)).await;
        let (status, _, _) = post(
            server.port,
            r#"{"model": "scratch", "messages": [{"role": "user", "content": "hi"}]}"#,
            &[],
        )
        .await;
        assert_eq!(status, 502);
        assert!(wait_for_noise(&recorded, 3, Duration::from_secs(5)).await);
        assert_eq!(
            noise_paths(&recorded),
            ["/session/start", "/session/rename", "/session/archive"]
        );
    }

    #[tokio::test]
    async fn volatile_without_web_credential_fails_explicitly() {
        let config = Config {
            models: vec![decl("scratch", ModelKind::Volatile(CloseStrategy::Archive))],
            ..config_open()
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "never"}));
        let server = serve_with(config, gadget.clone(), Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = post(
            server.port,
            r#"{"model": "scratch", "messages": [{"role": "user", "content": "hi"}]}"#,
            &[],
        )
        .await;
        assert_eq!(status, 502);
        assert!(
            json_body(&raw)["error"]["message"]
                .as_str()
                .unwrap()
                .contains("web credential not configured")
        );
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn title_model_creates_then_reuses() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let sessions = json!({"sessions": [
            {"session_id": "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
             "title": "work", "archived": false, "updated_at_ms": 100},
            {"session_id": "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb",
             "title": "work", "archived": false, "updated_at_ms": 300},
        ]});
        let (gateway_url, recorded) = start_fake_noise(lifecycle_responder(sessions, 200)).await;
        let config = Config {
            auto_mark_read: false,
            models: vec![decl("work", ModelKind::Title("work".to_string()))],
            ..config_with_web(&base)
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "on it"}));
        let server = serve_shim(shim_with_web_noise(config, gadget.clone(), &gateway_url)).await;
        let (status, _, _) = post(
            server.port,
            r#"{"model": "work", "messages": [{"role": "user", "content": "hi"}]}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        // Duplicates resolve to the newest; no session starts.
        assert_eq!(noise_paths(&recorded), ["/api/session/list"]);
        let asks = gadget.ask_calls.lock().unwrap();
        assert_eq!(
            asks[0].1.as_deref(),
            Some("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb")
        );
    }

    #[tokio::test]
    async fn title_model_creates_when_absent() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(lifecycle_responder(json!({"sessions": []}), 200)).await;
        let config = Config {
            auto_mark_read: false,
            models: vec![decl("work", ModelKind::Title("work".to_string()))],
            ..config_with_web(&base)
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "on it"}));
        let server = serve_shim(shim_with_web_noise(config, gadget.clone(), &gateway_url)).await;
        let (status, _, _) = post(
            server.port,
            r#"{"model": "work", "messages": [{"role": "user", "content": "hi"}]}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        // The rename lands in the background; the reply
        // already returned on the created session.
        assert!(wait_for_noise(&recorded, 3, Duration::from_secs(5)).await);
        assert_eq!(
            noise_paths(&recorded),
            ["/api/session/list", "/session/start", "/session/rename"]
        );
        let rename = recorded.lock().unwrap()[2].clone();
        assert_eq!(rename.body["title"], "work");
        let asks = gadget.ask_calls.lock().unwrap();
        assert_eq!(asks[0].1.as_deref(), Some(VOLATILE_ID));
    }

    #[tokio::test]
    async fn declared_models_list_and_scope() {
        let config = Config {
            api_keys: vec![
                api_key("full"),
                scoped_key("scoped", &["scratch"]),
                scoped_key("pair", &["alice", "work"]),
            ],
            models: vec![
                decl("alice", ModelKind::Session(THREAD_ID.to_string())),
                decl("scratch", ModelKind::Volatile(CloseStrategy::Archive)),
                decl("work", ModelKind::Title("work".to_string())),
            ],
            ..config_open()
        };
        let gadget = Arc::new(FakeGadget::new());
        let server = serve_with(config, gadget, Arc::new(FakeReplyWait::new())).await;
        let list = |raw: &[u8]| -> Vec<String> {
            json_body(raw)["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["id"].as_str().unwrap().to_string())
                .collect()
        };
        let (status, _, raw) = http_request(
            server.port,
            "GET",
            "/v1/models",
            None,
            &[("Authorization", "Bearer full")],
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(list(&raw), ["muse", "alice", "scratch", "work"]);
        let (_, _, raw) = http_request(
            server.port,
            "GET",
            "/v1/models",
            None,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(list(&raw), ["scratch"]);
        let (_, _, raw) = http_request(
            server.port,
            "GET",
            "/v1/models",
            None,
            &[("Authorization", "Bearer pair")],
        )
        .await;
        assert_eq!(list(&raw), ["alice", "work"]);
    }

    #[tokio::test]
    async fn model_scoped_key_reaches_only_its_model() {
        let config = Config {
            api_keys: vec![scoped_key("scoped", &["alice"])],
            models: vec![
                decl("alice", ModelKind::Session(THREAD_ID.to_string())),
                decl(
                    "bob",
                    ModelKind::Session("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string()),
                ),
            ],
            ..config_open()
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "hi alice"}));
        let server = serve_with(config, gadget, Arc::new(FakeReplyWait::new())).await;
        let (status, _, _) = post(
            server.port,
            r#"{"model": "alice", "messages": [{"role": "user", "content": "hi"}]}"#,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 200);
        let (status, _, raw) = post(
            server.port,
            r#"{"model": "bob", "messages": [{"role": "user", "content": "hi"}]}"#,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 403);
        assert_denied(&raw);
        // The default model stays out of a model scope.
        let (status, _, _) = post(
            server.port,
            r#"{"model": "muse", "messages": [{"role": "user", "content": "hi"}]}"#,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 403);
    }

    #[tokio::test]
    async fn declared_model_wins_over_default_name() {
        let config = Config {
            models: vec![decl("muse", ModelKind::Session(THREAD_ID.to_string()))],
            ..config_open()
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "hi"}));
        let server = serve_with(config, gadget.clone(), Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = http_request(server.port, "GET", "/v1/models", None, &[]).await;
        assert_eq!(status, 200);
        assert_eq!(json_body(&raw)["data"].as_array().unwrap().len(), 1);
        let (status, _, _) = post(
            server.port,
            r#"{"model": "MUSE", "messages": [{"role": "user", "content": "hi"}]}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        let asks = gadget.ask_calls.lock().unwrap();
        assert_eq!(asks[0].1.as_deref(), Some(THREAD_ID));
    }

    #[tokio::test]
    async fn volatile_stream_closes_after_stream() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(lifecycle_responder(json!({"sessions": []}), 200)).await;
        let config = Config {
            models: vec![decl("scratch", ModelKind::Volatile(CloseStrategy::Archive))],
            ..config_with_web(&base)
        };
        let mut gadget = FakeGadget::new();
        gadget.ask_replies = Mutex::new(vec![Ok(json!({"ok": true, "reply": "streamed"}))].into());
        let gadget = Arc::new(gadget);
        let server = serve_shim(shim_with_web_noise(config, gadget, &gateway_url)).await;
        let (status, _, raw) = post(
            server.port,
            r#"{"model": "scratch", "stream": true,
                "messages": [{"role": "user", "content": "hi"}]}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains("streamed"), "{text}");
        assert!(text.contains("[DONE]"), "{text}");
        // The close may land just after the last frame; wait
        // for the archive call to record.
        let deadline = Instant::now() + Duration::from_secs(15);
        while !noise_paths(&recorded)
            .iter()
            .any(|path| path == "/session/archive")
            && Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let paths = noise_paths(&recorded);
        assert_eq!(paths.first().map(String::as_str), Some("/session/start"));
        assert!(paths.contains(&"/session/archive".to_string()), "{paths:?}");
    }

    #[tokio::test]
    async fn orphan_sweep_removes_only_old_volatile() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let sessions = json!({"sessions": [
            {"session_id": "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
             "title": "limen-volatile-scratch-aaaa1111", "archived": false,
             "updated_at_ms": now_ms - 7_200_000},
            {"session_id": "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb",
             "title": "limen-volatile-scratch-bbbb2222", "archived": false,
             "updated_at_ms": now_ms - 60_000},
            {"session_id": THREAD_ID, "title": "work", "archived": false,
             "updated_at_ms": now_ms - 7_200_000},
        ]});
        let (gateway_url, recorded) = start_fake_noise(lifecycle_responder(sessions, 200)).await;
        let config = Config {
            models: vec![decl("scratch", ModelKind::Volatile(CloseStrategy::Archive))],
            ..config_with_web(&base)
        };
        let shim = shim_with_web_noise(config, Arc::new(FakeGadget::new()), &gateway_url);
        shim.client.sweep_orphans().await;
        let recorded = recorded.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].path, "/api/session/list");
        assert_eq!(recorded[1].path, "/session/archive");
        assert_eq!(
            recorded[1].body["session_id"],
            "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"
        );
    }

    /// A tunnel responder whose close routes answer the
    /// scripted statuses in order, then 200.
    fn flaky_close_responder(close_statuses: Vec<u16>) -> NoiseResponder {
        let statuses = Arc::new(Mutex::new(close_statuses));
        Arc::new(move |_, path, _| {
            let (status, body) = match path {
                "/session/start" => (200, json!({"session_id": VOLATILE_ID})),
                "/api/session/list" => (
                    200,
                    json!({"sessions": [{"session_id": VOLATILE_ID, "title": "",
                     "archived": false, "updated_at_ms": 0}]}),
                ),
                "/session/archive" | "/session/delete" => {
                    let status = {
                        let mut queue = statuses.lock().unwrap();
                        if queue.is_empty() {
                            200
                        } else {
                            queue.remove(0)
                        }
                    };
                    (status, json!({"archived": true, "deleted": true}))
                }
                _ => (200, json!({"ok": true})),
            };
            vec![FakeFrame::Response(
                status,
                serde_json::to_vec(&body).unwrap(),
                true,
            )]
        })
    }

    #[tokio::test]
    async fn volatile_close_retries_transient_failure() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (gateway_url, recorded) = start_fake_noise(flaky_close_responder(vec![502, 429])).await;
        let config = Config {
            models: vec![decl("scratch", ModelKind::Volatile(CloseStrategy::Delete))],
            ..config_with_web(&base)
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "gone"}));
        let mut shim = shim_with_web_noise(config, gadget, &gateway_url);
        shim.client.background_retry_backoff = backon::ExponentialBuilder::new()
            .with_min_delay(Duration::from_millis(10))
            .with_max_delay(Duration::from_millis(10))
            .with_max_times(2);
        shim.client.background_rate_limit_backoff = backon::ExponentialBuilder::new()
            .with_min_delay(Duration::from_millis(10))
            .with_max_delay(Duration::from_millis(10))
            .with_max_times(2);
        let server = serve_shim(shim).await;
        let (status, _, _) = post(
            server.port,
            r#"{"model": "scratch", "messages": [{"role": "user", "content": "hi"}]}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        // Start and the background rename, then three
        // delete attempts: the close retries transient
        // failures in the background until it lands.
        assert!(wait_for_noise(&recorded, 5, Duration::from_secs(5)).await);
        let paths = noise_paths(&recorded);
        assert_eq!(paths[0], "/session/start");
        assert_eq!(
            paths
                .iter()
                .filter(|path| *path == "/session/rename")
                .count(),
            1,
            "{paths:?}"
        );
        assert_eq!(
            paths
                .iter()
                .filter(|path| *path == "/session/delete")
                .count(),
            3,
            "{paths:?}"
        );
    }

    #[tokio::test]
    async fn volatile_close_retry_exhaustion_keeps_the_reply() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(flaky_close_responder(vec![502, 502, 502, 502])).await;
        let config = Config {
            models: vec![decl("scratch", ModelKind::Volatile(CloseStrategy::Archive))],
            ..config_with_web(&base)
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "still here"}));
        let mut shim = shim_with_web_noise(config, gadget, &gateway_url);
        shim.client.background_retry_backoff = backon::ExponentialBuilder::new()
            .with_min_delay(Duration::from_millis(10))
            .with_max_delay(Duration::from_millis(10))
            .with_max_times(2);
        shim.client.background_rate_limit_backoff = backon::ExponentialBuilder::new()
            .with_min_delay(Duration::from_millis(10))
            .with_max_delay(Duration::from_millis(10))
            .with_max_times(2);
        let mut client = shim.client.clone();
        client.orphan_age_bound = Duration::ZERO;
        let server = serve_shim(shim).await;
        let (status, _, raw) = post(
            server.port,
            r#"{"model": "scratch", "messages": [{"role": "user", "content": "hi"}]}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(
            json_body(&raw)["choices"][0]["message"]["content"],
            "still here"
        );
        // First attempt plus the two bounded retries, then
        // the session stays for the sweep: no fourth
        // attempt from the close itself.
        assert!(wait_for_noise(&recorded, 5, Duration::from_secs(5)).await);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let archive_count = |recorded: &Arc<Mutex<Vec<RecordedNoiseRequest>>>| {
            noise_paths(recorded)
                .iter()
                .filter(|path| *path == "/session/archive")
                .count()
        };
        assert_eq!(archive_count(&recorded), 3);
        // The registry entry survives the failed close, so
        // the sweep still selects the session and closes
        // it. Only that confirmed close drops the entry:
        // a second sweep archives nothing more.
        client.sweep_orphans().await;
        assert_eq!(archive_count(&recorded), 5);
        client.sweep_orphans().await;
        assert_eq!(archive_count(&recorded), 5);
    }

    #[tokio::test]
    async fn orphan_sweep_uses_model_strategy_from_title() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let old = now_ms - 7_200_000;
        let sessions = json!({"sessions": [
            {"session_id": "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
             "title": "limen-volatile-guest-aaaa1111", "archived": false,
             "updated_at_ms": old},
            {"session_id": "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb",
             "title": "limen-volatile-scratch-bbbb2222", "archived": false,
             "updated_at_ms": old},
            {"session_id": "cccccccc-cccc-cccc-cccc-cccccccccccc",
             "title": "limen-volatile-unknown-cccc3333", "archived": false,
             "updated_at_ms": old},
        ]});
        let (gateway_url, recorded) = start_fake_noise(lifecycle_responder(sessions, 200)).await;
        let config = Config {
            models: vec![
                decl("guest", ModelKind::Volatile(CloseStrategy::Delete)),
                decl("scratch", ModelKind::Volatile(CloseStrategy::Archive)),
            ],
            ..config_with_web(&base)
        };
        let shim = shim_with_web_noise(config, Arc::new(FakeGadget::new()), &gateway_url);
        shim.client.sweep_orphans().await;
        let recorded = recorded.lock().unwrap();
        let closes: Vec<(&str, &str)> = recorded[1..]
            .iter()
            .map(|request| {
                (
                    request.path.as_str(),
                    request.body["session_id"].as_str().unwrap(),
                )
            })
            .collect();
        // Delete-purge model deletes, archive model and the
        // unknown model take the global archive default.
        assert_eq!(
            closes,
            [
                ("/session/delete", "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"),
                ("/session/archive", "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb"),
                ("/session/archive", "cccccccc-cccc-cccc-cccc-cccccccccccc"),
            ]
        );
    }

    /// A tunnel responder whose rename route answers the
    /// scripted statuses in order, then 200.
    fn flaky_rename_responder(rename_statuses: Vec<u16>) -> NoiseResponder {
        let statuses = Arc::new(Mutex::new(rename_statuses));
        Arc::new(move |_, path, _| {
            let (status, body) = match path {
                "/session/start" => (200, json!({"session_id": VOLATILE_ID})),
                "/session/rename" => {
                    let status = {
                        let mut queue = statuses.lock().unwrap();
                        if queue.is_empty() {
                            200
                        } else {
                            queue.remove(0)
                        }
                    };
                    (status, json!({"ok": true}))
                }
                _ => (200, json!({"ok": true, "archived": true, "deleted": true})),
            };
            vec![FakeFrame::Response(
                status,
                serde_json::to_vec(&body).unwrap(),
                true,
            )]
        })
    }

    #[tokio::test]
    async fn volatile_rename_retries_transient_failure() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(flaky_rename_responder(vec![429, 502])).await;
        let config = Config {
            models: vec![decl("scratch", ModelKind::Volatile(CloseStrategy::Delete))],
            ..config_with_web(&base)
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "renamed"}));
        let mut shim = shim_with_web_noise(config, gadget, &gateway_url);
        shim.client.background_retry_backoff = backon::ExponentialBuilder::new()
            .with_min_delay(Duration::from_millis(10))
            .with_max_delay(Duration::from_millis(10))
            .with_max_times(2);
        shim.client.background_rate_limit_backoff = backon::ExponentialBuilder::new()
            .with_min_delay(Duration::from_millis(10))
            .with_max_delay(Duration::from_millis(10))
            .with_max_times(2);
        let server = serve_shim(shim).await;
        let (status, _, _) = post(
            server.port,
            r#"{"model": "scratch", "messages": [{"role": "user", "content": "hi"}]}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        // Start, three background rename attempts, and the
        // delete close. The reply never waited on the
        // rename retries.
        assert!(wait_for_noise(&recorded, 5, Duration::from_secs(5)).await);
        let paths = noise_paths(&recorded);
        assert_eq!(paths[0], "/session/start");
        assert_eq!(
            paths
                .iter()
                .filter(|path| *path == "/session/rename")
                .count(),
            3,
            "{paths:?}"
        );
        assert_eq!(
            paths
                .iter()
                .filter(|path| *path == "/session/delete")
                .count(),
            1,
            "{paths:?}"
        );
    }

    #[tokio::test]
    async fn orphan_sweep_removes_registry_untitled_only() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let old = now_ms - 7_200_000;
        // The created session lists untitled, as a failed
        // rename leaves it; an untitled session the registry
        // never recorded sits beside it, equally old.
        let sessions = json!({"sessions": [
            {"session_id": VOLATILE_ID, "title": "", "archived": false,
             "updated_at_ms": old},
            {"session_id": "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb",
             "title": "", "archived": false, "updated_at_ms": old},
        ]});
        let (gateway_url, recorded) = start_fake_noise(lifecycle_responder(sessions, 200)).await;
        let config = Config {
            models: vec![decl("guest", ModelKind::Volatile(CloseStrategy::Delete))],
            ..config_with_web(&base)
        };
        let mut shim = shim_with_web_noise(config, Arc::new(FakeGadget::new()), &gateway_url);
        shim.client.orphan_age_bound = Duration::ZERO;
        let session_id = shim
            .client
            .create_volatile("guest", CloseStrategy::Delete)
            .await
            .unwrap();
        assert_eq!(session_id, VOLATILE_ID);
        // The rename runs in the background; let it land
        // before the sweep reads the list.
        assert!(wait_for_noise(&recorded, 2, Duration::from_secs(5)).await);
        shim.client.sweep_orphans().await;
        let recorded = recorded.lock().unwrap();
        let paths: Vec<&str> = recorded.iter().map(|r| r.path.as_str()).collect();
        // Start, rename, list, then only the registry session
        // closes, with its recorded delete strategy. The
        // unknown untitled session stays untouched.
        assert_eq!(
            paths,
            [
                "/session/start",
                "/session/rename",
                "/api/session/list",
                "/session/delete",
            ]
        );
        assert_eq!(recorded[3].body["session_id"], VOLATILE_ID);
    }

    // -- Responses API (cycle 013) ---------------------------------------

    async fn post_path(
        port: u16,
        path: &str,
        body: &str,
        headers: &[(&str, &str)],
    ) -> (u16, Option<String>, Vec<u8>) {
        http_request(port, "POST", path, Some(body), headers).await
    }

    #[tokio::test]
    async fn responses_chain_reuses_one_volatile_session() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(lifecycle_responder(json!({"sessions": []}), 200)).await;
        let config = Config {
            models: vec![decl("scratch", ModelKind::Volatile(CloseStrategy::Delete))],
            ..config_with_web(&base)
        };
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![
            Ok(json!({"ok": true, "reply": "first answer"})),
            Ok(json!({"ok": true, "reply": "second answer"})),
        ]));
        let server = serve_shim(shim_with_web_noise(config, gadget.clone(), &gateway_url)).await;
        let (status, _, raw) = post_path(
            server.port,
            "/v1/responses",
            r#"{"model": "scratch", "input": "first question"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        let first = json_body(&raw);
        assert_eq!(first["object"], "response");
        assert_eq!(first["output"][0]["content"][0]["text"], "first answer");
        assert_eq!(first["usage"]["total_tokens"], 0);
        let response_id = first["id"].as_str().unwrap().to_string();
        let conversation_id = first["conversation"]["id"].as_str().unwrap().to_string();
        assert!(response_id.starts_with("resp_"));
        assert!(conversation_id.starts_with("conv_"));

        let body =
            format!(r#"{{"previous_response_id": "{response_id}", "input": "second question"}}"#);
        let (status, _, raw) = post_path(server.port, "/v1/responses", &body, &[]).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(
            json_body(&raw)["output"][0]["content"][0]["text"],
            "second answer"
        );
        // One session start for two turns, both sends to
        // the same live session, second prompt carries
        // only the new input.
        assert!(wait_for_noise(&recorded, 2, Duration::from_secs(5)).await);
        let paths = noise_paths(&recorded);
        assert_eq!(
            paths
                .iter()
                .filter(|path| *path == "/session/start")
                .count(),
            1,
            "{paths:?}"
        );
        let rename = recorded
            .lock()
            .unwrap()
            .iter()
            .find(|request| request.path == "/session/rename")
            .unwrap()
            .clone();
        assert!(
            rename.body["title"]
                .as_str()
                .unwrap()
                .starts_with("limen-responses-scratch-")
        );
        {
            let asks = gadget.ask_calls.lock().unwrap();
            assert_eq!(asks.len(), 2);
            assert_eq!(asks[0].1.as_deref(), Some(VOLATILE_ID));
            assert_eq!(asks[1].1.as_deref(), Some(VOLATILE_ID));
            assert!(asks[1].0.contains("second question"));
            assert!(!asks[1].0.contains("first question"), "{}", asks[1].0);
        }

        let path = format!("/v1/conversations/{conversation_id}");
        let (status, _, raw) = http_request(server.port, "DELETE", &path, None, &[]).await;
        assert_eq!(status, 200);
        assert_eq!(json_body(&raw)["deleted"], true);
        assert!(wait_for_path(&recorded, "/session/delete", Duration::from_secs(5)).await);
        let body = format!(r#"{{"conversation": "{conversation_id}", "input": "again"}}"#);
        let (status, _, raw) = post_path(server.port, "/v1/responses", &body, &[]).await;
        assert_eq!(status, 404);
        assert_eq!(json_body(&raw)["error"]["code"], "conversation_not_found");
    }

    #[tokio::test]
    async fn conversation_initial_items_and_model_prompt_first_turn_only() {
        let mut alice = decl("alice", ModelKind::Session(THREAD_ID.to_string()));
        alice.prompt = Some("declared prompt".to_string());
        let config = Config {
            auto_mark_read: false,
            models: vec![alice],
            ..config_open()
        };
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![
            Ok(json!({"ok": true, "reply": "one"})),
            Ok(json!({"ok": true, "reply": "two"})),
        ]));
        let server = serve_with(config, gadget.clone(), Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = post_path(
            server.port,
            "/v1/conversations",
            r#"{"model": "alice", "metadata": {"job": "batch-1"}, "items": [
                {"type": "message", "role": "developer", "content": "initial context"}
            ]}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        let conversation = json_body(&raw);
        assert_eq!(conversation["object"], "conversation");
        assert_eq!(conversation["metadata"]["job"], "batch-1");
        let id = conversation["id"].as_str().unwrap().to_string();
        assert!(gadget.ask_calls.lock().unwrap().is_empty());

        let body = format!(r#"{{"conversation": {{"id": "{id}"}}, "input": "go"}}"#);
        let (status, _, _) = post_path(server.port, "/v1/responses", &body, &[]).await;
        assert_eq!(status, 200);
        let body = format!(r#"{{"conversation": "{id}", "input": "again"}}"#);
        let (status, _, _) = post_path(server.port, "/v1/responses", &body, &[]).await;
        assert_eq!(status, 200);
        let asks = gadget.ask_calls.lock().unwrap();
        assert!(asks[0].0.contains("declared prompt"), "{}", asks[0].0);
        assert!(asks[0].0.contains("initial context"), "{}", asks[0].0);
        assert!(!asks[1].0.contains("declared prompt"), "{}", asks[1].0);
        assert!(!asks[1].0.contains("initial context"), "{}", asks[1].0);
        assert_eq!(asks[0].1.as_deref(), Some(THREAD_ID));
        assert_eq!(asks[1].1.as_deref(), Some(THREAD_ID));
    }

    #[tokio::test]
    async fn responses_owner_scope_mismatch_and_exclusion_errors() {
        let config = Config {
            auto_mark_read: false,
            api_keys: vec![api_key("key-one"), api_key("key-two")],
            models: vec![
                decl("alice", ModelKind::Session(THREAD_ID.to_string())),
                decl(
                    "bob",
                    ModelKind::Session("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string()),
                ),
            ],
            ..config_open()
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "hi"}));
        let server = serve_with(config, gadget, Arc::new(FakeReplyWait::new())).await;
        let one = [("Authorization", "Bearer key-one")];
        let two = [("Authorization", "Bearer key-two")];
        let (status, _, raw) = post_path(
            server.port,
            "/v1/conversations",
            r#"{"model": "alice"}"#,
            &one,
        )
        .await;
        assert_eq!(status, 200);
        let id = json_body(&raw)["id"].as_str().unwrap().to_string();
        let path = format!("/v1/conversations/{id}");
        let (status, _, raw) = http_request(server.port, "GET", &path, None, &two).await;
        assert_eq!(status, 404);
        assert_eq!(json_body(&raw)["error"]["code"], "conversation_not_found");

        let body = format!(r#"{{"conversation": "{id}", "model": "bob", "input": "hi"}}"#);
        let (status, _, raw) = post_path(server.port, "/v1/responses", &body, &one).await;
        assert_eq!(status, 400);
        assert_eq!(json_body(&raw)["error"]["code"], "model_mismatch");

        let body = format!(
            r#"{{"conversation": "{id}", "previous_response_id": "resp_x", "input": "hi"}}"#
        );
        let (status, _, raw) = post_path(server.port, "/v1/responses", &body, &one).await;
        assert_eq!(status, 400);
        assert_eq!(
            json_body(&raw)["error"]["code"],
            "mutually_exclusive_parameters"
        );

        let body = format!(r#"{{"conversation": "{id}", "store": false, "input": "hi"}}"#);
        let (status, _, raw) = post_path(server.port, "/v1/responses", &body, &one).await;
        assert_eq!(status, 400);
        assert_eq!(
            json_body(&raw)["error"]["code"],
            "mutually_exclusive_parameters"
        );

        let (status, _, raw) = post_path(
            server.port,
            "/v1/responses",
            r#"{"model": "alice", "input": "hi", "tools": [{"type": "web_search"}]}"#,
            &one,
        )
        .await;
        assert_eq!(status, 400);
        assert_eq!(json_body(&raw)["error"]["code"], "unsupported_tool");
    }

    #[tokio::test]
    async fn conversation_cap_and_bound_delete_unmaps_only() {
        let config = Config {
            auto_mark_read: false,
            responses_max_conversations: 1,
            models: vec![decl("alice", ModelKind::Session(THREAD_ID.to_string()))],
            ..config_open()
        };
        let gadget = Arc::new(FakeGadget::new());
        let server = serve_with(config, gadget, Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = post_path(
            server.port,
            "/v1/conversations",
            r#"{"model": "alice"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        let id = json_body(&raw)["id"].as_str().unwrap().to_string();
        let (status, _, raw) = post_path(
            server.port,
            "/v1/conversations",
            r#"{"model": "alice"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 429);
        assert_eq!(json_body(&raw)["error"]["code"], "conversation_limit");
        let path = format!("/v1/conversations/{id}");
        let (status, _, _) = http_request(server.port, "DELETE", &path, None, &[]).await;
        assert_eq!(status, 200);
        let (status, _, _) = http_request(server.port, "GET", &path, None, &[]).await;
        assert_eq!(status, 404);
        // The slot frees after delete.
        let (status, _, _) = post_path(
            server.port,
            "/v1/conversations",
            r#"{"model": "alice"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
    }

    #[tokio::test]
    async fn responses_store_false_closes_and_does_not_chain() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(lifecycle_responder(json!({"sessions": []}), 200)).await;
        let config = Config {
            models: vec![decl("scratch", ModelKind::Volatile(CloseStrategy::Delete))],
            ..config_with_web(&base)
        };
        let gadget = gadget_with_reply(json!({"ok": true, "reply": "once"}));
        let server = serve_shim(shim_with_web_noise(config, gadget, &gateway_url)).await;
        let (status, _, raw) = post_path(
            server.port,
            "/v1/responses",
            r#"{"model": "scratch", "store": false, "input": "hi"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        let body = json_body(&raw);
        assert_eq!(body["store"], false);
        assert!(body["conversation"].is_null());
        let response_id = body["id"].as_str().unwrap().to_string();
        assert!(wait_for_path(&recorded, "/session/delete", Duration::from_secs(5)).await);
        let chained = format!(r#"{{"previous_response_id": "{response_id}", "input": "again"}}"#);
        let (status, _, raw) = post_path(server.port, "/v1/responses", &chained, &[]).await;
        assert_eq!(status, 404);
        assert_eq!(
            json_body(&raw)["error"]["code"],
            "previous_response_not_found"
        );
    }

    #[tokio::test]
    async fn responses_stream_typed_events() {
        let config = Config {
            auto_mark_read: false,
            models: vec![decl("alice", ModelKind::Session(THREAD_ID.to_string()))],
            ..config_open()
        };
        let mut gadget = FakeGadget::new()
            .with_ask_replies(vec![Ok(json!({"ok": true, "reply": "Hello world"}))]);
        gadget.listen_items = Mutex::new(
            vec![
                ev(event("message.user", "n1", "")),
                ev(event("delta.text_append", "a1", "Hello ")),
                ev(event("delta.text_append", "a1", "world")),
                ev(event("delta.message_done", "a1", "Hello world")),
            ]
            .into(),
        );
        let server = serve_with(config, Arc::new(gadget), Arc::new(FakeReplyWait::new())).await;
        let (status, content_type, raw) = post_path(
            server.port,
            "/v1/responses",
            r#"{"model": "alice", "stream": true, "input": "hi"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(content_type.as_deref(), Some("text/event-stream"));
        let text = String::from_utf8_lossy(&raw);
        let types: Vec<&str> = text
            .lines()
            .filter_map(|line| line.strip_prefix("event: "))
            .collect();
        assert_eq!(
            types,
            [
                "response.created",
                "response.in_progress",
                "response.output_item.added",
                "response.content_part.added",
                "response.output_text.delta",
                "response.output_text.delta",
                "response.output_text.done",
                "response.content_part.done",
                "response.output_item.done",
                "response.completed",
            ],
            "{text}"
        );
        assert!(text.contains("\"sequence_number\": 9"), "{text}");
        assert!(text.contains("Hello world"), "{text}");
        assert!(!text.contains("[DONE]"), "{text}");
    }

    #[tokio::test]
    async fn responses_function_tool_round_trip() {
        let config = Config {
            auto_mark_read: false,
            models: vec![decl("alice", ModelKind::Session(THREAD_ID.to_string()))],
            ..config_open()
        };
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![
            Ok(json!({"ok": true, "reply": "{\"tool_calls\": [{\"name\": \"lookup\", \"arguments\": {\"q\": \"x\"}}]}"})),
            Ok(json!({"ok": true, "reply": "found it"})),
        ]));
        let server = serve_with(config, gadget.clone(), Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = post_path(
            server.port,
            "/v1/responses",
            r#"{"model": "alice", "input": "look up x", "tools": [
                {"type": "function", "name": "lookup", "description": "Look up",
                 "parameters": {"type": "object", "properties": {"q": {"type": "string"}}}}
            ]}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        let first = json_body(&raw);
        assert_eq!(first["output"][0]["type"], "function_call");
        assert_eq!(first["output"][0]["name"], "lookup");
        let call_id = first["output"][0]["call_id"].as_str().unwrap().to_string();
        let response_id = first["id"].as_str().unwrap().to_string();
        let body = format!(
            r#"{{"previous_response_id": "{response_id}", "input": [
                {{"type": "function_call_output", "call_id": "{call_id}", "output": "result-x"}}
            ]}}"#
        );
        let (status, _, raw) = post_path(server.port, "/v1/responses", &body, &[]).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(
            json_body(&raw)["output"][0]["content"][0]["text"],
            "found it"
        );
        let asks = gadget.ask_calls.lock().unwrap();
        assert!(asks[1].0.contains("result-x"), "{}", asks[1].0);
        assert_eq!(asks[0].1, asks[1].1);
    }

    #[tokio::test]
    async fn responses_concurrent_turns_serialize() {
        let config = Config {
            auto_mark_read: false,
            models: vec![decl("alice", ModelKind::Session(THREAD_ID.to_string()))],
            ..config_open()
        };
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![
            Ok(json!({"ok": true, "reply": "one"})),
            Ok(json!({"ok": true, "reply": "two"})),
        ]));
        *gadget.ask_sleep.lock().unwrap() = Duration::from_millis(300);
        let server = serve_with(config, gadget, Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = post_path(
            server.port,
            "/v1/conversations",
            r#"{"model": "alice"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        let id = json_body(&raw)["id"].as_str().unwrap().to_string();
        let body = format!(r#"{{"conversation": "{id}", "input": "hi"}}"#);
        let started = Instant::now();
        let (first, second) = tokio::join!(
            post_path(server.port, "/v1/responses", &body, &[]),
            post_path(server.port, "/v1/responses", &body, &[]),
        );
        assert_eq!(first.0, 200);
        assert_eq!(second.0, 200);
        assert!(
            started.elapsed() >= Duration::from_millis(550),
            "turns overlapped: {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn conversation_idle_expiry_unmaps() {
        let config = Config {
            auto_mark_read: false,
            responses_idle_ttl: Duration::from_millis(100),
            models: vec![decl("alice", ModelKind::Session(THREAD_ID.to_string()))],
            ..config_open()
        };
        let server = serve_with(
            config,
            Arc::new(FakeGadget::new()),
            Arc::new(FakeReplyWait::new()),
        )
        .await;
        let (status, _, raw) = post_path(
            server.port,
            "/v1/conversations",
            r#"{"model": "alice"}"#,
            &[],
        )
        .await;
        assert_eq!(status, 200);
        let id = json_body(&raw)["id"].as_str().unwrap().to_string();
        tokio::time::sleep(Duration::from_millis(350)).await;
        let path = format!("/v1/conversations/{id}");
        let (status, _, raw) = http_request(server.port, "GET", &path, None, &[]).await;
        assert_eq!(status, 404);
        assert_eq!(json_body(&raw)["error"]["code"], "conversation_not_found");
    }
    // -- classifier decisions (cycle 015) --------------------------------

    const DECISIONS_BODY: &str = r#"{
        "state": {"ticket": "the printer on floor two is jammed"},
        "questions": {
            "urgent": {"type": "noul", "instructions": "Is this urgent?"},
            "team": {"type": "choice", "instructions": "Which team owns this?",
                     "criteria": {"hardware": "physical devices", "network": null}},
            "severity": {"type": "score", "instructions": "How severe is this?",
                         "criteria": ["low", "medium", "high"]}
        }
    }"#;

    const DECISIONS_REPLY: &str = r#"{"answers": {
        "q1": {"type": "noul", "noul": 0.8},
        "q2": {"type": "choice",
               "probabilities": {"hardware": 0.7, "network": 0.3}},
        "q3": {"type": "score",
               "probabilities": {"0": 0.1, "1": 0.3, "2": 0.6}}
    }}"#;

    /// Serve the decisions world: fake web gateway,
    /// fake Noise tunnel for the session lifecycle, a
    /// gadget answering the scripted classifier replies
    /// in order.
    async fn decisions_server(
        config: Config,
        replies: Vec<&str>,
    ) -> (
        TestServer<FakeGadget, FakeReplyWait>,
        Arc<Mutex<Vec<RecordedNoiseRequest>>>,
        Arc<FakeGadget>,
    ) {
        let (gateway_url, recorded) =
            start_fake_noise(lifecycle_responder(json!({"sessions": []}), 200)).await;
        let gadget = Arc::new(
            FakeGadget::new().with_ask_replies(
                replies
                    .into_iter()
                    .map(|reply| Ok(json!({"ok": true, "reply": reply})))
                    .collect(),
            ),
        );
        let server = serve_shim(shim_with_web_noise(config, gadget.clone(), &gateway_url)).await;
        (server, recorded, gadget)
    }

    async fn decisions_post(
        port: u16,
        body: &str,
        headers: &[(&str, &str)],
    ) -> (u16, Option<String>, Vec<u8>) {
        http_request(port, "POST", "/v1/decisions", Some(body), headers).await
    }

    #[tokio::test]
    async fn post_decisions_mixed_batch_one_turn_and_deletes() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let mut scratch = decl("scratch", ModelKind::Volatile(CloseStrategy::Archive));
        scratch.prompt = Some("Classify carefully.".to_string());
        let config = Config {
            models: vec![scratch],
            ..config_with_web(&base)
        };
        let (server, recorded, gadget) = decisions_server(config, vec![DECISIONS_REPLY]).await;
        let body = DECISIONS_BODY.replace(
            "\"state\"",
            "\"model\": \"scratch\", \"session_id\": \"ignored\", \"user\": \"ignored\", \"state\"",
        );
        let (status, _, raw) = decisions_post(server.port, &body, &[]).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        let answer = json_body(&raw);
        assert!(
            answer["id"].as_str().unwrap().starts_with("dec_"),
            "{}",
            answer["id"]
        );
        assert_eq!(answer["model"], "scratch");
        assert_eq!(
            answer["answers"]["urgent"],
            json!({"type": "noul", "noul": 0.8})
        );
        assert_eq!(answer["answers"]["team"]["choice"], "hardware");
        assert_eq!(answer["answers"]["team"]["confidence"], 0.7);
        assert_eq!(answer["answers"]["severity"]["score"], 1.5);
        assert_eq!(answer["usage"]["total_tokens"], 0);
        assert_eq!(answer["usage"]["cost"], 0);
        assert!(answer["latency_ms"].is_u64());
        // One session, one turn, deleted after the
        // request. The archive strategy of the model
        // never applies: deletion is the contract.
        assert!(wait_for_path(&recorded, "/session/delete", Duration::from_secs(5)).await);
        let paths = noise_paths(&recorded);
        assert_eq!(
            paths,
            ["/session/start", "/session/rename", "/session/delete"]
        );
        let rename = recorded.lock().unwrap()[1].clone();
        assert!(
            rename.body["title"]
                .as_str()
                .unwrap()
                .starts_with("limen-decisions-scratch-"),
            "{}",
            rename.body["title"]
        );
        let asks = gadget.ask_calls.lock().unwrap();
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].1.as_deref(), Some(VOLATILE_ID));
        // The declared model prompt precedes the
        // classifier instruction. The caller keys never
        // reach the model.
        assert!(
            asks[0].0.starts_with("system: Classify carefully."),
            "{}",
            asks[0].0
        );
        assert!(asks[0].0.contains("printer on floor two"), "{}", asks[0].0);
        assert!(!asks[0].0.contains("\"urgent\""), "{}", asks[0].0);
    }

    #[tokio::test]
    async fn post_decisions_32_questions_one_session_one_turn() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let mut questions = serde_json::Map::new();
        let mut answers = serde_json::Map::new();
        for index in 1..=32 {
            questions.insert(
                format!("k{index}"),
                json!({"type": "noul", "instructions": "Yes?"}),
            );
            answers.insert(format!("q{index}"), json!({"type": "noul", "noul": 0.5}));
        }
        let body = serde_json::to_string(&json!({
            "state": "a state to judge",
            "questions": questions,
        }))
        .unwrap();
        let reply = serde_json::to_string(&json!({"answers": answers})).unwrap();
        let (server, recorded, gadget) =
            decisions_server(config_with_web(&base), vec![&reply]).await;
        let (status, _, raw) = decisions_post(server.port, &body, &[]).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(json_body(&raw)["answers"].as_object().unwrap().len(), 32);
        assert!(wait_for_path(&recorded, "/session/delete", Duration::from_secs(5)).await);
        let paths = noise_paths(&recorded);
        assert_eq!(
            paths
                .iter()
                .filter(|path| *path == "/session/start")
                .count(),
            1,
            "{paths:?}"
        );
        assert_eq!(gadget.ask_calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn post_decisions_auth_scope_and_omitted_model() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let config = Config {
            api_keys: vec![scoped_key("scoped", &["alice"])],
            models: vec![
                decl("alice", ModelKind::Session(THREAD_ID.to_string())),
                decl(
                    "bob",
                    ModelKind::Session("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string()),
                ),
            ],
            ..config_with_web(&base)
        };
        let (server, recorded, gadget) = decisions_server(config, vec![DECISIONS_REPLY]).await;
        // No key: the completions denial.
        let (status, _, raw) = decisions_post(server.port, DECISIONS_BODY, &[]).await;
        assert_eq!(status, 403);
        assert_denied(&raw);
        // A model outside the scope: denied. Unknown: 404.
        let bob = DECISIONS_BODY.replace("\"state\"", "\"model\": \"bob\", \"state\"");
        let (status, _, raw) =
            decisions_post(server.port, &bob, &[("Authorization", "Bearer scoped")]).await;
        assert_eq!(status, 403);
        assert_denied(&raw);
        let nope = DECISIONS_BODY.replace("\"state\"", "\"model\": \"nope\", \"state\"");
        let (status, _, raw) =
            decisions_post(server.port, &nope, &[("Authorization", "Bearer scoped")]).await;
        assert_eq!(status, 404);
        assert_eq!(json_body(&raw)["error"]["code"], "model_not_found");
        assert!(recorded.lock().unwrap().is_empty());
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
        // Omitted model under a single-model scope
        // serves, in a fresh session: the bound session
        // of the model never sees the state.
        let (status, _, raw) = decisions_post(
            server.port,
            DECISIONS_BODY,
            &[("Authorization", "Bearer scoped")],
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(json_body(&raw)["model"], "alice");
        {
            let asks = gadget.ask_calls.lock().unwrap();
            assert_eq!(asks.len(), 1);
            assert_eq!(asks[0].1.as_deref(), Some(VOLATILE_ID));
        }
        assert!(wait_for_path(&recorded, "/session/delete", Duration::from_secs(5)).await);
        let rename = recorded
            .lock()
            .unwrap()
            .iter()
            .find(|request| request.path == "/session/rename")
            .unwrap()
            .clone();
        assert!(
            rename.body["title"]
                .as_str()
                .unwrap()
                .starts_with("limen-decisions-alice-"),
            "{}",
            rename.body["title"]
        );
    }

    #[tokio::test]
    async fn post_decisions_validation_errors_cost_no_turn() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (server, recorded, gadget) =
            decisions_server(config_with_web(&base), vec![DECISIONS_REPLY]).await;
        let cases: [(String, &str); 6] = [
            (
                DECISIONS_BODY.replace("\"state\"", "\"stream\": true, \"state\""),
                "unsupported_parameter",
            ),
            (
                DECISIONS_BODY.replace("\"noul\"", "\"box\""),
                "unsupported_question_type",
            ),
            (
                r#"{"state": {"type": "image_url", "image_url": {"url": "x"}},
                    "questions": {"a": {"type": "noul", "instructions": "Yes?"}}}"#
                    .to_string(),
                "invalid_state",
            ),
            (
                r#"{"state": "x", "questions": {}}"#.to_string(),
                "invalid_questions",
            ),
            ("{not json".to_string(), "invalid_json"),
            (
                format!(
                    r#"{{"state": "{}", "questions":
                        {{"a": {{"type": "noul", "instructions": "Yes?"}}}}}}"#,
                    "a".repeat(MAX_DECISIONS_BODY_BYTES)
                ),
                "body_too_large",
            ),
        ];
        for (body, code) in cases {
            let (status, _, raw) = decisions_post(server.port, &body, &[]).await;
            assert_eq!(status, 400, "{code}");
            let error = &json_body(&raw)["error"];
            assert_eq!(error["code"], code);
            assert_eq!(error["type"], "invalid_request_error", "{code}");
        }
        // Validation completes before any session starts.
        assert!(recorded.lock().unwrap().is_empty());
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn post_decisions_correction_asks_failed_only() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        // The first reply fails q2 only: the
        // probabilities sum to 1.4. The correction reply
        // also re-answers q1 with a different value.
        // The valid q1 answer is not re-rolled.
        let first = r#"{"answers": {
            "q1": {"type": "noul", "noul": 0.8},
            "q2": {"type": "choice",
                   "probabilities": {"hardware": 0.9, "network": 0.5}},
            "q3": {"type": "score",
                   "probabilities": {"0": 0.1, "1": 0.3, "2": 0.6}}
        }}"#;
        let correction = r#"{"answers": {
            "q1": {"type": "noul", "noul": 0.1},
            "q2": {"type": "choice",
                   "probabilities": {"hardware": 0.25, "network": 0.75}}
        }}"#;
        let (server, recorded, gadget) =
            decisions_server(config_with_web(&base), vec![first, correction]).await;
        let (status, _, raw) = decisions_post(server.port, DECISIONS_BODY, &[]).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        let answer = json_body(&raw);
        assert_eq!(answer["answers"]["urgent"]["noul"], 0.8);
        assert_eq!(answer["answers"]["team"]["choice"], "network");
        assert_eq!(answer["answers"]["team"]["confidence"], 0.75);
        assert_eq!(answer["answers"]["severity"]["score"], 1.5);
        {
            let asks = gadget.ask_calls.lock().unwrap();
            assert_eq!(asks.len(), 2);
            assert!(asks[1].0.contains("- q2:"), "{}", asks[1].0);
            assert!(asks[1].0.contains("sum"), "{}", asks[1].0);
            assert!(!asks[1].0.contains("\"q1\""), "{}", asks[1].0);
            assert!(!asks[1].0.contains("\"q3\""), "{}", asks[1].0);
        }
        assert!(wait_for_path(&recorded, "/session/delete", Duration::from_secs(5)).await);
    }

    #[tokio::test]
    async fn post_decisions_invalid_output_is_named_502_and_deletes() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (server, recorded, gadget) = decisions_server(
            config_with_web(&base),
            vec!["I cannot classify this.", "Still prose.", "No JSON here."],
        )
        .await;
        let (status, _, raw) = decisions_post(server.port, DECISIONS_BODY, &[]).await;
        assert_eq!(status, 502, "{}", String::from_utf8_lossy(&raw));
        let body = json_body(&raw);
        assert_eq!(body["error"]["code"], "classifier_invalid_output");
        assert_eq!(body["error"]["type"], "server_error");
        // No partial answers, no fabricated answer.
        assert!(body.get("answers").is_none(), "{body}");
        // One turn plus two correction turns, then stop.
        assert_eq!(gadget.ask_calls.lock().unwrap().len(), 3);
        assert!(wait_for_path(&recorded, "/session/delete", Duration::from_secs(5)).await);
        assert_eq!(
            noise_paths(&recorded).last().map(String::as_str),
            Some("/session/delete")
        );
    }

    #[tokio::test]
    async fn post_decisions_deadline_is_504_and_deletes() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let config = Config {
            decisions_timeout: Duration::from_millis(200),
            ..config_with_web(&base)
        };
        let (server, recorded, gadget) = decisions_server(config, vec![DECISIONS_REPLY]).await;
        *gadget.ask_sleep.lock().unwrap() = Duration::from_secs(5);
        let (status, _, raw) = decisions_post(server.port, DECISIONS_BODY, &[]).await;
        assert_eq!(status, 504, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(json_body(&raw)["error"]["code"], "classifier_timeout");
        // The session still deletes past the deadline.
        assert!(wait_for_path(&recorded, "/session/delete", Duration::from_secs(5)).await);
    }

    #[tokio::test]
    async fn post_decisions_without_web_credential_fails_explicitly() {
        let gadget = gadget_with_reply(json!({"ok": true, "reply": DECISIONS_REPLY}));
        let server = serve_with(
            config_open(),
            gadget.clone(),
            Arc::new(FakeReplyWait::new()),
        )
        .await;
        let (status, _, raw) = decisions_post(server.port, DECISIONS_BODY, &[]).await;
        assert_eq!(status, 502);
        let error = &json_body(&raw)["error"];
        assert_eq!(error["code"], "backend_error");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("web credential not configured"),
            "{}",
            error["message"]
        );
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn post_decisions_main_dm_gadget_only() {
        // No web credential: main needs no lifecycle
        // call, so the gadget candidate serves and the
        // shared session is never deleted.
        let gadget = gadget_with_reply(json!({"ok": true, "reply": DECISIONS_REPLY}));
        let config = Config {
            dms: vec![dm_decl("ops", DmChannel::Main)],
            ..config_open()
        };
        let server = serve_with(config, gadget.clone(), Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = decisions_post(server.port, DECISIONS_BODY, &[]).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        let asks = gadget.ask_calls.lock().unwrap();
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].1, None);
    }

    #[tokio::test]
    async fn post_decisions_uuid_dm_gadget_only() {
        let gadget = gadget_with_reply(json!({"ok": true, "reply": DECISIONS_REPLY}));
        let config = Config {
            dms: vec![dm_decl("ops", DmChannel::Session(THREAD_ID.to_string()))],
            ..config_open()
        };
        let server = serve_with(config, gadget.clone(), Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = decisions_post(server.port, DECISIONS_BODY, &[]).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        let asks = gadget.ask_calls.lock().unwrap();
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].1.as_deref(), Some(THREAD_ID));
    }

    #[tokio::test]
    async fn post_decisions_title_dm_without_web_fails_explicitly() {
        let gadget = gadget_with_reply(json!({"ok": true, "reply": DECISIONS_REPLY}));
        let config = Config {
            dms: vec![dm_decl("ops", DmChannel::Title("classifier".to_string()))],
            ..config_open()
        };
        let server = serve_with(config, gadget.clone(), Arc::new(FakeReplyWait::new())).await;
        let (status, _, raw) = decisions_post(server.port, DECISIONS_BODY, &[]).await;
        assert_eq!(status, 502);
        assert!(
            json_body(&raw)["error"]["message"]
                .as_str()
                .unwrap()
                .contains("web credential not configured"),
            "{}",
            String::from_utf8_lossy(&raw)
        );
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn post_decisions_title_dm_web_reuses_and_never_deletes() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let sessions = json!({"sessions": [
            {"session_id": THREAD_ID, "title": "classifier",
             "archived": false, "updated_at_ms": 1},
        ]});
        let (gateway_url, recorded) = start_fake_noise(lifecycle_responder(sessions, 200)).await;
        let gadget = gadget_with_reply(json!({"ok": true, "reply": DECISIONS_REPLY}));
        let config = Config {
            dms: vec![dm_decl("ops", DmChannel::Title("classifier".to_string()))],
            ..config_with_web(&base)
        };
        let server = serve_shim(shim_with_web_noise(config, gadget.clone(), &gateway_url)).await;
        let (status, _, raw) = decisions_post(server.port, DECISIONS_BODY, &[]).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        let asks = gadget.ask_calls.lock().unwrap();
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].1.as_deref(), Some(THREAD_ID));
        drop(asks);
        // Resolution lists only: no start, no delete of
        // the shared session.
        assert_eq!(noise_paths(&recorded), ["/api/session/list"]);
    }

    #[tokio::test]
    async fn post_decisions_shared_dm_serializes_turns() {
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![
            Ok(json!({"ok": true, "reply": DECISIONS_REPLY})),
            Ok(json!({"ok": true, "reply": DECISIONS_REPLY})),
        ]));
        *gadget.ask_sleep.lock().unwrap() = Duration::from_millis(300);
        let config = Config {
            dms: vec![dm_decl("ops", DmChannel::Main)],
            ..config_open()
        };
        let server = serve_with(config, gadget.clone(), Arc::new(FakeReplyWait::new())).await;
        let started = Instant::now();
        let (first, second) = tokio::join!(
            decisions_post(server.port, DECISIONS_BODY, &[]),
            decisions_post(server.port, DECISIONS_BODY, &[]),
        );
        assert_eq!(first.0, 200);
        assert_eq!(second.0, 200);
        // Two 300ms turns on one shared session run in
        // sequence, not in parallel.
        assert!(
            started.elapsed() >= Duration::from_millis(550),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(gadget.ask_calls.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn post_decisions_backend_failure_is_502_and_deletes() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let (gateway_url, recorded) =
            start_fake_noise(lifecycle_responder(json!({"sessions": []}), 200)).await;
        let gadget = gadget_with_reply(json!({
            "ok": false, "error": "turn refused", "status": 500,
        }));
        let server = serve_shim(shim_with_web_noise(
            config_with_web(&base),
            gadget,
            &gateway_url,
        ))
        .await;
        let (status, _, raw) = decisions_post(server.port, DECISIONS_BODY, &[]).await;
        assert_eq!(status, 502, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(json_body(&raw)["error"]["code"], "backend_error");
        assert!(wait_for_path(&recorded, "/session/delete", Duration::from_secs(5)).await);
    }

    #[tokio::test]
    async fn post_decisions_dm_scope_grants_and_denies() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let mut triage = dm_decl("triage", DmChannel::Volatile);
        triage.prompt = Some("Judge only the state.".to_string());
        let config = Config {
            api_keys: vec![
                scoped_key("dmkey", &["triage"]),
                scoped_key("guestkey", &["guest"]),
                scoped_key("emptykey", &[]),
                api_key("fullkey"),
            ],
            models: vec![decl("guest", ModelKind::Volatile(CloseStrategy::Delete))],
            dms: vec![triage],
            // The global volatile strategy archives; a
            // volatile decision model still deletes.
            volatile_strategy: CloseStrategy::Archive,
            ..config_with_web(&base)
        };
        let (server, recorded, gadget) = decisions_server(
            config,
            vec![DECISIONS_REPLY, DECISIONS_REPLY, DECISIONS_REPLY],
        )
        .await;
        let named = |name: &str| {
            DECISIONS_BODY.replace("\"state\"", &format!("\"model\": \"{name}\", \"state\""))
        };
        // A model-only token classifies nothing, named
        // or omitted, and an empty scope authorizes
        // nothing. Denial starts no session.
        for (body, key) in [
            (DECISIONS_BODY.to_string(), "guestkey"),
            (named("triage"), "guestkey"),
            (DECISIONS_BODY.to_string(), "emptykey"),
            (named("triage"), "emptykey"),
        ] {
            let (status, _, raw) = decisions_post(
                server.port,
                &body,
                &[("Authorization", &format!("Bearer {key}"))],
            )
            .await;
            assert_eq!(status, 403, "{key}");
            assert_denied(&raw);
        }
        // A model name while decision models are
        // declared is a named 400, in scope or not. An
        // unknown name is 404, as on completions.
        for (name, key, status_want) in [
            ("guest", "guestkey", 400),
            ("guest", "dmkey", 400),
            ("muse", "fullkey", 400),
            ("nope", "dmkey", 404),
        ] {
            let (status, _, raw) = decisions_post(
                server.port,
                &named(name),
                &[("Authorization", &format!("Bearer {key}"))],
            )
            .await;
            assert_eq!(status, status_want, "{name} {key}");
            assert_eq!(json_body(&raw)["error"]["code"], "model_not_found");
        }
        assert!(recorded.lock().unwrap().is_empty());
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
        // The DM-scoped token classifies: explicit name
        // in any case, omitted name under the single
        // reachable decision model, and the unscoped
        // token naming it. The name echoes lowercase.
        for (body, key) in [
            (named("TRIAGE"), "dmkey"),
            (DECISIONS_BODY.to_string(), "dmkey"),
            (named("triage"), "fullkey"),
        ] {
            let (status, _, raw) = decisions_post(
                server.port,
                &body,
                &[("Authorization", &format!("Bearer {key}"))],
            )
            .await;
            assert_eq!(status, 200, "{key}: {}", String::from_utf8_lossy(&raw));
            assert_eq!(json_body(&raw)["model"], "triage");
        }
        // Every volatile session deletes, never
        // archives, and carries the decisions title.
        // Deletes close in the background; wait for all
        // three to land.
        let deadline = Instant::now() + Duration::from_secs(5);
        while noise_paths(&recorded)
            .iter()
            .filter(|path| *path == "/session/delete")
            .count()
            < 3
            && Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let paths = noise_paths(&recorded);
        assert_eq!(
            paths
                .iter()
                .filter(|path| *path == "/session/start")
                .count(),
            3,
            "{paths:?}"
        );
        assert_eq!(
            paths
                .iter()
                .filter(|path| *path == "/session/delete")
                .count(),
            3,
            "{paths:?}"
        );
        assert!(!paths.iter().any(|path| path == "/session/archive"));
        let rename = recorded
            .lock()
            .unwrap()
            .iter()
            .find(|request| request.path == "/session/rename")
            .unwrap()
            .clone();
        assert!(
            rename.body["title"]
                .as_str()
                .unwrap()
                .starts_with("limen-decisions-triage-"),
            "{}",
            rename.body["title"]
        );
        // The decision model prompt precedes the
        // classifier instruction on every request.
        {
            let asks = gadget.ask_calls.lock().unwrap();
            assert_eq!(asks.len(), 3);
            assert!(
                asks.iter()
                    .all(|ask| ask.0.starts_with("system: Judge only the state.")),
                "{}",
                asks[0].0
            );
        }
        // Decision models never list as models: the
        // DM-scoped token lists nothing, the model
        // token lists its model only.
        let (status, _, raw) = http_request(
            server.port,
            "GET",
            "/v1/models",
            None,
            &[("Authorization", "Bearer dmkey")],
        )
        .await;
        assert_eq!(status, 200);
        assert!(json_body(&raw)["data"].as_array().unwrap().is_empty());
        let (status, _, raw) = http_request(
            server.port,
            "GET",
            "/v1/models",
            None,
            &[("Authorization", "Bearer guestkey")],
        )
        .await;
        assert_eq!(status, 200);
        let data = json_body(&raw)["data"].clone();
        assert_eq!(data.as_array().unwrap().len(), 1);
        assert_eq!(data[0]["id"], "guest");
    }

    #[tokio::test]
    async fn post_decisions_omitted_dm_several_reachable_is_400() {
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![
            Ok(json!({"ok": true, "reply": DECISIONS_REPLY})),
            Ok(json!({"ok": true, "reply": DECISIONS_REPLY})),
        ]));
        let mut audit = dm_decl("audit", DmChannel::Session(THREAD_ID.to_string()));
        audit.prompt = Some("Audit the state.".to_string());
        let config = Config {
            dms: vec![audit, dm_decl("ops", DmChannel::Main)],
            ..config_open()
        };
        let server = serve_with(config, gadget.clone(), Arc::new(FakeReplyWait::new())).await;
        // Several reachable decision models and no
        // name: a named 400, no turn. There is no
        // default decision model.
        let (status, _, raw) = decisions_post(server.port, DECISIONS_BODY, &[]).await;
        assert_eq!(status, 400);
        assert_eq!(json_body(&raw)["error"]["code"], "model_required");
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
        // An explicit name selects its session, in any
        // case, echoed lowercase. The prompt precedes
        // the instruction on the shared session too.
        let body = DECISIONS_BODY.replace("\"state\"", "\"model\": \"AUDIT\", \"state\"");
        let (status, _, raw) = decisions_post(server.port, &body, &[]).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(json_body(&raw)["model"], "audit");
        let body = DECISIONS_BODY.replace("\"state\"", "\"model\": \"ops\", \"state\"");
        let (status, _, raw) = decisions_post(server.port, &body, &[]).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(json_body(&raw)["model"], "ops");
        {
            let asks = gadget.ask_calls.lock().unwrap();
            assert_eq!(asks.len(), 2);
            assert_eq!(asks[0].1.as_deref(), Some(THREAD_ID));
            assert!(
                asks[0].0.starts_with("system: Audit the state."),
                "{}",
                asks[0].0
            );
            assert_eq!(asks[1].1, None);
        }
        // A decision model name is not a model: the
        // completions surface answers 404, and the
        // models list holds models only.
        let (status, _, raw) = post(
            server.port,
            r#"{"model": "audit", "messages": [{"role": "user", "content": "hi"}]}"#,
            &[],
        )
        .await;
        assert_eq!(status, 404);
        assert_eq!(json_body(&raw)["error"]["code"], "model_not_found");
        let (status, _, raw) = http_request(server.port, "GET", "/v1/models", None, &[]).await;
        assert_eq!(status, 200);
        let data = json_body(&raw)["data"].clone();
        assert_eq!(data.as_array().unwrap().len(), 1);
        assert_eq!(data[0]["id"], "muse");
    }

    #[tokio::test]
    async fn post_decisions_dm_sessions_parallel_and_serialize() {
        let other = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let gadget = Arc::new(FakeGadget::new().with_ask_replies(vec![
            Ok(json!({"ok": true, "reply": DECISIONS_REPLY})),
            Ok(json!({"ok": true, "reply": DECISIONS_REPLY})),
            Ok(json!({"ok": true, "reply": DECISIONS_REPLY})),
            Ok(json!({"ok": true, "reply": DECISIONS_REPLY})),
        ]));
        *gadget.ask_sleep.lock().unwrap() = Duration::from_millis(300);
        let config = Config {
            dms: vec![
                dm_decl("alias", DmChannel::Session(THREAD_ID.to_string())),
                dm_decl("one", DmChannel::Session(THREAD_ID.to_string())),
                dm_decl("two", DmChannel::Session(other.to_string())),
            ],
            ..config_open()
        };
        let server = serve_with(config, gadget.clone(), Arc::new(FakeReplyWait::new())).await;
        let named = |name: &str| {
            DECISIONS_BODY.replace("\"state\"", &format!("\"model\": \"{name}\", \"state\""))
        };
        // Two decision models on two sessions classify
        // in parallel: two 300ms turns overlap.
        let one = named("one");
        let two = named("two");
        let started = Instant::now();
        let (first, second) = tokio::join!(
            decisions_post(server.port, &one, &[]),
            decisions_post(server.port, &two, &[]),
        );
        assert_eq!(first.0, 200);
        assert_eq!(second.0, 200);
        assert!(
            started.elapsed() < Duration::from_millis(550),
            "turns serialized across sessions: {:?}",
            started.elapsed()
        );
        // Two decision models on one session serialize:
        // the lock is per session, not per name.
        let alias = named("alias");
        let started = Instant::now();
        let (first, second) = tokio::join!(
            decisions_post(server.port, &one, &[]),
            decisions_post(server.port, &alias, &[]),
        );
        assert_eq!(first.0, 200);
        assert_eq!(second.0, 200);
        assert!(
            started.elapsed() >= Duration::from_millis(550),
            "turns overlapped in one session: {:?}",
            started.elapsed()
        );
        assert_eq!(gadget.ask_calls.lock().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn post_decisions_volatile_dm_without_web_fails_explicitly() {
        let gadget = gadget_with_reply(json!({"ok": true, "reply": DECISIONS_REPLY}));
        let config = Config {
            dms: vec![dm_decl("triage", DmChannel::Volatile)],
            ..config_open()
        };
        let server = serve_with(config, gadget.clone(), Arc::new(FakeReplyWait::new())).await;
        let body = DECISIONS_BODY.replace("\"state\"", "\"model\": \"triage\", \"state\"");
        let (status, _, raw) = decisions_post(server.port, &body, &[]).await;
        assert_eq!(status, 502);
        assert!(
            json_body(&raw)["error"]["message"]
                .as_str()
                .unwrap()
                .contains("web credential not configured"),
            "{}",
            String::from_utf8_lossy(&raw)
        );
        assert!(gadget.ask_calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn orphan_sweep_deletes_decisions_never_archives() {
        let (base, _) = start_fake_web_gateway(200, b"{}".to_vec()).await;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let sessions = json!({"sessions": [
            {"session_id": "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
             "title": "limen-decisions-scratch-aaaa1111", "archived": false,
             "updated_at_ms": now_ms - 7_200_000},
            {"session_id": "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb",
             "title": "limen-volatile-scratch-bbbb2222", "archived": false,
             "updated_at_ms": now_ms - 7_200_000},
        ]});
        let (gateway_url, recorded) = start_fake_noise(lifecycle_responder(sessions, 200)).await;
        // The model archives. The decisions leftover
        // still deletes: it holds the state.
        let config = Config {
            models: vec![decl("scratch", ModelKind::Volatile(CloseStrategy::Archive))],
            ..config_with_web(&base)
        };
        let shim = shim_with_web_noise(config, Arc::new(FakeGadget::new()), &gateway_url);
        shim.client.sweep_orphans().await;
        let recorded = recorded.lock().unwrap();
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[0].path, "/api/session/list");
        let closes: Vec<(&str, &str)> = recorded[1..]
            .iter()
            .map(|request| {
                (
                    request.path.as_str(),
                    request.body["session_id"].as_str().unwrap(),
                )
            })
            .collect();
        assert!(
            closes.contains(&("/session/delete", "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa")),
            "{closes:?}"
        );
        assert!(
            closes.contains(&("/session/archive", "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb")),
            "{closes:?}"
        );
    }
}
