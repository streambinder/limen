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

#[derive(Debug, Clone)]
pub struct Config {
    pub socket_path: String,
    pub port: u16,
    pub timeout: Duration,
    pub model_aliases: Vec<String>,
    /// Named sessions: lowercase name to session UUID.
    pub session_aliases: HashMap<String, String>,
    /// Custom prompt per named session, keyed by lowercase name.
    pub session_prompts: HashMap<String, String>,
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
    /// keys, sorted by exposed name. Empty keeps the legacy
    /// alias surface exactly as before.
    pub models: Vec<ModelDecl>,
    /// The global volatile close default from
    /// `SHIM_VOLATILE_STRATEGY`; a per-model suffix overrides
    /// it at parse time. The orphan sweep closes with it.
    pub volatile_strategy: CloseStrategy,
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
}

impl Default for Config {
    fn default() -> Self {
        Config {
            socket_path: DEFAULT_SOCKET_PATH.to_string(),
            port: DEFAULT_PORT,
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_S),
            model_aliases: Vec::new(),
            session_aliases: HashMap::new(),
            session_prompts: HashMap::new(),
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

fn env_list(name: &str) -> Vec<String> {
    env::var(name)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

/// Parse `SHIM_SESSION_ALIASES`: a JSON object mapping a session
/// name to a session UUID, for example
/// `{"alice": "12345678-1234-1234-1234-1234567890ab"}`. Names are
/// matched case-insensitively; `main` is reserved and rejected.
pub fn parse_session_aliases(raw: &str) -> Result<HashMap<String, String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(HashMap::new());
    }
    let parsed: HashMap<String, String> = serde_json::from_str(trimmed)
        .map_err(|err| format!("SHIM_SESSION_ALIASES is not a JSON object: {err}"))?;
    let mut out = HashMap::new();
    for (name, uuid) in parsed {
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty() || name.contains('/') || name.contains(char::is_whitespace) {
            return Err(format!(
                "SHIM_SESSION_ALIASES has an invalid session name {name:?}"
            ));
        }
        if name == "main" {
            return Err("SHIM_SESSION_ALIASES must not define \"main\"".to_string());
        }
        let uuid = uuid.trim().to_ascii_lowercase();
        if !is_uuid(&uuid) {
            return Err(format!(
                "SHIM_SESSION_ALIASES[{name}] is not a UUID: {uuid:?}"
            ));
        }
        if out.insert(name.clone(), uuid).is_some() {
            return Err(format!("SHIM_SESSION_ALIASES defines {name:?} twice"));
        }
    }
    Ok(out)
}

/// Parse `SHIM_SESSION_PROMPTS`: a JSON object mapping a session
/// name to its custom prompt. Every name must have a session alias
/// or a declared model; prompts are empty when unset. One prompt
/// surface serves both configuration forms.
pub fn parse_session_prompts(
    raw: &str,
    aliases: &HashMap<String, String>,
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
        if !aliases.contains_key(&name) && !models.iter().any(|model| model.name == name) {
            return Err(format!("SHIM_SESSION_PROMPTS[{name}] has no session alias"));
        }
        let prompt = prompt.trim().to_string();
        if prompt.is_empty() {
            return Err(format!("SHIM_SESSION_PROMPTS[{name}] is empty"));
        }
        out.insert(name, prompt);
    }
    Ok(out)
}

/// The scope of one API key: the session UUIDs of the legacy
/// `key:session1;session2` form, or the declared model names
/// of the `key=model1+model2` form. An empty set authorizes
/// nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyScope {
    Sessions(HashSet<String>),
    Models(HashSet<String>),
}

/// One API key with its optional scope: `None` is full access.
#[derive(Debug, Clone)]
pub struct ApiKey {
    pub key: String,
    pub scope: Option<KeyScope>,
}

/// Parse `SHIM_API_KEYS`: comma-separated items, each a key or a
/// key with a scope. The model form `key=model1+model2` limits
/// the key to declared models; the legacy form
/// `key:session1;session2` limits it to named sessions,
/// resolved to session UUIDs here. An unknown scope name, a
/// duplicate key value, or an empty key fails startup, so a
/// misconfigured scope never silently opens or closes access.
pub fn parse_api_keys(
    raw: &str,
    session_aliases: &HashMap<String, String>,
    models: &[ModelDecl],
) -> Result<Vec<ApiKey>, String> {
    let mut keys = Vec::new();
    for item in raw.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let (key, scope) = if let Some((key, scope_raw)) = item.split_once('=') {
            let mut set = HashSet::new();
            for name in scope_raw.split('+') {
                let name = name.trim().to_ascii_lowercase();
                if name.is_empty() {
                    continue;
                }
                if !models.iter().any(|model| model.name == name) {
                    return Err(format!(
                        "SHIM_API_KEYS scope names an undeclared model {name:?}"
                    ));
                }
                set.insert(name);
            }
            (key.trim(), Some(KeyScope::Models(set)))
        } else if let Some((key, scope_raw)) = item.split_once(':') {
            let mut set = HashSet::new();
            for name in scope_raw.split(';') {
                let name = name.trim().to_ascii_lowercase();
                if name.is_empty() {
                    continue;
                }
                let Some(uuid) = session_aliases.get(&name) else {
                    return Err(format!(
                        "SHIM_API_KEYS scope names an unknown session {name:?}"
                    ));
                };
                set.insert(uuid.clone());
            }
            (key.trim(), Some(KeyScope::Sessions(set)))
        } else {
            (item, None)
        };
        if key.is_empty() {
            return Err("SHIM_API_KEYS has an empty key".to_string());
        }
        if keys.iter().any(|k: &ApiKey| k.key == key) {
            return Err(format!("SHIM_API_KEYS defines {key:?} twice"));
        }
        keys.push(ApiKey {
            key: key.to_string(),
            scope,
        });
    }
    Ok(keys)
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

/// Parse the `SHIM_MODEL_<NAME>` declarations from an
/// environment iterator. `SHIM_MODEL_ALIASES` is the legacy
/// alias variable, never a declaration. The exposed name is
/// the suffix in lowercase; letters, digits, and underscores
/// only. Declarations come back sorted by name, so the
/// models list is deterministic. A duplicate name, an
/// invalid name, or an invalid value fails startup.
pub fn parse_model_declarations(
    vars: impl Iterator<Item = (String, String)>,
    default_strategy: CloseStrategy,
) -> Result<Vec<ModelDecl>, String> {
    let mut models: Vec<ModelDecl> = Vec::new();
    for (key, value) in vars {
        if key == "SHIM_MODEL_ALIASES" {
            continue;
        }
        let Some(suffix) = key.strip_prefix("SHIM_MODEL_") else {
            continue;
        };
        if suffix.is_empty()
            || !suffix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(format!("{key} is not a valid model declaration name"));
        }
        let name = suffix.to_ascii_lowercase();
        if models.iter().any(|model| model.name == name) {
            return Err(format!("SHIM_MODEL_ declares {name:?} twice"));
        }
        let kind = parse_model_value(&key, &value, default_strategy)?;
        models.push(ModelDecl { name, kind });
    }
    models.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(models)
}

/// The startup warning lines for the configuration: one
/// deprecation line when legacy alias or session-scope
/// configuration is present, and one line per declared
/// model name that collides with a legacy alias. The model
/// wins over the alias.
pub fn startup_warnings(config: &Config) -> Vec<String> {
    let mut warnings = Vec::new();
    let legacy_scope = config
        .api_keys
        .iter()
        .any(|key| matches!(key.scope, Some(KeyScope::Sessions(_))));
    if !config.model_aliases.is_empty() || !config.session_aliases.is_empty() || legacy_scope {
        warnings.push(
            "legacy alias configuration is deprecated; declare models with SHIM_MODEL_<NAME>"
                .to_string(),
        );
    }
    for model in &config.models {
        let collides = config.session_aliases.contains_key(&model.name)
            || config
                .model_aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(&model.name));
        if collides {
            warnings.push(format!(
                "declared model {:?} collides with a legacy alias; the model wins",
                model.name
            ));
        }
    }
    warnings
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
        let models = parse_model_declarations(env::vars(), volatile_strategy)?;
        let session_aliases =
            parse_session_aliases(&env::var("SHIM_SESSION_ALIASES").unwrap_or_default())?;
        let session_prompts = parse_session_prompts(
            &env::var("SHIM_SESSION_PROMPTS").unwrap_or_default(),
            &session_aliases,
            &models,
        )?;
        let api_keys = parse_api_keys(
            &env::var("SHIM_API_KEYS").unwrap_or_default(),
            &session_aliases,
            &models,
        )?;
        let config = Config {
            socket_path: env::var("MUSEGADGET_SOCKET")
                .unwrap_or_else(|_| DEFAULT_SOCKET_PATH.to_string()),
            port: env_u16("SHIM_PORT", DEFAULT_PORT)?,
            timeout: Duration::from_secs(env_u64("SHIM_TIMEOUT_S", DEFAULT_TIMEOUT_S)?),
            model_aliases: env_list("SHIM_MODEL_ALIASES"),
            session_aliases,
            session_prompts,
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
        };
        for warning in startup_warnings(&config) {
            log(&warning);
        }
        Ok(config)
    }

    /// A config for tests: one alias, no keys, tiny waits.
    pub fn test_default() -> Config {
        Config {
            socket_path: "/nonexistent/gadget.sock".to_string(),
            port: 0,
            model_aliases: vec!["muse".to_string()],
            discovery_wait: Duration::from_secs(0),
            discovery_poll: Duration::from_millis(0),
            reply_wait_s: 30,
            reply_poll: Duration::from_millis(10),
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
        assert!(config.session_aliases.is_empty());
        assert!(config.session_prompts.is_empty());
        assert!(config.web_cookie.is_none());
        assert_eq!(config.web_api_base, "https://api.muse.ai");
        assert_eq!(config.web_cookie_base, "https://muse.ai");
        assert!(config.vm_id.is_none());
        assert_eq!(config.state_dir, PathBuf::from("/var/lib/musegadget"));
        assert!(config.auto_mark_read);
        assert!(config.models.is_empty());
        assert_eq!(config.volatile_strategy, CloseStrategy::Archive);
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
    fn parse_session_aliases_cases() {
        assert!(parse_session_aliases("").unwrap().is_empty());
        assert!(parse_session_aliases("  ").unwrap().is_empty());
        let one =
            parse_session_aliases(r#"{"Alice": "12345678-1234-1234-1234-1234567890AB"}"#).unwrap();
        assert_eq!(
            one.get("alice"),
            Some(&"12345678-1234-1234-1234-1234567890ab".to_string())
        );
        assert!(parse_session_aliases("not json").is_err());
        assert!(parse_session_aliases(r#"["alice"]"#).is_err());
        assert!(
            parse_session_aliases(r#"{"alice": "not-a-uuid"}"#)
                .unwrap_err()
                .contains("is not a UUID")
        );
        assert!(
            parse_session_aliases(r#"{"main": "12345678-1234-1234-1234-1234567890ab"}"#)
                .unwrap_err()
                .contains("must not define")
        );
        assert!(
            parse_session_aliases(r#"{"a/b": "12345678-1234-1234-1234-1234567890ab"}"#).is_err()
        );
        assert!(
            parse_session_aliases(
                r#"{"Alice": "12345678-1234-1234-1234-1234567890ab", "alice": "12345678-1234-1234-1234-1234567890ab"}"#
            )
            .unwrap_err()
            .contains("twice")
        );
    }

    #[test]
    fn parse_session_prompts_cases() {
        let aliases =
            parse_session_aliases(r#"{"alice": "12345678-1234-1234-1234-1234567890ab"}"#).unwrap();
        assert!(parse_session_prompts("", &aliases, &[]).unwrap().is_empty());
        let one = parse_session_prompts(
            r#"{"Alice": "  You are talking to Alice.  "}"#,
            &aliases,
            &[],
        )
        .unwrap();
        assert_eq!(
            one.get("alice"),
            Some(&"You are talking to Alice.".to_string())
        );
        assert!(
            parse_session_prompts(r#"{"bob": "hi"}"#, &aliases, &[])
                .unwrap_err()
                .contains("has no session alias")
        );
        assert!(
            parse_session_prompts(r#"{"alice": "  "}"#, &aliases, &[])
                .unwrap_err()
                .contains("is empty")
        );
        assert!(parse_session_prompts("not json", &aliases, &[]).is_err());
    }

    #[test]
    fn parse_api_keys_cases() {
        let aliases = parse_session_aliases(
            r#"{"alice": "12345678-1234-1234-1234-1234567890ab", "bob": "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"}"#,
        )
        .unwrap();
        assert!(parse_api_keys("", &aliases, &[]).unwrap().is_empty());
        assert!(parse_api_keys("  ", &aliases, &[]).unwrap().is_empty());
        let one = parse_api_keys("k1", &aliases, &[]).unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].key, "k1");
        assert!(one[0].scope.is_none());
        let one = parse_api_keys("k1:alice", &aliases, &[]).unwrap();
        assert_eq!(
            one[0].scope,
            Some(KeyScope::Sessions(HashSet::from([
                "12345678-1234-1234-1234-1234567890ab".to_string()
            ])))
        );
        let one = parse_api_keys("k1:Alice;BOB", &aliases, &[]).unwrap();
        assert_eq!(
            one[0].scope,
            Some(KeyScope::Sessions(HashSet::from([
                "12345678-1234-1234-1234-1234567890ab".to_string(),
                "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string(),
            ])))
        );
        let one = parse_api_keys("k1:", &aliases, &[]).unwrap();
        assert_eq!(one[0].scope, Some(KeyScope::Sessions(HashSet::new())));
        let two = parse_api_keys(" k1 , k2:alice ", &aliases, &[]).unwrap();
        assert_eq!(two.len(), 2);
        assert_eq!(two[0].key, "k1");
        assert!(two[0].scope.is_none());
        assert_eq!(two[1].key, "k2");
        assert!(
            parse_api_keys("k1:mallory", &aliases, &[])
                .unwrap_err()
                .contains("unknown session")
        );
        assert!(
            parse_api_keys("k1,k1:alice", &aliases, &[])
                .unwrap_err()
                .contains("twice")
        );
        assert!(
            parse_api_keys(":alice", &aliases, &[])
                .unwrap_err()
                .contains("empty key")
        );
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
                ("SHIM_MODEL_ALIASES", "muse,other"),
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
                },
                ModelDecl {
                    name: "bob".to_string(),
                    kind: ModelKind::Session("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string()),
                },
                ModelDecl {
                    name: "scratch".to_string(),
                    kind: ModelKind::Volatile(CloseStrategy::Archive),
                },
                ModelDecl {
                    name: "work".to_string(),
                    kind: ModelKind::Title("work notes".to_string()),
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
    fn parse_api_keys_model_scope_cases() {
        let models = parse_model_declarations(
            env_vars(&[
                ("SHIM_MODEL_SCRATCH", "volatile"),
                ("SHIM_MODEL_WORK", "title:work"),
            ])
            .into_iter(),
            CloseStrategy::Archive,
        )
        .unwrap();
        let none: HashMap<String, String> = HashMap::new();
        let keys = parse_api_keys("k1=scratch+WORK,k2,k3=", &none, &models).unwrap();
        assert_eq!(
            keys[0].scope,
            Some(KeyScope::Models(HashSet::from([
                "scratch".to_string(),
                "work".to_string(),
            ])))
        );
        assert!(keys[1].scope.is_none());
        assert_eq!(keys[2].scope, Some(KeyScope::Models(HashSet::new())));
        assert!(
            parse_api_keys("k1=ghost", &none, &models)
                .unwrap_err()
                .contains("undeclared model")
        );
        assert!(
            parse_api_keys("=scratch", &none, &models)
                .unwrap_err()
                .contains("empty key")
        );
    }

    #[test]
    fn parse_session_prompts_accepts_declared_model() {
        let models = parse_model_declarations(
            env_vars(&[("SHIM_MODEL_SCRATCH", "volatile")]).into_iter(),
            CloseStrategy::Archive,
        )
        .unwrap();
        let none: HashMap<String, String> = HashMap::new();
        let prompts = parse_session_prompts(r#"{"scratch": "Be brief."}"#, &none, &models).unwrap();
        assert_eq!(prompts.get("scratch"), Some(&"Be brief.".to_string()));
    }

    #[test]
    fn startup_warnings_cases() {
        assert!(startup_warnings(&Config::default()).is_empty());
        let legacy = Config {
            session_aliases: HashMap::from([(
                "alice".to_string(),
                "12345678-1234-1234-1234-1234567890ab".to_string(),
            )]),
            ..Config::default()
        };
        let warnings = startup_warnings(&legacy);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("deprecated"));
        let colliding = Config {
            model_aliases: vec!["muse".to_string()],
            models: vec![
                ModelDecl {
                    name: "muse".to_string(),
                    kind: ModelKind::Volatile(CloseStrategy::Archive),
                },
                ModelDecl {
                    name: "scratch".to_string(),
                    kind: ModelKind::Volatile(CloseStrategy::Archive),
                },
            ],
            ..Config::default()
        };
        let warnings = startup_warnings(&colliding);
        assert_eq!(warnings.len(), 2);
        assert!(warnings[1].contains("collides"));
        assert!(warnings[1].contains("muse"));
    }
}
