//! Distill option widgets into plain text.
//!
//! Terminal harnesses have no widget runtime: they show the raw
//! `[[hatch_widget:...]]` token as text. The service carries the
//! option widgets of a wait reply in `widgets`; this module renders
//! each one as a numbered list in place of its token. Other widget
//! kinds are left alone, and a token with no widget stays as it is.

use serde_json::Value;

const TOKEN_PREFIX: &str = "[[hatch_widget:";

/// The byte range of the first widget token in `text`, if any.
fn first_token(text: &str) -> Option<(usize, usize)> {
    let start = text.find(TOKEN_PREFIX)?;
    let after = start + TOKEN_PREFIX.len();
    let end = text[after..].find("]]").map(|index| after + index + 2)?;
    Some((start, end))
}

/// Replace each option widget token in `content` with its options
/// as a numbered list (`1) label`, one per line). A widget with an
/// id replaces its own token; one without an id replaces the first
/// token left. Content with no widgets, or no matching token, is
/// returned unchanged. An option widget with no options removes its
/// token.
pub fn distill(content: &str, widgets: &Value) -> String {
    let Some(list) = widgets.as_array() else {
        return content.to_string();
    };
    let mut out = content.to_string();
    for widget in list {
        if widget.get("kind").and_then(Value::as_str) != Some("option") {
            continue;
        }
        let labels: Vec<&str> = widget
            .get("options")
            .and_then(Value::as_array)
            .map(|options| options.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let rendered = labels
            .iter()
            .enumerate()
            .map(|(index, label)| format!("{}) {label}", index + 1))
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(id) = widget.get("id").and_then(Value::as_str) {
            let token = format!("{TOKEN_PREFIX}{id}]]");
            if out.contains(&token) {
                out = out.replacen(&token, &rendered, 1);
                continue;
            }
            // The id may carry the `widget-` prefix the token lacks,
            // or lack the one the token carries.
            let alt = if let Some(bare) = id.strip_prefix("widget-") {
                format!("{TOKEN_PREFIX}{bare}]]")
            } else {
                format!("{TOKEN_PREFIX}widget-{id}]]")
            };
            if out.contains(&alt) {
                out = out.replacen(&alt, &rendered, 1);
            }
            continue;
        }
        if let Some((start, end)) = first_token(&out) {
            out.replace_range(start..end, &rendered);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn widget(id: &str, options: &[&str]) -> Value {
        json!({"id": id, "kind": "option", "options": options})
    }

    #[test]
    fn distill_matches_token_by_id() {
        let widgets = json!([widget("widget-1", &["Yes, repair it", "Wait, talk first"])]);
        assert_eq!(
            distill("Pick one: [[hatch_widget:widget-1]]", &widgets),
            "Pick one: 1) Yes, repair it\n2) Wait, talk first"
        );
    }

    #[test]
    fn distill_matches_id_without_widget_prefix() {
        let widgets = json!([widget("abc", &["One", "Two"])]);
        assert_eq!(
            distill("Choose: [[hatch_widget:widget-abc]]", &widgets),
            "Choose: 1) One\n2) Two"
        );
    }

    #[test]
    fn distill_falls_back_to_first_token_without_id() {
        let widgets = json!([{"kind": "option", "options": ["A", "B"]}]);
        assert_eq!(
            distill("Q [[hatch_widget:widget-9]]", &widgets),
            "Q 1) A\n2) B"
        );
    }

    #[test]
    fn distill_replaces_several_widgets() {
        let widgets = json!([widget("widget-1", &["A"]), widget("widget-2", &["B", "C"]),]);
        assert_eq!(
            distill(
                "First [[hatch_widget:widget-1]] then [[hatch_widget:widget-2]]",
                &widgets
            ),
            "First 1) A then 1) B\n2) C"
        );
    }

    #[test]
    fn distill_leaves_content_without_widgets_unchanged() {
        let text = "Plain text, no token here.";
        assert_eq!(distill(text, &Value::Null), text);
        assert_eq!(distill(text, &json!([])), text);
    }

    #[test]
    fn distill_ignores_non_option_widgets() {
        let widgets = json!([{"id": "widget-1", "kind": "html", "options": ["A"]}]);
        let text = "See [[hatch_widget:widget-1]]";
        assert_eq!(distill(text, &widgets), text);
    }

    #[test]
    fn distill_leaves_content_without_matching_token_unchanged() {
        let widgets = json!([widget("widget-1", &["A"])]);
        let text = "No token in this text.";
        assert_eq!(distill(text, &widgets), text);
    }

    #[test]
    fn distill_removes_token_with_no_options() {
        let widgets = json!([widget("widget-1", &[])]);
        assert_eq!(distill("Q [[hatch_widget:widget-1]]", &widgets), "Q ");
    }
}
