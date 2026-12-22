//! Prompt-injected tool calling.
//!
//! The gadget channel carries text turns only: the Muse cannot emit
//! native OpenAI `tool_calls`. The shim instead appends the tool
//! schemas to the prompt and asks the Muse to answer with a
//! `{"tool_calls": [...]}` JSON object when it wants a tool; the
//! reply is then parsed back into real OpenAI `tool_calls`.
//! Pi executes the tools locally; the shim only transports the calls
//! and renders the tool results back into the next prompt.
//!
//! The pattern is proven live: a probe turn with one tool definition
//! came back as exact `{"tool_calls": [...]}` JSON with the right
//! name and arguments, no refusal, no prose.

use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};

use crate::json::{py_str, python_dumps};

/// One function tool from the request's `tools` array.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// Parse the request body's `tools`: only `type: "function"`
/// entries with a string `function.name` are kept; anything else is
/// ignored.
pub fn parse_tools(body: &Map<String, Value>) -> Vec<ToolDef> {
    let mut tools = Vec::new();
    if let Some(Value::Array(items)) = body.get("tools") {
        for item in items {
            let Some(map) = item.as_object() else {
                continue;
            };
            if map.get("type").and_then(Value::as_str) != Some("function") {
                continue;
            }
            let Some(func) = map.get("function").and_then(Value::as_object) else {
                continue;
            };
            let Some(name) = func.get("name").and_then(Value::as_str) else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            tools.push(ToolDef {
                name: name.to_string(),
                description: func.get("description").map_or(String::new(), py_str),
                parameters: func
                    .get("parameters")
                    .cloned()
                    .unwrap_or(Value::Object(Default::default())),
            });
        }
    }
    tools
}

/// How the request wants the tools used.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolChoice {
    /// Use a tool when it helps; the default.
    Auto,
    /// Never inject the tools.
    None,
    /// The named tool must be used.
    Function(String),
}

/// Parse the request body's `tool_choice`: the strings "auto",
/// "none", "required", or `{"type": "function", "function": {"name":
/// ...}}`. Anything unrecognised means auto.
pub fn parse_tool_choice(body: &Map<String, Value>) -> ToolChoice {
    match body.get("tool_choice") {
        Some(Value::String(choice)) => match choice.as_str() {
            "none" => ToolChoice::None,
            _ => ToolChoice::Auto,
        },
        Some(Value::Object(map)) => {
            if let Some(func) = map.get("function").and_then(Value::as_object)
                && let Some(name) = func.get("name").and_then(Value::as_str)
                && !name.is_empty()
            {
                return ToolChoice::Function(name.to_string());
            }
            ToolChoice::Auto
        }
        _ => ToolChoice::Auto,
    }
}

/// Whether the tools are injected into the prompt at all.
pub fn tools_active(tools: &[ToolDef], choice: &ToolChoice) -> bool {
    !tools.is_empty() && *choice != ToolChoice::None
}

/// The tool appendix, in the wording the live probe obeyed: the
/// tool list, then the instruction to answer with tool_calls JSON.
pub fn tool_appendix(tools: &[ToolDef], choice: &ToolChoice) -> String {
    let mut lines = vec![
        "You have these tools available, but you cannot run them yourself: they run on the caller's machine."
            .to_string(),
        "Use one when it helps answer, instead of guessing:".to_string(),
    ];
    for tool in tools {
        let params = tool.parameters.as_object().is_some_and(|p| !p.is_empty());
        if params {
            lines.push(format!(
                "- {}({}): {}",
                tool.name,
                python_dumps(&tool.parameters),
                tool.description
            ));
        } else {
            lines.push(format!("- {}: {}", tool.name, tool.description));
        }
    }
    lines.push(String::new());
    match choice {
        ToolChoice::Function(name) => lines.push(format!(
            "You must use the `{name}` tool: reply with ONLY a JSON object of the form \
             {{\"tool_calls\": [{{\"name\": \"{name}\", \"arguments\": {{...}}}}]}} \
             and nothing else."
        )),
        _ => lines.push(
            "If you use a tool, reply with ONLY a JSON object of the form \
             {\"tool_calls\": [{\"name\": \"<tool>\", \"arguments\": {...}}]} and nothing else. \
             Never describe a tool call in prose and never use any other tool mechanism. \
             If you need no tool, just reply with the answer."
                .to_string(),
        ),
    }
    lines.join("\n")
}

/// One parsed tool call, ready for the OpenAI response shape.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

impl ToolCall {
    /// The OpenAI `tool_calls` entry: arguments serialised as a string.
    pub fn to_openai(&self) -> Value {
        json!({
            "id": self.id,
            "type": "function",
            "function": {
                "name": self.name,
                "arguments": python_dumps(&self.arguments),
            },
        })
    }
}

/// Call ids, unique within the shim process so a later turn's tool
/// results map back to the right call.
static NEXT_CALL_ID: AtomicU64 = AtomicU64::new(1);

/// Parse a `{"tool_calls": [...]}` JSON object out of the reply
/// text: the whole text, else the outermost braces, with an optional
/// markdown fence stripped. The Muse sometimes slips a character:
/// a lone invalid escape such as `\d` in a regex, a missing
/// closing brace, or a closer dropped before the comma between two
/// calls. Those slips are repaired and retried before giving up,
/// so one malformed reply does not stall the loop. A reply cut off
/// mid-value is never completed: it goes to the correction turn
/// instead.
/// Names must match a defined tool and arguments must be an object
/// (or a JSON string holding one); anything else returns None and
/// the reply stays plain text.
pub fn parse_tool_calls(text: &str, tools: &[ToolDef]) -> Option<Vec<ToolCall>> {
    for candidate in reply_candidates(text) {
        if let Some(calls) = try_parse_calls(&candidate, tools) {
            return Some(calls);
        }
    }
    None
}

/// Parse one JSON object out of a reply text, with
/// the same slip tolerance as tool-call parsing: a
/// markdown fence, prose around one JSON object, a
/// lone invalid escape, and a missing closer on a
/// reply that ends with a closer. A reply cut off
/// mid-value is never completed from partial content.
pub fn parse_json_object_reply(text: &str) -> Option<Value> {
    for candidate in reply_candidates(text) {
        if let Ok(value @ Value::Object(_)) = serde_json::from_str::<Value>(&candidate) {
            return Some(value);
        }
    }
    None
}

/// The candidate texts of one reply, in parse order:
/// the reply proper, the escape repair, the brace
/// repair, the outermost braces of each, and the
/// missing-closer repair of each. The brace repair
/// only runs on a text that ends with a closer: a
/// reply cut off mid-value has lost content, and
/// completing it would fabricate a result from
/// partial content. That reply goes to the correction
/// turn instead.
fn reply_candidates(text: &str) -> Vec<String> {
    let trimmed = strip_fence(text);
    let repaired = repair_escapes(trimmed);
    let mut candidates = vec![trimmed.to_string(), repaired.clone()];
    if trimmed.ends_with('}') || trimmed.ends_with(']') {
        candidates.push(repair_braces(&repaired));
    }
    for candidate in [trimmed, repaired.as_str()] {
        let Some(start) = candidate.find('{') else {
            continue;
        };
        let Some(end) = candidate.rfind('}') else {
            continue;
        };
        if end <= start {
            continue;
        }
        candidates.push(candidate[start..=end].to_string());
    }
    for base in [trimmed, repaired.as_str()] {
        if let Some(fixed) = repair_missing_closer(base) {
            candidates.push(fixed);
        }
    }
    candidates
}

/// Strip a markdown fence and surrounding whitespace: the reply
/// proper, for parsing and for the diagnosis.
fn strip_fence(text: &str) -> &str {
    let trimmed = text.trim();
    if let Some(rest) = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
    {
        rest.trim().strip_suffix("```").unwrap_or(rest).trim()
    } else {
        trimmed
    }
}

/// Parse one candidate JSON text into tool calls, or None.
fn try_parse_calls(text: &str, tools: &[ToolDef]) -> Option<Vec<ToolCall>> {
    let parsed = serde_json::from_str::<Value>(text).ok()?;
    let calls = parsed.get("tool_calls")?.as_array()?;
    if calls.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for entry in calls {
        let map = entry.as_object()?;
        let name = map.get("name").and_then(Value::as_str)?;
        if !tools.iter().any(|tool| tool.name == name) {
            return None;
        }
        let arguments = match map.get("arguments") {
            None => Value::Object(Default::default()),
            Some(Value::Object(_)) => map.get("arguments").unwrap().clone(),
            Some(Value::String(raw)) => match serde_json::from_str::<Value>(raw) {
                Ok(Value::Object(_)) => serde_json::from_str::<Value>(raw).unwrap(),
                _ => return None,
            },
            Some(_) => return None,
        };
        let id = NEXT_CALL_ID.fetch_add(1, Ordering::SeqCst);
        out.push(ToolCall {
            id: format!("call_{id}"),
            name: name.to_string(),
            arguments,
        });
    }
    Some(out)
}

/// Escape lone backslashes: a `\` followed by a character that is
/// not a JSON escape (`" \ / b f n r t u`) becomes `\\`, so a regex
/// such as `(\d+)` parses. Already-escaped backslashes are left
/// alone.
fn repair_escapes(text: &str) -> String {
    const VALID: &[char] = &['"', '\\', '/', 'b', 'f', 'n', 'r', 't', 'u'];
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.peek() {
            None => out.push_str("\\\\"),
            Some(&next) if VALID.contains(&next) => {
                out.push('\\');
                out.push(chars.next().unwrap());
            }
            Some(_) => out.push_str("\\\\"),
        }
    }
    out
}

/// Repair a JSON text whose braces do not balance: insert a
/// missing closer before the closer that follows it, drop an
/// extraneous closer, and append the closers left open at the end.
/// Braces inside strings do not count; an unterminated string is
/// left alone. The result is only a candidate: the caller still
/// parses it and gives up when it does not parse.
fn repair_braces(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 4);
    let mut stack: Vec<char> = Vec::new();
    let mut in_string = false;
    let mut escaped = false;
    for ch in text.chars() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                out.push(ch);
            }
            '{' | '[' => {
                stack.push(ch);
                out.push(ch);
            }
            '}' | ']' => {
                let want = if ch == '}' { '{' } else { '[' };
                if stack.last() == Some(&want) {
                    stack.pop();
                    out.push(ch);
                } else if stack.contains(&want) {
                    // A closer for an opener below the top: close
                    // the openers above it first.
                    while let Some(&open) = stack.last() {
                        if open == want {
                            break;
                        }
                        out.push(if open == '{' { '}' } else { ']' });
                        stack.pop();
                    }
                    stack.pop();
                    out.push(ch);
                }
                // Else an extraneous closer: drop it.
            }
            _ => out.push(ch),
        }
    }
    if in_string {
        return text.to_string();
    }
    while let Some(open) = stack.pop() {
        out.push(if open == '{' { '}' } else { ']' });
    }
    out
}

/// Opening and closing braces outside strings, for the diagnosis.
fn brace_balance(text: &str) -> (usize, usize) {
    let mut open = 0;
    let mut close = 0;
    let mut in_string = false;
    let mut escaped = false;
    for ch in text.chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => open += 1,
            '}' => close += 1,
            _ => {}
        }
    }
    (open, close)
}

/// Byte indices of the structural commas in the text: a `,`
/// outside any string. Commas inside argument strings are not
/// separators, so they are skipped.
fn structural_comma_positions(text: &str) -> Vec<usize> {
    let mut positions = Vec::new();
    let mut in_string = false;
    let mut escaped = false;
    for (index, ch) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            ',' => positions.push(index),
            _ => {}
        }
    }
    positions
}

/// Insert the one `}` a reply dropped before the comma that
/// separates two tool calls: `..."}]}, {"name": ...` is missing
/// the closer of the first call object. The JSON error position is
/// where the parser first noticed the break, so the structural
/// comma just before it is the separator whose object never
/// closed. Returns None when there is no such comma. The result
/// is only a candidate: the caller still parses it and gives up
/// when it does not parse.
fn repair_missing_closer(text: &str) -> Option<String> {
    let err = serde_json::from_str::<Value>(text).err()?;
    let mut offset = err.column().saturating_sub(1);
    for line in text.lines().take(err.line().saturating_sub(1)) {
        offset += line.len() + 1;
    }
    let pos = structural_comma_positions(text)
        .into_iter()
        .rfind(|&p| p < offset)?;
    let mut out = String::with_capacity(text.len() + 1);
    out.push_str(&text[..pos]);
    out.push('}');
    out.push_str(&text[pos..]);
    Some(out)
}

/// A one-line diagnosis of why a reply did not parse as tool
/// calls, for the correction hint: the JSON error, and the brace
/// balance when it does not add up. A reply that does not end with
/// a closer was cut off mid-value, so the hint says so instead.
/// When the JSON parses but a call names a tool the request does
/// not define, the hint names that tool with the tools that are
/// available: the Muse sometimes reaches for a tool from another
/// harness instead of one in the request. The diagnosis names the
/// defect, never the reply content.
pub fn parse_diagnosis(text: &str, tools: &[ToolDef]) -> String {
    let trimmed = strip_fence(text);
    if !trimmed.ends_with('}') && !trimmed.ends_with(']') {
        return "your reply looks cut off before the end; send the complete JSON object"
            .to_string();
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(parsed) => match unknown_tool_name(&parsed, tools) {
            Some(name) => {
                let available = tools
                    .iter()
                    .map(|tool| tool.name.clone())
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("tool \"{name}\" is not available; the available tools are: {available}")
            }
            None => "the JSON parses but the tool names or arguments do not match the request"
                .to_string(),
        },
        Err(err) => {
            let (open, close) = brace_balance(trimmed);
            if open > close {
                let missing = open - close;
                let braces = if missing == 1 {
                    "a closing brace is missing".to_string()
                } else {
                    format!("{missing} closing braces are missing")
                };
                format!("{err}; {open} opening braces but only {close} closing braces, so {braces}")
            } else if close > open {
                format!(
                    "{err}; {close} closing braces but only {open} opening braces, so there are extra closing braces"
                )
            } else {
                err.to_string()
            }
        }
    }
}

/// The first tool name in a parsed reply that no defined tool
/// carries, if any.
fn unknown_tool_name(parsed: &Value, tools: &[ToolDef]) -> Option<String> {
    let calls = parsed.get("tool_calls")?.as_array()?;
    for entry in calls {
        let name = entry.get("name")?.as_str()?;
        if !tools.iter().any(|tool| tool.name == name) {
            return Some(name.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn defs() -> Vec<ToolDef> {
        let body = json!({
            "tools": [
                {"type": "function", "function": {
                    "name": "multiply",
                    "description": "Multiply two numbers",
                    "parameters": {"type": "object", "properties": {
                        "a": {"type": "number"}, "b": {"type": "number"}}}
                }},
                {"type": "function", "function": {
                    "name": "read",
                    "description": "Read a file"
                }},
            ]
        });
        parse_tools(body.as_object().unwrap())
    }

    fn choice(value: Value) -> ToolChoice {
        parse_tool_choice(value.as_object().unwrap())
    }

    #[test]
    fn parse_tools_keeps_functions_only() {
        let body = json!({
            "tools": [
                {"type": "function", "function": {"name": "ok"}},
                {"type": "code_interpreter", "function": {"name": "no"}},
                {"type": "function", "function": {}},
                {"type": "function", "name": "not-nested"},
                "not-an-object",
            ]
        });
        let tools = parse_tools(body.as_object().unwrap());
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "ok");
        assert_eq!(tools[0].description, "");
        assert!(tools[0].parameters.is_object());
    }

    #[test]
    fn parse_tool_choice_variants() {
        assert_eq!(choice(json!({"tool_choice": "none"})), ToolChoice::None);
        assert_eq!(choice(json!({"tool_choice": "auto"})), ToolChoice::Auto);
        assert_eq!(choice(json!({"tool_choice": "required"})), ToolChoice::Auto);
        assert_eq!(
            choice(json!({"tool_choice": {"type": "function", "function": {"name": "read"}}})),
            ToolChoice::Function("read".to_string())
        );
        assert_eq!(choice(json!({})), ToolChoice::Auto);
    }

    #[test]
    fn tools_active_needs_tools_and_choice() {
        assert!(tools_active(&defs(), &ToolChoice::Auto));
        assert!(!tools_active(&defs(), &ToolChoice::None));
        assert!(!tools_active(&[], &ToolChoice::Auto));
    }

    #[test]
    fn appendix_lists_tools_and_shape() {
        let appendix = tool_appendix(&defs(), &ToolChoice::Auto);
        assert!(appendix.contains("- multiply("));
        assert!(appendix.contains("Multiply two numbers"));
        assert!(appendix.contains("- read: Read a file"));
        assert!(appendix.contains(r#""tool_calls""#));
        assert!(appendix.contains("you cannot run them yourself"));
        assert!(appendix.contains("never use any other tool mechanism"));
        assert!(appendix.contains("If you need no tool"));
        let forced = tool_appendix(&defs(), &ToolChoice::Function("read".to_string()));
        assert!(forced.contains("You must use the `read` tool"));
        assert!(forced.contains("you cannot run them yourself"));
    }

    #[test]
    fn parse_exact_probe_reply() {
        let calls = parse_tool_calls(
            r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17, "b": 23}}]}"#,
            &defs(),
        )
        .unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "multiply");
        assert_eq!(calls[0].arguments, json!({"a": 17, "b": 23}));
        assert!(calls[0].id.starts_with("call_"));
        let openai = calls[0].to_openai();
        assert_eq!(openai["type"], "function");
        assert_eq!(openai["function"]["name"], "multiply");
        assert!(openai["function"]["arguments"].is_string());
    }

    #[test]
    fn parse_tolerates_fence_and_surrounding_text() {
        let calls = parse_tool_calls(
            "Here it is:\n```json\n{\"tool_calls\": [{\"name\": \"read\", \"arguments\": {}}]}\n```",
            &defs(),
        )
        .unwrap();
        assert_eq!(calls[0].name, "read");
        assert_eq!(calls[0].arguments, json!({}));
    }

    #[test]
    fn parse_rejects_unknown_names_and_bad_arguments() {
        assert!(
            parse_tool_calls(
                r#"{"tool_calls": [{"name": "nope", "arguments": {}}]}"#,
                &defs()
            )
            .is_none()
        );
        assert!(
            parse_tool_calls(
                r#"{"tool_calls": [{"name": "multiply", "arguments": [1]}]}"#,
                &defs()
            )
            .is_none()
        );
        assert!(parse_tool_calls("just text", &defs()).is_none());
        assert!(parse_tool_calls(r#"{"tool_calls": []}"#, &defs()).is_none());
    }

    #[test]
    fn parse_accepts_string_arguments_and_unique_ids() {
        let first = parse_tool_calls(
            r#"{"tool_calls": [{"name": "multiply", "arguments": "{\"a\": 2, \"b\": 3}"}]}"#,
            &defs(),
        )
        .unwrap();
        assert_eq!(first[0].arguments, json!({"a": 2, "b": 3}));
        let again = parse_tool_calls(
            r#"{"tool_calls": [{"name": "read", "arguments": {}}]}"#,
            &defs(),
        )
        .unwrap();
        assert_ne!(first[0].id, again[0].id);
    }

    #[test]
    fn repair_escapes_fixes_invalid_escapes_only() {
        assert_eq!(repair_escapes(r"a (\d+) b"), r"a (\\d+) b");
        assert_eq!(repair_escapes(r#"a \n \" \\ b"#), r#"a \n \" \\ b"#);
        assert_eq!(repair_escapes("trailing \\"), "trailing \\\\");
    }

    #[test]
    fn repair_braces_fixes_unbalanced_text() {
        assert_eq!(
            repair_braces(r#"{"tool_calls": [{"name": "read", "arguments": {}}]}"#),
            r#"{"tool_calls": [{"name": "read", "arguments": {}}]}"#
        );
        assert_eq!(
            repair_braces(r#"{"tool_calls": [{"name": "read", "arguments": {}}]"#),
            r#"{"tool_calls": [{"name": "read", "arguments": {}}]}"#
        );
        assert_eq!(
            repair_braces(r#"{"tool_calls": [{"name": "read", "arguments": {"command": "x"}]}"#),
            r#"{"tool_calls": [{"name": "read", "arguments": {"command": "x"}}]}"#
        );
        assert_eq!(repair_braces(r#"{"a": "{""#), r#"{"a": "{"}"#);
        assert_eq!(repair_braces(r#"{"a": "}"}"#), r#"{"a": "}"}"#);
        assert_eq!(repair_braces("{\"a\": 1}}"), "{\"a\": 1}");
    }

    #[test]
    fn parse_repairs_malformed_reply() {
        // A read call whose argument holds a regex with a lone `\d`
        // escape, and whose entry brace is missing: the two slips
        // the Muse made in one live reply. Each slip alone, and
        // both together, must still parse.
        let missing_brace = r#"{"tool_calls": [{"name": "read", "arguments": {"command": "grep -E '(\\d+)' /tmp/work/list.txt"}]}"#;
        let bad_escape = r#"{"tool_calls": [{"name": "read", "arguments": {"command": "grep -E '(\d+)' /tmp/work/list.txt"}}]}"#;
        let both = r#"{"tool_calls": [{"name": "read", "arguments": {"command": "grep -E '(\d+)' /tmp/work/list.txt"}]}"#;
        for text in [missing_brace, bad_escape, both] {
            let calls = parse_tool_calls(text, &defs()).unwrap();
            assert_eq!(calls[0].name, "read");
        }
    }

    #[test]
    fn parse_repairs_missing_brace_before_comma() {
        // A two-call reply whose first call object lost its closer
        // before the comma separating it from the second call: a
        // slip seen in one live reply. The calls must parse with
        // their full arguments, not truncated ones.
        let text = r#"{"tool_calls": [{"name": "read", "arguments": {"path": "/tmp/work/file.txt"}, {"name": "multiply", "arguments": {"a": 2, "b": 3}}]}"#;
        let calls = parse_tool_calls(text, &defs()).unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "read");
        assert_eq!(calls[0].arguments, json!({"path": "/tmp/work/file.txt"}));
        assert_eq!(calls[1].name, "multiply");
        assert_eq!(calls[1].arguments, json!({"a": 2, "b": 3}));
        // The same slip together with a lone invalid escape: the
        // escape repair runs first, then the closer repair.
        let both = r#"{"tool_calls": [{"name": "read", "arguments": {"command": "grep -E '(\d+)' /tmp/work/list.txt"}, {"name": "multiply", "arguments": {"a": 2, "b": 3}}]}"#;
        let calls = parse_tool_calls(both, &defs()).unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "read");
        assert_eq!(
            calls[0].arguments,
            json!({"command": "grep -E '(\\d+)' /tmp/work/list.txt"})
        );
    }

    #[test]
    fn parse_diagnosis_names_the_defect() {
        let missing = r#"{"tool_calls": [{"name": "read", "arguments": {"path": "/tmp/work/file.txt"}, {"name": "multiply", "arguments": {"a": 2, "b": 3}}]}"#;
        assert!(parse_diagnosis(missing, &defs()).contains("a closing brace is missing"));
        let cut_off = r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17"#;
        assert!(parse_diagnosis(cut_off, &defs()).contains("cut off"));
    }

    #[test]
    fn parse_diagnosis_names_an_unknown_tool() {
        let wrong_tool = r#"{"tool_calls": [{"name": "muse.write", "arguments": {"path": "/tmp/work/out.txt", "content": "hi"}}]}"#;
        let diagnosis = parse_diagnosis(wrong_tool, &defs());
        assert!(diagnosis.contains("tool \"muse.write\" is not available"));
        assert!(diagnosis.contains("available tools are: multiply, read"));
    }

    #[test]
    fn parse_still_rejects_unrepairable_replies() {
        assert!(parse_tool_calls("not json at all", &defs()).is_none());
        assert!(
            parse_tool_calls(
                r#"{"tool_calls": [{"name": "nope", "arguments": {}}]}"#,
                &defs()
            )
            .is_none()
        );
        // Cut off mid-value: completing it would fabricate a call
        // from partial arguments, so it stays unparsed.
        assert!(
            parse_tool_calls(
                r#"{"tool_calls": [{"name": "multiply", "arguments": {"a": 17"#,
                &defs()
            )
            .is_none()
        );
    }
}
