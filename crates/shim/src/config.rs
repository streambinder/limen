//! Runtime configuration, read from the environment at startup.
//!
//! Every value mirrors a module-level constant of the Python shim,
//! same name and same default.

use std::collections::{HashMap, HashSet};
use std::env;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::model::is_uuid;

pub const DEFAULT_SOCKET_PATH: &str = "/run/musegadget/musegadget.sock";
pub const DEFAULT_PORT: u16 = 8001;
pub const DEFAULT_TIMEOUT_S: u64 = 1800;
pub const DEFAULT_DISCOVERY_WAIT_S: u64 = 60;
pub const DEFAULT_DISCOVERY_POLL: Duration = Duration::from_secs(2);
pub const DEFAULT_REPLIES_DIR: &str = "/workspace/replies";
pub const DEFAULT_REPLY_WAIT_S: u64 = 600;
/// The context window reported per model in `GET /v1/models`.
/// A configured value, not a measured one: the gadget never reports it.
pub const DEFAULT_CONTEXT_WINDOW: u64 = 1_000_000;
/// The upstream service never waits longer than this per turn.
pub const MAX_WAIT_S: u64 = 600;
pub const DEFAULT_REPLY_POLL: Duration = Duration::from_secs(2);
/// The plain-HTTPS gateway base for the web channel.
pub const DEFAULT_WEB_API_BASE: &str = "https://api.muse.ai";
/// The web session base the cookie derivation talks to.
pub const DEFAULT_WEB_COOKIE_BASE: &str = "https://muse.ai";
/// The state directory: pairing data and the persisted web
/// cookie state. The entrypoint uses the same variable.
pub const DEFAULT_STATE_DIR: &str = "/var/lib/musegadget";
/// Concurrent background cleanup calls the generic
/// client admits. Calls a request waits on never queue.
pub const DEFAULT_CLIENT_MAX_CONCURRENCY: usize = 2;
/// Background cleanup calls queued past the cap. The
/// bound is high: cleanup waits instead of failing.
pub const DEFAULT_CLIENT_QUEUE: usize = 4096;
/// Minimum spacing between background cleanup starts.
pub const DEFAULT_CLIENT_PACE_MS: u64 = 100;
/// Live correlated conversations one token may hold.
pub const DEFAULT_RESPONSES_MAX_CONVERSATIONS: usize = 32;
/// Idle seconds before a correlated conversation closes.
pub const DEFAULT_RESPONSES_IDLE_TTL_S: u64 = 3600;
/// Seconds one classifier decision request may take,
/// session start, turn, and correction turns together.
pub const DEFAULT_DECISIONS_TIMEOUT_S: u64 = 180;

#[derive(Debug, Clone)]
pub struct Config {
    pub socket_path: String,
    pub port: u16,
    pub timeout: Duration,
    /// The default model name: the discovered agent name
    /// lowercased, bound to the main session. `None` until
    /// startup discovery sets it, and stays `None` when
    /// discovery fails.
    pub default_model: Option<String>,
    /// Custom prompt per declared model from the JSON
    /// prompt map, keyed by lowercase name. A per-model
    /// prompt key wins over this map.
    pub model_prompts: HashMap<String, String>,
    pub context_window: u64,
    pub discovery_wait: Duration,
    pub discovery_poll: Duration,
    pub replies_dir: PathBuf,
    pub reply_wait_s: u64,
    pub reply_poll: Duration,
    pub api_keys: Vec<ApiKey>,
    /// The web session cookie seed, `Cookie` header form, `None`
    /// when unset or empty. The shim derives the web token from
    /// it and renews it; the rotated value persists in the state
    /// directory. Never logged.
    pub web_cookie: Option<String>,
    /// The plain-HTTPS gateway base for the web channel.
    pub web_api_base: String,
    /// The web session base the cookie derivation talks to.
    pub web_cookie_base: String,
    /// The personal VM id override for the Noise tunnel, `None`
    /// when unset or empty. Never required: the derivation
    /// resolves the VM id from the session. The override exists
    /// for a hypothetical multi-VM or multi-Muse user.
    pub vm_id: Option<String>,
    /// The state directory holding the persisted web cookie
    /// state beside the pairing data.
    pub state_dir: PathBuf,
    /// Mark a non-main session seen after each completed turn.
    /// `true` unless `SHIM_AUTO_MARK_READ=false`: the opt-out
    /// covers both channels, web and gadget.
    pub auto_mark_read: bool,
    /// Models the operator declares through `SHIM_MODEL_<NAME>`
    /// keys, sorted by exposed name. They add to the
    /// default model.
    pub models: Vec<ModelDecl>,
    /// The global volatile close default from
    /// `SHIM_VOLATILE_STRATEGY`; a per-model suffix overrides
    /// it at parse time. The orphan sweep closes with it.
    pub volatile_strategy: CloseStrategy,
    /// Concurrent background cleanup calls admitted by
    /// the generic client gate, from
    /// `SHIM_CLIENT_MAX_CONCURRENCY`.
    pub client_max_concurrency: usize,
    /// Queued background cleanup calls past the cap, from
    /// `SHIM_CLIENT_QUEUE`. Past the bound a cleanup call
    /// fails with a named overload error.
    pub client_queue: usize,
    /// Minimum spacing between background cleanup starts,
    /// from `SHIM_CLIENT_PACE_MS`.
    pub client_pace: Duration,
    /// Live correlated conversations per token, from
    /// `SHIM_RESPONSES_MAX_CONVERSATIONS`.
    pub responses_max_conversations: usize,
    /// Idle bound of a correlated conversation, from
    /// `SHIM_RESPONSES_IDLE_TTL_S`.
    pub responses_idle_ttl: Duration,
    /// Deadline of one classifier decision request,
    /// from `SHIM_DECISIONS_TIMEOUT_S`.
    pub decisions_timeout: Duration,
    /// Decision models the operator declares through
    /// `SHIM_DM_<NAME>` keys, sorted by exposed name.
    /// Empty means one implicit volatile decision model
    /// serves classifier decisions through model
    /// resolution.
    pub dms: Vec<DmDecl>,
}

/// The session classifier decisions run in. The values
/// mirror a model channel, plus `main`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DmChannel {
    /// A fresh session per request, deleted after it.
    Volatile,
    /// The main chat, shared and never deleted.
    Main,
    /// One configured session, by UUID, shared and
    /// never deleted.
    Session(String),
    /// A session resolved by exact title, shared and
    /// never deleted. Resolution needs the web
    /// credential; a missing title creates the session.
    Title(String),
}

impl DmChannel {
    /// Whether turns serialize on a shared session.
    pub fn is_shared(&self) -> bool {
        !matches!(self, DmChannel::Volatile)
    }
}

/// One decision model the operator declares: the
/// exposed name, the session it binds to, and its
/// prompt. The name is disjoint from every model name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmDecl {
    pub name: String,
    pub channel: DmChannel,
    /// The prompt from `SHIM_DM_<NAME>_PROMPT`, if set.
    pub prompt: Option<String>,
}

/// How a volatile session closes at the end of its request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseStrategy {
    Archive,
    Delete,
}

impl CloseStrategy {
    pub fn name(self) -> &'static str {
        match self {
            CloseStrategy::Archive => "archive",
            CloseStrategy::Delete => "delete",
        }
    }
}

/// What one declared model binds to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelKind {
    /// A fresh session per request, closed at the end of
    /// the request with the carried strategy.
    Volatile(CloseStrategy),
    /// One configured session, by UUID.
    Session(String),
    /// A session resolved by exact title at runtime.
    Title(String),
}

/// One model the operator declares: the exposed name and
/// what it binds to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDecl {
    pub name: String,
    pub kind: ModelKind,
    /// The prompt from `SHIM_MODEL_<NAME>_PROMPT`, if set.
    pub prompt: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            socket_path: DEFAULT_SOCKET_PATH.to_string(),
            port: DEFAULT_PORT,
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_S),
            default_model: None,
            model_prompts: HashMap::new(),
            context_window: DEFAULT_CONTEXT_WINDOW,
            discovery_wait: Duration::from_secs(DEFAULT_DISCOVERY_WAIT_S),
            discovery_poll: DEFAULT_DISCOVERY_POLL,
            replies_dir: PathBuf::from(DEFAULT_REPLIES_DIR),
            reply_wait_s: DEFAULT_REPLY_WAIT_S,
            reply_poll: DEFAULT_REPLY_POLL,
            api_keys: Vec::new(),
            web_cookie: None,
            web_api_base: DEFAULT_WEB_API_BASE.to_string(),
            web_cookie_base: DEFAULT_WEB_COOKIE_BASE.to_string(),
            vm_id: None,
            state_dir: PathBuf::from(DEFAULT_STATE_DIR),
            auto_mark_read: true,
            models: Vec::new(),
            volatile_strategy: CloseStrategy::Archive,
            client_max_concurrency: DEFAULT_CLIENT_MAX_CONCURRENCY,
            client_queue: DEFAULT_CLIENT_QUEUE,
            client_pace: Duration::from_millis(DEFAULT_CLIENT_PACE_MS),
            responses_max_conversations: DEFAULT_RESPONSES_MAX_CONVERSATIONS,
            responses_idle_ttl: Duration::from_secs(DEFAULT_RESPONSES_IDLE_TTL_S),
            decisions_timeout: Duration::from_secs(DEFAULT_DECISIONS_TIMEOUT_S),
            dms: Vec::new(),
        }
    }
}

fn env_u64(name: &str, default: u64) -> Result<u64, String> {
    match env::var(name) {
        Ok(raw) => raw
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("{name}={raw:?} is not a number")),
        Err(env::VarError::NotPresent) => Ok(default),
        Err(env::VarError::NotUnicode(_)) => Err(format!("{name} is not valid Unicode")),
    }
}

fn env_u16(name: &str, default: u16) -> Result<u16, String> {
    match env::var(name) {
        Ok(raw) => raw
            .trim()
            .parse::<u16>()
            .map_err(|_| format!("{name}={raw:?} is not a port")),
        Err(env::VarError::NotPresent) => Ok(default),
        Err(env::VarError::NotUnicode(_)) => Err(format!("{name} is not valid Unicode")),
    }
}

fn env_usize(name: &str, default: usize, minimum: usize) -> Result<usize, String> {
    let value = env_u64(name, default as u64)?;
    let value = usize::try_from(value).map_err(|_| format!("{name}={value} is too large"))?;
    if value < minimum {
        return Err(format!("{name}={value} is below {minimum}"));
    }
    Ok(value)
}

/// Parse `SHIM_SESSION_PROMPTS`: a JSON object mapping a
/// declared model name to its custom prompt. Every name
/// must be a declared model; prompts are empty when
/// unset. A per-model prompt key wins over this map.
pub fn parse_model_prompts(
    raw: &str,
    models: &[ModelDecl],
) -> Result<HashMap<String, String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(HashMap::new());
    }
    let parsed: HashMap<String, String> = serde_json::from_str(trimmed)
        .map_err(|err| format!("SHIM_SESSION_PROMPTS is not a JSON object: {err}"))?;
    let mut out = HashMap::new();
    for (name, prompt) in parsed {
        let name = name.trim().to_ascii_lowercase();
        if !models.iter().any(|model| model.name == name) {
            return Err(format!(
                "SHIM_SESSION_PROMPTS[{name}] has no declared model"
            ));
        }
        let prompt = prompt.trim().to_string();
        if prompt.is_empty() {
            return Err(format!("SHIM_SESSION_PROMPTS[{name}] is empty"));
        }
        out.insert(name, prompt);
    }
    Ok(out)
}

/// One API key with its optional scope: `None` is full
/// access, `Some` holds the model and decision model
/// names the key may reach, in one set over the union
/// namespace. An empty set authorizes nothing.
#[derive(Debug, Clone)]
pub struct ApiKey {
    pub key: String,
    pub scope: Option<HashSet<String>>,
}

/// Parse `SHIM_API_KEYS`: comma-separated items, each a
/// key or a key with a scope. The scope form
/// `key=name1+name2` limits the key to those models and
/// decision models, in one set over the union
/// namespace; the default model is named like any
/// other. Scope names are lowercased. A token may
/// contain only letters, digits, and `-._~/`. A colon
/// scope, a duplicate key value, an empty key, or a
/// token outside that set fails startup, so a
/// misconfigured key never silently opens or closes
/// access. Errors name the entry and scope, never the
/// token value. Scope names are validated against the
/// exposed models and declared decision models at
/// startup, after discovery names the default model.
pub fn parse_api_keys(raw: &str) -> Result<Vec<ApiKey>, String> {
    let mut keys = Vec::new();
    for (index, item) in raw.split(',').enumerate() {
        if item.trim().is_empty() {
            continue;
        }
        let entry = index + 1;
        let (key, scope) = if let Some((key, scope_raw)) = item.split_once('=') {
            let set: HashSet<String> = scope_raw
                .split('+')
                .map(|name| name.trim().to_ascii_lowercase())
                .filter(|name| !name.is_empty())
                .collect();
            (key, Some(set))
        } else if item.contains(':') {
            return Err(format!(
                "SHIM_API_KEYS entry {entry} uses a colon scope, which is not supported; scope by name as key=name1+name2"
            ));
        } else {
            (item, None)
        };
        validate_api_token(entry, scope.as_ref(), key)?;
        if keys.iter().any(|k: &ApiKey| k.key == key) {
            return Err(format!(
                "SHIM_API_KEYS entry {entry} ({}) duplicates an earlier token",
                scope_label(scope.as_ref())
            ));
        }
        keys.push(ApiKey {
            key: key.to_string(),
            scope,
        });
    }
    Ok(keys)
}

fn scope_label(scope: Option<&HashSet<String>>) -> String {
    match scope {
        None => "unscoped".to_string(),
        Some(scope) if scope.is_empty() => "empty scope".to_string(),
        Some(scope) => {
            let mut names: Vec<&str> = scope.iter().map(String::as_str).collect();
            names.sort_unstable();
            format!("scope {}", names.join("+"))
        }
    }
}

fn validate_api_token(
    entry: usize,
    scope: Option<&HashSet<String>>,
    key: &str,
) -> Result<(), String> {
    let label = scope_label(scope);
    let problem = if key.is_empty() {
        Some("is empty")
    } else if key.chars().any(char::is_whitespace) {
        Some("contains whitespace")
    } else if key.chars().any(char::is_control) {
        Some("contains a control character")
    } else if !key.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/')
    }) {
        Some("contains a character outside letters, digits, and -._~/")
    } else {
        None
    };
    match problem {
        Some(problem) => Err(format!(
            "SHIM_API_KEYS entry {entry} ({label}) token {problem}"
        )),
        None => Ok(()),
    }
}

/// Refuse a name declared as both a model and a
/// decision model. The two namespaces are disjoint, so
/// a scope name and a request name each mean one
/// thing.
pub fn check_declared_name_collisions(models: &[ModelDecl], dms: &[DmDecl]) -> Result<(), String> {
    for dm in dms {
        if models.iter().any(|model| model.name == dm.name) {
            let upper = dm.name.to_ascii_uppercase();
            return Err(format!(
                "{:?} is declared as both a model (SHIM_MODEL_{upper}) and a decision model (SHIM_DM_{upper}); model and decision model names must be disjoint",
                dm.name
            ));
        }
    }
    Ok(())
}

/// Validate the name namespaces and every token scope
/// after discovery names the default model: a decision
/// model named as the default model refuses startup,
/// and a scope may name declared models, declared
/// decision models, and the default model, in one set
/// over the union namespace. A scope naming anything
/// else refuses startup, so a typo cannot silently
/// widen or narrow access.
pub fn validate_scopes(config: &Config) -> Result<(), String> {
    check_declared_name_collisions(&config.models, &config.dms)?;
    if let Some(default) = &config.default_model
        && config.dms.iter().any(|dm| &dm.name == default)
    {
        let upper = default.to_ascii_uppercase();
        return Err(format!(
            "SHIM_DM_{upper} declares {default:?}, which is also the discovered default model; model and decision model names must be disjoint"
        ));
    }
    for key in &config.api_keys {
        let Some(scope) = &key.scope else { continue };
        for name in scope {
            let declared = config.models.iter().any(|model| &model.name == name)
                || config.dms.iter().any(|dm| &dm.name == name);
            let default = config.default_model.as_deref() == Some(name.as_str());
            if !declared && !default {
                return Err(format!(
                    "SHIM_API_KEYS scope names an undeclared model or decision model {name:?}"
                ));
            }
        }
    }
    Ok(())
}

/// Parse `SHIM_VOLATILE_STRATEGY`: the global volatile close
/// default. An empty value means `archive`; `archive` and
/// `delete` are the only accepted values, strict lowercase
/// after trimming, like `SHIM_AUTO_MARK_READ`.
pub fn parse_volatile_strategy(raw: &str) -> Result<CloseStrategy, String> {
    match raw.trim() {
        "" | "archive" => Ok(CloseStrategy::Archive),
        "delete" => Ok(CloseStrategy::Delete),
        _ => Err(format!(
            "SHIM_VOLATILE_STRATEGY={raw:?} is not archive or delete"
        )),
    }
}

/// Parse one `SHIM_MODEL_<NAME>` value: `volatile` with an
/// optional close suffix, `session:<uuid>`, a bare uuid, or
/// `title:<session title>`. Anything else is a named error.
fn parse_model_value(
    key: &str,
    raw: &str,
    default_strategy: CloseStrategy,
) -> Result<ModelKind, String> {
    let value = raw.trim();
    match value {
        "volatile" => return Ok(ModelKind::Volatile(default_strategy)),
        "volatile:archive" => return Ok(ModelKind::Volatile(CloseStrategy::Archive)),
        "volatile:delete" => return Ok(ModelKind::Volatile(CloseStrategy::Delete)),
        _ => {}
    }
    if let Some(uuid) = value.strip_prefix("session:") {
        let uuid = uuid.trim().to_ascii_lowercase();
        if is_uuid(&uuid) {
            return Ok(ModelKind::Session(uuid));
        }
        return Err(format!("{key} session value is not a UUID: {uuid:?}"));
    }
    if let Some(title) = value.strip_prefix("title:") {
        let title = title.trim();
        if !title.is_empty() {
            return Ok(ModelKind::Title(title.to_string()));
        }
        return Err(format!("{key} title value is empty"));
    }
    let uuid = value.to_ascii_lowercase();
    if is_uuid(&uuid) {
        return Ok(ModelKind::Session(uuid));
    }
    Err(format!(
        "{key}={value:?} is not volatile, session:<uuid>, a uuid, or title:<title>"
    ))
}

/// Parse one `SHIM_DM_<NAME>` value: `volatile` or
/// `volatile:delete` for a fresh session per request,
/// deleted on every exit, `main`, `session:<uuid>`, a
/// bare uuid, or `title:<session title>` for a shared
/// session. Decision state is deleted, never archived:
/// `volatile:archive` fails startup, and the global
/// volatile strategy never applies. Anything else is a
/// named error.
fn parse_dm_value(key: &str, raw: &str) -> Result<DmChannel, String> {
    let value = raw.trim();
    match value {
        "volatile" | "volatile:delete" => return Ok(DmChannel::Volatile),
        "volatile:archive" => {
            return Err(format!(
                "{key}={value:?} archives decision state; decision sessions are deleted, use volatile"
            ));
        }
        "main" => return Ok(DmChannel::Main),
        _ => {}
    }
    if let Some(uuid) = value.strip_prefix("session:") {
        let uuid = uuid.trim().to_ascii_lowercase();
        if is_uuid(&uuid) {
            return Ok(DmChannel::Session(uuid));
        }
        return Err(format!("{key} session value is not a UUID: {uuid:?}"));
    }
    if let Some(title) = value.strip_prefix("title:") {
        let title = title.trim();
        if !title.is_empty() {
            return Ok(DmChannel::Title(title.to_string()));
        }
        return Err(format!("{key} title value is empty"));
    }
    let uuid = value.to_ascii_lowercase();
    if is_uuid(&uuid) {
        return Ok(DmChannel::Session(uuid));
    }
    Err(format!(
        "{key}={value:?} is not volatile, main, session:<uuid>, a uuid, or title:<title>"
    ))
}

/// One parsed declaration: the exposed name, the
/// parsed value, and the prompt companion, if set.
struct Declaration<V> {
    name: String,
    value: V,
    prompt: Option<String>,
}

/// Parse the declarations under one environment prefix,
/// the shared grammar of models and decision models.
/// The exposed name is the suffix in lowercase; letters,
/// digits, and underscores only, underscores preserved.
/// A `<prefix><NAME>_PROMPT` key carries the prompt of
/// the named declaration, so a name ending in `_PROMPT`
/// cannot be declared: the declaration must exist, the
/// prompt is trimmed and non-empty, and one prompt per
/// declaration. Declarations come back sorted by name.
/// A duplicate name in any case, an invalid name, or an
/// invalid value fails startup with a named error.
fn parse_declarations<V>(
    vars: impl Iterator<Item = (String, String)>,
    prefix: &str,
    noun: &str,
    mut parse_value: impl FnMut(&str, &str) -> Result<V, String>,
) -> Result<Vec<Declaration<V>>, String> {
    let mut declarations: Vec<Declaration<V>> = Vec::new();
    let mut prompts: Vec<(String, String, String)> = Vec::new();
    for (key, value) in vars {
        let Some(suffix) = key.strip_prefix(prefix) else {
            continue;
        };
        if suffix.is_empty()
            || !suffix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(format!("{key} is not a valid {noun} declaration name"));
        }
        if let Some(base) = suffix.strip_suffix("_PROMPT") {
            if base.is_empty() {
                return Err(format!("{key} is not a valid {noun} declaration name"));
            }
            let prompt = value.trim().to_string();
            if prompt.is_empty() {
                return Err(format!("{key} prompt is empty"));
            }
            let name = base.to_ascii_lowercase();
            prompts.push((key, name, prompt));
            continue;
        }
        let name = suffix.to_ascii_lowercase();
        if declarations.iter().any(|decl| decl.name == name) {
            return Err(format!("{prefix} declares {name:?} twice"));
        }
        let value = parse_value(&key, &value)?;
        declarations.push(Declaration {
            name,
            value,
            prompt: None,
        });
    }
    for (key, name, prompt) in prompts {
        let Some(decl) = declarations.iter_mut().find(|decl| decl.name == name) else {
            return Err(format!("{key} has no declared {noun} {name:?}"));
        };
        if decl.prompt.is_some() {
            return Err(format!("{key} declares the prompt of {name:?} twice"));
        }
        decl.prompt = Some(prompt);
    }
    declarations.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(declarations)
}

/// Parse the `SHIM_MODEL_<NAME>` declarations from an
/// environment iterator, with the shared declaration
/// grammar. A volatile value without a suffix takes
/// the global volatile strategy.
pub fn parse_model_declarations(
    vars: impl Iterator<Item = (String, String)>,
    default_strategy: CloseStrategy,
) -> Result<Vec<ModelDecl>, String> {
    let declarations = parse_declarations(vars, "SHIM_MODEL_", "model", |key, value| {
        parse_model_value(key, value, default_strategy)
    })?;
    Ok(declarations
        .into_iter()
        .map(|decl| ModelDecl {
            name: decl.name,
            kind: decl.value,
            prompt: decl.prompt,
        })
        .collect())
}

/// Parse the `SHIM_DM_<NAME>` declarations from an
/// environment iterator, with the shared declaration
/// grammar. `SHIM_DM_CHANNEL` set to a non-empty value
/// refuses startup and names the declaration form: it
/// never parses as a decision model named `channel`.
/// An empty value means unset, as elsewhere.
pub fn parse_dm_declarations(
    vars: impl Iterator<Item = (String, String)>,
) -> Result<Vec<DmDecl>, String> {
    let mut kept: Vec<(String, String)> = Vec::new();
    for (key, value) in vars {
        if key == "SHIM_DM_CHANNEL" {
            if !value.trim().is_empty() {
                return Err(
                    "SHIM_DM_CHANNEL is not supported; declare a decision model with SHIM_DM_<NAME> instead"
                        .to_string(),
                );
            }
            continue;
        }
        kept.push((key, value));
    }
    let declarations = parse_declarations(
        kept.into_iter(),
        "SHIM_DM_",
        "decision model",
        parse_dm_value,
    )?;
    Ok(declarations
        .into_iter()
        .map(|decl| DmDecl {
            name: decl.name,
            channel: decl.value,
            prompt: decl.prompt,
        })
        .collect())
}

/// Parse `SHIM_WEB_COOKIE`: trim the value; an empty value means
/// no web credential. The value itself is never logged.
pub fn parse_web_cookie(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Parse a base URL variable: trim the value and a trailing
/// slash; an empty value means the default base.
fn parse_base(raw: &str, default: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        default.to_string()
    } else {
        trimmed.trim_end_matches('/').to_string()
    }
}

/// Parse `SHIM_WEB_API_BASE`: an empty value means the default
/// plain-HTTPS gateway base.
pub fn parse_web_api_base(raw: &str) -> String {
    parse_base(raw, DEFAULT_WEB_API_BASE)
}

/// Parse `SHIM_WEB_COOKIE_BASE`: an empty value means the default
/// web session base.
pub fn parse_web_cookie_base(raw: &str) -> String {
    parse_base(raw, DEFAULT_WEB_COOKIE_BASE)
}

/// Parse `SHIM_VM_ID`: trim the value; an empty value means no
/// override. The value itself is never logged.
pub fn parse_vm_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Parse `SHIM_AUTO_MARK_READ`: the boolean convention for
/// `SHIM_*` variables. An empty value means the default
/// `true`; `true` and `false` are the only accepted values,
/// strict lowercase after trimming. Anything else fails
/// startup with a named error: the parser never guesses, so a
/// typo cannot silently mark against an intended opt-out or
/// stop marking against an intended opt-in.
pub fn parse_auto_mark_read(raw: &str) -> Result<bool, String> {
    match raw.trim() {
        "" | "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("SHIM_AUTO_MARK_READ={raw:?} is not true or false")),
    }
}

impl Config {
    /// Read the configuration from the environment, like the Python
    /// shim's module-level `os.environ.get` calls.
    pub fn from_env() -> Result<Config, String> {
        let volatile_strategy =
            parse_volatile_strategy(&env::var("SHIM_VOLATILE_STRATEGY").unwrap_or_default())?;
        let vars: Vec<(String, String)> = env::vars().collect();
        let models = parse_model_declarations(vars.iter().cloned(), volatile_strategy)?;
        let dms = parse_dm_declarations(vars.into_iter())?;
        check_declared_name_collisions(&models, &dms)?;
        let model_prompts = parse_model_prompts(
            &env::var("SHIM_SESSION_PROMPTS").unwrap_or_default(),
            &models,
        )?;
        let api_keys = parse_api_keys(&env::var("SHIM_API_KEYS").unwrap_or_default())?;
        let config = Config {
            socket_path: env::var("MUSEGADGET_SOCKET")
                .unwrap_or_else(|_| DEFAULT_SOCKET_PATH.to_string()),
            port: env_u16("SHIM_PORT", DEFAULT_PORT)?,
            timeout: Duration::from_secs(env_u64("SHIM_TIMEOUT_S", DEFAULT_TIMEOUT_S)?),
            default_model: None,
            model_prompts,
            context_window: env_u64("SHIM_CONTEXT_WINDOW", DEFAULT_CONTEXT_WINDOW)?,
            discovery_wait: Duration::from_secs(env_u64(
                "SHIM_DISCOVERY_WAIT_S",
                DEFAULT_DISCOVERY_WAIT_S,
            )?),
            discovery_poll: DEFAULT_DISCOVERY_POLL,
            replies_dir: PathBuf::from(
                env::var("SHIM_REPLIES_DIR").unwrap_or_else(|_| DEFAULT_REPLIES_DIR.to_string()),
            ),
            reply_wait_s: env_u64("SHIM_REPLY_WAIT_S", DEFAULT_REPLY_WAIT_S)?,
            reply_poll: DEFAULT_REPLY_POLL,
            api_keys,
            web_cookie: parse_web_cookie(&env::var("SHIM_WEB_COOKIE").unwrap_or_default()),
            web_api_base: parse_web_api_base(&env::var("SHIM_WEB_API_BASE").unwrap_or_default()),
            web_cookie_base: parse_web_cookie_base(
                &env::var("SHIM_WEB_COOKIE_BASE").unwrap_or_default(),
            ),
            vm_id: parse_vm_id(&env::var("SHIM_VM_ID").unwrap_or_default()),
            state_dir: PathBuf::from(
                env::var("MUSEGADGET_STATE_DIR")
                    .ok()
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| DEFAULT_STATE_DIR.to_string()),
            ),
            auto_mark_read: parse_auto_mark_read(
                &env::var("SHIM_AUTO_MARK_READ").unwrap_or_default(),
            )?,
            models,
            volatile_strategy,
            client_max_concurrency: env_usize(
                "SHIM_CLIENT_MAX_CONCURRENCY",
                DEFAULT_CLIENT_MAX_CONCURRENCY,
                1,
            )?,
            client_queue: env_usize("SHIM_CLIENT_QUEUE", DEFAULT_CLIENT_QUEUE, 0)?,
            client_pace: Duration::from_millis(env_u64(
                "SHIM_CLIENT_PACE_MS",
                DEFAULT_CLIENT_PACE_MS,
            )?),
            responses_max_conversations: env_usize(
                "SHIM_RESPONSES_MAX_CONVERSATIONS",
                DEFAULT_RESPONSES_MAX_CONVERSATIONS,
                1,
            )?,
            responses_idle_ttl: Duration::from_secs(env_usize(
                "SHIM_RESPONSES_IDLE_TTL_S",
                DEFAULT_RESPONSES_IDLE_TTL_S as usize,
                1,
            )? as u64),
            decisions_timeout: Duration::from_secs(env_usize(
                "SHIM_DECISIONS_TIMEOUT_S",
                DEFAULT_DECISIONS_TIMEOUT_S as usize,
                1,
            )? as u64),
            dms,
        };
        Ok(config)
    }

    /// A config for tests: the default model, no keys,
    /// tiny waits.
    pub fn test_default() -> Config {
        Config {
            socket_path: "/nonexistent/gadget.sock".to_string(),
            port: 0,
            default_model: Some("muse".to_string()),
            discovery_wait: Duration::from_secs(0),
            discovery_poll: Duration::from_millis(0),
            reply_wait_s: 30,
            reply_poll: Duration::from_millis(10),
            client_pace: Duration::ZERO,
            ..Config::default()
        }
    }
}

/// Log one line to stderr, `[shim HH:MM:SS] ...`, like the Python
/// shim. Only lengths, timings and event types are ever logged:
/// never message contents.
pub fn log(msg: &str) {
    eprintln!("[shim {}] {msg}", hhmmss());
}

fn hhmmss() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_python() {
        let config = Config::default();
        assert_eq!(config.socket_path, "/run/musegadget/musegadget.sock");
        assert_eq!(config.port, 8001);
        assert_eq!(config.timeout, Duration::from_secs(1800));
        assert_eq!(config.discovery_wait, Duration::from_secs(60));
        assert_eq!(config.reply_wait_s, 600);
        assert_eq!(config.context_window, 1_000_000);
        assert_eq!(MAX_WAIT_S, 600);
        assert!(config.default_model.is_none());
        assert!(config.model_prompts.is_empty());
        assert!(config.web_cookie.is_none());
        assert_eq!(config.web_api_base, "https://api.muse.ai");
        assert_eq!(config.web_cookie_base, "https://muse.ai");
        assert!(config.vm_id.is_none());
        assert_eq!(config.state_dir, PathBuf::from("/var/lib/musegadget"));
        assert!(config.auto_mark_read);
        assert!(config.models.is_empty());
        assert_eq!(config.volatile_strategy, CloseStrategy::Archive);
        assert_eq!(config.responses_max_conversations, 32);
        assert_eq!(config.responses_idle_ttl, Duration::from_secs(3600));
        assert_eq!(config.decisions_timeout, Duration::from_secs(180));
        assert!(config.dms.is_empty());
    }

    #[test]
    fn parse_web_cookie_cases() {
        assert_eq!(
            parse_web_cookie("hatch_sess=abc"),
            Some("hatch_sess=abc".to_string())
        );
        assert_eq!(
            parse_web_cookie("  hatch_sess=abc  "),
            Some("hatch_sess=abc".to_string())
        );
        assert_eq!(parse_web_cookie(""), None);
        assert_eq!(parse_web_cookie("   "), None);
    }

    #[test]
    fn parse_web_cookie_base_cases() {
        assert_eq!(parse_web_cookie_base(""), "https://muse.ai");
        assert_eq!(parse_web_cookie_base("   "), "https://muse.ai");
        assert_eq!(
            parse_web_cookie_base("https://example.test/"),
            "https://example.test"
        );
    }

    #[test]
    fn parse_web_api_base_cases() {
        assert_eq!(parse_web_api_base(""), "https://api.muse.ai");
        assert_eq!(parse_web_api_base("   "), "https://api.muse.ai");
        assert_eq!(
            parse_web_api_base("https://example.test"),
            "https://example.test"
        );
        assert_eq!(
            parse_web_api_base("https://example.test/"),
            "https://example.test"
        );
        assert_eq!(
            parse_web_api_base("  https://example.test///  "),
            "https://example.test"
        );
    }

    #[test]
    fn parse_vm_id_cases() {
        assert_eq!(parse_vm_id("vm-1"), Some("vm-1".to_string()));
        assert_eq!(parse_vm_id("  vm-1  "), Some("vm-1".to_string()));
        assert_eq!(parse_vm_id(""), None);
        assert_eq!(parse_vm_id("   "), None);
    }

    #[test]
    fn parse_auto_mark_read_cases() {
        // Unset and empty mean the default: marking stays on.
        assert_eq!(parse_auto_mark_read(""), Ok(true));
        assert_eq!(parse_auto_mark_read("   "), Ok(true));
        assert_eq!(parse_auto_mark_read("true"), Ok(true));
        assert_eq!(parse_auto_mark_read("  true  "), Ok(true));
        assert_eq!(parse_auto_mark_read("false"), Ok(false));
        assert_eq!(parse_auto_mark_read("  false  "), Ok(false));
        // Anything else fails startup naming the variable:
        // strict lowercase, no guessing at 1/0 or yes/no.
        for raw in ["TRUE", "False", "1", "0", "yes", "no", "off"] {
            let err = parse_auto_mark_read(raw).unwrap_err();
            assert!(
                err.contains("SHIM_AUTO_MARK_READ"),
                "error must name the variable: {err}"
            );
        }
    }

    #[test]
    fn parse_model_prompts_cases() {
        let models = parse_model_declarations(
            env_vars(&[("SHIM_MODEL_ALICE", "volatile")]).into_iter(),
            CloseStrategy::Archive,
        )
        .unwrap();
        assert!(parse_model_prompts("", &models).unwrap().is_empty());
        let one = parse_model_prompts(r#"{"Alice": "  Be brief.  "}"#, &models).unwrap();
        assert_eq!(one.get("alice"), Some(&"Be brief.".to_string()));
        assert!(
            parse_model_prompts(r#"{"bob": "hi"}"#, &models)
                .unwrap_err()
                .contains("has no declared model")
        );
        assert!(
            parse_model_prompts(r#"{"alice": "  "}"#, &models)
                .unwrap_err()
                .contains("is empty")
        );
        assert!(parse_model_prompts("not json", &models).is_err());
    }

    #[test]
    fn parse_api_keys_cases() {
        assert!(parse_api_keys("").unwrap().is_empty());
        assert!(parse_api_keys("  ").unwrap().is_empty());
        let one = parse_api_keys("k1").unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].key, "k1");
        assert!(one[0].scope.is_none());
        let keys = parse_api_keys("k1=scratch+WORK,k2,k3=").unwrap();
        assert_eq!(
            keys[0].scope,
            Some(HashSet::from(["scratch".to_string(), "work".to_string()]))
        );
        assert!(keys[1].scope.is_none());
        assert_eq!(keys[2].scope, Some(HashSet::new()));
        assert!(
            parse_api_keys("k1:alice")
                .unwrap_err()
                .contains("colon scope")
        );
        let duplicate = parse_api_keys("k1,k1=scratch").unwrap_err();
        assert!(duplicate.contains("entry 2 (scope scratch)"));
        assert!(duplicate.contains("duplicates"));
        assert!(!duplicate.contains("k1"));
        assert!(
            parse_api_keys("=scratch")
                .unwrap_err()
                .contains("entry 1 (scope scratch) token is empty")
        );
        let valid = parse_api_keys("Abc-123._~/xyz=scratch").unwrap();
        assert_eq!(valid[0].key, "Abc-123._~/xyz");
        for raw in [
            "bad token=scratch",
            "bad\ttoken=scratch",
            " bad-token=scratch",
            "bad-token =scratch",
        ] {
            let error = parse_api_keys(raw).unwrap_err();
            assert!(error.contains("entry 1 (scope scratch)"), "{error}");
            assert!(error.contains("contains whitespace"), "{error}");
            assert!(!error.contains("bad"), "{error}");
        }
        let control = parse_api_keys("bad\u{7}token").unwrap_err();
        assert!(control.contains("entry 1 (unscoped)"));
        assert!(control.contains("control character"));
        assert!(!control.contains("bad"));
        let outside = parse_api_keys("ok,bad@token=work+scratch").unwrap_err();
        assert!(outside.contains("entry 2 (scope scratch+work)"));
        assert!(outside.contains("outside letters, digits, and -._~/"));
        assert!(!outside.contains("bad@token"));
    }

    #[test]
    fn validate_scopes_cases() {
        let config = Config {
            default_model: Some("muse".to_string()),
            models: vec![ModelDecl {
                name: "scratch".to_string(),
                kind: ModelKind::Volatile(CloseStrategy::Archive),
                prompt: None,
            }],
            api_keys: parse_api_keys("k1=muse+scratch,k2=scratch,k3").unwrap(),
            ..Config::default()
        };
        assert!(validate_scopes(&config).is_ok());
        let bad = Config {
            api_keys: parse_api_keys("k1=ghost").unwrap(),
            ..config.clone()
        };
        assert!(
            validate_scopes(&bad)
                .unwrap_err()
                .contains("undeclared model")
        );
        // Without discovery the default name is unknown,
        // so a scope naming it refuses.
        let undiscovered = Config {
            default_model: None,
            api_keys: parse_api_keys("k1=muse").unwrap(),
            ..config
        };
        assert!(validate_scopes(&undiscovered).is_err());
    }

    fn env_vars(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn parse_model_declarations_cases() {
        let models = parse_model_declarations(
            env_vars(&[
                ("SHIM_MODEL_SCRATCH", "volatile"),
                ("SHIM_MODEL_WORK", "title:work notes"),
                (
                    "SHIM_MODEL_ALICE",
                    "session:12345678-1234-1234-1234-1234567890AB",
                ),
                ("SHIM_MODEL_BOB", "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"),
                ("UNRELATED", "volatile"),
            ])
            .into_iter(),
            CloseStrategy::Archive,
        )
        .unwrap();
        assert_eq!(
            models,
            [
                ModelDecl {
                    name: "alice".to_string(),
                    kind: ModelKind::Session("12345678-1234-1234-1234-1234567890ab".to_string()),
                    prompt: None,
                },
                ModelDecl {
                    name: "bob".to_string(),
                    kind: ModelKind::Session("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string()),
                    prompt: None,
                },
                ModelDecl {
                    name: "scratch".to_string(),
                    kind: ModelKind::Volatile(CloseStrategy::Archive),
                    prompt: None,
                },
                ModelDecl {
                    name: "work".to_string(),
                    kind: ModelKind::Title("work notes".to_string()),
                    prompt: None,
                },
            ]
        );
        assert!(
            parse_model_declarations(env_vars(&[]).into_iter(), CloseStrategy::Archive)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn parse_model_declarations_strategy_override() {
        let models = parse_model_declarations(
            env_vars(&[
                ("SHIM_MODEL_ONE", "volatile"),
                ("SHIM_MODEL_TWO", "volatile:archive"),
                ("SHIM_MODEL_THREE", "volatile:delete"),
            ])
            .into_iter(),
            CloseStrategy::Delete,
        )
        .unwrap();
        assert_eq!(models[0].kind, ModelKind::Volatile(CloseStrategy::Delete));
        assert_eq!(models[1].kind, ModelKind::Volatile(CloseStrategy::Delete));
        assert_eq!(models[2].kind, ModelKind::Volatile(CloseStrategy::Archive));
    }

    #[test]
    fn parse_model_declarations_rejects_bad_input() {
        for pairs in [
            vec![("SHIM_MODEL_X", "sometimes")],
            vec![("SHIM_MODEL_X", "volatile:keep")],
            vec![("SHIM_MODEL_X", "session:not-a-uuid")],
            vec![("SHIM_MODEL_X", "title:  ")],
            vec![("SHIM_MODEL_X", "")],
            vec![("SHIM_MODEL_", "volatile")],
            vec![("SHIM_MODEL_A-B", "volatile")],
            vec![("SHIM_MODEL_X", "volatile"), ("SHIM_MODEL_x", "volatile")],
        ] {
            let err =
                parse_model_declarations(env_vars(&pairs).into_iter(), CloseStrategy::Archive)
                    .unwrap_err();
            assert!(err.contains("SHIM_MODEL"), "{err}");
        }
    }

    #[test]
    fn parse_dm_declarations_cases() {
        let dms = parse_dm_declarations(
            env_vars(&[
                ("SHIM_DM_TRIAGE_QUEUE", "volatile"),
                ("SHIM_DM_OPS", "main"),
                (
                    "SHIM_DM_AUDIT",
                    "session:12345678-1234-1234-1234-1234567890AB",
                ),
                ("SHIM_DM_NOTES", "title: classifier notes "),
                ("SHIM_DM_BARE", "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"),
                ("SHIM_DM_QUICK", "volatile:delete"),
                ("UNRELATED", "volatile"),
            ])
            .into_iter(),
        )
        .unwrap();
        // Sorted by name, underscores preserved, UUIDs
        // and titles trimmed and lowercased as models do.
        assert_eq!(
            dms,
            [
                DmDecl {
                    name: "audit".to_string(),
                    channel: DmChannel::Session("12345678-1234-1234-1234-1234567890ab".to_string()),
                    prompt: None,
                },
                DmDecl {
                    name: "bare".to_string(),
                    channel: DmChannel::Session("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string()),
                    prompt: None,
                },
                DmDecl {
                    name: "notes".to_string(),
                    channel: DmChannel::Title("classifier notes".to_string()),
                    prompt: None,
                },
                DmDecl {
                    name: "ops".to_string(),
                    channel: DmChannel::Main,
                    prompt: None,
                },
                DmDecl {
                    name: "quick".to_string(),
                    channel: DmChannel::Volatile,
                    prompt: None,
                },
                DmDecl {
                    name: "triage_queue".to_string(),
                    channel: DmChannel::Volatile,
                    prompt: None,
                },
            ]
        );
        assert!(
            parse_dm_declarations(env_vars(&[]).into_iter())
                .unwrap()
                .is_empty()
        );
        // An empty SHIM_DM_CHANNEL means unset and
        // declares no decision model named channel.
        assert!(
            parse_dm_declarations(env_vars(&[("SHIM_DM_CHANNEL", "  ")]).into_iter())
                .unwrap()
                .is_empty()
        );
        assert!(!DmChannel::Volatile.is_shared());
        assert!(DmChannel::Main.is_shared());
    }

    #[test]
    fn parse_dm_declarations_rejects_bad_input() {
        for pairs in [
            vec![("SHIM_DM_X", "sometimes")],
            vec![("SHIM_DM_X", "volatile:archive")],
            vec![("SHIM_DM_X", "volatile:keep")],
            vec![("SHIM_DM_X", "session:not-a-uuid")],
            vec![("SHIM_DM_X", "title:  ")],
            vec![("SHIM_DM_X", "")],
            vec![("SHIM_DM_X", "Main")],
            vec![("SHIM_DM_", "volatile")],
            vec![("SHIM_DM_A-B", "volatile")],
            vec![("SHIM_DM_X", "volatile"), ("SHIM_DM_x", "main")],
        ] {
            let err = parse_dm_declarations(env_vars(&pairs).into_iter()).unwrap_err();
            assert!(err.contains("SHIM_DM"), "{err}");
        }
        // SHIM_DM_CHANNEL refuses startup and names the
        // declaration form, whatever value it carries.
        for value in ["volatile", "main", "title:notes"] {
            let err = parse_dm_declarations(env_vars(&[("SHIM_DM_CHANNEL", value)]).into_iter())
                .unwrap_err();
            assert!(err.contains("SHIM_DM_CHANNEL"), "{err}");
            assert!(err.contains("SHIM_DM_<NAME>"), "{err}");
        }
    }

    #[test]
    fn parse_dm_prompt_key_cases() {
        let dms = parse_dm_declarations(
            env_vars(&[
                ("SHIM_DM_TRIAGE", "volatile"),
                ("SHIM_DM_TRIAGE_PROMPT", "  Judge only the state.  "),
                ("SHIM_DM_OPS", "main"),
            ])
            .into_iter(),
        )
        .unwrap();
        assert_eq!(dms[0].name, "ops");
        assert_eq!(dms[0].prompt, None);
        assert_eq!(dms[1].name, "triage");
        assert_eq!(dms[1].prompt, Some("Judge only the state.".to_string()));
        for pairs in [
            vec![("SHIM_DM_GHOST_PROMPT", "hi")],
            vec![("SHIM_DM_X", "volatile"), ("SHIM_DM_X_PROMPT", "  ")],
            vec![
                ("SHIM_DM_X", "volatile"),
                ("SHIM_DM_X_PROMPT", "one"),
                ("SHIM_DM_x_PROMPT", "two"),
            ],
            vec![("SHIM_DM__PROMPT", "hi")],
        ] {
            let err = parse_dm_declarations(env_vars(&pairs).into_iter()).unwrap_err();
            assert!(err.contains("SHIM_DM"), "{err}");
        }
    }

    #[test]
    fn dm_name_collisions_refuse() {
        let models = parse_model_declarations(
            env_vars(&[("SHIM_MODEL_TRIAGE", "volatile")]).into_iter(),
            CloseStrategy::Archive,
        )
        .unwrap();
        let dms =
            parse_dm_declarations(env_vars(&[("SHIM_DM_triage", "main")]).into_iter()).unwrap();
        let err = check_declared_name_collisions(&models, &dms).unwrap_err();
        assert!(err.contains("SHIM_MODEL_TRIAGE"), "{err}");
        assert!(err.contains("SHIM_DM_TRIAGE"), "{err}");
        let disjoint =
            parse_dm_declarations(env_vars(&[("SHIM_DM_OPS", "main")]).into_iter()).unwrap();
        assert!(check_declared_name_collisions(&models, &disjoint).is_ok());
    }

    #[test]
    fn validate_scopes_dm_cases() {
        let config = Config {
            default_model: Some("muse".to_string()),
            models: vec![ModelDecl {
                name: "guest".to_string(),
                kind: ModelKind::Volatile(CloseStrategy::Delete),
                prompt: None,
            }],
            dms: vec![DmDecl {
                name: "triage".to_string(),
                channel: DmChannel::Volatile,
                prompt: None,
            }],
            // One scope set over the union namespace:
            // model plus decision model, decision model
            // alone, and unscoped all validate.
            api_keys: parse_api_keys("k1=guest+triage,k2=TRIAGE,k3,k4=").unwrap(),
            ..Config::default()
        };
        assert!(validate_scopes(&config).is_ok());
        let unknown = Config {
            api_keys: parse_api_keys("k1=ghost").unwrap(),
            ..config.clone()
        };
        assert!(
            validate_scopes(&unknown)
                .unwrap_err()
                .contains("undeclared model or decision model")
        );
        // A decision model named as the discovered
        // default model refuses after discovery.
        let default_collision = Config {
            dms: vec![DmDecl {
                name: "muse".to_string(),
                channel: DmChannel::Main,
                prompt: None,
            }],
            api_keys: Vec::new(),
            ..config.clone()
        };
        let err = validate_scopes(&default_collision).unwrap_err();
        assert!(err.contains("SHIM_DM_MUSE"), "{err}");
        assert!(err.contains("default model"), "{err}");
        // A decision model named as a declared model
        // refuses in the same validation.
        let declared_collision = Config {
            dms: vec![DmDecl {
                name: "guest".to_string(),
                channel: DmChannel::Main,
                prompt: None,
            }],
            api_keys: Vec::new(),
            ..config
        };
        assert!(
            validate_scopes(&declared_collision)
                .unwrap_err()
                .contains("disjoint")
        );
    }

    #[test]
    fn parse_volatile_strategy_cases() {
        assert_eq!(parse_volatile_strategy(""), Ok(CloseStrategy::Archive));
        assert_eq!(
            parse_volatile_strategy(" archive "),
            Ok(CloseStrategy::Archive)
        );
        assert_eq!(parse_volatile_strategy("delete"), Ok(CloseStrategy::Delete));
        for raw in ["DELETE", "keep", "true"] {
            assert!(
                parse_volatile_strategy(raw)
                    .unwrap_err()
                    .contains("SHIM_VOLATILE_STRATEGY")
            );
        }
    }

    #[test]
    fn parse_model_prompt_key_cases() {
        let models = parse_model_declarations(
            env_vars(&[
                ("SHIM_MODEL_GUEST", "volatile:delete"),
                ("SHIM_MODEL_GUEST_PROMPT", "  Answer only the request.  "),
                ("SHIM_MODEL_SCRATCH", "volatile"),
            ])
            .into_iter(),
            CloseStrategy::Archive,
        )
        .unwrap();
        assert_eq!(models[0].name, "guest");
        assert_eq!(
            models[0].prompt,
            Some("Answer only the request.".to_string())
        );
        assert_eq!(models[1].prompt, None);
        for pairs in [
            vec![("SHIM_MODEL_GHOST_PROMPT", "hi")],
            vec![("SHIM_MODEL_X", "volatile"), ("SHIM_MODEL_X_PROMPT", "  ")],
            vec![
                ("SHIM_MODEL_X", "volatile"),
                ("SHIM_MODEL_X_PROMPT", "one"),
                ("SHIM_MODEL_x_PROMPT", "two"),
            ],
            vec![("SHIM_MODEL__PROMPT", "hi")],
        ] {
            let err =
                parse_model_declarations(env_vars(&pairs).into_iter(), CloseStrategy::Archive)
                    .unwrap_err();
            assert!(err.contains("SHIM_MODEL"), "{err}");
        }
    }
}
