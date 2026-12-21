//! Image generation support: the media references a
//! generation turn leaves in session history, the
//! instruction prompt built from the request fields, and
//! the `fs.read` page shape the harvest pages through.
//!
//! The shapes are the probe-proven ones (cycle 011): a
//! reference appears as `sandbox://workspace/blob:<uuid>`
//! with mime and dimensions, and as the plain path form
//! `workspace/blob:<uuid>`. One `fs.read` page answers
//! `data_base64`, `eof`, `len`, `offset`, and `path`.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

/// The path prefix every generated media reference
/// carries, after the `sandbox://` scheme is stripped.
const BLOB_PREFIX: &str = "workspace/blob:";

/// One generated media reference extracted from history:
/// the `fs.read` path and the blob id it deduplicates by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaRef {
    pub path: String,
    pub blob_id: String,
}

/// The generation instruction for one request: exactly
/// `count` images, the dimension request when a size is
/// given, then the prompt text verbatim. The count and
/// the size are requests to the backend, not guarantees.
pub fn generation_prompt(prompt: &str, count: u64, size: Option<&str>) -> String {
    let noun = if count == 1 { "image" } else { "images" };
    let mut instruction = format!("Generate exactly {count} {noun}");
    if let Some(size) = size {
        instruction.push_str(&format!(" at size {size}"));
    }
    instruction.push_str(&format!(
        ". Reply with the generated {noun} and a short caption.\n\n{prompt}"
    ));
    instruction
}

/// The media references in one history value, in
/// first-seen order, deduplicated by blob id. Remote
/// URLs and references with a non-image mime are
/// skipped; payload subtrees are never references.
pub fn media_refs(history: &Value) -> Vec<MediaRef> {
    let mut refs: Vec<MediaRef> = Vec::new();
    walk(history, &mut refs);
    refs
}

fn walk(value: &Value, refs: &mut Vec<MediaRef>) {
    match value {
        Value::Object(map) => {
            // A metadata field may carry a JSON string with
            // the reference inside it.
            if let Some(Value::String(metadata)) = map.get("metadata")
                && metadata.trim_start().starts_with('{')
                && let Ok(parsed) = serde_json::from_str::<Value>(metadata)
            {
                walk(&parsed, refs);
            }
            let mime = map
                .get("mime")
                .or_else(|| map.get("mime_type"))
                .and_then(Value::as_str);
            if mime.is_none_or(|mime| mime.starts_with("image/")) {
                for key in ["path", "uri", "image_path"] {
                    if let Some(Value::String(path)) = map.get(key) {
                        push_ref(path, refs);
                    }
                }
            }
            for (key, child) in map {
                if key == "data_base64" || key == "request" {
                    continue;
                }
                walk(child, refs);
            }
        }
        Value::Array(items) => {
            for item in items {
                walk(item, refs);
            }
        }
        Value::String(text) => {
            for token in text.split(|c: char| c.is_whitespace() || c == '"' || c == '\'') {
                push_ref(token, refs);
            }
        }
        _ => {}
    }
}

/// Record one candidate string when it is a blob
/// reference not seen yet. The `sandbox://` scheme is
/// stripped; anything else, remote URLs included, is
/// not a reference the harvest can fetch.
fn push_ref(candidate: &str, refs: &mut Vec<MediaRef>) {
    let trimmed = candidate
        .trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | ',' | '.'));
    let path = trimmed.strip_prefix("sandbox://").unwrap_or(trimmed);
    let Some(blob_id) = path.strip_prefix(BLOB_PREFIX) else {
        return;
    };
    if blob_id.is_empty()
        || !blob_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return;
    }
    if refs.iter().any(|seen| seen.blob_id == blob_id) {
        return;
    }
    refs.push(MediaRef {
        path: path.to_string(),
        blob_id: blob_id.to_string(),
    });
}

/// One decoded `fs.read` page: the bytes and whether the
/// file ends here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsPage {
    pub bytes: Vec<u8>,
    pub eof: bool,
}

/// Decode one `fs.read` page value. A missing or
/// undecodable byte field is a named error, never empty
/// bytes read as success.
pub fn decode_fs_page(page: &Value) -> Result<FsPage, String> {
    let encoded = page
        .get("data_base64")
        .and_then(Value::as_str)
        .ok_or_else(|| "media harvest page carries no bytes".to_string())?;
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| "media harvest page carries no valid bytes".to_string())?;
    let eof = page.get("eof").and_then(Value::as_bool).unwrap_or(false);
    Ok(FsPage { bytes, eof })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BLOB_A: &str = "11111111-2222-3333-4444-555555555555";
    const BLOB_B: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

    /// A fixture history in the proven event shapes: a
    /// presentation reference with mime and dimensions,
    /// the plain path form of the same blob, a metadata
    /// JSON string, a remote URL, and a non-image blob.
    fn fixture_history() -> Value {
        json!({"chat_events": [
            {"event_name": "message.user", "seq": 1,
             "payload": {"content": "draw a bicycle"}},
            {"event_name": "message.assistant", "seq": 2,
             "payload": {"content": "Generating."}},
            {"event_name": "delta.presentation", "seq": 3,
             "payload": {"resources": [
                 {"path": format!("sandbox://workspace/blob:{BLOB_A}"),
                  "mime": "image/webp", "width": 1792,
                  "height": 1344, "byte_len": 272178},
                 {"path": format!("workspace/blob:{BLOB_A}")},
                 {"uri": "https://example.invalid/media/raw/blob:x"},
                 {"path": format!("workspace/blob:{BLOB_B}"),
                  "mime": "video/mp4"},
             ]}},
            {"event_name": "message.assistant", "seq": 4,
             "payload": {
                 "content": "Here it is.",
                 "metadata": format!(
                     "{{\"path\": \"workspace/blob:{BLOB_B}\", \
                      \"mime\": \"image/png\"}}"
                 ),
                 "data_base64": "workspace/blob:should-not-appear",
             }},
        ]})
    }

    #[test]
    fn media_refs_extract_and_deduplicate() {
        let refs = media_refs(&fixture_history());
        // The presentation blob once, then the metadata
        // blob: the video-mime form of the second blob is
        // skipped, its image-mime metadata form is kept.
        assert_eq!(
            refs,
            [
                MediaRef {
                    path: format!("workspace/blob:{BLOB_A}"),
                    blob_id: BLOB_A.to_string(),
                },
                MediaRef {
                    path: format!("workspace/blob:{BLOB_B}"),
                    blob_id: BLOB_B.to_string(),
                },
            ]
        );
    }

    #[test]
    fn media_refs_from_text_and_empty_history() {
        let text = json!({"payload": {"content":
            format!("see sandbox://workspace/blob:{BLOB_A} now")}});
        assert_eq!(media_refs(&text).len(), 1);
        assert!(media_refs(&json!({"chat_events": []})).is_empty());
        assert!(media_refs(&json!({"content": "no image here"})).is_empty());
        // A malformed blob id is not a reference.
        assert!(media_refs(&json!({"path": "workspace/blob:../etc"})).is_empty());
        assert!(media_refs(&json!({"path": "workspace/blob:"})).is_empty());
    }

    #[test]
    fn generation_prompt_shapes() {
        assert_eq!(
            generation_prompt("a red bicycle", 1, None),
            "Generate exactly 1 image. Reply with the generated \
             image and a short caption.\n\na red bicycle"
        );
        assert_eq!(
            generation_prompt("two cats", 2, Some("1024x1024")),
            "Generate exactly 2 images at size 1024x1024. Reply \
             with the generated images and a short caption.\n\ntwo cats"
        );
    }

    #[test]
    fn decode_fs_page_cases() {
        let page = json!({
            "data_base64": STANDARD.encode(b"image-bytes"),
            "eof": true, "len": 11, "offset": 0,
            "path": format!("workspace/blob:{BLOB_A}"),
            "read_only": true,
        });
        let decoded = decode_fs_page(&page).unwrap();
        assert_eq!(decoded.bytes, b"image-bytes");
        assert!(decoded.eof);
        let mid = json!({"data_base64": STANDARD.encode(b"part"), "eof": false});
        assert!(!decode_fs_page(&mid).unwrap().eof);
        assert_eq!(
            decode_fs_page(&json!({"eof": true})).unwrap_err(),
            "media harvest page carries no bytes"
        );
        assert_eq!(
            decode_fs_page(&json!({"data_base64": "not base64!"})).unwrap_err(),
            "media harvest page carries no valid bytes"
        );
    }
}
