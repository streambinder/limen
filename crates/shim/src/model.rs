//! Model addressing: session id sanitizing, `resolve_model` and the
//! `/v1/models` listing. Direct port of the Python helpers.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};
use uuid::Uuid;

use crate::config::ModelDecl;

/// The UUIDv5 namespace for deterministic session labels. A
/// session source value that is not a UUID maps to
/// `Uuid::new_v5(&LABEL_NAMESPACE, label)`, so the same label
/// resolves to the same session across restarts. The value is
/// fixed: changing it would move every labelled session.
pub const LABEL_NAMESPACE: Uuid = Uuid::from_u128(0x72c9_5acd_7e31_4346_8908_04ac_b3de_ba44);

/// Resolve a session source value to the session id the service
/// gets: a UUID passes through lowercased, `main` means the main
/// chat, and any other label maps deterministically to a UUIDv5
/// under `LABEL_NAMESPACE`. Labels are lowercased first, so
/// `Alice` and `alice` name the same session. A generic OpenAI
/// client can therefore name a session with the `user` field,
/// which the gateway would otherwise reject with HTTP 400.
pub fn resolve_session_source(source: &str) -> Option<String> {
    if source.eq_ignore_ascii_case("main") {
        return None;
    }
    if is_uuid(source) {
        return Some(source.to_ascii_lowercase());
    }
    Some(Uuid::new_v5(&LABEL_NAMESPACE, source.to_ascii_lowercase().as_bytes()).to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRoute {
    pub alias: String,
    pub session_id: Option<String>,
    /// The named session alias the model resolved through, if any.
    pub session_alias: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ModelAddressError {
    pub message: String,
    pub status: u16,
    pub code: &'static str,
}

pub(crate) fn is_uuid(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (i, &b) in bytes.iter().enumerate() {
        match i {
            8 | 13 | 18 | 23 => {
                if b != b'-' {
                    return false;
                }
            }
            _ => {
                if !b.is_ascii_hexdigit() {
                    return false;
                }
            }
        }
    }
    true
}

/// Resolve a model string to its alias and conversation.
///
/// Forms: `<alias>`, `<alias>/main`, `<alias>/<uuid>`,
/// `<alias>/<name>`. The conversation in the model wins over the
/// session source; a bare alias uses the session source, or the main
/// chat when there is none. A session source that is not a UUID is a
/// label: it maps to a UUIDv5 under `LABEL_NAMESPACE`, and `main`
/// means the main chat. Alias matching is case-insensitive and
/// the returned alias is the configured spelling. A `<name>` is a
/// session alias from the configuration: it maps to a session UUID.
/// Unknown aliases are 404 `model_not_found`; a malformed
/// conversation is 400 `invalid_model`.
pub fn resolve_model(
    model: &str,
    session_source: Option<&str>,
    aliases: &[String],
    session_aliases: &HashMap<String, String>,
) -> Result<ModelRoute, ModelAddressError> {
    let trimmed = model.trim();
    let (name, conversation) = match trimmed.split_once('/') {
        Some((name, conversation)) => (name, Some(conversation)),
        None => (trimmed, None),
    };
    let Some(canonical) = aliases
        .iter()
        .find(|alias| alias.eq_ignore_ascii_case(name))
    else {
        return Err(ModelAddressError {
            message: format!("The model `{model}` does not exist"),
            status: 404,
            code: "model_not_found",
        });
    };
    let alias = canonical.clone();
    match conversation {
        None => Ok(ModelRoute {
            alias,
            session_id: session_source.and_then(resolve_session_source),
            session_alias: None,
        }),
        Some("main") => Ok(ModelRoute {
            alias,
            session_id: None,
            session_alias: None,
        }),
        Some(conversation) if is_uuid(conversation) => Ok(ModelRoute {
            alias,
            session_id: Some(conversation.to_ascii_lowercase()),
            session_alias: None,
        }),
        Some(conversation) => {
            let key = conversation.to_ascii_lowercase();
            match session_aliases.get(&key) {
                Some(uuid) => Ok(ModelRoute {
                    alias,
                    session_id: Some(uuid.clone()),
                    session_alias: Some(key),
                }),
                None => Err(ModelAddressError {
                    message: format!(
                        "Invalid model `{model}`: expected <alias> or <alias>/<uuid> or <alias>/<name> or <alias>/main"
                    ),
                    status: 400,
                    code: "invalid_model",
                }),
            }
        }
    }
}

/// The `/v1/models` entries for the configured aliases, plus one
/// `<alias>/<name>` entry per session alias, under the first alias.
/// `allowed` holds the session UUIDs a scoped key may use: with a
/// scope, only the in-scope session entries appear. `None` lists
/// everything, as today.
pub fn model_list(
    aliases: &[String],
    context_window: u64,
    session_aliases: &HashMap<String, String>,
    allowed: Option<&HashSet<String>>,
) -> Value {
    let mut entries: Vec<Value> = aliases
        .iter()
        .map(|alias| {
            json!({
                "id": alias,
                "object": "model",
                "created": 0,
                "owned_by": "musegadget-shim",
                "context_window": context_window,
            })
        })
        .collect();
    if let Some(first) = aliases.first() {
        let mut names: Vec<&String> = session_aliases.keys().collect();
        names.sort();
        for name in names {
            if let Some(allowed) = allowed
                && !allowed.contains(&session_aliases[name])
            {
                continue;
            }
            entries.push(json!({
                "id": format!("{first}/{name}"),
                "object": "model",
                "created": 0,
                "owned_by": "musegadget-shim",
                "context_window": context_window,
            }));
        }
    }
    Value::Array(entries)
}

/// The `/v1/models` entries for the declared models, in
/// declaration order. `allowed` holds the model names a
/// scoped key may reach; `None` lists every declaration.
pub fn declared_model_list(
    models: &[ModelDecl],
    context_window: u64,
    allowed: Option<&HashSet<String>>,
) -> Value {
    Value::Array(
        models
            .iter()
            .filter(|model| allowed.is_none_or(|allowed| allowed.contains(&model.name)))
            .map(|model| {
                json!({
                    "id": model.name,
                    "object": "model",
                    "created": 0,
                    "owned_by": "musegadget-shim",
                    "context_window": context_window,
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aliases() -> Vec<String> {
        vec!["muse".to_string()]
    }

    #[test]
    fn session_source_uuid_passes_through_lowercased() {
        assert_eq!(
            resolve_session_source("12345678-1234-1234-1234-1234567890AB"),
            Some("12345678-1234-1234-1234-1234567890ab".to_string())
        );
    }

    #[test]
    fn session_source_main_is_main_chat() {
        assert_eq!(resolve_session_source("main"), None);
        assert_eq!(resolve_session_source("MAIN"), None);
    }

    #[test]
    fn session_source_label_maps_to_stable_uuidv5() {
        assert_eq!(
            resolve_session_source("alice"),
            Some("a42ffa64-cdec-5369-be93-0242827856f6".to_string())
        );
        assert_eq!(
            resolve_session_source("probe-label"),
            Some("6a786da3-6341-5ac1-99aa-5c7e096d31ae".to_string())
        );
        assert_eq!(
            resolve_session_source("alice"),
            resolve_session_source("alice")
        );
        assert_ne!(
            resolve_session_source("alice"),
            resolve_session_source("bob")
        );
    }

    #[test]
    fn session_source_label_is_case_insensitive() {
        assert_eq!(
            resolve_session_source("Alice"),
            resolve_session_source("alice")
        );
    }

    #[test]
    fn resolve_bare_alias_uses_session_source() {
        let none: HashMap<String, String> = HashMap::new();
        assert_eq!(
            resolve_model("muse", Some("sess-9"), &aliases(), &none).unwrap(),
            ModelRoute {
                alias: "muse".to_string(),
                session_id: Some("22322fab-9225-5897-ab91-a496539de9ba".to_string()),
                session_alias: None,
            }
        );
        assert_eq!(
            resolve_model("muse", None, &aliases(), &none).unwrap(),
            ModelRoute {
                alias: "muse".to_string(),
                session_id: None,
                session_alias: None,
            }
        );
    }

    #[test]
    fn resolve_alias_match_is_case_insensitive() {
        let aliases = vec!["Muse".to_string()];
        let none: HashMap<String, String> = HashMap::new();
        for form in ["muse", "Muse", "MUSE", "mUsE"] {
            assert_eq!(
                resolve_model(form, None, &aliases, &none).unwrap(),
                ModelRoute {
                    alias: "Muse".to_string(),
                    session_id: None,
                    session_alias: None,
                },
                "{form}"
            );
        }
        let route = resolve_model(
            "muse/12345678-1234-1234-1234-1234567890AB",
            Some("sess-9"),
            &aliases,
            &none,
        )
        .unwrap();
        assert_eq!(route.alias, "Muse");
        assert_eq!(
            route.session_id,
            Some("12345678-1234-1234-1234-1234567890ab".to_string())
        );
        assert_eq!(
            resolve_model("MUSE/main", Some("sess-9"), &aliases, &none).unwrap(),
            ModelRoute {
                alias: "Muse".to_string(),
                session_id: None,
                session_alias: None,
            }
        );
    }

    #[test]
    fn resolve_slash_uuid_wins_over_header() {
        let none: HashMap<String, String> = HashMap::new();
        let route = resolve_model(
            "muse/12345678-1234-1234-1234-1234567890AB",
            Some("sess-9"),
            &aliases(),
            &none,
        )
        .unwrap();
        assert_eq!(
            route,
            ModelRoute {
                alias: "muse".to_string(),
                session_id: Some("12345678-1234-1234-1234-1234567890ab".to_string()),
                session_alias: None,
            }
        );
    }

    #[test]
    fn resolve_slash_main_is_main_even_with_header() {
        let none: HashMap<String, String> = HashMap::new();
        assert_eq!(
            resolve_model("muse/main", Some("sess-9"), &aliases(), &none).unwrap(),
            ModelRoute {
                alias: "muse".to_string(),
                session_id: None,
                session_alias: None,
            }
        );
    }

    #[test]
    fn resolve_unknown_alias_is_404() {
        let none: HashMap<String, String> = HashMap::new();
        let err = resolve_model("nope", None, &aliases(), &none).unwrap_err();
        assert_eq!(err.status, 404);
        assert_eq!(err.code, "model_not_found");
        assert_eq!(err.message, "The model `nope` does not exist");
    }

    #[test]
    fn resolve_bad_conversation_is_400() {
        let none: HashMap<String, String> = HashMap::new();
        for bad in [
            "muse/not-a-name",
            "muse/",
            "muse/12345678-1234-1234-1234-1234567890ab/extra",
            "muse/12345678",
        ] {
            let err = resolve_model(bad, None, &aliases(), &none).unwrap_err();
            assert_eq!(err.status, 400, "{bad}");
            assert_eq!(err.code, "invalid_model", "{bad}");
        }
    }

    #[test]
    fn resolve_label_source_maps_to_uuidv5() {
        let none: HashMap<String, String> = HashMap::new();
        assert_eq!(
            resolve_model("muse", Some("alice"), &aliases(), &none).unwrap(),
            ModelRoute {
                alias: "muse".to_string(),
                session_id: Some("a42ffa64-cdec-5369-be93-0242827856f6".to_string()),
                session_alias: None,
            }
        );
        assert_eq!(
            resolve_model("muse", Some("main"), &aliases(), &none).unwrap(),
            ModelRoute {
                alias: "muse".to_string(),
                session_id: None,
                session_alias: None,
            }
        );
    }

    #[test]
    fn resolve_default_id_is_unknown() {
        let none: HashMap<String, String> = HashMap::new();
        // The Python suite checks that a placeholder name is not an alias.
        let err = resolve_model("limen", None, &aliases(), &none).unwrap_err();
        assert_eq!(err.status, 404);
        assert_eq!(err.code, "model_not_found");
    }

    #[test]
    fn model_list_lists_configured_aliases() {
        let two = vec!["muse".to_string(), "other".to_string()];
        let none: HashMap<String, String> = HashMap::new();
        let list = model_list(&two, 1_000_000, &none, None);
        let ids: Vec<&str> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["muse", "other"]);
        assert!(
            list.as_array()
                .unwrap()
                .iter()
                .all(|m| m["context_window"].as_u64() == Some(1_000_000))
        );
        let one = model_list(&aliases()[..], 1_000_000, &none, None);
        assert_eq!(one.as_array().unwrap().len(), 1);
    }

    #[test]
    fn resolve_session_alias_maps_to_uuid() {
        let sessions: HashMap<String, String> = HashMap::from([(
            "alice".to_string(),
            "12345678-1234-1234-1234-1234567890ab".to_string(),
        )]);
        let route = resolve_model("muse/alice", Some("sess-9"), &aliases(), &sessions).unwrap();
        assert_eq!(
            route,
            ModelRoute {
                alias: "muse".to_string(),
                session_id: Some("12345678-1234-1234-1234-1234567890ab".to_string()),
                session_alias: Some("alice".to_string()),
            }
        );
        let route = resolve_model("MUSE/ALICE", None, &aliases(), &sessions).unwrap();
        assert_eq!(route.session_alias, Some("alice".to_string()));
    }

    #[test]
    fn model_list_lists_session_aliases() {
        let sessions: HashMap<String, String> = HashMap::from([
            (
                "bob".to_string(),
                "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string(),
            ),
            (
                "alice".to_string(),
                "12345678-1234-1234-1234-1234567890ab".to_string(),
            ),
        ]);
        let list = model_list(&aliases()[..], 1_000_000, &sessions, None);
        let ids: Vec<&str> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["muse", "muse/alice", "muse/bob"]);
    }

    #[test]
    fn model_list_scope_hides_out_of_scope_sessions() {
        let sessions: HashMap<String, String> = HashMap::from([
            (
                "bob".to_string(),
                "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_string(),
            ),
            (
                "alice".to_string(),
                "12345678-1234-1234-1234-1234567890ab".to_string(),
            ),
        ]);
        let allowed = HashSet::from(["12345678-1234-1234-1234-1234567890ab".to_string()]);
        let list = model_list(&aliases()[..], 1_000_000, &sessions, Some(&allowed));
        let ids: Vec<&str> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["muse", "muse/alice"]);
        let list = model_list(&aliases()[..], 1_000_000, &sessions, Some(&HashSet::new()));
        let ids: Vec<&str> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["muse"]);
    }

    #[test]
    fn declared_model_list_filters_by_scope() {
        use crate::config::{CloseStrategy, ModelKind};
        let models = vec![
            ModelDecl {
                name: "scratch".to_string(),
                kind: ModelKind::Volatile(CloseStrategy::Archive),
            },
            ModelDecl {
                name: "work".to_string(),
                kind: ModelKind::Title("work".to_string()),
            },
        ];
        let ids = |list: &Value| -> Vec<String> {
            list.as_array()
                .unwrap()
                .iter()
                .map(|m| m["id"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(
            ids(&declared_model_list(&models, 1_000_000, None)),
            ["scratch", "work"]
        );
        let allowed = HashSet::from(["work".to_string()]);
        assert_eq!(
            ids(&declared_model_list(&models, 1_000_000, Some(&allowed))),
            ["work"]
        );
        assert_eq!(
            ids(&declared_model_list(
                &models,
                1_000_000,
                Some(&HashSet::new())
            )),
            Vec::<String>::new()
        );
    }
}
