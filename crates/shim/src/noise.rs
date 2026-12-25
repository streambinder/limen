//! Noise tunnel client (tier 2 of the web channel).
//!
//! The client opens the gateway tunnel from the muse-cli gateway
//! (`gateway.py` in `nikships/muse-cli`, read from the public
//! repository): `wss://hatch.metaaivm.com/v1/noise` with the
//! `vm_id` and the hatch token as query parameters, a Noise_XX
//! handshake with empty payloads, and protobuf envelopes
//! (`NoiseTransportFrame` outside, `ServiceRequest` /
//! `ServiceResponse` / `ServiceFrame` inside). The field numbers
//! below come from the `desc0.bin` / `desc1.bin` descriptors
//! shipped with that gateway. The chat routes ride the tunnel:
//! `chat.stream` and `chat.cancel` carry `noiseOnly: true` in
//! `routes.json`, so plain HTTPS cannot carry them. The seen
//! route (`POST /api/chat/{id}/seen`) is VM-local the same
//! way: the plain-HTTPS gateway answers 404 for it, proven
//! live in cycle 006, so `mark_seen` rides the tunnel too.
//!
//! The reply to a turn is collected by polling `chat.history`
//! over the tunnel, the same loop muse-cli uses: read the
//! newest history `seq` before the send, then poll until a
//! completed assistant event past that baseline appears. The
//! history route answers over the tunnel and 404s on plain
//! HTTPS, proven live in cycle 007 probes. A per-session
//! `chat.subscribe` over the tunnel delivers live deltas for
//! side chats, proven live in the same probes: the body is
//! NDJSON rows, filtered by session, with global rows mixed
//! in.
//!
//! `vm_id` resolution: the cookie derivation resolves it from
//! `GET /api/session` (see `webcred`); the configured
//! `SHIM_VM_ID` is an optional override for a hypothetical
//! multi-VM or multi-Muse user and is never required. The
//! token and the `vm_id` are read from the shared credential
//! cell at connect time, so a refresh swaps them without a
//! restart.
//!
//! One shape in this module is inferred, not proven live:
//! the image item of `chat.stream` (muse-cli never sends an
//! image: `cli.py`, `chat.py` and `bridge.py` send text items
//! only). The `chat.cancel` body, the per-session subscribe,
//! and the tunnel history are proven live (cycle 007 probes).
//! The rustls tunnel handshake is proven live too (cycle 006
//! deployment verdict).
//!
//! Degradation: the credential owner refreshes the token
//! every 12 hours; a dead cookie degrades the web channel
//! alone. Every method
//! below fails fast with a clear error instead of hanging: the
//! tunnel connect is a single attempt, the history poll has a
//! bounded timeout, and no method retries forever. A 401 or 403
//! is a scope denial: `cancel_turn` treats it as a best-effort
//! miss (`Ok(false)`), `stream_turn` reports it as a clear
//! degradation error. The log carries at most the operation,
//! the channel, and the status: never the token, the `vm_id`,
//! or any body.

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use prost::Message as ProstMessage;
use serde_json::{Value, json};
use snow::params::NoiseParams;
use snow::{Builder, TransportState};
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite};
use uuid::Uuid;

use crate::config::{Config, log};
use crate::gadget::SocketItem;
use crate::image::ImageInput;
use crate::webcred::WebChannel;

/// The gateway Noise endpoint. The `vm_id` and the hatch token
/// travel as query parameters, as in `gateway.py`.
pub const GATEWAY_NOISE_URL: &str = "wss://hatch.metaaivm.com/v1/noise";

/// The Noise pattern of the tunnel, as in `gateway.py`.
const NOISE_PATTERN: &str = "Noise_XX_25519_AESGCM_SHA256";

/// The `daemon` service id (`routes.json` leaves the service
/// unset for the chat routes, so the default applies).
const SERVICE_DAEMON: i32 = 0;

/// The handshake must finish within this time, as in
/// `gateway.py` (`timeout=20` on the handshake messages).
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);

/// The `chat.stream` send echo must arrive within this time;
/// a slow echo does not fail the turn, the history poll is
/// the source of truth. A `chat.cancel` exchange must finish
/// within this time.
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);

/// How often the reply poll re-reads `chat.history`, as in
/// muse-cli (`POLL = 1`).
const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// How long `stream_turn` waits for the reply, as in the
/// muse-cli send test (`WAIT_S = 120`).
const DEFAULT_REPLY_TIMEOUT: Duration = Duration::from_secs(120);

/// A Noise message carries at most 65535 bytes including the
/// 16-byte AEAD tag, so a transport frame payload stays well
/// below that limit (the frame encoding adds a few bytes).
const MAX_TRANSPORT_PAYLOAD: usize = 65_000;

/// A 401 or 403 means the credential lacks the scope: a
/// best-effort miss, not an error.
fn is_scope_denied(status: u16) -> bool {
    status == 401 || status == 403
}

/// Unwrap the gateway result envelope: a successful call
/// carries the payload under `result`, a refused call
/// carries `ok: false` with an `error`. A body without an
/// envelope passes through unchanged.
fn unwrap_result_envelope(operation: &str, value: Value) -> Result<Value, String> {
    if value.get("ok") == Some(&Value::Bool(false)) {
        let error = value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("no error detail");
        return Err(format!("web {operation} failed: {error}"));
    }
    match value.get("result") {
        Some(result) => Ok(result.clone()),
        None => Ok(value),
    }
}

/// Percent-encode a query value: only unreserved bytes pass
/// through unchanged.
const QUERY_VALUE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// The failure of a tunnel connect: a scope denial (the
/// gateway refused the upgrade with 401 or 403) is distinct
/// from any other failure, so callers can treat it as a
/// best-effort miss.
enum TunnelFailure {
    Denied,
    Failed(String),
}

// -- protobuf envelopes -------------------------------------------------
// Field numbers from `desc0.bin` (`ingress_rev_proxy`) and
// `desc1.bin` (`hatch.noise`) in muse-cli. The structs are
// written by hand; no codegen runs in this repository.

/// The outer frame: one Noise message carries one frame. A
/// payload larger than one message is split across frames
/// that share a `chunk_id` (`total_chunks` > 1, `chunk_index`
/// 0-based); only the joined payload parses.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct NoiseTransportFrame {
    #[prost(int64, tag = "1")]
    pub chunk_id: i64,
    #[prost(uint32, tag = "2")]
    pub chunk_index: u32,
    #[prost(uint32, tag = "3")]
    pub total_chunks: u32,
    #[prost(bytes, tag = "4")]
    pub payload: Vec<u8>,
}

/// The service envelope: the service id plus the serialized
/// `ServiceFrame`.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ServiceRequest {
    #[prost(enumeration = "ServiceType", tag = "1")]
    pub service: i32,
    #[prost(bytes, tag = "2")]
    pub payload: Vec<u8>,
}

/// The service response envelope: the serialized `ServiceFrame`.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ServiceResponse {
    #[prost(bytes, tag = "1")]
    pub payload: Vec<u8>,
}

/// One service call: a stream id plus one of request,
/// response, body chunk, or reset.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ServiceFrame {
    #[prost(int64, tag = "1")]
    pub stream_id: i64,
    #[prost(oneof = "service_frame::Kind", tags = "2, 3, 4, 5")]
    pub kind: Option<service_frame::Kind>,
}

pub mod service_frame {
    //! The oneof of `ServiceFrame`.

    /// The single kind carried by a `ServiceFrame`.
    #[derive(Clone, PartialEq, ::prost::Oneof)]
    pub enum Kind {
        #[prost(message, tag = "2")]
        Request(super::ApplicationRequest),
        #[prost(message, tag = "3")]
        Response(super::ApplicationResponse),
        #[prost(message, tag = "4")]
        BodyChunk(super::BodyChunk),
        #[prost(message, tag = "5")]
        Reset(super::Reset),
    }
}

/// The service ids, as in `gateway.py` (`SERVICE_IDS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum ServiceType {
    Daemon = 0,
    Sentinel = 1,
    Vault = 2,
    Authd = 3,
    SshAccess = 4,
    Yolk = 5,
}

/// One HTTP-style header inside an application request or
/// response.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Header {
    #[prost(string, tag = "1")]
    pub key: String,
    #[prost(string, tag = "2")]
    pub value: String,
}

/// The application request: verb, path, headers, body, and
/// whether the body ends here.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ApplicationRequest {
    #[prost(string, tag = "1")]
    pub verb: String,
    #[prost(string, tag = "2")]
    pub path: String,
    #[prost(message, repeated, tag = "3")]
    pub headers: Vec<Header>,
    #[prost(bytes, tag = "4")]
    pub body: Vec<u8>,
    #[prost(bool, tag = "5")]
    pub end_body: bool,
}

/// The application response: status, headers, body, and
/// whether the body ends here.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ApplicationResponse {
    #[prost(int32, tag = "1")]
    pub status: i32,
    #[prost(message, repeated, tag = "2")]
    pub headers: Vec<Header>,
    #[prost(bytes, tag = "3")]
    pub body: Vec<u8>,
    #[prost(bool, tag = "4")]
    pub end_body: bool,
}

/// One chunk of a response body, after the response head.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct BodyChunk {
    #[prost(bytes, tag = "1")]
    pub data: Vec<u8>,
    #[prost(bool, tag = "2")]
    pub end_body: bool,
}

/// A stream reset: the code and the reason.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Reset {
    #[prost(int32, tag = "1")]
    pub code: i32,
    #[prost(string, tag = "2")]
    pub reason: String,
}

// -- tunnel -------------------------------------------------------------

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// The outcome of one exchange: the status with the response
/// body, or a timeout while waiting for the response.
enum ExchangeOutcome {
    Completed(u16, Vec<u8>),
    TimedOut,
}

/// One open tunnel: the WebSocket, the Noise transport state,
/// the next stream id (streams start at 1, as in
/// `gateway.py`), and the reassembly buffers for chunked
/// payloads, keyed by `chunk_id`.
pub struct NoiseTunnel {
    ws: WsStream,
    noise: TransportState,
    next_stream: i64,
    chunks: HashMap<i64, HashMap<u32, Vec<u8>>>,
}

/// Join the chunks of one `chunk_id` in index order, `None`
/// while any chunk is still missing.
fn assemble_chunks(parts: &HashMap<u32, Vec<u8>>, total: u32) -> Option<Vec<u8>> {
    if !(0..total).all(|index| parts.contains_key(&index)) {
        return None;
    }
    let mut joined = Vec::new();
    for index in 0..total {
        if let Some(part) = parts.get(&index) {
            joined.extend_from_slice(part);
        }
    }
    Some(joined)
}

/// Read one WebSocket message, or fail when the tunnel closes
/// or the read times out. The message never carries the URL,
/// so no token can leak through the error.
async fn read_ws_message(
    ws: &mut WsStream,
    timeout: Duration,
) -> Result<tungstenite::Message, TunnelFailure> {
    let failure = |what: &str| TunnelFailure::Failed(format!("noise tunnel read failed: {what}"));
    match tokio::time::timeout(timeout, ws.next()).await {
        Ok(Some(Ok(message))) => Ok(message),
        Ok(Some(Err(err))) => Err(failure(&err.to_string())),
        Ok(None) => Err(failure("the gateway closed the tunnel")),
        Err(_) => Err(failure("timed out")),
    }
}

impl NoiseTunnel {
    /// Open the tunnel: the WebSocket upgrade, then the
    /// Noise_XX handshake with empty payloads, as in
    /// `gateway.py`. A 401 or 403 on the upgrade is a
    /// `Denied`; any other failure is a `Failed`.
    async fn connect(
        gateway_url: &str,
        vm_id: &str,
        token: &str,
    ) -> Result<NoiseTunnel, TunnelFailure> {
        // The URL carries the token: it is never logged and
        // never appears in an error.
        let url = format!(
            "{gateway_url}?vm_id={}&auth_token={}",
            utf8_percent_encode(vm_id, QUERY_VALUE),
            utf8_percent_encode(token, QUERY_VALUE)
        );
        let (mut ws, _) = connect_async(&url).await.map_err(|err| match &err {
            tungstenite::Error::Http(response) if is_scope_denied(response.status().as_u16()) => {
                TunnelFailure::Denied
            }
            tungstenite::Error::Http(response) => TunnelFailure::Failed(format!(
                "noise tunnel refused with status {}",
                response.status()
            )),
            _ => TunnelFailure::Failed(format!("noise tunnel connect failed: {err}")),
        })?;
        let params: NoiseParams = NOISE_PATTERN.parse().map_err(|err| {
            TunnelFailure::Failed(format!("noise pattern {NOISE_PATTERN:?} is invalid: {err}"))
        })?;
        let keypair = Builder::new(params.clone())
            .generate_keypair()
            .map_err(|err| {
                TunnelFailure::Failed(format!("noise keypair generation failed: {err}"))
            })?;
        let mut handshake = Builder::new(params)
            .local_private_key(&keypair.private)
            .map_err(|err| TunnelFailure::Failed(format!("noise keypair setup failed: {err}")))?
            .build_initiator()
            .map_err(|err| TunnelFailure::Failed(format!("noise handshake setup failed: {err}")))?;
        let mut buf = vec![0u8; 2048];
        let len = handshake
            .write_message(b"", &mut buf)
            .map_err(|err| TunnelFailure::Failed(format!("noise handshake write failed: {err}")))?;
        ws.send(tungstenite::Message::Binary(Bytes::copy_from_slice(
            &buf[..len],
        )))
        .await
        .map_err(|err| TunnelFailure::Failed(format!("noise handshake send failed: {err}")))?;
        let second = read_ws_message(&mut ws, HANDSHAKE_TIMEOUT).await?;
        let tungstenite::Message::Binary(second) = second else {
            return Err(TunnelFailure::Failed(
                "noise handshake expected a binary message".to_string(),
            ));
        };
        let mut payload = vec![0u8; 2048];
        handshake
            .read_message(&second, &mut payload)
            .map_err(|err| TunnelFailure::Failed(format!("noise handshake read failed: {err}")))?;
        let len = handshake
            .write_message(b"", &mut buf)
            .map_err(|err| TunnelFailure::Failed(format!("noise handshake write failed: {err}")))?;
        ws.send(tungstenite::Message::Binary(Bytes::copy_from_slice(
            &buf[..len],
        )))
        .await
        .map_err(|err| TunnelFailure::Failed(format!("noise handshake send failed: {err}")))?;
        if !handshake.is_handshake_finished() {
            return Err(TunnelFailure::Failed(
                "noise handshake did not finish".to_string(),
            ));
        }
        let noise = handshake
            .into_transport_mode()
            .map_err(|err| TunnelFailure::Failed(format!("noise transport setup failed: {err}")))?;
        Ok(NoiseTunnel {
            ws,
            noise,
            next_stream: 1,
            chunks: HashMap::new(),
        })
    }

    /// Close the tunnel with a Close frame, best-effort.
    pub async fn close(mut self) {
        let _ = self.ws.send(tungstenite::Message::Close(None)).await;
        let _ = self.ws.close(None).await;
    }

    /// Send one service frame, split across transport frames
    /// when the request is larger than one Noise message.
    async fn send_service_frame(&mut self, frame: &ServiceFrame) -> Result<(), String> {
        let request = ServiceRequest {
            service: SERVICE_DAEMON,
            payload: frame.encode_to_vec(),
        };
        let raw = request.encode_to_vec();
        let chunk_id = Uuid::new_v4().as_u128() as i64;
        let slices: Vec<&[u8]> = if raw.is_empty() {
            vec![&[][..]]
        } else {
            raw.chunks(MAX_TRANSPORT_PAYLOAD).collect()
        };
        let total = slices.len() as u32;
        for (index, slice) in slices.iter().enumerate() {
            let transport = NoiseTransportFrame {
                chunk_id,
                chunk_index: index as u32,
                total_chunks: total,
                payload: slice.to_vec(),
            };
            let plain = transport.encode_to_vec();
            let mut buf = vec![0u8; 65_535];
            let len = self
                .noise
                .write_message(&plain, &mut buf)
                .map_err(|err| format!("noise encrypt failed: {err}"))?;
            self.ws
                .send(tungstenite::Message::Binary(Bytes::copy_from_slice(
                    &buf[..len],
                )))
                .await
                .map_err(|err| format!("noise send failed: {err}"))?;
        }
        Ok(())
    }

    /// Read one service frame, reassembling chunked payloads
    /// by `chunk_id`, as in `gateway.py::_read_frame`.
    async fn read_service_frame(&mut self) -> Result<ServiceFrame, String> {
        let payload = loop {
            let message = self
                .ws
                .next()
                .await
                .ok_or("noise tunnel closed by the gateway")?
                .map_err(|err| format!("noise read failed: {err}"))?;
            let tungstenite::Message::Binary(data) = message else {
                continue;
            };
            let mut buf = vec![0u8; 65_535];
            let len = self
                .noise
                .read_message(&data, &mut buf)
                .map_err(|err| format!("noise decrypt failed: {err}"))?;
            let frame = NoiseTransportFrame::decode(&buf[..len])
                .map_err(|err| format!("noise frame is not protobuf: {err}"))?;
            let total = frame.total_chunks.max(1);
            if total == 1 {
                break frame.payload;
            }
            let parts = self.chunks.entry(frame.chunk_id).or_default();
            parts.insert(frame.chunk_index, frame.payload);
            let Some(joined) = assemble_chunks(parts, total) else {
                continue;
            };
            self.chunks.remove(&frame.chunk_id);
            break joined;
        };
        let response = ServiceResponse::decode(payload.as_slice())
            .map_err(|err| format!("noise response is not protobuf: {err}"))?;
        ServiceFrame::decode(response.payload.as_slice())
            .map_err(|err| format!("noise frame is not protobuf: {err}"))
    }

    /// Send one request frame and return its stream id,
    /// without reading the response: the subscription path
    /// reads the frames itself.
    async fn open_stream(
        &mut self,
        verb: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<i64, String> {
        let stream_id = self.next_stream;
        self.next_stream += 1;
        let raw = match &body {
            Some(body) => serde_json::to_vec(body)
                .map_err(|err| format!("noise request body is not JSON: {err}"))?,
            None => Vec::new(),
        };
        let mut headers = vec![Header {
            key: "x-request-id".to_string(),
            value: Uuid::new_v4().to_string(),
        }];
        if !raw.is_empty() {
            headers.push(Header {
                key: "content-type".to_string(),
                value: "application/json".to_string(),
            });
        }
        let frame = ServiceFrame {
            stream_id,
            kind: Some(service_frame::Kind::Request(ApplicationRequest {
                verb: verb.to_string(),
                path: path.to_string(),
                headers,
                body: raw,
                end_body: true,
            })),
        };
        self.send_service_frame(&frame).await?;
        Ok(stream_id)
    }

    /// Send one request and collect its response: the response
    /// head plus body chunks until `end_body`, skipping frames
    /// of other streams. A reset fails the exchange. The
    /// outcome is `TimedOut` when no response arrives within
    /// the timeout.
    async fn exchange(
        &mut self,
        verb: &str,
        path: &str,
        body: Option<Value>,
        timeout: Duration,
    ) -> Result<ExchangeOutcome, String> {
        let stream_id = self.next_stream;
        self.next_stream += 1;
        let raw = match &body {
            Some(body) => serde_json::to_vec(body)
                .map_err(|err| format!("noise request body is not JSON: {err}"))?,
            None => Vec::new(),
        };
        let mut headers = vec![Header {
            key: "x-request-id".to_string(),
            value: Uuid::new_v4().to_string(),
        }];
        if !raw.is_empty() {
            headers.push(Header {
                key: "content-type".to_string(),
                value: "application/json".to_string(),
            });
        }
        let request = ApplicationRequest {
            verb: verb.to_string(),
            path: path.to_string(),
            headers,
            body: raw,
            end_body: true,
        };
        let frame = ServiceFrame {
            stream_id,
            kind: Some(service_frame::Kind::Request(request)),
        };
        self.send_service_frame(&frame).await?;
        let deadline = Instant::now() + timeout;
        let mut status: Option<i32> = None;
        let mut body: Vec<u8> = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(ExchangeOutcome::TimedOut);
            }
            let frame = match tokio::time::timeout(remaining, self.read_service_frame()).await {
                Ok(Ok(frame)) => frame,
                Ok(Err(err)) => return Err(err),
                Err(_) => return Ok(ExchangeOutcome::TimedOut),
            };
            if frame.stream_id != stream_id {
                continue;
            }
            match frame.kind {
                Some(service_frame::Kind::Response(response)) => {
                    status = Some(response.status);
                    body.extend_from_slice(&response.body);
                    if response.end_body {
                        break;
                    }
                }
                Some(service_frame::Kind::BodyChunk(chunk)) => {
                    if status.is_none() {
                        continue;
                    }
                    body.extend_from_slice(&chunk.data);
                    if chunk.end_body {
                        break;
                    }
                }
                Some(service_frame::Kind::Reset(reset)) => {
                    return Err(format!(
                        "noise stream reset {}: {}",
                        reset.code, reset.reason
                    ));
                }
                _ => continue,
            }
        }
        let Some(status) = status else {
            return Err("noise exchange ended without a response".to_string());
        };
        let status = u16::try_from(status).unwrap_or(0);
        Ok(ExchangeOutcome::Completed(status, body))
    }
}

// -- client -------------------------------------------------------------

/// The newest `seq` in a history body, 0 when the history
/// carries no events.
fn max_seq(history: &Value) -> u64 {
    history
        .get("chat_events")
        .and_then(Value::as_array)
        .map(|events| {
            events
                .iter()
                .filter_map(|event| event.get("seq").and_then(Value::as_u64))
                .max()
                .unwrap_or(0)
        })
        .unwrap_or(0)
}

/// Whether one history event is the completed reply to the
/// sent turn: an assistant event past the baseline, with no
/// `reply_to_message_id` (a genuine reply, not a background
/// push), with text, and with a status. This mirrors
/// `is_reply` in muse-cli `cli.py` and the bypass kit.
fn is_reply(event: &Value, baseline: u64) -> bool {
    if event.get("event_name").and_then(Value::as_str) != Some("message.assistant") {
        return false;
    }
    if event.get("seq").and_then(Value::as_u64).unwrap_or(0) <= baseline {
        return false;
    }
    if event
        .get("reply_to_message_id")
        .is_some_and(|id| !id.is_null())
    {
        return false;
    }
    let Some(payload) = event.get("payload").and_then(Value::as_object) else {
        return false;
    };
    if payload
        .get("reply_to_message_id")
        .is_some_and(|id| !id.is_null())
    {
        return false;
    }
    let has_text = payload
        .get("display_text")
        .and_then(Value::as_str)
        .is_some_and(|text| !text.is_empty())
        || payload
            .get("content")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty());
    if !has_text {
        return false;
    }
    payload
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|status| !status.is_empty())
}

/// The text of the first completed reply past the baseline
/// in a history body, in `seq` order.
fn find_reply(history: &Value, baseline: u64) -> Option<String> {
    let events = history.get("chat_events")?.as_array()?;
    let mut ordered: Vec<&Value> = events.iter().collect();
    ordered.sort_by_key(|event| event.get("seq").and_then(Value::as_u64).unwrap_or(0));
    for event in ordered {
        if is_reply(event, baseline) {
            let payload = event.get("payload")?;
            let text = payload
                .get("display_text")
                .or_else(|| payload.get("content"))?
                .as_str()?;
            return Some(text.to_string());
        }
    }
    None
}

/// Normalize one subscription row to the event shape the
/// stream translator consumes, or `None` for a row of
/// another session or a global row with no event name. The
/// event name lives under `event_name`, `event`, or `type`;
/// the text under `payload.text`, `payload.display_text`,
/// `payload.content`, or the row `text`. A row that names
/// its session is filtered against the subscription target;
/// a row with no session passes only for the main chat.
fn normalize_row(row: &Value, target: Option<&str>) -> Option<Value> {
    let name = ["event_name", "event", "type"]
        .into_iter()
        .find_map(|key| row.get(key).and_then(Value::as_str))?;
    let payload = row.get("payload");
    let row_session = row.get("session_id").and_then(Value::as_str).or_else(|| {
        payload
            .and_then(|p| p.get("session_id"))
            .and_then(Value::as_str)
    });
    match (target, row_session) {
        (Some(target), Some(session)) if session != target => return None,
        (Some(_), None) if name.starts_with("sessions.") => return None,
        _ => {}
    }
    let text = [
        payload.and_then(|p| p.get("text")),
        payload.and_then(|p| p.get("display_text")),
        payload.and_then(|p| p.get("content")),
        row.get("text"),
    ]
    .into_iter()
    .find_map(|value| value.and_then(Value::as_str))
    .unwrap_or("");
    Some(json!({"event": name, "text": text}))
}

/// Sequence fields observed on accepted subscription rows.
/// The live probe of cycle 017 proved the field paths but
/// no replay after a cursor, so the shim only records a
/// per-subscription summary: a future mid-turn loss then
/// carries the cursor state needed to judge a resume
/// design. Row text never enters the summary.
#[derive(Debug, Default)]
struct SequenceSummary {
    rows: u64,
    delta_rows: u64,
    first_seq: Option<u64>,
    last_seq: Option<u64>,
    max_seq: Option<u64>,
    seq_regressions: u64,
    last_delta_seq: Option<u64>,
    max_delta_seq: Option<u64>,
    last_message_seq: Option<u64>,
    max_chat_event_seq: Option<u64>,
}

impl SequenceSummary {
    fn observe(&mut self, row: &Value, name: &str) {
        self.rows += 1;
        if let Some(seq) = row.get("seq").and_then(Value::as_u64) {
            if self.first_seq.is_none() {
                self.first_seq = Some(seq);
            }
            if self.last_seq.is_some_and(|last| seq <= last) {
                self.seq_regressions += 1;
            }
            self.last_seq = Some(seq);
            self.max_seq = Some(self.max_seq.map_or(seq, |max| max.max(seq)));
        }
        let payload = row.get("payload");
        if name.starts_with("delta.") {
            self.delta_rows += 1;
            if let Some(seq) = payload
                .and_then(|payload| payload.get("seq"))
                .and_then(Value::as_u64)
            {
                self.last_delta_seq = Some(seq);
                self.max_delta_seq = Some(self.max_delta_seq.map_or(seq, |max| max.max(seq)));
            }
            if let Some(seq) = payload
                .and_then(|payload| payload.get("message_seq"))
                .and_then(Value::as_u64)
            {
                self.last_message_seq = Some(seq);
            }
        }
        let chat_event_seq = payload
            .and_then(|payload| payload.get("chat_event_seq"))
            .and_then(Value::as_u64)
            .or_else(|| {
                payload
                    .and_then(|payload| payload.get("payload"))
                    .and_then(|nested| nested.get("chat_event_seq"))
                    .and_then(Value::as_u64)
            });
        if let Some(seq) = chat_event_seq {
            self.max_chat_event_seq = Some(self.max_chat_event_seq.map_or(seq, |max| max.max(seq)));
        }
    }

    fn log_line(&self) -> String {
        fn field(value: Option<u64>) -> String {
            value.map_or_else(|| "-".to_string(), |value| value.to_string())
        }
        format!(
            "noise subscribe sequences rows={} delta_rows={} seq_first={} seq_last={} \
             seq_max={} seq_regressions={} delta_seq_last={} delta_seq_max={} \
             message_seq_last={} chat_event_seq_max={}",
            self.rows,
            self.delta_rows,
            field(self.first_seq),
            field(self.last_seq),
            field(self.max_seq),
            self.seq_regressions,
            field(self.last_delta_seq),
            field(self.max_delta_seq),
            field(self.last_message_seq),
            field(self.max_chat_event_seq),
        )
    }
}

/// Forward every complete NDJSON row in `buffer` as a
/// normalized event. Returns false when the receiver is
/// gone. The translator emits nothing before the turn user
/// event; a web subscription may not carry one, so the
/// first delta start synthesizes it. The subscription opens
/// before the send, so the first delta start is the turn
/// the caller sent.
fn forward_rows(
    buffer: &mut Vec<u8>,
    target: Option<&str>,
    user_sent: &mut bool,
    sequences: &mut SequenceSummary,
    tx: &mpsc::UnboundedSender<Result<SocketItem, String>>,
) -> bool {
    while let Some(pos) = buffer.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = buffer.drain(..=pos).collect();
        let Ok(row) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let Some(event) = normalize_row(&row, target) else {
            continue;
        };
        let name = event.get("event").and_then(Value::as_str).unwrap_or("");
        sequences.observe(&row, name);
        if name == "message.user" {
            *user_sent = true;
        } else if name == "delta.message_start" && !*user_sent {
            *user_sent = true;
            if tx
                .send(Ok(SocketItem::Event(
                    json!({"event": "message.user", "text": ""}),
                )))
                .is_err()
            {
                return false;
            }
        }
        if tx.send(Ok(SocketItem::Event(event))).is_err() {
            return false;
        }
    }
    true
}

/// One entry of `sessions.list`: the fields title
/// resolution and the orphan sweep read. The list excludes
/// archived sessions; the flag stays for completeness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEntry {
    pub session_id: String,
    pub title: String,
    pub archived: bool,
    pub updated_at_ms: u64,
}

/// The Noise client: the shared web credential for the
/// tunnel URL token and `vm_id`, and the gateway base.
#[derive(Clone)]
pub struct NoiseClient {
    channel: Arc<WebChannel>,
    gateway_url: String,
    node_id: String,
    reply_timeout: Duration,
    exchange_timeout: Duration,
}

impl fmt::Debug for NoiseClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Credential values never appear in a debug rendering.
        f.debug_struct("NoiseClient")
            .field("gateway_url", &self.gateway_url)
            .finish_non_exhaustive()
    }
}

impl NoiseClient {
    /// Build a client on the shared credential. The gateway
    /// base is the shared `hatch.metaaivm.com` endpoint; tests
    /// point it at a local fake.
    pub fn new(channel: Arc<WebChannel>) -> NoiseClient {
        let node_id = Uuid::new_v4().as_simple().to_string();
        NoiseClient {
            channel,
            gateway_url: GATEWAY_NOISE_URL.to_string(),
            node_id: node_id[..16].to_string(),
            reply_timeout: DEFAULT_REPLY_TIMEOUT,
            exchange_timeout: EXCHANGE_TIMEOUT,
        }
    }

    /// Point the tunnel at another gateway base. Tests use a
    /// local fake; production uses the shared endpoint.
    pub fn with_gateway_url(mut self, url: &str) -> NoiseClient {
        self.gateway_url = url.to_string();
        self
    }

    /// Wait at most this long for the reply in `stream_turn`.
    pub fn with_reply_timeout(mut self, timeout: Duration) -> NoiseClient {
        self.reply_timeout = timeout;
        self
    }

    /// Wait at most this long for one tunnel exchange (the
    /// `chat.stream` echo or a `chat.cancel` response).
    pub fn with_exchange_timeout(mut self, timeout: Duration) -> NoiseClient {
        self.exchange_timeout = timeout;
        self
    }

    /// Build a client from the configuration and the shared
    /// credential, `None` when the configured web base is
    /// not a URL: a misconfigured web adapter degrades
    /// visibly instead of failing every operation later.
    pub fn from_config(config: &Config, channel: Arc<WebChannel>) -> Option<NoiseClient> {
        if config
            .web_api_base
            .trim_end_matches('/')
            .parse::<hyper::Uri>()
            .is_err()
        {
            log("web client disabled: web base is not a URL");
            return None;
        }
        Some(NoiseClient::new(channel))
    }

    /// Open the tunnel for one call. The token and the VM id
    /// are read from the credential cell at connect time; a
    /// missing credential degrades the call, never hangs it.
    async fn connect(&self) -> Result<NoiseTunnel, TunnelFailure> {
        let Some(token) = self.channel.ensure_token().await else {
            return Err(TunnelFailure::Failed(
                "web channel degraded: no derived web token".to_string(),
            ));
        };
        let Some(vm_id) = self.channel.vm_id() else {
            return Err(TunnelFailure::Failed(
                "web channel degraded: no VM id derived".to_string(),
            ));
        };
        NoiseTunnel::connect(&self.gateway_url, &vm_id, &token).await
    }

    /// Read `chat.history` over the tunnel: the history
    /// operation of the web adapter. The session scope is
    /// the proven probe shape; no session reads the main
    /// chat. A 401 or 403 is a best-effort miss (`Ok(None)`);
    /// any other failure is an error.
    pub async fn history(&self, thread_id: Option<&str>) -> Result<Option<Value>, String> {
        let mut tunnel = match self.connect().await {
            Ok(tunnel) => tunnel,
            Err(TunnelFailure::Denied) => return Ok(None),
            Err(TunnelFailure::Failed(err)) => return Err(err),
        };
        let path = match thread_id {
            Some(thread_id) => {
                format!(
                    "/chat/history?session_id={}&limit=50",
                    utf8_percent_encode(thread_id, QUERY_VALUE)
                )
            }
            None => "/chat/history?limit=50".to_string(),
        };
        let outcome = tunnel
            .exchange("GET", &path, None, self.exchange_timeout)
            .await;
        tunnel.close().await;
        match outcome {
            Ok(ExchangeOutcome::Completed(status, body)) => {
                log(&format!("noise history status={status}"));
                if is_scope_denied(status) {
                    return Ok(None);
                }
                if !(200..300).contains(&status) {
                    return Err(format!("web chat.history failed with status {status}"));
                }
                let parsed = serde_json::from_slice(&body)
                    .map_err(|err| format!("web chat.history body is not JSON: {err}"))?;
                Ok(Some(parsed))
            }
            Ok(ExchangeOutcome::TimedOut) => Err("web chat.history timed out".to_string()),
            Err(err) => Err(err),
        }
    }

    /// The newest history `seq` of a thread: the baseline the
    /// reply must pass. A denied history fails fast: a
    /// baseline of 0 would return an old reply as the new
    /// answer, so the turn is never sent on a failed read.
    async fn baseline_seq(&self, thread_id: Option<&str>) -> Result<u64, String> {
        match self.history(thread_id).await {
            Ok(Some(body)) => Ok(max_seq(&body)),
            Ok(None) => Err(
                "web channel degraded: chat.history denied (status 401 or 403); \
                the web token may be expired or lack scope"
                    .to_string(),
            ),
            Err(err) => Err(err),
        }
    }

    /// Poll `chat.history` until the completed reply past the
    /// baseline arrives, or the reply timeout passes. A denied
    /// history fails fast with a clear error; a failed poll is
    /// transient and retries on the next poll. The wait is
    /// bounded: it never hangs.
    async fn wait_reply(&self, thread_id: Option<&str>, baseline: u64) -> Result<String, String> {
        let deadline = Instant::now() + self.reply_timeout;
        loop {
            match self.history(thread_id).await {
                Ok(Some(body)) => {
                    if let Some(text) = find_reply(&body, baseline) {
                        return Ok(text);
                    }
                }
                Ok(None) => {
                    return Err(
                        "web channel degraded: chat.history denied while waiting for the reply; \
                        the web token may be expired or lack scope"
                            .to_string(),
                    );
                }
                Err(_) => {}
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "no assistant reply within {}s for the thread",
                    self.reply_timeout.as_secs()
                ));
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// Send one turn through `chat.stream` over the tunnel,
    /// without collecting the reply. No session sends to the
    /// main chat. The image item shape is inferred, not
    /// proven live (see the module docs). A denied tunnel or
    /// a denied send fails fast with a clear error, never a
    /// hang. A slow send echo does not fail the turn: the
    /// history poll is the source of truth for wait turns.
    pub async fn send_turn(
        &self,
        thread_id: Option<&str>,
        text: &str,
        image: Option<&ImageInput>,
    ) -> Result<(), String> {
        let mut items = vec![json!({"type": "text", "text": text})];
        if let Some(image) = image {
            items.push(json!({
                "type": "image",
                "mime_type": image.mime_type,
                "data_base64": image.data_base64,
            }));
        }
        let mut body = json!({
            "items": items,
            "node_id": self.node_id,
            "capabilities": {},
        });
        if let Some(thread_id) = thread_id {
            body["session_id"] = json!(thread_id);
        }
        let mut tunnel = self.connect().await.map_err(|failure| match failure {
            TunnelFailure::Denied => {
                "web channel degraded: the gateway refused the tunnel (status 401 or 403); \
                the web token may be expired or lack scope"
                    .to_string()
            }
            TunnelFailure::Failed(err) => err,
        })?;
        let outcome = tunnel
            .exchange("POST", "/chat/stream", Some(body), self.exchange_timeout)
            .await;
        tunnel.close().await;
        match outcome {
            Ok(ExchangeOutcome::Completed(status, _)) => {
                if is_scope_denied(status) {
                    return Err(
                        "web channel degraded: chat.stream denied (status 401 or 403); \
                        the web token may be expired or lack scope"
                            .to_string(),
                    );
                }
                if !(200..300).contains(&status) {
                    return Err(format!("web chat.stream refused with status {status}"));
                }
                Ok(())
            }
            Ok(ExchangeOutcome::TimedOut) => {
                log("noise chat.stream echo timed out; polling history");
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    /// Send one turn through the web adapter and collect the
    /// reply by polling `chat.history`, mirroring the
    /// muse-cli collection loop.
    pub async fn stream_turn(
        &self,
        thread_id: Option<&str>,
        text: &str,
        image: Option<&ImageInput>,
    ) -> Result<String, String> {
        let baseline = self.baseline_seq(thread_id).await?;
        self.send_turn(thread_id, text, image).await?;
        self.wait_reply(thread_id, baseline).await
    }

    /// Open the per-session event subscription of the web
    /// adapter on a background task. `ready` is set once the
    /// subscription head answers success; a denied or
    /// unknown session delivers one error item instead, so
    /// the caller falls back before any byte reaches the
    /// client. Rows arrive as normalized events; `stop` ends
    /// the subscription and closes the tunnel.
    pub fn subscribe(
        &self,
        thread_id: Option<&str>,
        ready: Option<watch::Sender<bool>>,
        stop: Option<watch::Receiver<bool>>,
    ) -> mpsc::UnboundedReceiver<Result<SocketItem, String>> {
        let client = self.clone();
        let thread_id = thread_id.map(str::to_string);
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            client
                .subscribe_task(thread_id.as_deref(), ready, stop, tx)
                .await;
        });
        rx
    }

    async fn subscribe_task(
        &self,
        thread_id: Option<&str>,
        ready: Option<watch::Sender<bool>>,
        stop: Option<watch::Receiver<bool>>,
        tx: mpsc::UnboundedSender<Result<SocketItem, String>>,
    ) {
        let mut tunnel = match self.connect().await {
            Ok(tunnel) => tunnel,
            Err(TunnelFailure::Denied) => {
                let _ = tx.send(Err(
                    "web channel degraded: the gateway refused the tunnel (status 401 or 403)"
                        .to_string(),
                ));
                return;
            }
            Err(TunnelFailure::Failed(err)) => {
                let _ = tx.send(Err(err));
                return;
            }
        };
        let mut body = json!({"capabilities": ["delta_stream", "chat_cancel"]});
        if let Some(thread_id) = thread_id {
            body["session_id"] = json!(thread_id);
        }
        let stream_id = match tunnel
            .open_stream("POST", "/chat/subscribe", Some(body))
            .await
        {
            Ok(stream_id) => stream_id,
            Err(err) => {
                let _ = tx.send(Err(err));
                tunnel.close().await;
                return;
            }
        };
        let mut head_seen = false;
        let head_deadline = Instant::now() + self.exchange_timeout;
        let mut buffer: Vec<u8> = Vec::new();
        let mut user_sent = false;
        let mut sequences = SequenceSummary::default();
        loop {
            if !head_seen && Instant::now() >= head_deadline {
                let _ = tx.send(Err("web chat.subscribe timed out".to_string()));
                break;
            }
            if let Some(stop) = &stop
                && *stop.borrow()
            {
                break;
            }
            let frame =
                match tokio::time::timeout(Duration::from_millis(500), tunnel.read_service_frame())
                    .await
                {
                    Ok(Ok(frame)) => frame,
                    Ok(Err(err)) => {
                        if !head_seen {
                            let _ = tx.send(Err(err));
                        } else {
                            log(&format!("noise subscribe stream ended: {err}"));
                        }
                        break;
                    }
                    Err(_) => continue,
                };
            if frame.stream_id != stream_id {
                continue;
            }
            match frame.kind {
                Some(service_frame::Kind::Response(response)) => {
                    let status = u16::try_from(response.status).unwrap_or(0);
                    log(&format!("noise subscribe status={status}"));
                    if !(200..300).contains(&status) {
                        let _ = tx.send(Err(format!(
                            "web chat.subscribe refused with status {status}"
                        )));
                        break;
                    }
                    head_seen = true;
                    if let Some(ready) = &ready {
                        let _ = ready.send(true);
                    }
                    buffer.extend_from_slice(&response.body);
                    if !forward_rows(&mut buffer, thread_id, &mut user_sent, &mut sequences, &tx) {
                        break;
                    }
                    if response.end_body {
                        break;
                    }
                }
                Some(service_frame::Kind::BodyChunk(chunk)) => {
                    if !head_seen {
                        continue;
                    }
                    buffer.extend_from_slice(&chunk.data);
                    if !forward_rows(&mut buffer, thread_id, &mut user_sent, &mut sequences, &tx) {
                        break;
                    }
                    if chunk.end_body {
                        break;
                    }
                }
                Some(service_frame::Kind::Reset(reset)) => {
                    let err = format!("noise subscribe reset {}: {}", reset.code, reset.reason);
                    if !head_seen {
                        let _ = tx.send(Err(err));
                    } else {
                        log(&err);
                    }
                    break;
                }
                _ => continue,
            }
        }
        if head_seen {
            log(&sequences.log_line());
        }
        tunnel.close().await;
    }

    /// Cancel a turn through `chat.cancel` over the tunnel.
    /// A 401 or 403 is a best-effort miss and returns `false`,
    /// never an error. Any other failure is an error. The
    /// cancel body is the proven probe shape (cycle 007).
    pub async fn cancel_turn(&self, thread_id: &str) -> Result<bool, String> {
        let mut tunnel = match self.connect().await {
            Ok(tunnel) => tunnel,
            Err(TunnelFailure::Denied) => return Ok(false),
            Err(TunnelFailure::Failed(err)) => return Err(err),
        };
        let outcome = tunnel
            .exchange(
                "POST",
                "/chat/cancel",
                Some(json!({"session_id": thread_id})),
                self.exchange_timeout,
            )
            .await;
        tunnel.close().await;
        match outcome {
            Ok(ExchangeOutcome::Completed(status, _body)) => {
                if is_scope_denied(status) {
                    return Ok(false);
                }
                if !(200..300).contains(&status) {
                    return Err(format!("web chat.cancel failed with status {status}"));
                }
                Ok(true)
            }
            Ok(ExchangeOutcome::TimedOut) => Err("web chat.cancel timed out".to_string()),
            Err(err) => Err(err),
        }
    }

    /// Mark a thread seen through `chat.mark_seen` over the
    /// tunnel. The exchange carries no body, mirroring the
    /// reference client. A 401 or 403, on the upgrade or on
    /// the exchange, is a best-effort miss and returns
    /// `false`, never an error. Any other failure is an
    /// error. The outcome logs one line with the operation,
    /// the channel, and the status: the journal line is the
    /// live verdict of the route.
    pub async fn mark_seen(&self, thread_id: &str) -> Result<bool, String> {
        let mut tunnel = match self.connect().await {
            Ok(tunnel) => tunnel,
            Err(TunnelFailure::Denied) => {
                log("noise mark_seen status=denied");
                return Ok(false);
            }
            Err(TunnelFailure::Failed(err)) => return Err(err),
        };
        let outcome = tunnel
            .exchange(
                "POST",
                &format!("/api/chat/{thread_id}/seen"),
                None,
                self.exchange_timeout,
            )
            .await;
        tunnel.close().await;
        match outcome {
            Ok(ExchangeOutcome::Completed(status, _body)) => {
                log(&format!("noise mark_seen status={status}"));
                if is_scope_denied(status) {
                    return Ok(false);
                }
                if !(200..300).contains(&status) {
                    return Err(format!("web chat.mark_seen failed with status {status}"));
                }
                Ok(true)
            }
            Ok(ExchangeOutcome::TimedOut) => Err("web chat.mark_seen timed out".to_string()),
            Err(err) => Err(err),
        }
    }

    /// One session lifecycle call over the tunnel. Unlike
    /// the best-effort operations, a denied or refused call
    /// is an error: the caller asked for a session change
    /// and must know it did not happen. The routes and body
    /// shapes are the proven probe shapes (cycle 008).
    async fn lifecycle(
        &self,
        operation: &str,
        verb: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let mut tunnel = self.connect().await.map_err(|failure| match failure {
            TunnelFailure::Denied => format!(
                "web channel degraded: the gateway refused the tunnel for {operation} \
                (status 401 or 403); the web token may be expired or lack scope"
            ),
            TunnelFailure::Failed(err) => err,
        })?;
        let outcome = tunnel
            .exchange(verb, path, body, self.exchange_timeout)
            .await;
        tunnel.close().await;
        match outcome {
            Ok(ExchangeOutcome::Completed(status, body)) => {
                log(&format!("noise {operation} status={status}"));
                if !(200..300).contains(&status) {
                    return Err(format!("web {operation} failed with status {status}"));
                }
                if body.is_empty() {
                    return Ok(json!({}));
                }
                let value: Value = serde_json::from_slice(&body)
                    .map_err(|err| format!("web {operation} body is not JSON: {err}"))?;
                unwrap_result_envelope(operation, value)
            }
            Ok(ExchangeOutcome::TimedOut) => Err(format!("web {operation} timed out")),
            Err(err) => Err(err),
        }
    }

    /// Start a fresh side session through `session.start`.
    /// The server ignores a title on start; the caller
    /// renames after. Returns the new session id.
    pub async fn session_start(&self) -> Result<String, String> {
        let body = self
            .lifecycle(
                "session.start",
                "POST",
                "/session/start",
                Some(json!({
                    "method": "/api/session/start",
                    "params": {"origin": "fresh", "lifecycle": "persistent"},
                })),
            )
            .await?;
        body.get("session_id")
            .or_else(|| body.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "web session.start returned no session id".to_string())
    }

    /// Rename a session through `session.rename`. The body
    /// carries no `method` field, unlike the other session
    /// operations: the proven probe shape.
    pub async fn session_rename(&self, thread_id: &str, title: &str) -> Result<(), String> {
        self.lifecycle(
            "session.rename",
            "POST",
            "/session/rename",
            Some(json!({"session_id": thread_id, "title": title})),
        )
        .await?;
        Ok(())
    }

    /// Archive a session through `session.archive`. The
    /// archived session leaves `sessions.list`.
    pub async fn session_archive(&self, thread_id: &str) -> Result<(), String> {
        let body = self
            .lifecycle(
                "session.archive",
                "POST",
                "/session/archive",
                Some(json!({
                    "method": "/api/session/archive",
                    "session_id": thread_id,
                })),
            )
            .await?;
        if body.get("archived") == Some(&Value::Bool(false)) {
            return Err("web session.archive did not archive the session".to_string());
        }
        Ok(())
    }

    /// Delete a session through `session.delete`, active or
    /// archived. The deleted session leaves `sessions.list`.
    pub async fn session_delete(&self, thread_id: &str) -> Result<(), String> {
        let body = self
            .lifecycle(
                "session.delete",
                "POST",
                "/session/delete",
                Some(json!({
                    "method": "/api/session/delete",
                    "session_id": thread_id,
                })),
            )
            .await?;
        if body.get("deleted") == Some(&Value::Bool(false)) {
            return Err("web session.delete did not delete the session".to_string());
        }
        Ok(())
    }

    /// List sessions through `sessions.list`. The list
    /// excludes archived sessions. Entries without a session
    /// id are skipped; a missing title reads as empty and a
    /// missing update time as zero.
    pub async fn sessions_list(&self) -> Result<Vec<SessionEntry>, String> {
        let body = self
            .lifecycle("sessions.list", "GET", "/api/session/list", None)
            .await?;
        let sessions = body
            .get("sessions")
            .and_then(Value::as_array)
            .ok_or_else(|| "web sessions.list returned no sessions array".to_string())?;
        Ok(sessions
            .iter()
            .filter_map(|entry| {
                let session_id = entry.get("session_id")?.as_str()?.to_string();
                Some(SessionEntry {
                    session_id,
                    title: entry
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    archived: entry.get("archived") == Some(&Value::Bool(true)),
                    updated_at_ms: entry
                        .get("updated_at_ms")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                })
            })
            .collect())
    }

    /// Read one page of a generated media file through
    /// `fs.read`: the harvest route of the web adapter.
    /// The body shape is the proven probe shape (cycle
    /// 011): `{path, offset, len}` in, `data_base64` and
    /// `eof` out. The gadget credential cannot run it.
    pub async fn fs_read(&self, path: &str, offset: u64, len: u64) -> Result<Value, String> {
        self.lifecycle(
            "fs.read",
            "POST",
            "/fs/read",
            Some(json!({"path": path, "offset": offset, "len": len})),
        )
        .await
    }

    /// Write one chunk of a staged reference file
    /// through `fs.write`: the upload route of the web
    /// adapter. The body shape is the proven probe shape
    /// (cycle 012): every field but `offset` is required.
    /// The answer carries `bytes_written`.
    pub async fn fs_write(&self, body: Value) -> Result<Value, String> {
        self.lifecycle("fs.write", "POST", "/fs/write", Some(body))
            .await
    }

    /// Stat one staged reference file through `fs.stat`:
    /// the answer carries `size`, the staged size check.
    pub async fn fs_stat(&self, path: &str) -> Result<Value, String> {
        self.lifecycle("fs.stat", "POST", "/fs/stat", Some(json!({"path": path})))
            .await
    }

    /// Delete one staged reference file through
    /// `fs.delete`, never recursively.
    pub async fn fs_delete(&self, path: &str) -> Result<Value, String> {
        self.lifecycle(
            "fs.delete",
            "POST",
            "/fs/delete",
            Some(json!({"path": path, "recursive": false})),
        )
        .await
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use http_body_util::{BodyExt, Full};
    use hyper::StatusCode;
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use std::convert::Infallible;
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    const TEST_TOKEN: &str = "test-web-token";
    const VM_ID: &str = "test-vm-id";
    const THREAD_ID: &str = "12345678-1234-1234-1234-1234567890ab";

    /// One scripted HTTP answer per call: the call number
    /// (1-based) and the request path give a status and bytes.
    type HttpResponder = Arc<dyn Fn(usize, &str) -> (StatusCode, Vec<u8>) + Send + Sync>;

    /// One scripted Noise answer: the verb, the path, and the
    /// parsed JSON body give the frames the fake sends back.
    pub(crate) type NoiseResponder =
        Arc<dyn Fn(&str, &str, &Value) -> Vec<FakeFrame> + Send + Sync>;

    /// One frame the fake Noise server sends back.
    pub(crate) enum FakeFrame {
        /// A response head with the status, the body, and its
        /// `end_body` flag.
        Response(u16, Vec<u8>, bool),
        /// A body chunk with its `end_body` flag.
        Chunk(Vec<u8>, bool),
        /// A stream reset with its code and reason.
        Reset(i32, String),
        /// A bare Ping, to prove the client skips it.
        Ping,
        /// A response for another stream id, to prove the
        /// client skips it.
        ForeignResponse(u16, Vec<u8>),
    }

    // -- framing round-trips ---------------------------------------------
    // No captured handshake frame from the Python gateway is
    // available in this repository (the local kit holds no
    // capture), so no replay test exists: none is invented.
    // The fake Noise server below exercises the real handshake
    // (initiator against a `snow` responder) instead.

    #[test]
    fn transport_frame_round_trip() {
        let frame = NoiseTransportFrame {
            chunk_id: -42,
            chunk_index: 1,
            total_chunks: 3,
            payload: b"payload".to_vec(),
        };
        let decoded = NoiseTransportFrame::decode(frame.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded, frame);
    }

    #[test]
    fn service_request_round_trip() {
        let request = ServiceRequest {
            service: ServiceType::Daemon as i32,
            payload: b"frame".to_vec(),
        };
        let decoded = ServiceRequest::decode(request.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded, request);
        let response = ServiceResponse {
            payload: b"frame".to_vec(),
        };
        let decoded = ServiceResponse::decode(response.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded, response);
    }

    #[test]
    fn service_frame_round_trip() {
        let request = ServiceFrame {
            stream_id: 7,
            kind: Some(service_frame::Kind::Request(ApplicationRequest {
                verb: "POST".to_string(),
                path: "/chat/stream".to_string(),
                headers: vec![Header {
                    key: "x-request-id".to_string(),
                    value: "req-1".to_string(),
                }],
                body: b"{}".to_vec(),
                end_body: true,
            })),
        };
        let decoded = ServiceFrame::decode(request.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded, request);
        let response = ServiceFrame {
            stream_id: 7,
            kind: Some(service_frame::Kind::Response(ApplicationResponse {
                status: 200,
                headers: vec![],
                body: b"{}".to_vec(),
                end_body: true,
            })),
        };
        let decoded = ServiceFrame::decode(response.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded, response);
        let chunk = ServiceFrame {
            stream_id: 7,
            kind: Some(service_frame::Kind::BodyChunk(BodyChunk {
                data: b"more".to_vec(),
                end_body: true,
            })),
        };
        let decoded = ServiceFrame::decode(chunk.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded, chunk);
        let reset = ServiceFrame {
            stream_id: 7,
            kind: Some(service_frame::Kind::Reset(Reset {
                code: 1,
                reason: "cancelled".to_string(),
            })),
        };
        let decoded = ServiceFrame::decode(reset.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded, reset);
    }

    #[test]
    fn assemble_chunks_joins_in_order() {
        let parts = HashMap::from([
            (2u32, b"c".to_vec()),
            (0u32, b"a".to_vec()),
            (1u32, b"b".to_vec()),
        ]);
        assert_eq!(assemble_chunks(&parts, 3).unwrap(), b"abc".to_vec());
        assert!(assemble_chunks(&parts, 4).is_none());
        assert!(assemble_chunks(&HashMap::from([(0u32, b"a".to_vec())]), 2).is_none());
    }

    // -- reply detection ---------------------------------------------------

    fn event(seq: u64, name: &str, text: &str, status: Option<&str>) -> Value {
        let mut payload = json!({"display_text": text});
        if let Some(status) = status {
            payload["status"] = json!(status);
        }
        json!({"event_name": name, "seq": seq, "payload": payload})
    }

    #[test]
    fn is_reply_cases() {
        assert!(is_reply(
            &event(6, "message.assistant", "hi", Some("completed")),
            5
        ));
        assert!(!is_reply(
            &event(5, "message.assistant", "hi", Some("completed")),
            5
        ));
        assert!(!is_reply(
            &event(6, "message.user", "hi", Some("completed")),
            5
        ));
        assert!(!is_reply(&event(6, "message.assistant", "hi", None), 5));
        assert!(!is_reply(
            &event(6, "message.assistant", "", Some("completed")),
            5
        ));
        let mut replied = event(6, "message.assistant", "hi", Some("completed"));
        replied["reply_to_message_id"] = json!("msg-1");
        assert!(!is_reply(&replied, 5));
        let mut replied = event(6, "message.assistant", "hi", Some("completed"));
        replied["payload"]["reply_to_message_id"] = json!("msg-1");
        assert!(!is_reply(&replied, 5));
    }

    #[test]
    fn find_reply_picks_first_completed_past_baseline() {
        let history = json!({"chat_events": [
            event(6, "message.assistant", "draft", None),
            event(7, "message.assistant", "final", Some("completed")),
            event(8, "message.assistant", "later", Some("completed")),
        ]});
        assert_eq!(find_reply(&history, 5).unwrap(), "final");
        assert_eq!(find_reply(&history, 7).unwrap(), "later");
        assert!(find_reply(&history, 8).is_none());
        assert!(find_reply(&json!({"chat_events": []}), 0).is_none());
        assert!(find_reply(&json!({}), 0).is_none());
    }

    #[test]
    fn max_seq_cases() {
        assert_eq!(
            max_seq(
                &json!({"chat_events": [event(3, "message.user", "a", None), event(9, "message.assistant", "b", Some("completed"))]})
            ),
            9
        );
        assert_eq!(max_seq(&json!({"chat_events": []})), 0);
        assert_eq!(max_seq(&json!({})), 0);
    }

    #[test]
    fn query_value_encode_cases() {
        assert_eq!(
            utf8_percent_encode("vm-1_~.", QUERY_VALUE).to_string(),
            "vm-1_~."
        );
        assert_eq!(
            utf8_percent_encode("a b/c?d&e=f", QUERY_VALUE).to_string(),
            "a%20b%2Fc%3Fd%26e%3Df"
        );
    }

    #[test]
    fn debug_never_carries_credential() {
        let channel = WebChannel::for_test("https://example.test", TEST_TOKEN, Some(VM_ID));
        let client = NoiseClient::new(channel);
        let rendered = format!("{client:?}");
        assert!(!rendered.contains(TEST_TOKEN));
        assert!(!rendered.contains(VM_ID));
    }

    // -- fake HTTP server ---------------------------------------------------

    /// Serve one scripted response per call on a local port;
    /// every request path is recorded. The handler receives
    /// the 1-based call number and the path.
    async fn start_fake_http(respond: HttpResponder) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = paths.clone();
        let count = Arc::new(Mutex::new(0usize));
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let recorded = recorded.clone();
                let respond = respond.clone();
                let count = count.clone();
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let service = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                        let recorded = recorded.clone();
                        let respond = respond.clone();
                        let count = count.clone();
                        async move {
                            let path = req
                                .uri()
                                .path_and_query()
                                .map(|part| part.to_string())
                                .unwrap_or_default();
                            let _ = req.into_body().collect().await;
                            let mut n = count.lock().unwrap();
                            *n += 1;
                            let call = *n;
                            recorded.lock().unwrap().push(path.clone());
                            let (status, body) = respond(call, &path);
                            let response = hyper::Response::builder()
                                .status(status)
                                .header("Content-Type", "application/json")
                                .body(Full::new(Bytes::from(body)))
                                .unwrap();
                            Ok::<_, Infallible>(response)
                        }
                    });
                    let _ = http1::Builder::new().serve_connection(io, service).await;
                });
            }
        });
        (format!("http://{addr}"), paths)
    }

    fn fixed_http(status: StatusCode, body: Value) -> HttpResponder {
        let raw = serde_json::to_vec(&body).unwrap();
        Arc::new(move |_, _| (status, raw.clone()))
    }

    // -- fake Noise server ---------------------------------------------------

    #[derive(Debug, Clone)]
    pub(crate) struct RecordedNoiseRequest {
        pub(crate) verb: String,
        pub(crate) path: String,
        pub(crate) body: Value,
    }

    /// Serve one Noise tunnel on a local port, as a `snow`
    /// responder. Every application request is recorded; the
    /// responder closure answers with a status and a JSON
    /// body. Large responses are split across transport
    /// frames, so the client reassembly runs.
    pub(crate) async fn start_fake_noise(
        respond: NoiseResponder,
    ) -> (String, Arc<Mutex<Vec<RecordedNoiseRequest>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded: Arc<Mutex<Vec<RecordedNoiseRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded_task = recorded.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let respond = respond.clone();
                let recorded_task = recorded_task.clone();
                tokio::spawn(async move {
                    let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    let params: NoiseParams = NOISE_PATTERN.parse().unwrap();
                    let keypair = Builder::new(params.clone()).generate_keypair().unwrap();
                    let mut handshake = Builder::new(params)
                        .local_private_key(&keypair.private)
                        .unwrap()
                        .build_responder()
                        .unwrap();
                    let Some(Ok(tungstenite::Message::Binary(first))) = ws.next().await else {
                        return;
                    };
                    let mut buf = vec![0u8; 2048];
                    if handshake.read_message(&first, &mut buf).is_err() {
                        return;
                    }
                    let Ok(len) = handshake.write_message(b"", &mut buf) else {
                        return;
                    };
                    if ws
                        .send(tungstenite::Message::Binary(Bytes::copy_from_slice(
                            &buf[..len],
                        )))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    let Some(Ok(tungstenite::Message::Binary(third))) = ws.next().await else {
                        return;
                    };
                    if handshake.read_message(&third, &mut buf).is_err() {
                        return;
                    }
                    let Ok(mut noise) = handshake.into_transport_mode() else {
                        return;
                    };
                    let mut chunks: HashMap<i64, HashMap<u32, Vec<u8>>> = HashMap::new();
                    loop {
                        let Some(Ok(message)) = ws.next().await else {
                            return;
                        };
                        let tungstenite::Message::Binary(data) = message else {
                            continue;
                        };
                        let mut plain = vec![0u8; 65_535];
                        let Ok(len) = noise.read_message(&data, &mut plain) else {
                            return;
                        };
                        let Ok(frame) = NoiseTransportFrame::decode(&plain[..len]) else {
                            return;
                        };
                        let total = frame.total_chunks.max(1);
                        let payload = if total == 1 {
                            frame.payload
                        } else {
                            let parts = chunks.entry(frame.chunk_id).or_default();
                            parts.insert(frame.chunk_index, frame.payload);
                            let Some(joined) = assemble_chunks(parts, total) else {
                                continue;
                            };
                            chunks.remove(&frame.chunk_id);
                            joined
                        };
                        let Ok(request) = ServiceRequest::decode(payload.as_slice()) else {
                            return;
                        };
                        let Ok(service_frame) = ServiceFrame::decode(request.payload.as_slice())
                        else {
                            return;
                        };
                        let Some(service_frame::Kind::Request(app)) = service_frame.kind else {
                            continue;
                        };
                        let body: Value = if app.body.is_empty() {
                            Value::Null
                        } else {
                            serde_json::from_slice(&app.body).unwrap_or(Value::Null)
                        };
                        recorded_task.lock().unwrap().push(RecordedNoiseRequest {
                            verb: app.verb.clone(),
                            path: app.path.clone(),
                            body: body.clone(),
                        });
                        let frames = respond(&app.verb, &app.path, &body);
                        for frame in frames {
                            if let FakeFrame::Ping = frame {
                                let _ = ws.send(tungstenite::Message::Ping(Bytes::new())).await;
                                continue;
                            }
                            let service_frame = match frame {
                                FakeFrame::Response(status, body, end_body) => ServiceFrame {
                                    stream_id: service_frame.stream_id,
                                    kind: Some(service_frame::Kind::Response(
                                        ApplicationResponse {
                                            status: status as i32,
                                            headers: vec![],
                                            body,
                                            end_body,
                                        },
                                    )),
                                },
                                FakeFrame::Chunk(data, end_body) => ServiceFrame {
                                    stream_id: service_frame.stream_id,
                                    kind: Some(service_frame::Kind::BodyChunk(BodyChunk {
                                        data,
                                        end_body,
                                    })),
                                },
                                FakeFrame::Reset(code, reason) => ServiceFrame {
                                    stream_id: service_frame.stream_id,
                                    kind: Some(service_frame::Kind::Reset(Reset { code, reason })),
                                },
                                FakeFrame::ForeignResponse(status, body) => ServiceFrame {
                                    stream_id: service_frame.stream_id + 99,
                                    kind: Some(service_frame::Kind::Response(
                                        ApplicationResponse {
                                            status: status as i32,
                                            headers: vec![],
                                            body,
                                            end_body: true,
                                        },
                                    )),
                                },
                                FakeFrame::Ping => unreachable!(),
                            };
                            let response = ServiceResponse {
                                payload: service_frame.encode_to_vec(),
                            };
                            let raw = response.encode_to_vec();
                            let chunk_id = Uuid::new_v4().as_u128() as i64;
                            let slices: Vec<&[u8]> = if raw.is_empty() {
                                vec![&[][..]]
                            } else {
                                raw.chunks(60_000).collect()
                            };
                            let total = slices.len() as u32;
                            for (index, slice) in slices.iter().enumerate() {
                                let transport = NoiseTransportFrame {
                                    chunk_id,
                                    chunk_index: index as u32,
                                    total_chunks: total,
                                    payload: slice.to_vec(),
                                };
                                let plain = transport.encode_to_vec();
                                let mut out = vec![0u8; 65_535];
                                let Ok(len) = noise.write_message(&plain, &mut out) else {
                                    return;
                                };
                                if ws
                                    .send(tungstenite::Message::Binary(Bytes::copy_from_slice(
                                        &out[..len],
                                    )))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }
                        }
                    }
                });
            }
        });
        (format!("ws://{addr}/v1/noise"), recorded)
    }

    pub(crate) fn json_responder(status: u16, body: Value) -> NoiseResponder {
        let raw = serde_json::to_vec(&body).unwrap();
        Arc::new(move |_, _, _| vec![FakeFrame::Response(status, raw.clone(), true)])
    }

    /// A responder that answers nothing: the client waits
    /// for the exchange timeout.
    fn silent_responder() -> NoiseResponder {
        Arc::new(|_, _, _| vec![])
    }

    fn noise_client_for(gateway_url: &str) -> NoiseClient {
        let channel = WebChannel::for_test("https://example.test", TEST_TOKEN, Some(VM_ID));
        NoiseClient::new(channel)
            .with_gateway_url(gateway_url)
            .with_exchange_timeout(Duration::from_secs(5))
    }

    /// A tunnel responder for one web turn: `chat.history`
    /// answers the scripted bodies in order (the last one
    /// repeats), every other path answers the stream status.
    fn turn_responder(histories: Vec<(u16, Value)>, stream_status: u16) -> NoiseResponder {
        let count = Arc::new(Mutex::new(0usize));
        Arc::new(move |_, path, _| {
            if path.starts_with("/chat/history") {
                let mut n = count.lock().unwrap();
                let index = (*n).min(histories.len() - 1);
                *n += 1;
                let (status, body) = &histories[index];
                vec![FakeFrame::Response(
                    *status,
                    serde_json::to_vec(body).unwrap(),
                    true,
                )]
            } else {
                vec![FakeFrame::Response(
                    stream_status,
                    b"{\"ok\": true}".to_vec(),
                    true,
                )]
            }
        })
    }

    /// The standard turn: baseline history, then the reply.
    fn reply_turn_responder() -> NoiseResponder {
        turn_responder(vec![(200, baseline_history()), (200, reply_history())], 200)
    }

    fn baseline_history() -> Value {
        json!({"chat_events": [
            {"event_name": "message.user", "seq": 5,
             "payload": {"display_text": "hello", "status": "completed"}},
        ]})
    }

    fn reply_history() -> Value {
        json!({"chat_events": [
            {"event_name": "message.user", "seq": 5,
             "payload": {"display_text": "hello", "status": "completed"}},
            {"event_name": "message.assistant", "seq": 6,
             "payload": {"display_text": "the reply", "status": "completed"}},
        ]})
    }

    // -- cancel_turn ---------------------------------------------------------

    #[tokio::test]
    async fn cancel_turn_sends_post_with_session_id() {
        let (gateway_url, recorded) =
            start_fake_noise(json_responder(200, json!({"ok": true}))).await;
        let client = noise_client_for(&gateway_url);
        assert!(client.cancel_turn(THREAD_ID).await.unwrap());
        let request = recorded.lock().unwrap().first().unwrap().clone();
        assert_eq!(request.verb, "POST");
        assert_eq!(request.path, "/chat/cancel");
        assert_eq!(request.body, json!({"session_id": THREAD_ID}));
    }

    #[tokio::test]
    async fn cancel_turn_forbidden_is_a_miss_not_an_error() {
        let (gateway_url, _) =
            start_fake_noise(json_responder(403, json!({"error": "no scope"}))).await;
        let client = noise_client_for(&gateway_url);
        assert!(!client.cancel_turn(THREAD_ID).await.unwrap());
    }

    #[tokio::test]
    async fn cancel_turn_unauthorized_is_a_miss_not_an_error() {
        let (gateway_url, _) =
            start_fake_noise(json_responder(401, json!({"error": "no scope"}))).await;
        let client = noise_client_for(&gateway_url);
        assert!(!client.cancel_turn(THREAD_ID).await.unwrap());
    }

    #[tokio::test]
    async fn cancel_turn_other_status_is_an_error() {
        let (gateway_url, _) =
            start_fake_noise(json_responder(500, json!({"error": "boom"}))).await;
        let client = noise_client_for(&gateway_url);
        assert!(client.cancel_turn(THREAD_ID).await.is_err());
    }

    #[tokio::test]
    async fn cancel_turn_denied_upgrade_is_a_miss() {
        let (base, _) = start_fake_http(fixed_http(
            StatusCode::FORBIDDEN,
            json!({"error": "no scope"}),
        ))
        .await;
        let client = noise_client_for(&format!(
            "{}/v1/noise",
            base.replacen("http://", "ws://", 1)
        ));
        assert!(!client.cancel_turn(THREAD_ID).await.unwrap());
    }

    #[tokio::test]
    async fn cancel_turn_closed_port_is_an_error() {
        let client = noise_client_for("ws://127.0.0.1:9/v1/noise");
        assert!(client.cancel_turn(THREAD_ID).await.is_err());
    }

    // -- mark_seen -----------------------------------------------------------

    #[tokio::test]
    async fn mark_seen_sends_post_without_body() {
        let (gateway_url, recorded) =
            start_fake_noise(json_responder(200, json!({"ok": true}))).await;
        let client = noise_client_for(&gateway_url);
        assert!(client.mark_seen(THREAD_ID).await.unwrap());
        let request = recorded.lock().unwrap().first().unwrap().clone();
        assert_eq!(request.verb, "POST");
        assert_eq!(request.path, format!("/api/chat/{THREAD_ID}/seen"));
        assert_eq!(request.body, Value::Null);
    }

    #[tokio::test]
    async fn mark_seen_forbidden_is_a_miss_not_an_error() {
        let (gateway_url, _) =
            start_fake_noise(json_responder(403, json!({"error": "no scope"}))).await;
        let client = noise_client_for(&gateway_url);
        assert!(!client.mark_seen(THREAD_ID).await.unwrap());
    }

    #[tokio::test]
    async fn mark_seen_unauthorized_is_a_miss_not_an_error() {
        let (gateway_url, _) =
            start_fake_noise(json_responder(401, json!({"error": "no scope"}))).await;
        let client = noise_client_for(&gateway_url);
        assert!(!client.mark_seen(THREAD_ID).await.unwrap());
    }

    #[tokio::test]
    async fn mark_seen_other_status_is_an_error() {
        let (gateway_url, _) =
            start_fake_noise(json_responder(404, json!({"error": "no route"}))).await;
        let client = noise_client_for(&gateway_url);
        assert!(client.mark_seen(THREAD_ID).await.is_err());
    }

    #[tokio::test]
    async fn mark_seen_denied_upgrade_is_a_miss() {
        let (base, _) = start_fake_http(fixed_http(
            StatusCode::FORBIDDEN,
            json!({"error": "no scope"}),
        ))
        .await;
        let client = noise_client_for(&format!(
            "{}/v1/noise",
            base.replacen("http://", "ws://", 1)
        ));
        assert!(!client.mark_seen(THREAD_ID).await.unwrap());
    }

    #[tokio::test]
    async fn mark_seen_closed_port_is_an_error() {
        let client = noise_client_for("ws://127.0.0.1:9/v1/noise");
        assert!(client.mark_seen(THREAD_ID).await.is_err());
    }

    #[tokio::test]
    async fn mark_seen_times_out_on_silent_tunnel() {
        let (gateway_url, _) = start_fake_noise(silent_responder()).await;
        let client =
            noise_client_for(&gateway_url).with_exchange_timeout(Duration::from_millis(200));
        assert!(client.mark_seen(THREAD_ID).await.is_err());
    }

    // -- stream_turn ---------------------------------------------------------

    #[tokio::test]
    async fn stream_turn_sends_turn_and_collects_reply() {
        let (gateway_url, recorded) = start_fake_noise(reply_turn_responder()).await;
        let client = noise_client_for(&gateway_url);
        let reply = client
            .stream_turn(Some(THREAD_ID), "hello", None)
            .await
            .unwrap();
        assert_eq!(reply, "the reply");
        let requests = recorded.lock().unwrap().clone();
        let request = requests
            .iter()
            .find(|request| request.path == "/chat/stream")
            .unwrap()
            .clone();
        assert_eq!(request.verb, "POST");
        assert_eq!(request.path, "/chat/stream");
        assert_eq!(request.body["session_id"], json!(THREAD_ID));
        assert_eq!(
            request.body["items"][0],
            json!({"type": "text", "text": "hello"})
        );
        assert!(
            request.body["node_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
        );
        assert_eq!(request.body["capabilities"], json!({}));
        let history_paths: Vec<&str> = requests
            .iter()
            .map(|request| request.path.as_str())
            .filter(|path| path.starts_with("/chat/history"))
            .collect();
        assert!(history_paths.len() >= 2);
        assert!(
            history_paths
                .iter()
                .all(|path| path.starts_with(&format!("/chat/history?session_id={THREAD_ID}")))
        );
    }

    #[tokio::test]
    async fn stream_turn_sends_image_item() {
        let (gateway_url, recorded) = start_fake_noise(reply_turn_responder()).await;
        let client = noise_client_for(&gateway_url);
        let image = ImageInput {
            mime_type: "image/png".to_string(),
            data_base64: "aGk=".to_string(),
            filename: "image.png".to_string(),
        };
        let reply = client
            .stream_turn(Some(THREAD_ID), "look", Some(&image))
            .await
            .unwrap();
        assert_eq!(reply, "the reply");
        let request = recorded
            .lock()
            .unwrap()
            .iter()
            .find(|request| request.path == "/chat/stream")
            .unwrap()
            .clone();
        assert_eq!(
            request.body["items"][1],
            json!({"type": "image", "mime_type": "image/png", "data_base64": "aGk="})
        );
    }

    #[tokio::test]
    async fn stream_turn_denied_echo_fails_fast() {
        let (gateway_url, _) =
            start_fake_noise(turn_responder(vec![(200, baseline_history())], 403)).await;
        let client = noise_client_for(&gateway_url);
        let err = client
            .stream_turn(Some(THREAD_ID), "hello", None)
            .await
            .unwrap_err();
        assert!(err.contains("degraded"), "{err}");
    }

    #[tokio::test]
    async fn stream_turn_denied_history_fails_fast() {
        let (gateway_url, _) = start_fake_noise(turn_responder(
            vec![(403, json!({"error": "no scope"}))],
            200,
        ))
        .await;
        let client = noise_client_for(&gateway_url);
        let err = client
            .stream_turn(Some(THREAD_ID), "hello", None)
            .await
            .unwrap_err();
        assert!(err.contains("degraded"), "{err}");
    }

    #[tokio::test]
    async fn stream_turn_times_out_without_reply() {
        let (gateway_url, _) =
            start_fake_noise(turn_responder(vec![(200, json!({"chat_events": []}))], 200)).await;
        let client = noise_client_for(&gateway_url).with_reply_timeout(Duration::from_secs(2));
        let err = client
            .stream_turn(Some(THREAD_ID), "hello", None)
            .await
            .unwrap_err();
        assert!(err.contains("no assistant reply within 2s"), "{err}");
    }

    #[tokio::test]
    async fn stream_turn_sends_large_text_in_chunks() {
        let (gateway_url, recorded) = start_fake_noise(reply_turn_responder()).await;
        let client = noise_client_for(&gateway_url);
        let text = "x".repeat(200_000);
        let reply = client
            .stream_turn(Some(THREAD_ID), &text, None)
            .await
            .unwrap();
        assert_eq!(reply, "the reply");
        let request = recorded
            .lock()
            .unwrap()
            .iter()
            .find(|request| request.path == "/chat/stream")
            .unwrap()
            .clone();
        assert_eq!(
            request.body["items"][0]["text"].as_str().unwrap().len(),
            200_000
        );
    }

    #[tokio::test]
    async fn stream_turn_reads_large_chunked_echo() {
        let big = "y".repeat(100_000);
        let histories = [(200, baseline_history()), (200, reply_history())];
        let count = Arc::new(Mutex::new(0usize));
        let (gateway_url, _) = start_fake_noise(Arc::new(move |_, path, _| {
            if path.starts_with("/chat/history") {
                let mut n = count.lock().unwrap();
                let index = (*n).min(histories.len() - 1);
                *n += 1;
                vec![FakeFrame::Response(
                    200,
                    serde_json::to_vec(&histories[index].1).unwrap(),
                    true,
                )]
            } else {
                vec![FakeFrame::Response(
                    200,
                    serde_json::to_vec(&json!({"data": big})).unwrap(),
                    true,
                )]
            }
        }))
        .await;
        let client = noise_client_for(&gateway_url);
        let reply = client
            .stream_turn(Some(THREAD_ID), "hello", None)
            .await
            .unwrap();
        assert_eq!(reply, "the reply");
    }

    #[tokio::test]
    async fn stream_turn_denied_upgrade_fails_fast() {
        let (base, _) = start_fake_http(fixed_http(
            StatusCode::FORBIDDEN,
            json!({"error": "no scope"}),
        ))
        .await;
        let client = noise_client_for(&format!(
            "{}/v1/noise",
            base.replacen("http://", "ws://", 1)
        ));
        let err = client
            .stream_turn(Some(THREAD_ID), "hello", None)
            .await
            .unwrap_err();
        assert!(err.contains("degraded"), "{err}");
    }

    #[test]
    fn is_reply_without_payload_is_false() {
        assert!(!is_reply(
            &json!({"event_name": "message.assistant", "seq": 6}),
            5
        ));
    }

    #[test]
    fn find_reply_reads_content_when_no_display_text() {
        let history = json!({"chat_events": [
            {"event_name": "message.assistant", "seq": 6,
             "payload": {"content": "via content", "status": "completed"}},
        ]});
        assert_eq!(find_reply(&history, 5).unwrap(), "via content");
    }

    #[tokio::test]
    async fn cancel_turn_bad_gateway_upgrade_is_an_error() {
        let (base, _) = start_fake_http(fixed_http(
            StatusCode::BAD_GATEWAY,
            json!({"error": "asleep"}),
        ))
        .await;
        let client = noise_client_for(&format!(
            "{}/v1/noise",
            base.replacen("http://", "ws://", 1)
        ));
        let err = client.cancel_turn(THREAD_ID).await.unwrap_err();
        assert!(err.contains("refused with status 502"), "{err}");
    }

    #[tokio::test]
    async fn cancel_turn_times_out_on_silent_tunnel() {
        let (gateway_url, _) = start_fake_noise(silent_responder()).await;
        let client = noise_client_for(&gateway_url).with_exchange_timeout(Duration::from_secs(1));
        let err = client.cancel_turn(THREAD_ID).await.unwrap_err();
        assert!(err.contains("timed out"), "{err}");
    }

    #[tokio::test]
    async fn cancel_turn_reset_is_an_error() {
        let (gateway_url, _) = start_fake_noise(Arc::new(|_, _, _| {
            vec![FakeFrame::Reset(1, "cancelled".to_string())]
        }))
        .await;
        let client = noise_client_for(&gateway_url);
        let err = client.cancel_turn(THREAD_ID).await.unwrap_err();
        assert!(err.contains("reset 1: cancelled"), "{err}");
    }

    #[tokio::test]
    async fn stream_turn_collects_body_chunk_echo() {
        let histories = [baseline_history(), reply_history()];
        let count = Arc::new(Mutex::new(0usize));
        let (gateway_url, _) = start_fake_noise(Arc::new(move |_, path, _| {
            if path.starts_with("/chat/history") {
                let mut n = count.lock().unwrap();
                let index = (*n).min(histories.len() - 1);
                *n += 1;
                vec![FakeFrame::Response(
                    200,
                    serde_json::to_vec(&histories[index]).unwrap(),
                    true,
                )]
            } else {
                vec![
                    FakeFrame::Response(200, b"part".to_vec(), false),
                    FakeFrame::Chunk(b"rest".to_vec(), true),
                ]
            }
        }))
        .await;
        let client = noise_client_for(&gateway_url);
        assert_eq!(
            client
                .stream_turn(Some(THREAD_ID), "hello", None)
                .await
                .unwrap(),
            "the reply"
        );
    }

    #[tokio::test]
    async fn stream_turn_skips_ping_and_foreign_frames() {
        let histories = [baseline_history(), reply_history()];
        let count = Arc::new(Mutex::new(0usize));
        let (gateway_url, _) = start_fake_noise(Arc::new(move |_, path, _| {
            if path.starts_with("/chat/history") {
                let mut n = count.lock().unwrap();
                let index = (*n).min(histories.len() - 1);
                *n += 1;
                vec![FakeFrame::Response(
                    200,
                    serde_json::to_vec(&histories[index]).unwrap(),
                    true,
                )]
            } else {
                vec![
                    FakeFrame::Ping,
                    FakeFrame::ForeignResponse(200, b"{}".to_vec()),
                    FakeFrame::Response(200, b"{}".to_vec(), true),
                ]
            }
        }))
        .await;
        let client = noise_client_for(&gateway_url);
        assert_eq!(
            client
                .stream_turn(Some(THREAD_ID), "hello", None)
                .await
                .unwrap(),
            "the reply"
        );
    }

    #[tokio::test]
    async fn stream_turn_refused_echo_is_an_error() {
        let (gateway_url, _) =
            start_fake_noise(turn_responder(vec![(200, baseline_history())], 500)).await;
        let client = noise_client_for(&gateway_url);
        let err = client
            .stream_turn(Some(THREAD_ID), "hello", None)
            .await
            .unwrap_err();
        assert!(err.contains("refused with status 500"), "{err}");
    }

    #[tokio::test]
    async fn stream_turn_closed_port_fails_fast() {
        let client = noise_client_for("ws://127.0.0.1:9/v1/noise");
        let err = client
            .stream_turn(Some(THREAD_ID), "hello", None)
            .await
            .unwrap_err();
        assert!(err.contains("connect failed"), "{err}");
    }

    #[tokio::test]
    async fn stream_turn_baseline_error_fails_fast() {
        let (gateway_url, _) =
            start_fake_noise(turn_responder(vec![(500, json!({"error": "boom"}))], 200)).await;
        let client = noise_client_for(&gateway_url);
        assert!(
            client
                .stream_turn(Some(THREAD_ID), "hello", None)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn stream_turn_denied_history_mid_poll_fails_fast() {
        let (gateway_url, _) = start_fake_noise(turn_responder(
            vec![
                (200, baseline_history()),
                (403, json!({"error": "no scope"})),
            ],
            200,
        ))
        .await;
        let client = noise_client_for(&gateway_url);
        let err = client
            .stream_turn(Some(THREAD_ID), "hello", None)
            .await
            .unwrap_err();
        assert!(err.contains("denied while waiting"), "{err}");
    }

    #[tokio::test]
    async fn stream_turn_transient_history_error_retries() {
        let (gateway_url, _) = start_fake_noise(turn_responder(
            vec![
                (200, baseline_history()),
                (500, json!({"error": "boom"})),
                (200, reply_history()),
            ],
            200,
        ))
        .await;
        let client = noise_client_for(&gateway_url);
        assert_eq!(
            client
                .stream_turn(Some(THREAD_ID), "hello", None)
                .await
                .unwrap(),
            "the reply"
        );
    }

    #[tokio::test]
    async fn stream_turn_silent_echo_polls_history() {
        let histories = [baseline_history(), reply_history()];
        let count = Arc::new(Mutex::new(0usize));
        let (gateway_url, _) = start_fake_noise(Arc::new(move |_, path, _| {
            if path.starts_with("/chat/history") {
                let mut n = count.lock().unwrap();
                let index = (*n).min(histories.len() - 1);
                *n += 1;
                vec![FakeFrame::Response(
                    200,
                    serde_json::to_vec(&histories[index]).unwrap(),
                    true,
                )]
            } else {
                vec![]
            }
        }))
        .await;
        let client = noise_client_for(&gateway_url).with_exchange_timeout(Duration::from_secs(1));
        assert_eq!(
            client
                .stream_turn(Some(THREAD_ID), "hello", None)
                .await
                .unwrap(),
            "the reply"
        );
    }

    // -- subscribe and history ----------------------------------------------

    fn delta_rows() -> Vec<u8> {
        let rows = [
            json!({"event_name": "sessions.updated", "payload": {}}),
            json!({"event_name": "delta.text_append", "session_id": "other-session",
                   "payload": {"text": "stale"}}),
            json!({"event_name": "delta.message_start", "session_id": THREAD_ID,
                   "payload": {}}),
            json!({"event_name": "delta.text_append", "session_id": THREAD_ID,
                   "payload": {"text": "Hello "}}),
            json!({"event_name": "delta.text_append", "session_id": THREAD_ID,
                   "payload": {"text": "world"}}),
            json!({"event_name": "delta.message_done", "session_id": THREAD_ID,
                   "payload": {"display_text": "Hello world"}}),
        ];
        rows.iter()
            .map(|row| format!("{row}\n"))
            .collect::<String>()
            .into_bytes()
    }

    #[tokio::test]
    async fn subscribe_streams_filtered_normalized_rows() {
        let rows = delta_rows();
        let split = rows.len() / 2;
        let (first, rest) = rows.split_at(split);
        let first = first.to_vec();
        let rest = rest.to_vec();
        let (gateway_url, recorded) = start_fake_noise(Arc::new(move |_, _, _| {
            vec![
                FakeFrame::Response(200, first.clone(), false),
                FakeFrame::Chunk(rest.clone(), true),
            ]
        }))
        .await;
        let client = noise_client_for(&gateway_url);
        let (ready_tx, ready_rx) = watch::channel(false);
        let mut rx = client.subscribe(Some(THREAD_ID), Some(ready_tx), None);
        let mut events = Vec::new();
        while let Some(item) = rx.recv().await {
            match item.unwrap() {
                SocketItem::Event(event) => events.push(event),
                SocketItem::Result(_) => panic!("no result line on a subscription"),
            }
        }
        assert!(*ready_rx.borrow());
        let names: Vec<&str> = events
            .iter()
            .map(|event| event["event"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "message.user",
                "delta.message_start",
                "delta.text_append",
                "delta.text_append",
                "delta.message_done"
            ]
        );
        assert_eq!(events[2]["text"], "Hello ");
        assert_eq!(events[4]["text"], "Hello world");
        let request = recorded.lock().unwrap().first().unwrap().clone();
        assert_eq!(request.verb, "POST");
        assert_eq!(request.path, "/chat/subscribe");
        assert_eq!(request.body["session_id"], json!(THREAD_ID));
        assert_eq!(
            request.body["capabilities"],
            json!(["delta_stream", "chat_cancel"])
        );
    }

    #[tokio::test]
    async fn subscribe_refused_status_is_an_error_item() {
        let (gateway_url, _) =
            start_fake_noise(json_responder(404, json!({"error": "not_found"}))).await;
        let client = noise_client_for(&gateway_url);
        let (ready_tx, ready_rx) = watch::channel(false);
        let mut rx = client.subscribe(Some(THREAD_ID), Some(ready_tx), None);
        let item = rx.recv().await.unwrap();
        assert!(item.unwrap_err().contains("status 404"));
        assert!(!*ready_rx.borrow());
    }

    #[tokio::test]
    async fn subscribe_stop_ends_the_stream() {
        let (gateway_url, _) = start_fake_noise(Arc::new(|_, _, _| {
            vec![FakeFrame::Response(200, Vec::new(), false)]
        }))
        .await;
        let client = noise_client_for(&gateway_url);
        let (ready_tx, ready_rx) = watch::channel(false);
        let (stop_tx, stop_rx) = watch::channel(false);
        let mut rx = client.subscribe(Some(THREAD_ID), Some(ready_tx), Some(stop_rx));
        // Wait for the subscription head, then stop it.
        for _ in 0..100 {
            if *ready_rx.borrow() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(*ready_rx.borrow());
        stop_tx.send(true).unwrap();
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn history_reads_over_the_tunnel() {
        let (gateway_url, recorded) = start_fake_noise(json_responder(200, reply_history())).await;
        let client = noise_client_for(&gateway_url);
        let history = client.history(Some(THREAD_ID)).await.unwrap().unwrap();
        assert_eq!(history["chat_events"][1]["event_name"], "message.assistant");
        let request = recorded.lock().unwrap().first().unwrap().clone();
        assert_eq!(request.verb, "GET");
        assert_eq!(
            request.path,
            format!("/chat/history?session_id={THREAD_ID}&limit=50")
        );
    }

    #[tokio::test]
    async fn history_denied_is_a_miss() {
        let (gateway_url, _) =
            start_fake_noise(json_responder(403, json!({"error": "no scope"}))).await;
        let client = noise_client_for(&gateway_url);
        assert_eq!(client.history(Some(THREAD_ID)).await.unwrap(), None);
    }

    #[tokio::test]
    async fn send_turn_main_omits_session_id() {
        let (gateway_url, recorded) =
            start_fake_noise(json_responder(200, json!({"ok": true}))).await;
        let client = noise_client_for(&gateway_url);
        client.send_turn(None, "hello", None).await.unwrap();
        let request = recorded.lock().unwrap().first().unwrap().clone();
        assert_eq!(request.path, "/chat/stream");
        assert!(request.body.get("session_id").is_none());
    }

    #[test]
    fn normalize_row_filters_other_sessions() {
        let row = json!({"event_name": "delta.text_append", "session_id": "other",
                         "payload": {"text": "x"}});
        assert!(normalize_row(&row, Some(THREAD_ID)).is_none());
        let global = json!({"event_name": "sessions.updated", "payload": {}});
        assert!(normalize_row(&global, Some(THREAD_ID)).is_none());
        let own = json!({"type": "delta.text_append", "payload": {"content": "y"}});
        assert_eq!(
            normalize_row(&own, Some(THREAD_ID)).unwrap(),
            json!({"event": "delta.text_append", "text": "y"})
        );
        assert!(normalize_row(&json!({"payload": {}}), None).is_none());
    }

    #[test]
    fn sequence_summary_tracks_proven_fields() {
        let mut summary = SequenceSummary::default();
        assert_eq!(
            summary.log_line(),
            "noise subscribe sequences rows=0 delta_rows=0 seq_first=- seq_last=- \
             seq_max=- seq_regressions=0 delta_seq_last=- delta_seq_max=- \
             message_seq_last=- chat_event_seq_max=-"
        );
        summary.observe(
            &json!({"event": "message.user", "seq": 10,
                    "payload": {"seq": 10, "payload": {"chat_event_seq": 10}}}),
            "message.user",
        );
        summary.observe(
            &json!({"event": "delta.message_start", "seq": 20,
                    "payload": {"seq": 1, "message_seq": 11}}),
            "delta.message_start",
        );
        summary.observe(
            &json!({"event": "delta.text_append", "seq": 21,
                    "payload": {"seq": 2, "message_seq": 11, "text": "x"}}),
            "delta.text_append",
        );
        summary.observe(
            &json!({"event": "message.user", "seq": 10,
                    "payload": {"chat_event_seq": 10}}),
            "message.user",
        );
        summary.observe(
            &json!({"event": "delta.message_done", "seq": 22,
                    "payload": {"seq": 3, "message_seq": 11}}),
            "delta.message_done",
        );
        assert_eq!(
            summary.log_line(),
            "noise subscribe sequences rows=5 delta_rows=3 seq_first=10 seq_last=22 \
             seq_max=22 seq_regressions=1 delta_seq_last=3 delta_seq_max=3 \
             message_seq_last=11 chat_event_seq_max=10"
        );
    }

    // -- session lifecycle -------------------------------------------------

    #[tokio::test]
    async fn session_start_sends_proven_shape() {
        let (gateway_url, recorded) =
            start_fake_noise(json_responder(200, json!({"session_id": THREAD_ID}))).await;
        let client = noise_client_for(&gateway_url);
        assert_eq!(client.session_start().await.unwrap(), THREAD_ID);
        let request = recorded.lock().unwrap().first().unwrap().clone();
        assert_eq!(request.verb, "POST");
        assert_eq!(request.path, "/session/start");
        assert_eq!(request.body["method"], "/api/session/start");
        assert_eq!(request.body["params"]["origin"], "fresh");
        assert_eq!(request.body["params"]["lifecycle"], "persistent");
    }

    #[tokio::test]
    async fn session_start_reads_id_field_and_refuses_missing() {
        let (gateway_url, _) =
            start_fake_noise(json_responder(200, json!({"id": THREAD_ID}))).await;
        let client = noise_client_for(&gateway_url);
        assert_eq!(client.session_start().await.unwrap(), THREAD_ID);
        let (gateway_url, _) = start_fake_noise(json_responder(200, json!({"ok": true}))).await;
        let client = noise_client_for(&gateway_url);
        assert!(
            client
                .session_start()
                .await
                .unwrap_err()
                .contains("no session id")
        );
    }

    #[tokio::test]
    async fn session_rename_sends_proven_shape() {
        let (gateway_url, recorded) =
            start_fake_noise(json_responder(200, json!({"ok": true}))).await;
        let client = noise_client_for(&gateway_url);
        client.session_rename(THREAD_ID, "work").await.unwrap();
        let request = recorded.lock().unwrap().first().unwrap().clone();
        assert_eq!(request.verb, "POST");
        assert_eq!(request.path, "/session/rename");
        assert_eq!(request.body["session_id"], THREAD_ID);
        assert_eq!(request.body["title"], "work");
        assert!(request.body.get("method").is_none());
    }

    #[tokio::test]
    async fn session_archive_and_delete_send_proven_shapes() {
        let (gateway_url, recorded) = start_fake_noise(json_responder(
            200,
            json!({"archived": true, "deleted": true}),
        ))
        .await;
        let client = noise_client_for(&gateway_url);
        client.session_archive(THREAD_ID).await.unwrap();
        client.session_delete(THREAD_ID).await.unwrap();
        let recorded = recorded.lock().unwrap();
        assert_eq!(recorded[0].path, "/session/archive");
        assert_eq!(recorded[0].body["method"], "/api/session/archive");
        assert_eq!(recorded[0].body["session_id"], THREAD_ID);
        assert_eq!(recorded[1].path, "/session/delete");
        assert_eq!(recorded[1].body["method"], "/api/session/delete");
        assert_eq!(recorded[1].body["session_id"], THREAD_ID);
    }

    #[tokio::test]
    async fn session_archive_false_is_an_error() {
        let (gateway_url, _) =
            start_fake_noise(json_responder(200, json!({"archived": false}))).await;
        let client = noise_client_for(&gateway_url);
        assert!(
            client
                .session_archive(THREAD_ID)
                .await
                .unwrap_err()
                .contains("did not archive")
        );
        let (gateway_url, _) =
            start_fake_noise(json_responder(200, json!({"deleted": false}))).await;
        let client = noise_client_for(&gateway_url);
        assert!(
            client
                .session_delete(THREAD_ID)
                .await
                .unwrap_err()
                .contains("did not delete")
        );
    }

    #[tokio::test]
    async fn sessions_list_parses_entries() {
        let (gateway_url, recorded) = start_fake_noise(json_responder(
            200,
            json!({"sessions": [
                {"session_id": THREAD_ID, "title": "work", "archived": false,
                 "updated_at_ms": 1700000000000u64},
                {"session_id": "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"},
                {"title": "no id"},
            ]}),
        ))
        .await;
        let client = noise_client_for(&gateway_url);
        let entries = client.sessions_list().await.unwrap();
        assert_eq!(
            entries,
            [
                SessionEntry {
                    session_id: THREAD_ID.to_string(),
                    title: "work".to_string(),
                    archived: false,
                    updated_at_ms: 1_700_000_000_000,
                },
                SessionEntry {
                    session_id: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string(),
                    title: String::new(),
                    archived: false,
                    updated_at_ms: 0,
                },
            ]
        );
        let request = recorded.lock().unwrap().first().unwrap().clone();
        assert_eq!(request.verb, "GET");
        assert_eq!(request.path, "/api/session/list");
    }

    #[tokio::test]
    async fn lifecycle_denied_is_an_error_not_a_miss() {
        let (gateway_url, _) =
            start_fake_noise(json_responder(403, json!({"error": "no scope"}))).await;
        let client = noise_client_for(&gateway_url);
        assert!(
            client
                .session_start()
                .await
                .unwrap_err()
                .contains("status 403")
        );
        assert!(
            client
                .sessions_list()
                .await
                .unwrap_err()
                .contains("status 403")
        );
    }

    #[tokio::test]
    async fn lifecycle_unwraps_result_envelope() {
        let (gateway_url, _) = start_fake_noise(json_responder(
            200,
            json!({"result": {"session_id": THREAD_ID}}),
        ))
        .await;
        let client = noise_client_for(&gateway_url);
        assert_eq!(client.session_start().await.unwrap(), THREAD_ID);
        let (gateway_url, _) = start_fake_noise(json_responder(
            200,
            json!({"result": {"sessions": [
                {"session_id": THREAD_ID, "title": "work"},
            ]}}),
        ))
        .await;
        let client = noise_client_for(&gateway_url);
        let entries = client.sessions_list().await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].session_id, THREAD_ID);
        assert_eq!(entries[0].title, "work");
    }

    #[tokio::test]
    async fn lifecycle_ok_false_is_a_named_failure() {
        let (gateway_url, _) = start_fake_noise(json_responder(
            200,
            json!({"ok": false, "error": "session limit reached"}),
        ))
        .await;
        let client = noise_client_for(&gateway_url);
        let err = client.session_start().await.unwrap_err();
        assert!(err.contains("session.start"), "{err}");
        assert!(err.contains("session limit reached"), "{err}");
        let (gateway_url, _) = start_fake_noise(json_responder(200, json!({"ok": false}))).await;
        let client = noise_client_for(&gateway_url);
        assert!(
            client
                .sessions_list()
                .await
                .unwrap_err()
                .contains("sessions.list failed")
        );
    }
}
