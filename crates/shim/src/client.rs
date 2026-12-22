//! The generic client: one operation surface over the web
//! and gadget adapters (decision 0006).
//!
//! The HTTP layer calls operations on this client and never
//! touches an adapter. The registry is a static table: each
//! operation declares its ordered adapter candidates, the
//! capability each candidate provides, and the degradation
//! when a weaker candidate serves. Candidates are tried in
//! declared order, skipping unconfigured adapters; a
//! fallback never happens after response bytes reached the
//! client. Every adapter failure logs one line with the
//! operation, the adapter, and the cause: never message
//! contents, cookies, tokens, or keys.
//!
//! The adapters are named web and gadget. The web adapter
//! owns the cookie derivation and the Noise tunnel; the
//! gadget adapter owns the local socket to the SDK service.

use backon::{BackoffBuilder, ExponentialBuilder};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch};

use crate::config::{CloseStrategy, Config, ModelKind, log};
use crate::gadget::{Gadget, SocketItem};
use crate::image::ImageInput;
use crate::images::{decode_fs_page, media_refs, video_refs, write_chunks};
use crate::json::is_truthy;
use crate::noise::{GATEWAY_NOISE_URL, NoiseClient, SessionEntry};
use crate::webcred::WebChannel;

/// One adapter: a credential and transport pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Adapter {
    Web,
    Gadget,
}

impl Adapter {
    pub fn name(self) -> &'static str {
        match self {
            Adapter::Web => "web",
            Adapter::Gadget => "gadget",
        }
    }
}

/// One operation the HTTP layer asks the client for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    TurnSend,
    TurnEvents,
    History,
    Cancel,
    MarkSeen,
    SessionStart,
    SessionRename,
    SessionArchive,
    SessionDelete,
    SessionsList,
    AudioSpeech,
    MediaHarvest,
    MediaUpload,
}

impl Operation {
    /// The operation name in log lines.
    pub fn name(self) -> &'static str {
        match self {
            Operation::TurnSend => "turn_send",
            Operation::TurnEvents => "turn_events",
            Operation::History => "history",
            Operation::Cancel => "cancel",
            Operation::MarkSeen => "mark_seen",
            Operation::SessionStart => "session_start",
            Operation::SessionRename => "session_rename",
            Operation::SessionArchive => "session_archive",
            Operation::SessionDelete => "session_delete",
            Operation::SessionsList => "sessions_list",
            Operation::AudioSpeech => "audio_speech",
            Operation::MediaHarvest => "media_harvest",
            Operation::MediaUpload => "media_upload",
        }
    }

    /// The retry class of the operation: how the shared
    /// retry policy may repeat it. Reads and idempotent
    /// lifecycle calls retry on any transient failure. A
    /// call whose repetition could duplicate state (turn
    /// send, session start, chunk append) retries only on
    /// a failure proven pre-send. Turn events retry only
    /// before the first item, as the streaming fallback
    /// already requires.
    pub fn retry_class(self) -> RetryClass {
        match self {
            Operation::TurnSend | Operation::SessionStart | Operation::MediaUpload => {
                RetryClass::PreSendOnly
            }
            Operation::TurnEvents => RetryClass::PreFirstByte,
            Operation::History
            | Operation::Cancel
            | Operation::MarkSeen
            | Operation::SessionRename
            | Operation::SessionArchive
            | Operation::SessionDelete
            | Operation::SessionsList
            | Operation::AudioSpeech
            | Operation::MediaHarvest => RetryClass::Idempotent,
        }
    }

    /// Whether the operation rides the background queue:
    /// session rename, archive, and delete are cleanup
    /// nobody waits on, and the upstream rate limit hits
    /// them under parallel load. Every other operation,
    /// session start included, runs direct: a request
    /// waits on it, so it never queues behind cleanup.
    pub fn background(self) -> bool {
        matches!(
            self,
            Operation::SessionRename | Operation::SessionArchive | Operation::SessionDelete
        )
    }

    /// The operation name in the credential capabilities
    /// matrix. The registry test checks the matrix lists
    /// exactly these names, with turn events split by
    /// session kind.
    pub fn doc_name(self) -> &'static str {
        match self {
            Operation::TurnSend => "Turn send",
            Operation::TurnEvents => "Turn events",
            Operation::History => "History",
            Operation::Cancel => "Cancel on disconnect",
            Operation::MarkSeen => "Mark seen",
            Operation::SessionStart => "Session start",
            Operation::SessionRename => "Session rename",
            Operation::SessionArchive => "Session archive",
            Operation::SessionDelete => "Session delete",
            Operation::SessionsList => "Session list",
            Operation::AudioSpeech => "Audio speech",
            Operation::MediaHarvest => "Media harvest",
            Operation::MediaUpload => "Media upload",
        }
    }
}

/// How the shared retry policy may repeat one operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryClass {
    /// Repetition changes nothing twice: retry every
    /// transient failure.
    Idempotent,
    /// Repetition could duplicate state: retry only a
    /// failure proven to precede delivery.
    PreSendOnly,
    /// A stream: retry only before the first item.
    PreFirstByte,
}

/// One adapter candidate for one operation, with the
/// capability it provides.
#[derive(Debug, Clone, Copy)]
pub struct Candidate {
    pub adapter: Adapter,
    pub capability: &'static str,
}

const fn candidate(adapter: Adapter, capability: &'static str) -> Candidate {
    Candidate {
        adapter,
        capability,
    }
}

/// One registry row: an operation, its ordered candidates,
/// and the degradation when a weaker candidate serves.
#[derive(Debug, Clone, Copy)]
pub struct OperationSpec {
    pub operation: Operation,
    pub candidates: &'static [Candidate],
    pub degradation: &'static str,
}

const TURN_SEND: &[Candidate] = &[
    candidate(
        Adapter::Gadget,
        "wait path, widget distillation, image input, device identity",
    ),
    candidate(Adapter::Web, "chat.stream send, history poll reply"),
];
const TURN_EVENTS_SIDE: &[Candidate] = &[
    candidate(Adapter::Web, "per-session live deltas"),
    candidate(
        Adapter::Gadget,
        "subscription without side deltas; wait text",
    ),
];
const TURN_EVENTS_MAIN: &[Candidate] = &[
    candidate(Adapter::Gadget, "live deltas"),
    candidate(Adapter::Web, "unscoped subscription deltas"),
];
const HISTORY: &[Candidate] = &[candidate(Adapter::Web, "chat.history over the tunnel")];
const CANCEL: &[Candidate] = &[
    candidate(Adapter::Web, "chat.cancel over the tunnel"),
    candidate(Adapter::Gadget, "local stop only"),
];
const MARK_SEEN: &[Candidate] = &[
    candidate(Adapter::Web, "seen route over the tunnel"),
    candidate(Adapter::Gadget, "socket op, scope denial ignored"),
];
const SESSION_START: &[Candidate] = &[candidate(Adapter::Web, "session.start over the tunnel")];
const SESSION_RENAME: &[Candidate] = &[candidate(Adapter::Web, "session.rename over the tunnel")];
const SESSION_ARCHIVE: &[Candidate] = &[candidate(Adapter::Web, "session.archive over the tunnel")];
const SESSION_DELETE: &[Candidate] = &[candidate(Adapter::Web, "session.delete over the tunnel")];
const SESSIONS_LIST: &[Candidate] = &[candidate(Adapter::Web, "sessions.list over the tunnel")];
const AUDIO_SPEECH: &[Candidate] = &[candidate(
    Adapter::Gadget,
    "voice speak route, configured Muse voice",
)];
const MEDIA_HARVEST: &[Candidate] = &[candidate(
    Adapter::Web,
    "history media references, fs.read paging over the tunnel",
)];
const MEDIA_UPLOAD: &[Candidate] = &[candidate(
    Adapter::Web,
    "fs.write chunk staging, fs.stat verify, fs.delete over the tunnel",
)];

/// The operation registry. Turn events declares its order
/// per session kind, so it holds two rows; every other
/// operation holds one.
pub const REGISTRY: &[OperationSpec] = &[
    OperationSpec {
        operation: Operation::TurnSend,
        candidates: TURN_SEND,
        degradation: "web send collects the reply by history poll",
    },
    OperationSpec {
        operation: Operation::TurnEvents,
        candidates: TURN_EVENTS_SIDE,
        degradation: "side sessions degrade to the wait text",
    },
    OperationSpec {
        operation: Operation::TurnEvents,
        candidates: TURN_EVENTS_MAIN,
        degradation: "main session degrades to the wait text",
    },
    OperationSpec {
        operation: Operation::History,
        candidates: HISTORY,
        degradation: "no candidate: the web send cannot collect a reply",
    },
    OperationSpec {
        operation: Operation::Cancel,
        candidates: CANCEL,
        degradation: "the turn may still complete in the Muse",
    },
    OperationSpec {
        operation: Operation::MarkSeen,
        candidates: MARK_SEEN,
        degradation: "best-effort miss; the session stays unread",
    },
    OperationSpec {
        operation: Operation::SessionStart,
        candidates: SESSION_START,
        degradation: "no candidate: volatile and title models fail explicitly",
    },
    OperationSpec {
        operation: Operation::SessionRename,
        candidates: SESSION_RENAME,
        degradation: "no candidate: the created session closes unnamed",
    },
    OperationSpec {
        operation: Operation::SessionArchive,
        candidates: SESSION_ARCHIVE,
        degradation: "no candidate: the volatile session stays for the sweep",
    },
    OperationSpec {
        operation: Operation::SessionDelete,
        candidates: SESSION_DELETE,
        degradation: "no candidate: the volatile session stays for the sweep",
    },
    OperationSpec {
        operation: Operation::SessionsList,
        candidates: SESSIONS_LIST,
        degradation: "no candidate: title resolution and the sweep fail explicitly",
    },
    OperationSpec {
        operation: Operation::AudioSpeech,
        candidates: AUDIO_SPEECH,
        degradation: "no candidate: speech fails explicitly",
    },
    OperationSpec {
        operation: Operation::MediaHarvest,
        candidates: MEDIA_HARVEST,
        degradation: "no candidate: image generation fails explicitly",
    },
    OperationSpec {
        operation: Operation::MediaUpload,
        candidates: MEDIA_UPLOAD,
        degradation: "no candidate: image edits fail explicitly",
    },
];

/// The ordered candidates for one operation. `main` selects
/// the main-session order for turn events; other operations
/// ignore it.
pub fn candidates(operation: Operation, main: bool) -> &'static [Candidate] {
    match operation {
        Operation::TurnSend => TURN_SEND,
        Operation::TurnEvents => {
            if main {
                TURN_EVENTS_MAIN
            } else {
                TURN_EVENTS_SIDE
            }
        }
        Operation::History => HISTORY,
        Operation::Cancel => CANCEL,
        Operation::MarkSeen => MARK_SEEN,
        Operation::SessionStart => SESSION_START,
        Operation::SessionRename => SESSION_RENAME,
        Operation::SessionArchive => SESSION_ARCHIVE,
        Operation::SessionDelete => SESSION_DELETE,
        Operation::SessionsList => SESSIONS_LIST,
        Operation::AudioSpeech => AUDIO_SPEECH,
        Operation::MediaHarvest => MEDIA_HARVEST,
        Operation::MediaUpload => MEDIA_UPLOAD,
    }
}

/// The failure log line for one adapter attempt: operation,
/// adapter, cause. The cause never carries a credential or
/// a message body; callers pass status and transport causes
/// only.
pub fn failure_line(operation: Operation, adapter: Adapter, cause: &str) -> String {
    format!(
        "{} failed adapter={} error={cause}",
        operation.name(),
        adapter.name()
    )
}

/// Log one adapter failure in the registry shape.
pub fn log_failure(operation: Operation, adapter: Adapter, cause: &str) {
    log(&failure_line(operation, adapter, cause));
}

/// The coalescing window for tunnel marks: at most one
/// tunnel connect per session per window, plus one trailing
/// mark when turns complete inside the window.
const MARK_WINDOW: Duration = Duration::from_secs(10);

/// The title prefix every volatile session carries, before
/// the model name and a short random suffix. The orphan
/// sweep recognizes its sessions by this prefix alone.
pub const VOLATILE_TITLE_PREFIX: &str = "limen-volatile-";

/// The title prefix a correlated Responses session
/// carries. The orphan sweep recognizes it beside the
/// volatile prefix, so a restart leftover still closes
/// under the model purge strategy.
pub const RESPONSES_TITLE_PREFIX: &str = "limen-responses-";

/// The title prefix a classifier decision session
/// carries. The orphan sweep recognizes it beside the
/// volatile prefix and always deletes it, whatever
/// strategy the model declares: the session holds the
/// state the caller asked to judge once.
pub const DECISIONS_TITLE_PREFIX: &str = "limen-decisions-";

/// The explicit error a lifecycle operation answers with
/// when no web credential is configured. The gadget
/// credential cannot run session lifecycle operations, so
/// there is no weaker candidate to degrade to.
pub const MISSING_WEB_CREDENTIAL: &str =
    "web credential not configured: this model needs the web adapter";

/// The orphan age bound: an active volatile session whose
/// last update is older than this is an orphan. One hour
/// sits safely past any single request.
pub const ORPHAN_AGE_BOUND: Duration = Duration::from_secs(3600);

/// The delay before the first orphan sweep after startup,
/// so credential derivation settles first.
const SWEEP_FIRST_DELAY: Duration = Duration::from_secs(30);

/// The orphan sweep period after the first run.
const SWEEP_INTERVAL: Duration = Duration::from_secs(3600);

/// The retry backoff policies, built on the `backon`
/// crate exponential builder: the base delay doubles per
/// retry up to the cap, jitter spreads each delay, and
/// the retry count bounds the policy. The builder jitter
/// adds up to the base delay, so min and max below are
/// half the effective ceiling each delay stays under.
/// Classification, idempotency, and the background queue
/// stay ours; only the delay computation is the library.
const RETRY_BACKOFF: ExponentialBuilder = ExponentialBuilder::new()
    .with_jitter()
    .with_min_delay(Duration::from_millis(250))
    .with_max_delay(Duration::from_secs(2))
    .with_max_times(4);

/// The rate-limit backoff: a 429 means the upstream
/// budget is spent, so retries start from a longer base
/// and climb higher than other transient failures.
const RATE_LIMIT_BACKOFF: ExponentialBuilder = ExponentialBuilder::new()
    .with_jitter()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(20))
    .with_max_times(5);

/// The background retry backoff: cleanup nobody waits on
/// retries patiently for minutes, so a rate-limit burst
/// delays a close instead of leaving a session behind.
/// The orphan sweep stays the backstop past this policy.
const BACKGROUND_RETRY_BACKOFF: ExponentialBuilder = ExponentialBuilder::new()
    .with_jitter()
    .with_min_delay(Duration::from_millis(250))
    .with_max_delay(Duration::from_secs(30))
    .with_max_times(10);

/// The background rate-limit backoff: the same patience
/// from the longer base a 429 asks for.
const BACKGROUND_RATE_LIMIT_BACKOFF: ExponentialBuilder = ExponentialBuilder::new()
    .with_jitter()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(30))
    .with_max_times(10);

/// The named overload error: the background queue is full, so
/// the call fails at once instead of piling up behind
/// work the upstream cannot absorb anyway. It never
/// retries; a retry would join the same pileup.
pub const OVERLOAD_ERROR: &str = "client overloaded: too many queued background cleanup calls";

/// Whether one failure is a rate limit answer.
fn is_rate_limited(error: &str) -> bool {
    error.contains("status 429")
}

/// Whether one close failure is transient: a rate limit, a
/// gateway error, a timeout, or a transport failure below
/// the lifecycle layer. A refused or malformed lifecycle
/// answer and a missing credential never retry.
fn is_transient(error: &str) -> bool {
    if error == MISSING_WEB_CREDENTIAL || error == OVERLOAD_ERROR {
        return false;
    }
    if ["status 429", "status 502", "status 503", "status 504"]
        .iter()
        .any(|status| error.contains(status))
    {
        return true;
    }
    if error.ends_with("timed out") {
        return true;
    }
    // Lifecycle answers carry the `web ` prefix; anything
    // else is a transport failure from the tunnel connect
    // or exchange.
    !error.starts_with("web ")
}

/// Whether one failure is proven pre-send: the gateway
/// refused the call with 429 before running it, or the
/// transport never connected. Anything else may have
/// landed, so a duplicating call never repeats on it.
fn is_pre_send(error: &str) -> bool {
    error != OVERLOAD_ERROR
        && (error.contains("status 429")
            || error.contains("Connection refused")
            || error.contains("No such file or directory"))
}

/// Whether the shared policy retries this failure for
/// this operation.
fn retryable(operation: Operation, error: &str) -> bool {
    match operation.retry_class() {
        RetryClass::Idempotent => is_transient(error),
        RetryClass::PreSendOnly => is_pre_send(error),
        RetryClass::PreFirstByte => false,
    }
}

/// The model name one volatile title carries: the title
/// minus the prefix and the random suffix. `None` when the
/// title is not a volatile title shape.
fn volatile_title_model(title: &str) -> Option<&str> {
    let rest = title
        .strip_prefix(VOLATILE_TITLE_PREFIX)
        .or_else(|| title.strip_prefix(RESPONSES_TITLE_PREFIX))
        .or_else(|| title.strip_prefix(DECISIONS_TITLE_PREFIX))?;
    let (model, suffix) = rest.rsplit_once('-')?;
    if model.is_empty() || suffix.len() != 8 {
        return None;
    }
    Some(model)
}

/// How long the media harvest polls session history for
/// a generated media reference past the finished turn:
/// the presentation event may land after the reply text.
const HARVEST_POLL_BOUND: Duration = Duration::from_secs(30);

/// How often the media harvest re-reads session history.
const HARVEST_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// One `fs.read` page of the media harvest.
const HARVEST_PAGE_BYTES: u64 = 8 * 1024 * 1024;

/// The largest single image the media harvest collects.
/// Past it the harvest fails named, never truncated.
const HARVEST_MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;

/// How often the video harvest re-reads session
/// history while the job deadline runs.
const VIDEO_POLL_INTERVAL: Duration = Duration::from_secs(10);

/// The largest single video the media harvest
/// collects. Past it the job fails named, never
/// truncated.
const HARVEST_MAX_VIDEO_BYTES: usize = 64 * 1024 * 1024;

/// One `fs.write` chunk of the media upload: the
/// third-party staging size, small enough for one
/// tunnel exchange.
const UPLOAD_CHUNK_BYTES: usize = 512 * 1024;

/// The volatile title for one request: the prefix, the
/// model name, and a short random suffix.
pub fn volatile_title(model_name: &str) -> String {
    titled_session(VOLATILE_TITLE_PREFIX, model_name)
}

/// The correlated Responses title for one conversation.
pub fn responses_title(model_name: &str) -> String {
    titled_session(RESPONSES_TITLE_PREFIX, model_name)
}

/// The classifier decision title for one request.
pub fn decisions_title(model_name: &str) -> String {
    titled_session(DECISIONS_TITLE_PREFIX, model_name)
}

fn titled_session(prefix: &str, model_name: &str) -> String {
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    format!("{prefix}{model_name}-{}", &suffix[..8])
}

/// Pick the session a title model resolves to: the most
/// recently updated non-archived exact-title match. Titles
/// are not unique, so duplicates resolve to the newest.
/// Returns the match and the match count.
pub fn pick_title_match<'a>(
    entries: &'a [SessionEntry],
    title: &str,
) -> Option<(&'a SessionEntry, usize)> {
    let matches: Vec<&SessionEntry> = entries
        .iter()
        .filter(|entry| !entry.archived && entry.title == title)
        .collect();
    let count = matches.len();
    matches
        .into_iter()
        .max_by_key(|entry| entry.updated_at_ms)
        .map(|entry| (entry, count))
}

/// The orphan session ids in one list: active sessions
/// under the volatile, Responses, or decisions title
/// prefix whose last update is older than the age
/// bound. Nothing else is selected.
pub fn orphan_ids(entries: &[SessionEntry], now_ms: u64) -> Vec<String> {
    let bound_ms = ORPHAN_AGE_BOUND.as_millis() as u64;
    entries
        .iter()
        .filter(|entry| {
            !entry.archived
                && (entry.title.starts_with(VOLATILE_TITLE_PREFIX)
                    || entry.title.starts_with(RESPONSES_TITLE_PREFIX)
                    || entry.title.starts_with(DECISIONS_TITLE_PREFIX))
                && entry.updated_at_ms.saturating_add(bound_ms) < now_ms
        })
        .map(|entry| entry.session_id.clone())
        .collect()
}

/// One volatile session this process created and has not
/// confirmed closed. The registry is the sweep source for
/// sessions whose rename never landed: an untitled session
/// carries no title prefix to discover, so only the id
/// recorded at creation may select it. Untitled sessions
/// absent from the registry are never swept.
struct VolatileRecord {
    model: String,
    strategy: CloseStrategy,
    created: Instant,
}

/// Per-session mark state: when the last mark sent, and
/// whether a trailing mark is already scheduled.
struct MarkWindow {
    last: Instant,
    trailing: bool,
}

/// The audio one speech operation returns: raw bytes and
/// the content type the HTTP layer answers with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeechAudio {
    pub bytes: Vec<u8>,
    pub content_type: String,
}

/// The content type of one gadget speak format, when the
/// service reply carries none.
fn speech_content_type(format: &str) -> &'static str {
    match format {
        "pcm16" => "audio/L16;rate=24000;channels=1",
        _ => "audio/mpeg",
    }
}

/// Decode one speak socket reply into audio. A refusal
/// carries an error string, a status, or both; a success
/// carries base64 audio and its content type. Every
/// failure is a named error, never empty audio.
fn decode_speech(reply: &Value, format: &str) -> Result<SpeechAudio, String> {
    if !is_truthy(reply.get("ok").unwrap_or(&Value::Null)) {
        let cause = reply
            .get("error")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                reply
                    .get("status")
                    .and_then(Value::as_u64)
                    .map(|status| format!("status {status}"))
            })
            .unwrap_or_else(|| "unexpected reply".to_owned());
        return Err(format!("audio speech failed: {cause}"));
    }
    let encoded = reply
        .get("audio_base64")
        .and_then(Value::as_str)
        .ok_or_else(|| "audio speech reply carries no audio".to_string())?;
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| "audio speech reply carries no valid audio".to_string())?;
    if bytes.is_empty() {
        return Err("audio speech reply carries no audio".to_string());
    }
    let content_type = reply
        .get("content_type")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| speech_content_type(format))
        .to_string();
    Ok(SpeechAudio {
        bytes,
        content_type,
    })
}

/// One queued gate waiter.
struct Waiter {
    tx: oneshot::Sender<()>,
}

/// The mutable gate state.
struct GateState {
    running: usize,
    queue: std::collections::VecDeque<Waiter>,
    next_start: Option<Instant>,
}

/// The background gate: one FIFO queue for the cleanup
/// operations nobody waits on (session rename, archive,
/// delete, and the orphan sweep closes among them),
/// drained by a bounded number of concurrent slots with
/// paced starts, so parallel cleanup and its retries
/// cannot amplify each other against the upstream rate
/// limit. A retry waits out its backoff outside the
/// queue, then re-enters at the tail like any new call.
/// The queue bound is high; past it a cleanup call fails
/// with the named overload error and the volatile
/// registry plus the orphan sweep still own the session.
/// FIFO is strict within the background class. Calls a
/// request waits on never enter this queue.
pub struct Gate {
    state: Mutex<GateState>,
    max_concurrency: usize,
    queue_bound: usize,
    pace: Duration,
}

impl Gate {
    pub fn new(max_concurrency: usize, queue_bound: usize, pace: Duration) -> Self {
        Gate {
            state: Mutex::new(GateState {
                running: 0,
                queue: std::collections::VecDeque::new(),
                next_start: None,
            }),
            max_concurrency: max_concurrency.max(1),
            queue_bound,
            pace,
        }
    }

    /// Reserve the next paced start instant.
    fn reserve_start(&self, state: &mut GateState) -> Instant {
        let now = Instant::now();
        let start = match state.next_start {
            Some(next) if next > now => next,
            _ => now,
        };
        state.next_start = Some(start + self.pace);
        start
    }

    /// Admit one call in FIFO order, queueing behind the
    /// cap within the bound. The permit releases on drop
    /// and admits the head of the queue.
    pub async fn acquire(self: &Arc<Self>) -> Result<Permit, String> {
        enum Admission {
            Now(Instant),
            Queued(oneshot::Receiver<()>),
        }
        let admission = {
            let mut state = self.state.lock().unwrap();
            if state.running < self.max_concurrency && state.queue.is_empty() {
                state.running += 1;
                Admission::Now(self.reserve_start(&mut state))
            } else if state.queue.len() >= self.queue_bound {
                return Err(OVERLOAD_ERROR.to_string());
            } else {
                let (tx, rx) = oneshot::channel();
                state.queue.push_back(Waiter { tx });
                Admission::Queued(rx)
            }
        };
        let start = match admission {
            Admission::Now(start) => start,
            Admission::Queued(rx) => {
                // The release path counts this waiter as
                // running before it sends, so a closed
                // channel still means the slot is ours.
                let _ = rx.await;
                let mut state = self.state.lock().unwrap();
                self.reserve_start(&mut state)
            }
        };
        tokio::time::sleep_until(start.into()).await;
        Ok(Permit { gate: self.clone() })
    }

    /// Release one running call and admit waiters from
    /// the head of the queue while slots allow. A waiter
    /// that already gave up returns its slot to the pool.
    fn release(&self) {
        let mut state = self.state.lock().unwrap();
        state.running = state.running.saturating_sub(1);
        while state.running < self.max_concurrency {
            let Some(waiter) = state.queue.pop_front() else {
                break;
            };
            state.running += 1;
            if waiter.tx.send(()).is_err() {
                state.running -= 1;
            }
        }
    }
}

/// One admitted call slot. Dropping it admits the head
/// of the FIFO queue.
pub struct Permit {
    gate: Arc<Gate>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.gate.release();
    }
}

/// The generic client over the web and gadget adapters.
pub struct Client<G: Gadget> {
    pub config: Arc<Config>,
    pub gadget: Arc<G>,
    pub web: Option<Arc<WebChannel>>,
    /// The Noise gateway base; tests point it at a local fake.
    pub noise_gateway_url: String,
    /// The mark coalescing window; tests shorten it.
    pub mark_window: Duration,
    /// The delay before the first orphan sweep; tests
    /// shorten it.
    pub sweep_first_delay: Duration,
    /// The orphan sweep period; tests shorten it.
    pub sweep_interval: Duration,
    /// The media harvest history poll bound; tests
    /// shorten it.
    pub harvest_poll_bound: Duration,
    /// The media harvest history poll interval; tests
    /// shorten it.
    pub harvest_poll_interval: Duration,
    /// One `fs.read` page of the media harvest; tests
    /// shrink it to script multi-page reads.
    pub harvest_page_bytes: u64,
    /// The largest image the media harvest collects;
    /// tests shrink it to script the bound.
    pub harvest_max_image_bytes: usize,
    /// The largest video the media harvest collects;
    /// tests shrink it to script the bound.
    pub harvest_max_video_bytes: usize,
    /// The video harvest history poll interval; tests
    /// shorten it.
    pub video_poll_interval: Duration,
    /// One `fs.write` chunk of the media upload; tests
    /// shrink it to script multi-chunk staging.
    pub upload_chunk_bytes: usize,
    /// The shared retry backoff; tests shorten it.
    pub retry_backoff: ExponentialBuilder,
    /// The rate-limit backoff ceilings; tests shorten it.
    pub rate_limit_backoff: ExponentialBuilder,
    /// The background cleanup retry backoff; tests
    /// shorten it.
    pub background_retry_backoff: ExponentialBuilder,
    /// The background cleanup rate-limit ceilings; tests
    /// shorten it.
    pub background_rate_limit_backoff: ExponentialBuilder,
    /// The concurrency and pacing gate background cleanup
    /// rides. Foreground calls bypass it.
    pub gate: Arc<Gate>,
    /// The orphan age bound for registry entries; tests
    /// shorten it. Title discovery keeps the constant.
    pub orphan_age_bound: Duration,
    marks: Arc<Mutex<HashMap<String, MarkWindow>>>,
    volatiles: Arc<Mutex<HashMap<String, VolatileRecord>>>,
}

// Manual Clone: the derived one would demand G: Clone, but
// only the Arcs need cloning.
impl<G: Gadget> Clone for Client<G> {
    fn clone(&self) -> Self {
        Client {
            config: self.config.clone(),
            gadget: self.gadget.clone(),
            web: self.web.clone(),
            noise_gateway_url: self.noise_gateway_url.clone(),
            mark_window: self.mark_window,
            sweep_first_delay: self.sweep_first_delay,
            sweep_interval: self.sweep_interval,
            harvest_poll_bound: self.harvest_poll_bound,
            harvest_poll_interval: self.harvest_poll_interval,
            harvest_page_bytes: self.harvest_page_bytes,
            harvest_max_image_bytes: self.harvest_max_image_bytes,
            harvest_max_video_bytes: self.harvest_max_video_bytes,
            video_poll_interval: self.video_poll_interval,
            upload_chunk_bytes: self.upload_chunk_bytes,
            retry_backoff: self.retry_backoff,
            rate_limit_backoff: self.rate_limit_backoff,
            background_retry_backoff: self.background_retry_backoff,
            background_rate_limit_backoff: self.background_rate_limit_backoff,
            gate: self.gate.clone(),
            orphan_age_bound: self.orphan_age_bound,
            marks: self.marks.clone(),
            volatiles: self.volatiles.clone(),
        }
    }
}

impl<G: Gadget + 'static> Client<G> {
    pub fn new(config: Arc<Config>, gadget: Arc<G>) -> Self {
        // The credential owner derives at startup and refreshes
        // every 12 hours on its own task. Without a runtime
        // (unit tests of pure paths) the loop simply does not
        // spawn; web operations derive on demand instead.
        let web = WebChannel::from_config(&config);
        let runtime = tokio::runtime::Handle::try_current().is_ok();
        if let Some(channel) = &web
            && runtime
        {
            channel.spawn_refresh_loop();
        }
        let client = Client {
            config: config.clone(),
            gadget,
            web,
            noise_gateway_url: GATEWAY_NOISE_URL.to_string(),
            mark_window: MARK_WINDOW,
            sweep_first_delay: SWEEP_FIRST_DELAY,
            sweep_interval: SWEEP_INTERVAL,
            harvest_poll_bound: HARVEST_POLL_BOUND,
            harvest_poll_interval: HARVEST_POLL_INTERVAL,
            harvest_page_bytes: HARVEST_PAGE_BYTES,
            harvest_max_image_bytes: HARVEST_MAX_IMAGE_BYTES,
            harvest_max_video_bytes: HARVEST_MAX_VIDEO_BYTES,
            video_poll_interval: VIDEO_POLL_INTERVAL,
            upload_chunk_bytes: UPLOAD_CHUNK_BYTES,
            retry_backoff: RETRY_BACKOFF,
            rate_limit_backoff: RATE_LIMIT_BACKOFF,
            background_retry_backoff: BACKGROUND_RETRY_BACKOFF,
            background_rate_limit_backoff: BACKGROUND_RATE_LIMIT_BACKOFF,
            gate: Arc::new(Gate::new(
                config.client_max_concurrency,
                config.client_queue,
                config.client_pace,
            )),
            orphan_age_bound: ORPHAN_AGE_BOUND,
            marks: Arc::new(Mutex::new(HashMap::new())),
            volatiles: Arc::new(Mutex::new(HashMap::new())),
        };
        // The orphan sweep runs beside the refresh loop,
        // only with a web credential: without one there is
        // no list to read and no error repeats.
        if client.web.is_some() && runtime {
            client.spawn_orphan_sweep();
        }
        client
    }

    /// Whether the web adapter is configured. The gadget
    /// adapter is always a candidate: its absence surfaces
    /// as a transport failure and the next candidate serves.
    pub fn web_configured(&self) -> bool {
        self.web.is_some()
    }

    /// The web adapter client, when configured and buildable.
    fn noise_client(&self) -> Option<NoiseClient> {
        let channel = self.web.clone()?;
        NoiseClient::from_config(&self.config, channel)
            .map(|client| client.with_gateway_url(&self.noise_gateway_url))
    }

    /// Run one operation attempt under the shared retry
    /// policy: exponential backoff with jitter, repeating
    /// only the failures the operation retry class allows.
    /// Every Muse API call goes through here or through
    /// the streaming pre-first-byte path in `events`.
    async fn with_retry<T, F, Fut>(
        &self,
        operation: Operation,
        adapter: Adapter,
        mut call: F,
    ) -> Result<T, String>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<T, String>>,
    {
        let mut attempt = 1;
        // One delay iterator per policy; the failure class
        // of each attempt picks which one advances.
        let mut foreground = self.retry_backoff.build();
        let mut foreground_rate = self.rate_limit_backoff.build();
        let mut background = self.background_retry_backoff.build();
        let mut background_rate = self.background_rate_limit_backoff.build();
        loop {
            // Background cleanup rides the gate: the cap
            // and the pacing bound the load its retries can
            // add, and an overload answer fails at once,
            // never retries. A call a request waits on runs
            // direct and never queues behind cleanup.
            let permit = if operation.background() {
                match self.gate.acquire().await {
                    Ok(permit) => Some(permit),
                    Err(err) => {
                        log_failure(operation, adapter, &err);
                        return Err(err);
                    }
                }
            } else {
                None
            };
            let outcome = call().await;
            drop(permit);
            match outcome {
                Ok(value) => {
                    if attempt > 1 {
                        log(&format!(
                            "retry succeeded operation={} adapter={} attempt={attempt}",
                            operation.name(),
                            adapter.name()
                        ));
                    }
                    return Ok(value);
                }
                Err(err) => {
                    let delays = match (operation.background(), is_rate_limited(&err)) {
                        (true, true) => &mut background_rate,
                        (true, false) => &mut background,
                        (false, true) => &mut foreground_rate,
                        (false, false) => &mut foreground,
                    };
                    let Some(delay) = delays.next() else {
                        return Err(err);
                    };
                    if !retryable(operation, &err) {
                        return Err(err);
                    }
                    log(&format!(
                        "retry scheduled operation={} adapter={} attempt={} delay_ms={} error={err}",
                        operation.name(),
                        adapter.name(),
                        attempt + 1,
                        delay.as_millis()
                    ));
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
            }
        }
    }

    /// The turn send operation. The gadget candidate serves
    /// first; a transport failure logs and falls back to the
    /// web candidate. A rejected turn never falls back: the
    /// turn may already be delivered, and a second send
    /// would duplicate it. `wait_s` asks for the finished
    /// reply; without it the web candidate sends only. The
    /// reply keeps the gadget reply shape on both candidates.
    pub async fn send_turn(
        &self,
        prompt: String,
        session_id: Option<String>,
        wait_s: Option<u64>,
        image: Option<ImageInput>,
    ) -> Result<Value, String> {
        let gadget = self.gadget.clone();
        let ask = {
            let prompt = prompt.clone();
            let session_id = session_id.clone();
            let image = image.clone();
            move || {
                let gadget = gadget.clone();
                let prompt = prompt.clone();
                let session_id = session_id.clone();
                let image = image.clone();
                async move {
                    gadget
                        .ask(prompt, session_id, wait_s, image)
                        .await
                        .map_err(|err| err.to_string())
                }
            }
        };
        match self
            .with_retry(Operation::TurnSend, Adapter::Gadget, ask)
            .await
        {
            Ok(reply) => Ok(reply),
            Err(err) => {
                log_failure(Operation::TurnSend, Adapter::Gadget, &err);
                let Some(client) = self.noise_client() else {
                    return Err(err);
                };
                let web = self
                    .with_retry(Operation::TurnSend, Adapter::Web, || {
                        let client = client.clone();
                        let prompt = prompt.clone();
                        let session_id = session_id.clone();
                        let image = image.clone();
                        async move {
                            match wait_s {
                                Some(_) => client
                                    .stream_turn(session_id.as_deref(), &prompt, image.as_ref())
                                    .await
                                    .map(|text| json!({"ok": true, "reply": text})),
                                None => client
                                    .send_turn(session_id.as_deref(), &prompt, image.as_ref())
                                    .await
                                    .map(|()| json!({"ok": true})),
                            }
                        }
                    })
                    .await;
                match web {
                    Ok(reply) => Ok(reply),
                    Err(web_err) => {
                        log_failure(Operation::TurnSend, Adapter::Web, &web_err);
                        Err(web_err)
                    }
                }
            }
        }
    }

    /// Open the turn events operation on one adapter. The
    /// receiver yields normalized events and, for the gadget
    /// adapter, the final result line. `ready` is set once
    /// the subscription is live; `stop` ends it.
    pub fn events(
        &self,
        adapter: Adapter,
        session_id: Option<&str>,
        ready: Option<watch::Sender<bool>>,
        stop: Option<watch::Receiver<bool>>,
    ) -> Option<mpsc::UnboundedReceiver<Result<SocketItem, String>>> {
        if adapter == Adapter::Web && self.noise_client().is_none() {
            return None;
        }
        let (tx, out) = mpsc::unbounded_channel();
        let client = self.clone();
        let session_id = session_id.map(str::to_string);
        tokio::spawn(async move {
            // Pre-first-byte retry: a subscription that
            // fails before any item repeats on the shared
            // backoff. Once an item lands, failures pass
            // through untouched; the stream never replays.
            let mut attempt = 0;
            let mut foreground = client.retry_backoff.build();
            let mut foreground_rate = client.rate_limit_backoff.build();
            loop {
                // Turn events are foreground: the request
                // waits on them, so they never queue behind
                // background cleanup.
                let mut rx = match adapter {
                    Adapter::Gadget => {
                        let rx = client.gadget.listen(
                            session_id.as_deref(),
                            ready.clone(),
                            stop.clone(),
                        );
                        let (inner_tx, inner_rx) = mpsc::unbounded_channel();
                        tokio::spawn(async move {
                            let mut rx = rx;
                            while let Some(item) = rx.recv().await {
                                if inner_tx.send(item.map_err(|err| err.to_string())).is_err() {
                                    return;
                                }
                            }
                        });
                        inner_rx
                    }
                    Adapter::Web => {
                        let Some(noise) = client.noise_client() else {
                            return;
                        };
                        noise.subscribe(session_id.as_deref(), ready.clone(), stop.clone())
                    }
                };
                let mut delivered = false;
                let mut failure = None;
                while let Some(item) = rx.recv().await {
                    if !delivered && item.is_err() {
                        failure = item.err();
                        break;
                    }
                    delivered = true;
                    if tx.send(item).is_err() {
                        return;
                    }
                }
                let Some(err) = failure else { return };
                let delays = if is_rate_limited(&err) {
                    &mut foreground_rate
                } else {
                    &mut foreground
                };
                let Some(delay) = delays.next() else {
                    let _ = tx.send(Err(err));
                    return;
                };
                if !is_transient(&err) {
                    let _ = tx.send(Err(err));
                    return;
                }
                log(&format!(
                    "retry scheduled operation=turn_events adapter={} attempt={} delay_ms={} error={err}",
                    adapter.name(),
                    attempt + 2,
                    delay.as_millis()
                ));
                tokio::time::sleep(delay).await;
                attempt += 1;
            }
        });
        Some(out)
    }

    /// The legacy combined send-and-subscribe on the gadget
    /// adapter, for no-wait streaming turns. The receiver
    /// yields events and the final result line.
    pub fn legacy_stream(
        &self,
        prompt: &str,
        session_id: Option<&str>,
        image: Option<&ImageInput>,
    ) -> mpsc::UnboundedReceiver<Result<SocketItem, String>> {
        let (tx, out) = mpsc::unbounded_channel();
        let gadget = self.gadget.clone();
        let prompt = prompt.to_string();
        let session_id = session_id.map(str::to_string);
        let image = image.cloned();
        tokio::spawn(async move {
            // The combined send is foreground, like turn
            // events: it never queues behind cleanup.
            let mut rx = gadget.stream(&prompt, session_id.as_deref(), image.as_ref());
            while let Some(item) = rx.recv().await {
                if tx.send(item.map_err(|err| err.to_string())).is_err() {
                    return;
                }
            }
        });
        out
    }

    /// The cancel operation, fire-and-forget: the web
    /// candidate cancels the turn, the gadget candidate
    /// degrades to a local stop. The main session has no
    /// thread id the client can address, so only thread
    /// sessions cancel. A failure logs and never delays the
    /// disconnect handling.
    pub fn cancel(&self, session_id: Option<&str>) {
        let Some(thread_id) = session_id.map(str::to_string) else {
            return;
        };
        let Some(client) = self.noise_client() else {
            return;
        };
        let retry_client = self.clone();
        tokio::spawn(async move {
            let outcome = retry_client
                .with_retry(Operation::Cancel, Adapter::Web, || {
                    let client = client.clone();
                    let thread_id = thread_id.clone();
                    async move { client.cancel_turn(&thread_id).await }
                })
                .await;
            match outcome {
                Ok(true) => {}
                Ok(false) => {
                    log_failure(Operation::Cancel, Adapter::Web, "scope denied");
                }
                Err(err) => {
                    log_failure(Operation::Cancel, Adapter::Web, &err);
                }
            }
        });
    }

    /// The mark seen operation, best-effort and
    /// fire-and-forget. With a web credential the mark rides
    /// the Noise tunnel, coalesced per session; without one
    /// it sends the gadget socket op. A web failure never
    /// falls back to the gadget op (cycle 006). The main
    /// chat is never marked. `SHIM_AUTO_MARK_READ=false`
    /// disables marking entirely, before the adapter choice.
    pub fn mark_seen(&self, session_id: &Option<String>) {
        if !self.config.auto_mark_read {
            return;
        }
        let Some(thread_id) = session_id.clone() else {
            return;
        };
        if self.web.is_some() {
            let now = Instant::now();
            let trailing_delay = {
                let mut marks = self.marks.lock().unwrap();
                match marks.get_mut(&thread_id) {
                    None => {
                        marks.insert(
                            thread_id.clone(),
                            MarkWindow {
                                last: now,
                                trailing: false,
                            },
                        );
                        None
                    }
                    Some(window) if now.duration_since(window.last) >= self.mark_window => {
                        window.last = now;
                        window.trailing = false;
                        None
                    }
                    Some(window) if !window.trailing => {
                        window.trailing = true;
                        Some(window.last + self.mark_window - now)
                    }
                    Some(_) => return,
                }
            };
            match trailing_delay {
                None => self.spawn_mark(thread_id),
                Some(delay) => {
                    let client = self.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(delay).await;
                        if let Some(window) = client.marks.lock().unwrap().get_mut(&thread_id) {
                            window.last = Instant::now();
                            window.trailing = false;
                        }
                        client.spawn_mark(thread_id);
                    });
                }
            }
            return;
        }
        let gadget = self.gadget.clone();
        let retry_client = self.clone();
        tokio::spawn(async move {
            let outcome = retry_client
                .with_retry(Operation::MarkSeen, Adapter::Gadget, || {
                    let gadget = gadget.clone();
                    let thread_id = thread_id.clone();
                    async move {
                        gadget
                            .raw(json!({"op": "mark_seen", "thread_id": thread_id}))
                            .await
                            .map_err(|err| err.to_string())
                    }
                })
                .await;
            match outcome {
                Ok(value) if is_truthy(&value["ok"]) => {}
                Ok(value) => {
                    // The service answers in two shapes: validation
                    // and transport failures carry an "error" string,
                    // while a gateway reply carries "status" and
                    // "response" instead.
                    let cause = value
                        .get("error")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or_else(|| {
                            value
                                .get("status")
                                .and_then(Value::as_u64)
                                .map(|status| format!("status {status}"))
                        })
                        .unwrap_or_else(|| "unexpected reply".to_owned());
                    log(&format!(
                        "mark_seen failed session={thread_id} error={cause}"
                    ));
                }
                Err(err) => {
                    log(&format!("mark_seen failed session={thread_id} error={err}"));
                }
            }
        });
    }

    /// The audio speech operation. The gadget adapter is
    /// the only candidate: the speak route lives on the
    /// gadget service, and the text reaches no chat, so no
    /// session starts and the model choice changes nothing.
    /// `format` is the gadget format, `mp3` or `pcm16`.
    pub async fn speak(&self, text: &str, format: &str) -> Result<SpeechAudio, String> {
        let gadget = self.gadget.clone();
        let (text, format) = (text.to_string(), format.to_string());
        let reply = self
            .with_retry(Operation::AudioSpeech, Adapter::Gadget, || {
                let gadget = gadget.clone();
                let (text, format) = (text.clone(), format.clone());
                async move {
                    gadget
                        .raw(json!({"op": "speak", "text": text, "format": format}))
                        .await
                        .map_err(|err| err.to_string())
                }
            })
            .await
            .map_err(|err| {
                log_failure(Operation::AudioSpeech, Adapter::Gadget, &err);
                format!("audio speech failed: {err}")
            })?;
        let format = &format;
        decode_speech(&reply, format).inspect_err(|err| {
            log_failure(Operation::AudioSpeech, Adapter::Gadget, err);
        })
    }

    /// The media harvest operation. The web adapter is
    /// the only candidate: the history reference and the
    /// `fs.read` route both ride the tunnel, and the
    /// gadget credential cannot run either. Polls the
    /// session history until a media reference appears or
    /// the poll bound passes, then pages `fs.read` per
    /// reference, at most `limit` images. Every failure
    /// is named; an empty harvest is an error, never an
    /// empty success.
    pub async fn harvest_images(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<Vec<u8>>, String> {
        self.harvest_images_excluding(session_id, limit, &[]).await
    }

    /// The media harvest with an exclusion list: the
    /// staged reference paths of an edit never count as
    /// results, so a history carrying only the
    /// references polls to the bound and fails named.
    pub async fn harvest_images_excluding(
        &self,
        session_id: &str,
        limit: usize,
        exclude: &[String],
    ) -> Result<Vec<Vec<u8>>, String> {
        let client = self.lifecycle_client(Operation::MediaHarvest)?;
        let outcome = self.harvest_on(&client, session_id, limit, exclude).await;
        outcome.inspect_err(|err| {
            log_failure(Operation::MediaHarvest, Adapter::Web, err);
        })
    }

    /// The video harvest operation, on the media
    /// harvest registry row: the web adapter is the
    /// only candidate. Polls the session history until
    /// a video reference appears or the job deadline
    /// passes, then pages `fs.read` for the first
    /// reference, at most the video byte bound. The
    /// staged reference path never counts as a result.
    /// Every failure is named; an empty harvest is an
    /// error, never an empty success.
    pub async fn harvest_video(
        &self,
        session_id: &str,
        deadline: Instant,
        exclude: &[String],
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<(Vec<u8>, String), String> {
        let client = self.lifecycle_client(Operation::MediaHarvest)?;
        let outcome = self
            .harvest_video_on(&client, session_id, deadline, exclude, cancelled)
            .await;
        outcome.inspect_err(|err| {
            log_failure(Operation::MediaHarvest, Adapter::Web, err);
        })
    }

    async fn harvest_video_on(
        &self,
        client: &NoiseClient,
        session_id: &str,
        deadline: Instant,
        exclude: &[String],
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<(Vec<u8>, String), String> {
        let media = loop {
            if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("job deleted".to_string());
            }
            let history = self
                .with_retry(Operation::MediaHarvest, Adapter::Web, || {
                    let client = client.clone();
                    let session_id = session_id.to_string();
                    async move { client.history(Some(&session_id)).await }
                })
                .await;
            match history {
                Ok(Some(history)) => {
                    let found = video_refs(&history)
                        .into_iter()
                        .find(|media| !exclude.contains(&media.path));
                    if let Some(media) = found {
                        break media;
                    }
                }
                Ok(None) => {
                    return Err(
                        "web channel degraded: chat.history denied (status 401 or 403); \
                        the web token may be expired or lack scope"
                            .to_string(),
                    );
                }
                Err(err) => return Err(err),
            }
            if Instant::now() >= deadline {
                return Err("video request produced no video before the job deadline".to_string());
            }
            tokio::time::sleep(
                self.video_poll_interval
                    .min(deadline.saturating_duration_since(Instant::now())),
            )
            .await;
        };
        let mime = media.content_mime();
        let bytes = self
            .harvest_one_bounded(client, &media.path, self.harvest_max_video_bytes, "video")
            .await?;
        Ok((bytes, mime))
    }

    /// Whether the web adapter is configured, as the
    /// explicit missing-credential error when it is
    /// not. Surfaces that must fail before any record
    /// exists check here first.
    pub fn require_web(&self, operation: Operation) -> Result<(), String> {
        self.lifecycle_client(operation).map(|_| ())
    }

    async fn harvest_on(
        &self,
        client: &NoiseClient,
        session_id: &str,
        limit: usize,
        exclude: &[String],
    ) -> Result<Vec<Vec<u8>>, String> {
        let deadline = Instant::now() + self.harvest_poll_bound;
        let refs = loop {
            let history = self
                .with_retry(Operation::SessionDelete, Adapter::Web, || {
                    let client = client.clone();
                    let session_id = session_id.to_string();
                    async move { client.history(Some(&session_id)).await }
                })
                .await;
            match history {
                Ok(Some(history)) => {
                    let refs: Vec<_> = media_refs(&history)
                        .into_iter()
                        .filter(|media| !exclude.contains(&media.path))
                        .collect();
                    if !refs.is_empty() {
                        break refs;
                    }
                }
                Ok(None) => {
                    return Err(
                        "web channel degraded: chat.history denied (status 401 or 403); \
                        the web token may be expired or lack scope"
                            .to_string(),
                    );
                }
                Err(err) => return Err(err),
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "image request produced no image within {}s",
                    self.harvest_poll_bound.as_secs()
                ));
            }
            tokio::time::sleep(self.harvest_poll_interval).await;
        };
        let mut images = Vec::new();
        for media in refs.into_iter().take(limit) {
            images.push(self.harvest_one(client, &media.path).await?);
        }
        Ok(images)
    }

    /// Page one media reference through `fs.read` until
    /// `eof`, bounded per image. A page that makes no
    /// progress before `eof` fails named instead of
    /// looping.
    async fn harvest_one(&self, client: &NoiseClient, path: &str) -> Result<Vec<u8>, String> {
        self.harvest_one_bounded(client, path, self.harvest_max_image_bytes, "image")
            .await
    }

    async fn harvest_one_bounded(
        &self,
        client: &NoiseClient,
        path: &str,
        max_bytes: usize,
        noun: &str,
    ) -> Result<Vec<u8>, String> {
        let mut bytes: Vec<u8> = Vec::new();
        loop {
            let offset = bytes.len() as u64;
            let page = self
                .with_retry(Operation::MediaHarvest, Adapter::Web, || {
                    let client = client.clone();
                    let path = path.to_string();
                    async move { client.fs_read(&path, offset, self.harvest_page_bytes).await }
                })
                .await?;
            let page = decode_fs_page(&page)?;
            if page.bytes.is_empty() && !page.eof {
                return Err("media harvest page made no progress".to_string());
            }
            bytes.extend_from_slice(&page.bytes);
            if bytes.len() > max_bytes {
                return Err(format!("generated {noun} exceeds {max_bytes} bytes"));
            }
            if page.eof {
                break;
            }
        }
        if bytes.is_empty() {
            return Err(format!("media harvest returned no {noun} bytes"));
        }
        Ok(bytes)
    }

    /// The media upload operation. The web adapter is
    /// the only candidate: `fs.write`, `fs.stat`, and
    /// `fs.delete` ride the tunnel, and the gadget
    /// credential cannot run them. Stages one reference
    /// file under a unique per-request path in chunks,
    /// verifies the staged size, and returns the path.
    /// A failure deletes the partial file and names the
    /// cause; no turn sees a half-staged reference.
    pub async fn stage_reference(&self, bytes: &[u8], extension: &str) -> Result<String, String> {
        let client = self.lifecycle_client(Operation::MediaUpload)?;
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let path = format!(
            "workspace/user/files/.limen-edit-{}.{extension}",
            &suffix[..16]
        );
        let outcome = self.stage_on(&client, &path, bytes).await;
        if outcome.is_err() {
            let _ = self
                .with_retry(Operation::MediaHarvest, Adapter::Web, || {
                    let client = client.clone();
                    let path = path.clone();
                    async move { client.fs_delete(&path).await }
                })
                .await;
        }
        outcome.map(|()| path).inspect_err(|err| {
            log_failure(Operation::MediaUpload, Adapter::Web, err);
        })
    }

    async fn stage_on(&self, client: &NoiseClient, path: &str, bytes: &[u8]) -> Result<(), String> {
        let bodies = write_chunks(path, bytes, self.upload_chunk_bytes);
        let chunk_lens: Vec<usize> = if bytes.is_empty() {
            vec![0]
        } else {
            bytes
                .chunks(self.upload_chunk_bytes.max(1))
                .map(<[u8]>::len)
                .collect()
        };
        for (body, chunk_len) in bodies.into_iter().zip(chunk_lens) {
            let answer = self
                .with_retry(Operation::MediaUpload, Adapter::Web, || {
                    let client = client.clone();
                    let body = body.clone();
                    async move { client.fs_write(body).await }
                })
                .await?;
            if let Some(reported) = answer.get("bytes_written").and_then(Value::as_u64)
                && reported != chunk_len as u64
            {
                return Err(format!(
                    "media upload wrote {reported} bytes, expected {chunk_len}"
                ));
            }
        }
        let stat = self
            .with_retry(Operation::SessionDelete, Adapter::Web, || {
                let client = client.clone();
                let path = path.to_string();
                async move { client.fs_stat(&path).await }
            })
            .await?;
        let size = stat
            .get("size")
            .and_then(Value::as_u64)
            .ok_or_else(|| "media upload stat carries no size".to_string())?;
        if size != bytes.len() as u64 {
            return Err(format!(
                "media upload staged {size} bytes, expected {}",
                bytes.len()
            ));
        }
        Ok(())
    }

    /// Delete one staged reference file, best-effort: a
    /// failure logs in the registry shape and never
    /// replaces the answer.
    pub async fn delete_staged(&self, path: &str) {
        let outcome = match self.noise_client() {
            Some(client) => {
                self.with_retry(Operation::MediaHarvest, Adapter::Web, || {
                    let client = client.clone();
                    let path = path.to_string();
                    async move { client.fs_delete(&path).await.map(|_| ()) }
                })
                .await
            }
            None => Err(MISSING_WEB_CREDENTIAL.to_string()),
        };
        if let Err(err) = outcome {
            log_failure(Operation::MediaUpload, Adapter::Web, &err);
        }
    }

    /// The web adapter client for a lifecycle operation, or
    /// the explicit missing-credential error, logged in the
    /// registry shape. Lifecycle operations declare the web
    /// adapter as the only candidate.
    fn lifecycle_client(&self, operation: Operation) -> Result<NoiseClient, String> {
        match self.noise_client() {
            Some(client) => Ok(client),
            None => {
                log_failure(operation, Adapter::Web, MISSING_WEB_CREDENTIAL);
                Err(MISSING_WEB_CREDENTIAL.to_string())
            }
        }
    }

    /// Run one lifecycle operation on the web adapter,
    /// logging the failure line in the registry shape.
    async fn lifecycle_op<T, F, Fut>(&self, operation: Operation, mut call: F) -> Result<T, String>
    where
        F: FnMut(NoiseClient) -> Fut,
        Fut: std::future::Future<Output = Result<T, String>>,
    {
        let client = self.lifecycle_client(operation)?;
        self.with_retry(operation, Adapter::Web, || call(client.clone()))
            .await
            .inspect_err(|err| {
                log_failure(operation, Adapter::Web, err);
            })
    }

    /// The session start operation.
    pub async fn session_start(&self) -> Result<String, String> {
        self.lifecycle_op(Operation::SessionStart, |client| async move {
            client.session_start().await
        })
        .await
    }

    /// The session rename operation.
    pub async fn session_rename(&self, session_id: &str, title: &str) -> Result<(), String> {
        let (session_id, title) = (session_id.to_string(), title.to_string());
        self.lifecycle_op(Operation::SessionRename, |client| {
            let (session_id, title) = (session_id.clone(), title.clone());
            async move { client.session_rename(&session_id, &title).await }
        })
        .await
    }

    /// The session archive operation.
    pub async fn session_archive(&self, session_id: &str) -> Result<(), String> {
        let session_id = session_id.to_string();
        self.lifecycle_op(Operation::SessionArchive, |client| {
            let session_id = session_id.clone();
            async move { client.session_archive(&session_id).await }
        })
        .await
    }

    /// The session delete operation.
    pub async fn session_delete(&self, session_id: &str) -> Result<(), String> {
        let session_id = session_id.to_string();
        self.lifecycle_op(Operation::SessionDelete, |client| {
            let session_id = session_id.clone();
            async move { client.session_delete(&session_id).await }
        })
        .await
    }

    /// The session list operation.
    pub async fn sessions_list(&self) -> Result<Vec<SessionEntry>, String> {
        self.lifecycle_op(Operation::SessionsList, |client| async move {
            client.sessions_list().await
        })
        .await
    }

    /// Resolve a title model to its session: the most
    /// recently updated non-archived exact-title match, or
    /// a created and renamed session when no match exists.
    /// A duplicate choice logs one line.
    pub async fn resolve_title(&self, title: &str) -> Result<String, String> {
        let entries = self.sessions_list().await?;
        if let Some((entry, count)) = pick_title_match(&entries, title) {
            if count > 1 {
                log(&format!(
                    "title resolution picked the newest of {count} sessions with the title"
                ));
            }
            return Ok(entry.session_id.clone());
        }
        let session_id = self.session_start().await?;
        // The rename is background cleanup: the request
        // proceeds on the session id at once, and the
        // title lands when the queue drains. A rename that
        // finally fails archives the session, so no orphan
        // hides behind a title nobody can find; the next
        // request then creates a fresh one.
        let client = self.clone();
        let rename_id = session_id.clone();
        let title = title.to_string();
        tokio::spawn(async move {
            if client.session_rename(&rename_id, &title).await.is_err() {
                let _ = client.session_archive(&rename_id).await;
            }
        });
        Ok(session_id)
    }

    /// Record one volatile session at creation, before the
    /// rename: a rename that never lands leaves an untitled
    /// session only this registry can select for the sweep.
    fn register_volatile(&self, session_id: &str, model_name: &str, strategy: CloseStrategy) {
        self.volatiles.lock().unwrap().insert(
            session_id.to_string(),
            VolatileRecord {
                model: model_name.to_string(),
                strategy,
                created: Instant::now(),
            },
        );
    }

    /// Drop one registry entry on a confirmed close.
    fn forget_volatile(&self, session_id: &str) {
        self.volatiles.lock().unwrap().remove(session_id);
    }

    /// Create the volatile session for one request: start
    /// direct, register, then hand the rename to the
    /// background queue and return at once. The request
    /// never waits on the rename; the registry entry
    /// survives until a close confirms, so a session whose
    /// rename lands late or never still closes, and after
    /// a restart a landed title makes it discoverable.
    pub async fn create_volatile(
        &self,
        model_name: &str,
        strategy: CloseStrategy,
    ) -> Result<String, String> {
        self.create_titled(model_name, strategy, volatile_title(model_name))
            .await
    }

    /// Create the correlated session one Responses
    /// conversation reuses across turns. Creation is the
    /// volatile creation path with the Responses title:
    /// start direct, registry entry at once, rename in
    /// the background queue. The session stays live
    /// until delete or idle expiry closes it through
    /// `close_volatile`.
    pub async fn create_correlated(
        &self,
        model_name: &str,
        strategy: CloseStrategy,
    ) -> Result<String, String> {
        self.create_titled(model_name, strategy, responses_title(model_name))
            .await
    }

    /// Create the classifier session for one decision
    /// request. Creation is the volatile creation path
    /// with the decisions title and the delete strategy,
    /// whatever channel the model binds to and whatever
    /// close strategy it declares: the session holds
    /// the state, so deletion is the contract.
    pub async fn create_decisions(&self, model_name: &str) -> Result<String, String> {
        self.create_titled(
            model_name,
            CloseStrategy::Delete,
            decisions_title(model_name),
        )
        .await
    }

    async fn create_titled(
        &self,
        model_name: &str,
        strategy: CloseStrategy,
        title: String,
    ) -> Result<String, String> {
        let session_id = self.session_start().await?;
        self.register_volatile(&session_id, model_name, strategy);
        let client = self.clone();
        let rename_id = session_id.clone();
        tokio::spawn(async move {
            let _ = client.session_rename(&rename_id, &title).await;
        });
        Ok(session_id)
    }

    /// One close attempt per strategy.
    async fn attempt_close(&self, session_id: &str, strategy: CloseStrategy) -> Result<(), String> {
        match strategy {
            CloseStrategy::Archive => self.session_archive(session_id).await,
            CloseStrategy::Delete => self.session_delete(session_id).await,
        }
    }

    /// Close a volatile session per strategy on a
    /// background task: the close queues FIFO behind the
    /// other cleanup and retries patiently, so the
    /// response never waits on it and a rate-limit burst
    /// delays it instead of dropping it. The registry
    /// entry drops only on a confirmed close; a final
    /// failure leaves the session to the orphan sweep and
    /// never fails a completed reply.
    pub async fn close_volatile(&self, session_id: &str, strategy: CloseStrategy) {
        let client = self.clone();
        let session_id = session_id.to_string();
        tokio::spawn(async move {
            match client.attempt_close(&session_id, strategy).await {
                Ok(()) => {
                    client.forget_volatile(&session_id);
                    log(&format!(
                        "volatile session closed strategy={} session={session_id}",
                        strategy.name()
                    ));
                }
                Err(err) => log(&format!(
                    "volatile close failed strategy={} session={session_id} error={err}; orphan sweep owns it",
                    strategy.name()
                )),
            }
        });
    }

    /// The close strategy one orphan title resolves to:
    /// delete for a decisions title, always; else the
    /// declared volatile model the title names, else
    /// the global default.
    fn orphan_strategy(&self, title: &str) -> CloseStrategy {
        if title.starts_with(DECISIONS_TITLE_PREFIX) {
            return CloseStrategy::Delete;
        }
        let Some(model) = volatile_title_model(title) else {
            return self.config.volatile_strategy;
        };
        self.config
            .models
            .iter()
            .find(|decl| decl.name == model)
            .and_then(|decl| match decl.kind {
                ModelKind::Volatile(strategy) => Some(strategy),
                _ => None,
            })
            .unwrap_or(self.config.volatile_strategy)
    }

    /// One orphan sweep. Candidates come from two sources:
    /// registry entries older than the age bound, selected
    /// by id whatever title they carry, and title-prefix
    /// discovery for sessions that survived a restart. An
    /// untitled session in neither source is never touched.
    /// Registry entries the list no longer shows active are
    /// dropped. A transient close failure retries inline
    /// on the close backoff: the sweep already runs in the
    /// background. A list failure logs through the
    /// operation and ends the sweep; the next period
    /// retries.
    pub async fn sweep_orphans(&self) {
        let entries = match self.sessions_list().await {
            Ok(entries) => entries,
            Err(_) => return,
        };
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let mut orphans: Vec<(String, CloseStrategy)> = orphan_ids(&entries, now_ms)
            .into_iter()
            .map(|session_id| {
                let strategy = entries
                    .iter()
                    .find(|entry| entry.session_id == session_id)
                    .map(|entry| self.orphan_strategy(&entry.title))
                    .unwrap_or(self.config.volatile_strategy);
                (session_id, strategy)
            })
            .collect();
        let aged: Vec<(String, String, CloseStrategy)> = {
            let registry = self.volatiles.lock().unwrap();
            registry
                .iter()
                .filter(|(_, record)| record.created.elapsed() > self.orphan_age_bound)
                .map(|(session_id, record)| {
                    (session_id.clone(), record.model.clone(), record.strategy)
                })
                .collect()
        };
        for (session_id, model, strategy) in aged {
            match entries.iter().find(|entry| entry.session_id == session_id) {
                Some(entry) if !entry.archived => {
                    if let Some(slot) = orphans.iter_mut().find(|(id, _)| *id == session_id) {
                        slot.1 = strategy;
                    } else {
                        log(&format!(
                            "orphan sweep registry candidate session={session_id} model={model} strategy={}",
                            strategy.name()
                        ));
                        orphans.push((session_id, strategy));
                    }
                }
                _ => {
                    self.forget_volatile(&session_id);
                    log(&format!(
                        "volatile registry dropped session={session_id} model={model}; no longer active"
                    ));
                }
            }
        }
        for (session_id, strategy) in orphans {
            match self.attempt_close(&session_id, strategy).await {
                Ok(()) => {
                    self.forget_volatile(&session_id);
                    log(&format!(
                        "orphan sweep removed session={session_id} strategy={}",
                        strategy.name()
                    ));
                }
                Err(err) => log(&format!(
                    "orphan sweep failed session={session_id} strategy={} error={err}",
                    strategy.name()
                )),
            }
        }
    }

    /// Spawn the orphan sweep task: a first run after the
    /// startup delay, then one run per interval.
    fn spawn_orphan_sweep(&self) {
        let client = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(client.sweep_first_delay).await;
            loop {
                client.sweep_orphans().await;
                tokio::time::sleep(client.sweep_interval).await;
            }
        });
    }

    /// Send one tunnel mark on a detached task, under the
    /// shared retry policy. Every failure is logged and
    /// ignored: the mark never fails the turn.
    fn spawn_mark(&self, thread_id: String) {
        let client = self.clone();
        tokio::spawn(async move {
            let Some(noise) = client.noise_client() else {
                log(&format!(
                    "mark_seen failed session={thread_id} error=web client unavailable"
                ));
                return;
            };
            let outcome = client
                .with_retry(Operation::MarkSeen, Adapter::Web, || {
                    let noise = noise.clone();
                    let thread_id = thread_id.clone();
                    async move { noise.mark_seen(&thread_id).await }
                })
                .await;
            if let Err(err) = outcome {
                log(&format!("mark_seen failed session={thread_id} error={err}"));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapters(operation: Operation, main: bool) -> Vec<Adapter> {
        candidates(operation, main)
            .iter()
            .map(|candidate| candidate.adapter)
            .collect()
    }

    #[test]
    fn registry_orders_candidates_by_power() {
        assert_eq!(
            adapters(Operation::TurnSend, false),
            [Adapter::Gadget, Adapter::Web]
        );
        assert_eq!(
            adapters(Operation::TurnEvents, false),
            [Adapter::Web, Adapter::Gadget]
        );
        assert_eq!(
            adapters(Operation::TurnEvents, true),
            [Adapter::Gadget, Adapter::Web]
        );
        assert_eq!(adapters(Operation::History, false), [Adapter::Web]);
        assert_eq!(
            adapters(Operation::Cancel, false),
            [Adapter::Web, Adapter::Gadget]
        );
        assert_eq!(
            adapters(Operation::MarkSeen, false),
            [Adapter::Web, Adapter::Gadget]
        );
        for operation in [
            Operation::SessionStart,
            Operation::SessionRename,
            Operation::SessionArchive,
            Operation::SessionDelete,
            Operation::SessionsList,
        ] {
            assert_eq!(adapters(operation, false), [Adapter::Web]);
        }
        assert_eq!(adapters(Operation::AudioSpeech, false), [Adapter::Gadget]);
        assert_eq!(adapters(Operation::MediaHarvest, false), [Adapter::Web]);
        assert_eq!(adapters(Operation::MediaUpload, false), [Adapter::Web]);
    }

    #[test]
    fn registry_rows_declare_capability_and_degradation() {
        for spec in REGISTRY {
            assert!(!spec.candidates.is_empty(), "{}", spec.operation.name());
            assert!(!spec.degradation.is_empty(), "{}", spec.operation.name());
            for candidate in spec.candidates {
                assert!(!candidate.capability.is_empty());
            }
        }
        let operations: Vec<Operation> = REGISTRY.iter().map(|spec| spec.operation).collect();
        for operation in [
            Operation::TurnSend,
            Operation::TurnEvents,
            Operation::History,
            Operation::Cancel,
            Operation::MarkSeen,
            Operation::SessionStart,
            Operation::SessionRename,
            Operation::SessionArchive,
            Operation::SessionDelete,
            Operation::SessionsList,
            Operation::AudioSpeech,
            Operation::MediaHarvest,
            Operation::MediaUpload,
        ] {
            assert!(operations.contains(&operation), "{}", operation.name());
        }
    }

    #[test]
    fn failure_line_names_operation_adapter_cause() {
        assert_eq!(
            failure_line(Operation::TurnSend, Adapter::Gadget, "connection refused"),
            "turn_send failed adapter=gadget error=connection refused"
        );
        assert_eq!(
            failure_line(Operation::TurnEvents, Adapter::Web, "status 404"),
            "turn_events failed adapter=web error=status 404"
        );
    }

    #[test]
    fn docs_routing_table_matches_registry() {
        // FR-014: the credential capabilities matrix lists
        // exactly the registry operations, with turn events
        // split by session kind, plus the composed title,
        // volatile, and identity capabilities.
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/capabilities.md");
        let docs = std::fs::read_to_string(&path).unwrap();
        let routing = docs
            .split("## Routing")
            .nth(1)
            .expect("routing section")
            .split("\n## ")
            .next()
            .unwrap();
        let mut rows: Vec<String> = routing
            .lines()
            .filter(|line| line.starts_with("| "))
            .filter_map(|line| line.split('|').nth(1))
            .map(|cell| cell.trim().to_string())
            .filter(|cell| cell != "Operation" && !cell.starts_with("---"))
            .collect();
        rows.sort();
        let mut expected: Vec<String> = [
            Operation::TurnSend,
            Operation::TurnEvents,
            Operation::History,
            Operation::Cancel,
            Operation::MarkSeen,
            Operation::SessionStart,
            Operation::SessionRename,
            Operation::SessionArchive,
            Operation::SessionDelete,
            Operation::SessionsList,
            Operation::AudioSpeech,
            Operation::MediaHarvest,
            Operation::MediaUpload,
        ]
        .iter()
        .map(|operation| operation.doc_name())
        .filter(|name| *name != Operation::TurnEvents.doc_name())
        .map(str::to_string)
        .collect();
        expected.extend(
            [
                "Turn events (main session)",
                "Turn events (side session)",
                "Title resolution",
                "Volatile models",
                "Classifier decisions",
                "Identity and model discovery",
            ]
            .iter()
            .map(|name| name.to_string()),
        );
        expected.sort();
        assert_eq!(rows, expected);
    }

    fn entry(id: &str, title: &str, archived: bool, updated_at_ms: u64) -> SessionEntry {
        SessionEntry {
            session_id: id.to_string(),
            title: title.to_string(),
            archived,
            updated_at_ms,
        }
    }

    #[test]
    fn volatile_title_shape() {
        let title = volatile_title("scratch");
        assert!(title.starts_with("limen-volatile-scratch-"), "{title}");
        assert_eq!(title.len(), "limen-volatile-scratch-".len() + 8);
        assert_ne!(volatile_title("scratch"), volatile_title("scratch"));
        assert!(responses_title("scratch").starts_with("limen-responses-scratch-"));
        assert!(decisions_title("scratch").starts_with("limen-decisions-scratch-"));
    }

    #[test]
    fn pick_title_match_cases() {
        let entries = vec![
            entry("a", "work", false, 100),
            entry("b", "work", false, 300),
            entry("c", "work", true, 400),
            entry("d", "other", false, 500),
        ];
        let (picked, count) = pick_title_match(&entries, "work").unwrap();
        assert_eq!(picked.session_id, "b");
        assert_eq!(count, 2);
        assert!(pick_title_match(&entries, "missing").is_none());
        let archived_only = vec![entry("c", "work", true, 400)];
        assert!(pick_title_match(&archived_only, "work").is_none());
    }

    #[test]
    fn retry_classification_by_error() {
        // Transient classes retry for idempotent operations.
        for error in [
            "web session.delete failed with status 429",
            "noise tunnel refused with status 502",
            "noise tunnel refused with status 503",
            "noise tunnel refused with status 504",
            "web session.rename timed out",
            "Connection refused (os error 111)",
        ] {
            assert!(retryable(Operation::SessionDelete, error), "{error}");
            assert!(retryable(Operation::History, error), "{error}");
        }
        // Permanent classes never retry and surface at once.
        for error in [
            "web session.delete failed with status 400",
            "web session.delete failed with status 401",
            "web session.delete failed with status 403",
            "web session.delete failed with status 404",
            "web session.delete failed with status 409",
            "web session.delete failed with status 422",
            "web session.delete refused: read only",
            MISSING_WEB_CREDENTIAL,
        ] {
            assert!(!retryable(Operation::SessionDelete, error), "{error}");
            assert!(!retryable(Operation::TurnSend, error), "{error}");
        }
        // Duplicating operations retry only proven pre-send:
        // a 429 refusal and a connect failure repeat, a 502
        // or a timeout may have landed and never repeats.
        for operation in [
            Operation::TurnSend,
            Operation::SessionStart,
            Operation::MediaUpload,
        ] {
            assert!(retryable(operation, "noise tunnel refused with status 429"));
            assert!(retryable(operation, "Connection refused (os error 111)"));
            assert!(!retryable(
                operation,
                "noise tunnel refused with status 502"
            ));
            assert!(!retryable(operation, "web chat.stream timed out"));
        }
        // Turn events retry pre-first-byte in the events
        // path, never through the generic policy.
        assert!(!retryable(
            Operation::TurnEvents,
            "noise tunnel refused with status 502"
        ));
    }

    #[test]
    fn orphan_ids_cases() {
        let now = 10_000_000_000;
        let bound = ORPHAN_AGE_BOUND.as_millis() as u64;
        let entries = vec![
            entry(
                "old",
                "limen-volatile-scratch-aaaa1111",
                false,
                now - bound - 1,
            ),
            entry(
                "young",
                "limen-volatile-scratch-bbbb2222",
                false,
                now - 1000,
            ),
            entry("edge", "limen-volatile-work-cccc3333", false, now - bound),
            entry(
                "archived",
                "limen-volatile-scratch-dddd4444",
                true,
                now - bound - 1,
            ),
            entry("other", "work notes", false, now - bound - 1),
            entry(
                "correlated",
                "limen-responses-scratch-eeee5555",
                false,
                now - bound - 1,
            ),
            entry(
                "decisions",
                "limen-decisions-scratch-ffff6666",
                false,
                now - bound - 1,
            ),
        ];
        assert_eq!(
            orphan_ids(&entries, now),
            ["old", "correlated", "decisions"]
        );
    }

    #[test]
    fn close_transient_classification() {
        for error in [
            "web session.delete failed with status 429",
            "web session.archive failed with status 502",
            "web session.delete timed out",
            "connection reset by peer",
        ] {
            assert!(is_transient(error), "{error}");
        }
        for error in [
            "web session.delete failed with status 500",
            "web session.delete failed: refused",
            "web channel degraded: the gateway refused the tunnel",
            MISSING_WEB_CREDENTIAL,
        ] {
            assert!(!is_transient(error), "{error}");
        }
    }

    #[test]
    fn volatile_title_model_cases() {
        assert_eq!(
            volatile_title_model("limen-volatile-scratch-aaaa1111"),
            Some("scratch")
        );
        assert_eq!(
            volatile_title_model("limen-volatile-my_model-bbbb2222"),
            Some("my_model")
        );
        assert_eq!(
            volatile_title_model("limen-responses-my_model-bbbb2222"),
            Some("my_model")
        );
        assert_eq!(volatile_title_model("work notes"), None);
        assert_eq!(volatile_title_model("limen-volatile--aaaa1111"), None);
        assert_eq!(volatile_title_model("limen-volatile-scratch-short"), None);
    }

    #[test]
    fn decode_speech_success_and_content_type() {
        let reply = json!({
            "ok": true,
            "audio_base64": STANDARD.encode(b"audio-bytes"),
            "content_type": "audio/mpeg",
        });
        let audio = decode_speech(&reply, "mp3").unwrap();
        assert_eq!(audio.bytes, b"audio-bytes");
        assert_eq!(audio.content_type, "audio/mpeg");
        // No content type in the reply: the format names it.
        let bare = json!({"ok": true, "audio_base64": STANDARD.encode(b"pcm")});
        assert_eq!(
            decode_speech(&bare, "pcm16").unwrap().content_type,
            "audio/L16;rate=24000;channels=1"
        );
        assert_eq!(
            decode_speech(&bare, "mp3").unwrap().content_type,
            "audio/mpeg"
        );
    }

    #[test]
    fn decode_speech_named_errors() {
        let refused = json!({"ok": false, "status": 403, "error": "speak refused"});
        assert_eq!(
            decode_speech(&refused, "mp3").unwrap_err(),
            "audio speech failed: speak refused"
        );
        let status_only = json!({"ok": false, "status": 503});
        assert_eq!(
            decode_speech(&status_only, "mp3").unwrap_err(),
            "audio speech failed: status 503"
        );
        let bare = json!({"ok": false});
        assert_eq!(
            decode_speech(&bare, "mp3").unwrap_err(),
            "audio speech failed: unexpected reply"
        );
        let missing = json!({"ok": true});
        assert_eq!(
            decode_speech(&missing, "mp3").unwrap_err(),
            "audio speech reply carries no audio"
        );
        let empty = json!({"ok": true, "audio_base64": ""});
        assert_eq!(
            decode_speech(&empty, "mp3").unwrap_err(),
            "audio speech reply carries no audio"
        );
        let invalid = json!({"ok": true, "audio_base64": "not base64!"});
        assert_eq!(
            decode_speech(&invalid, "mp3").unwrap_err(),
            "audio speech reply carries no valid audio"
        );
    }

    #[tokio::test]
    async fn speak_rides_the_gadget_raw_op() {
        use crate::gadget::fake::{FakeGadget, io_error};
        let gadget = Arc::new(FakeGadget::new());
        gadget.raw_replies.lock().unwrap().push_back(Ok(json!({
            "ok": true,
            "audio_base64": STANDARD.encode(b"audio-bytes"),
            "content_type": "audio/mpeg",
        })));
        let mut client = Client::new(Arc::new(Config::test_default()), gadget.clone());
        client.retry_backoff = ExponentialBuilder::new()
            .with_min_delay(Duration::from_millis(1))
            .with_max_delay(Duration::from_millis(1))
            .with_max_times(4);
        let audio = client.speak("hello", "mp3").await.unwrap();
        assert_eq!(audio.bytes, b"audio-bytes");
        assert_eq!(
            gadget.raw_sent.lock().unwrap().as_slice(),
            [json!({"op": "speak", "text": "hello", "format": "mp3"})]
        );
        // A transport failure retries on the shared policy,
        // then surfaces named, never empty audio.
        for _ in 0..5 {
            gadget
                .raw_replies
                .lock()
                .unwrap()
                .push_back(Err(io_error("socket down")));
        }
        let err = client.speak("hello", "mp3").await.unwrap_err();
        assert!(err.starts_with("audio speech failed: "), "{err}");
    }
    #[tokio::test]
    async fn gate_fifo_order_under_concurrency() {
        let gate = Arc::new(Gate::new(1, 8, Duration::ZERO));
        let holder = gate.acquire().await.unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut tasks = Vec::new();
        for name in ["first", "second", "third"] {
            let gate = gate.clone();
            let order = order.clone();
            tasks.push(tokio::spawn(async move {
                let _permit = gate.acquire().await.unwrap();
                order.lock().unwrap().push(name);
            }));
            // Let each waiter enqueue before the next starts,
            // so the queue order is the spawn order.
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(holder);
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(
            order.lock().unwrap().as_slice(),
            ["first", "second", "third"]
        );
    }

    #[tokio::test]
    async fn gate_concurrency_cap_enforced() {
        let gate = Arc::new(Gate::new(2, 16, Duration::ZERO));
        let running = Arc::new(Mutex::new(0usize));
        let peak = Arc::new(Mutex::new(0usize));
        let mut tasks = Vec::new();
        for _ in 0..6 {
            let gate = gate.clone();
            let running = running.clone();
            let peak = peak.clone();
            tasks.push(tokio::spawn(async move {
                let _permit = gate.acquire().await.unwrap();
                {
                    let mut now = running.lock().unwrap();
                    *now += 1;
                    let mut top = peak.lock().unwrap();
                    *top = (*top).max(*now);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
                *running.lock().unwrap() -= 1;
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(*peak.lock().unwrap(), 2);
    }

    #[tokio::test]
    async fn gate_queue_bound_overload_error() {
        let gate = Arc::new(Gate::new(1, 1, Duration::ZERO));
        let _holder = gate.acquire().await.unwrap();
        let queued = {
            let gate = gate.clone();
            tokio::spawn(async move { gate.acquire().await.map(|_| ()) })
        };
        tokio::time::sleep(Duration::from_millis(10)).await;
        let err = gate.acquire().await.err().unwrap();
        assert_eq!(err, OVERLOAD_ERROR);
        assert!(!retryable(Operation::SessionDelete, &err));
        assert!(!retryable(Operation::TurnSend, &err));
        drop(_holder);
        queued.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn retry_reenters_queue_tail_after_backoff() {
        use crate::gadget::fake::FakeGadget;
        let gadget = Arc::new(FakeGadget::new());
        let mut client = Client::new(Arc::new(Config::test_default()), gadget);
        client.gate = Arc::new(Gate::new(1, 8, Duration::ZERO));
        // A long ceiling keeps the retry in its backoff
        // while fresh work runs; the test aborts it there.
        client.background_retry_backoff = ExponentialBuilder::new()
            .with_min_delay(Duration::from_secs(30))
            .with_max_delay(Duration::from_secs(30))
            .with_max_times(1);
        let order = Arc::new(Mutex::new(Vec::new()));
        let attempts = Arc::new(Mutex::new(0usize));
        let retrying = {
            let client = client.clone();
            let order = order.clone();
            let attempts = attempts.clone();
            tokio::spawn(async move {
                client
                    .with_retry(Operation::SessionDelete, Adapter::Web, || {
                        let order = order.clone();
                        let attempts = attempts.clone();
                        async move {
                            let mut count = attempts.lock().unwrap();
                            *count += 1;
                            if *count == 1 {
                                order.lock().unwrap().push("first attempt");
                                Err("noise tunnel refused with status 502".to_string())
                            } else {
                                order.lock().unwrap().push("retry");
                                Ok(())
                            }
                        }
                    })
                    .await
            })
        };
        // Wait for the first attempt to fail and enter its
        // backoff, then run fresh work: the backoff holds
        // no queue slot, so fresh work passes at once and
        // the retry re-enters at the tail afterwards.
        while order.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        client
            .with_retry(Operation::SessionDelete, Adapter::Web, || {
                let order = order.clone();
                async move {
                    order.lock().unwrap().push("fresh");
                    Ok(())
                }
            })
            .await
            .unwrap();
        assert_eq!(order.lock().unwrap().as_slice(), ["first attempt", "fresh"]);
        retrying.abort();
    }

    #[test]
    fn background_class_is_cleanup_only() {
        for operation in [
            Operation::SessionRename,
            Operation::SessionArchive,
            Operation::SessionDelete,
        ] {
            assert!(operation.background(), "{}", operation.name());
        }
        for operation in [
            Operation::TurnSend,
            Operation::TurnEvents,
            Operation::History,
            Operation::Cancel,
            Operation::MarkSeen,
            Operation::SessionStart,
            Operation::SessionsList,
            Operation::AudioSpeech,
            Operation::MediaHarvest,
            Operation::MediaUpload,
        ] {
            assert!(!operation.background(), "{}", operation.name());
        }
        // Background cleanup retries more patiently than
        // foreground calls on both policies.
        assert_eq!(BACKGROUND_RETRY_BACKOFF.build().count(), 10);
        assert_eq!(RETRY_BACKOFF.build().count(), 4);
        assert_eq!(BACKGROUND_RATE_LIMIT_BACKOFF.build().count(), 10);
        assert_eq!(RATE_LIMIT_BACKOFF.build().count(), 5);
    }

    #[tokio::test]
    async fn foreground_bypasses_full_background_queue() {
        use crate::gadget::fake::FakeGadget;
        let gadget = Arc::new(FakeGadget::new());
        let mut client = Client::new(Arc::new(Config::test_default()), gadget);
        // One background slot, no queue room: the holder
        // fills the background gate completely.
        client.gate = Arc::new(Gate::new(1, 0, Duration::ZERO));
        let _holder = client.gate.acquire().await.unwrap();
        // Every foreground class runs direct at once,
        // session start and turn send included.
        for operation in [
            Operation::TurnSend,
            Operation::SessionStart,
            Operation::History,
            Operation::AudioSpeech,
            Operation::MediaHarvest,
            Operation::MediaUpload,
        ] {
            let outcome = tokio::time::timeout(
                Duration::from_secs(1),
                client.with_retry(operation, Adapter::Web, || async { Ok(()) }),
            )
            .await
            .unwrap_or_else(|_| panic!("{} queued behind cleanup", operation.name()));
            outcome.unwrap();
        }
        // Background cleanup past the bound fails with the
        // named overload error, and only background does.
        for operation in [
            Operation::SessionRename,
            Operation::SessionArchive,
            Operation::SessionDelete,
        ] {
            let err = client
                .with_retry(operation, Adapter::Web, || async { Ok(()) })
                .await
                .unwrap_err();
            assert_eq!(err, OVERLOAD_ERROR);
        }
    }

    #[test]
    fn backoff_exponential_capped_jittered() {
        // Without jitter the library sequence doubles per
        // retry, monotonic, capped, then ends.
        let delays: Vec<Duration> = ExponentialBuilder::new()
            .with_min_delay(Duration::from_millis(250))
            .with_max_delay(Duration::from_secs(2))
            .with_max_times(6)
            .build()
            .collect();
        assert_eq!(
            delays,
            [
                Duration::from_millis(250),
                Duration::from_millis(500),
                Duration::from_secs(1),
                Duration::from_secs(2),
                Duration::from_secs(2),
                Duration::from_secs(2),
            ]
        );
        // The shipped policies jitter within bounds: each
        // delay at least its base ceiling, under twice the
        // cap, and the count matches the retry bound.
        for (policy, retries, cap) in [
            (RETRY_BACKOFF, 4, Duration::from_secs(4)),
            (RATE_LIMIT_BACKOFF, 5, Duration::from_secs(40)),
            (BACKGROUND_RETRY_BACKOFF, 10, Duration::from_secs(60)),
            (BACKGROUND_RATE_LIMIT_BACKOFF, 10, Duration::from_secs(60)),
        ] {
            let delays: Vec<Duration> = policy.build().collect();
            assert_eq!(delays.len(), retries);
            for delay in &delays {
                assert!(*delay < cap, "{delay:?}");
            }
        }
        // Background patience reaches minutes in total,
        // and the rate-limit base waits longer.
        let background_total: Duration = BACKGROUND_RETRY_BACKOFF.build().sum();
        assert!(background_total > Duration::from_secs(120));
        assert!(RATE_LIMIT_BACKOFF.build().next() > RETRY_BACKOFF.build().next());
        assert!(is_rate_limited("noise tunnel refused with status 429"));
        assert!(!is_rate_limited("noise tunnel refused with status 502"));
    }
}
