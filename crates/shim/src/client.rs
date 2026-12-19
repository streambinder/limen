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

use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

use crate::config::{Config, log};
use crate::gadget::{Gadget, SocketItem};
use crate::image::ImageInput;
use crate::json::is_truthy;
use crate::noise::{GATEWAY_NOISE_URL, NoiseClient};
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
        }
    }

    /// The operation name in the documentation routing
    /// table. The registry test checks the table lists
    /// exactly these names.
    pub fn doc_name(self) -> &'static str {
        match self {
            Operation::TurnSend => "Turn send",
            Operation::TurnEvents => "Turn events",
            Operation::History => "History",
            Operation::Cancel => "Cancel on disconnect",
            Operation::MarkSeen => "Mark seen",
        }
    }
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

/// Per-session mark state: when the last mark sent, and
/// whether a trailing mark is already scheduled.
struct MarkWindow {
    last: Instant,
    trailing: bool,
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
    marks: Arc<Mutex<HashMap<String, MarkWindow>>>,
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
            marks: self.marks.clone(),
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
        if let Some(channel) = &web
            && tokio::runtime::Handle::try_current().is_ok()
        {
            channel.spawn_refresh_loop();
        }
        Client {
            config,
            gadget,
            web,
            noise_gateway_url: GATEWAY_NOISE_URL.to_string(),
            mark_window: MARK_WINDOW,
            marks: Arc::new(Mutex::new(HashMap::new())),
        }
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
        match self
            .gadget
            .ask(prompt.clone(), session_id.clone(), wait_s, image.clone())
            .await
        {
            Ok(reply) => Ok(reply),
            Err(err) => {
                log_failure(Operation::TurnSend, Adapter::Gadget, &err.to_string());
                let Some(client) = self.noise_client() else {
                    return Err(err.to_string());
                };
                let web = match wait_s {
                    Some(_) => client
                        .stream_turn(session_id.as_deref(), &prompt, image.as_ref())
                        .await
                        .map(|text| json!({"ok": true, "reply": text})),
                    None => client
                        .send_turn(session_id.as_deref(), &prompt, image.as_ref())
                        .await
                        .map(|()| json!({"ok": true})),
                };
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
        match adapter {
            Adapter::Gadget => {
                let rx = self.gadget.listen(session_id, ready, stop);
                let (tx, out) = mpsc::unbounded_channel();
                tokio::spawn(async move {
                    let mut rx = rx;
                    while let Some(item) = rx.recv().await {
                        let mapped = item.map_err(|err| err.to_string());
                        if tx.send(mapped).is_err() {
                            return;
                        }
                    }
                });
                Some(out)
            }
            Adapter::Web => {
                let client = self.noise_client()?;
                Some(client.subscribe(session_id, ready, stop))
            }
        }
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
        let rx = self.gadget.stream(prompt, session_id, image);
        let (tx, out) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut rx = rx;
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
        tokio::spawn(async move {
            match client.cancel_turn(&thread_id).await {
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
        tokio::spawn(async move {
            match gadget
                .raw(json!({"op": "mark_seen", "thread_id": thread_id}))
                .await
            {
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

    /// Send one tunnel mark on a detached task. Every failure
    /// is logged and ignored: the mark never fails the turn.
    fn spawn_mark(&self, thread_id: String) {
        let client = self.noise_client();
        tokio::spawn(async move {
            match client {
                Some(client) => {
                    if let Err(err) = client.mark_seen(&thread_id).await {
                        log(&format!("mark_seen failed session={thread_id} error={err}"));
                    }
                }
                None => {
                    log(&format!(
                        "mark_seen failed session={thread_id} error=web client unavailable"
                    ));
                }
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
        // FR-014: the documentation routing table lists
        // exactly the registry operations.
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
        ]
        .iter()
        .map(|operation| operation.doc_name().to_string())
        .collect();
        expected.sort();
        assert_eq!(rows, expected);
    }
}
