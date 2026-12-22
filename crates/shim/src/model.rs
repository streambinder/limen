//! Model addressing: session id sanitizing, the flat
//! exposed name set, the omitted-model selection, and
//! the `/v1/models` listing.

use std::collections::HashSet;

use serde_json::{Value, json};
use uuid::Uuid;

use crate::config::Config;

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

/// The exposed model names, in list order: the default
/// model first when discovery named it, then the
/// declared models in declaration order. A declared
/// name equal to the default appears once, as the
/// declaration. Every name is lowercase.
pub fn exposed_names(config: &Config) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(default) = &config.default_model
        && !config.models.iter().any(|model| &model.name == default)
    {
        names.push(default.clone());
    }
    names.extend(config.models.iter().map(|model| model.name.clone()));
    names
}

/// The models one token may reach: the exposed names,
/// narrowed by the token scope. `None` scope reaches
/// every exposed model.
pub fn reachable_names(config: &Config, scope: &Option<HashSet<String>>) -> Vec<String> {
    exposed_names(config)
        .into_iter()
        .filter(|name| scope.as_ref().is_none_or(|scope| scope.contains(name)))
        .collect()
}

/// The decision models one token may reach: the
/// declared names in declaration order, narrowed by the
/// token scope over the union namespace. `None` scope
/// reaches every declared decision model.
pub fn reachable_dm_names(config: &Config, scope: &Option<HashSet<String>>) -> Vec<String> {
    config
        .dms
        .iter()
        .map(|dm| dm.name.clone())
        .filter(|name| scope.as_ref().is_none_or(|scope| scope.contains(name)))
        .collect()
}

/// Select the decision model for a request that omits
/// it: the single reachable decision model of the
/// token. A declared registry has no default decision
/// model, so several reachable names pick none and the
/// handler answers the named error. An explicit name
/// never reaches this function: it wins before
/// selection.
pub fn select_omitted_dm(reachable: &[String]) -> Option<String> {
    match reachable {
        [only] => Some(only.clone()),
        _ => None,
    }
}

/// Select the model for a request that omits it, by
/// precedence: the single reachable model of the token,
/// then the default model when the token reaches it.
/// `None` means no rule picks a model and the handler
/// answers the named error. An explicit model never
/// reaches this function: it wins before selection.
pub fn select_omitted_model(reachable: &[String], default_model: Option<&str>) -> Option<String> {
    if let [only] = reachable {
        return Some(only.clone());
    }
    let default = default_model?;
    reachable
        .iter()
        .find(|name| name.as_str() == default)
        .cloned()
}

/// The `/v1/models` entries for the reachable names, in
/// list order. Every id is the flat lowercase name.
pub fn model_list(names: &[String], context_window: u64) -> Value {
    Value::Array(
        names
            .iter()
            .map(|name| {
                json!({
                    "id": name,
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
    use crate::config::{CloseStrategy, DmChannel, DmDecl, ModelDecl, ModelKind};

    fn decl(name: &str) -> ModelDecl {
        ModelDecl {
            name: name.to_string(),
            kind: ModelKind::Volatile(CloseStrategy::Archive),
            prompt: None,
        }
    }

    fn config() -> Config {
        Config {
            default_model: Some("muse".to_string()),
            models: vec![decl("guest"), decl("scratch")],
            ..Config::default()
        }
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
            resolve_session_source("Alice"),
            resolve_session_source("alice")
        );
        assert_ne!(
            resolve_session_source("alice"),
            resolve_session_source("bob")
        );
    }

    #[test]
    fn exposed_names_default_first_then_declared() {
        assert_eq!(exposed_names(&config()), ["muse", "guest", "scratch"]);
        let zero = Config {
            default_model: Some("muse".to_string()),
            ..Config::default()
        };
        assert_eq!(exposed_names(&zero), ["muse"]);
        let undiscovered = Config {
            models: vec![decl("scratch")],
            ..Config::default()
        };
        assert_eq!(exposed_names(&undiscovered), ["scratch"]);
    }

    #[test]
    fn exposed_names_declared_collision_appears_once() {
        let colliding = Config {
            default_model: Some("scratch".to_string()),
            models: vec![decl("scratch")],
            ..Config::default()
        };
        assert_eq!(exposed_names(&colliding), ["scratch"]);
    }

    #[test]
    fn reachable_names_filtered_by_scope() {
        let config = config();
        assert_eq!(
            reachable_names(&config, &None),
            ["muse", "guest", "scratch"]
        );
        let guest = Some(HashSet::from(["guest".to_string()]));
        assert_eq!(reachable_names(&config, &guest), ["guest"]);
        let empty = Some(HashSet::new());
        assert!(reachable_names(&config, &empty).is_empty());
    }

    #[test]
    fn reachable_dm_names_filtered_by_scope() {
        let config = Config {
            dms: vec![
                DmDecl {
                    name: "audit".to_string(),
                    channel: DmChannel::Main,
                    prompt: None,
                },
                DmDecl {
                    name: "triage".to_string(),
                    channel: DmChannel::Volatile,
                    prompt: None,
                },
            ],
            ..config()
        };
        assert_eq!(reachable_dm_names(&config, &None), ["audit", "triage"]);
        let triage = Some(HashSet::from(["triage".to_string()]));
        assert_eq!(reachable_dm_names(&config, &triage), ["triage"]);
        // A model-only scope reaches no decision model.
        let guest = Some(HashSet::from(["guest".to_string()]));
        assert!(reachable_dm_names(&config, &guest).is_empty());
        let empty = Some(HashSet::new());
        assert!(reachable_dm_names(&config, &empty).is_empty());
        // Decision models never join the model listing.
        assert_eq!(
            reachable_names(&config, &None),
            ["muse", "guest", "scratch"]
        );
    }

    #[test]
    fn select_omitted_dm_single_reachable_only() {
        let names = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            select_omitted_dm(&names(&["triage"])),
            Some("triage".to_string())
        );
        assert_eq!(select_omitted_dm(&names(&["audit", "triage"])), None);
        assert_eq!(select_omitted_dm(&names(&[])), None);
    }

    #[test]
    fn select_omitted_model_precedence() {
        let names = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Single reachable model wins, default or not.
        assert_eq!(
            select_omitted_model(&names(&["guest"]), Some("muse")),
            Some("guest".to_string())
        );
        assert_eq!(
            select_omitted_model(&names(&["muse"]), Some("muse")),
            Some("muse".to_string())
        );
        // Several reachable including the default: default.
        assert_eq!(
            select_omitted_model(&names(&["muse", "guest", "scratch"]), Some("muse")),
            Some("muse".to_string())
        );
        // Several reachable without the default: no pick.
        assert_eq!(
            select_omitted_model(&names(&["guest", "scratch"]), Some("muse")),
            None
        );
        // Nothing reachable, or no default discovered.
        assert_eq!(select_omitted_model(&names(&[]), Some("muse")), None);
        assert_eq!(
            select_omitted_model(&names(&["guest", "scratch"]), None),
            None
        );
        assert_eq!(
            select_omitted_model(&names(&["scratch"]), None),
            Some("scratch".to_string())
        );
    }

    #[test]
    fn model_list_entries_are_flat() {
        let list = model_list(&["muse".to_string(), "scratch".to_string()], 1_000_000);
        let ids: Vec<&str> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["muse", "scratch"]);
        assert!(
            list.as_array()
                .unwrap()
                .iter()
                .all(|m| m["context_window"].as_u64() == Some(1_000_000))
        );
    }
}
