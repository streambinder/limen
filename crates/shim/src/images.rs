//! Image generation and edit support: the media
//! references a generation or edit turn leaves in
//! session history, the instruction prompts built from
//! the request fields, the multipart form an edit
//! request arrives in, and the `fs.read` and `fs.write`
//! shapes the harvest and the upload page through.
//!
//! The shapes are the probe-proven ones (cycles 011 and
//! 012): a generation reference appears as
//! `sandbox://workspace/blob:<uuid>` with mime and
//! dimensions, and as the plain path form
//! `workspace/blob:<uuid>`; an edit result appears as
//! `workspace/imagine_media/<name>.webp` with mime type
//! and dimensions. One `fs.read` page answers
//! `data_base64`, `eof`, `len`, `offset`, and `path`.
//! One `fs.write` chunk carries `path`, `offset`,
//! `data_base64`, `overwrite`, `append`, and
//! `create_parent`.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

/// The path prefix a generated media reference carries,
/// after the `sandbox://` scheme is stripped.
const BLOB_PREFIX: &str = "workspace/blob:";

/// The path prefix an edited media reference carries,
/// after the `sandbox://` scheme is stripped.
const IMAGINE_PREFIX: &str = "workspace/imagine_media/";

/// One generated or edited media reference extracted
/// from history: the `fs.read` path, which is also the
/// deduplication key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaRef {
    pub path: String,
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

/// The edit instruction for one request: exactly
/// `count` edited images, the dimension request when a
/// size is given, every staged reference cited by its
/// sandbox path, the mask named as the mask when one
/// is present, then the prompt text verbatim. The
/// count, the size, and the mask are requests to the
/// backend, not guarantees.
pub fn edit_prompt(
    prompt: &str,
    count: u64,
    size: Option<&str>,
    references: &[String],
    mask: Option<&str>,
) -> String {
    let noun = if count == 1 { "image" } else { "images" };
    let mut instruction = "Edit the reference image".to_string();
    if references.len() > 1 {
        instruction.push('s');
    }
    instruction.push_str(&format!(" and generate exactly {count} edited {noun}"));
    if let Some(size) = size {
        instruction.push_str(&format!(" at size {size}"));
    }
    instruction.push_str(". The reference images are:");
    for reference in references {
        instruction.push_str(&format!("\n- sandbox://{reference}"));
    }
    if let Some(mask) = mask {
        instruction.push_str(&format!(
            "\nThe mask image is sandbox://{mask}: it marks the area to edit."
        ));
    }
    instruction.push_str(&format!(
        "\nReply with the edited {noun} and a short caption.\n\n{prompt}"
    ));
    instruction
}

/// One field of a multipart form: its name, its file
/// name when the part is a file, and its raw bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultipartField {
    pub name: String,
    pub filename: Option<String>,
    pub data: Vec<u8>,
}

impl MultipartField {
    /// The field bytes as text, when they are UTF-8.
    pub fn text(&self) -> Option<&str> {
        std::str::from_utf8(&self.data).ok()
    }
}

/// Parse one multipart form body under its content
/// type. The boundary comes from the content type; a
/// missing boundary, a part without a name, or a body
/// that never closes is a named error, never a partial
/// form read as success.
pub fn parse_multipart(content_type: &str, body: &[u8]) -> Result<Vec<MultipartField>, String> {
    let boundary = content_type
        .split(';')
        .map(str::trim)
        .find_map(|part| part.strip_prefix("boundary="))
        .map(|value| value.trim_matches('"'))
        .filter(|value| !value.is_empty() && value.len() <= 200)
        .ok_or_else(|| "multipart boundary is missing".to_string())?;
    let delimiter = format!("--{boundary}").into_bytes();
    let mut fields = Vec::new();
    let mut rest = body;
    loop {
        let Some(start) = find_subslice(rest, &delimiter) else {
            return Err("multipart body carries no closing boundary".to_string());
        };
        rest = &rest[start + delimiter.len()..];
        if rest.starts_with(b"--") {
            return Ok(fields);
        }
        // One part: a line break, headers, a blank line,
        // then bytes up to the next delimiter line break.
        rest = strip_line_break(rest).ok_or_else(|| "multipart part is malformed".to_string())?;
        let header_end = find_subslice(rest, b"\r\n\r\n")
            .map(|pos| (pos, 4))
            .or_else(|| find_subslice(rest, b"\n\n").map(|pos| (pos, 2)))
            .ok_or_else(|| "multipart part carries no headers".to_string())?;
        let headers = std::str::from_utf8(&rest[..header_end.0])
            .map_err(|_| "multipart part headers are not text".to_string())?;
        let disposition = headers
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.trim()
                    .eq_ignore_ascii_case("content-disposition")
                    .then(|| value.trim())
            })
            .ok_or_else(|| "multipart part carries no disposition".to_string())?;
        let name = disposition_param(disposition, "name")
            .ok_or_else(|| "multipart part carries no name".to_string())?;
        let filename = disposition_param(disposition, "filename");
        rest = &rest[header_end.0 + header_end.1..];
        let end = find_part_end(rest, &delimiter)
            .ok_or_else(|| "multipart body carries no closing boundary".to_string())?;
        fields.push(MultipartField {
            name,
            filename,
            data: rest[..end].to_vec(),
        });
        rest = &rest[end..];
    }
}

/// One quoted parameter of a content disposition value.
fn disposition_param(disposition: &str, key: &str) -> Option<String> {
    disposition.split(';').map(str::trim).find_map(|part| {
        let (name, value) = part.split_once('=')?;
        (name.trim() == key).then(|| value.trim().trim_matches('"').to_string())
    })
}

fn strip_line_break(bytes: &[u8]) -> Option<&[u8]> {
    bytes
        .strip_prefix(b"\r\n")
        .or_else(|| bytes.strip_prefix(b"\n"))
}

/// The offset where one part's bytes end: the line
/// break that introduces the next delimiter.
fn find_part_end(bytes: &[u8], delimiter: &[u8]) -> Option<usize> {
    let mut from = 0;
    loop {
        let pos = find_subslice(&bytes[from..], delimiter)? + from;
        if pos >= 2 && &bytes[pos - 2..pos] == b"\r\n" {
            return Some(pos - 2);
        }
        if pos >= 1 && bytes[pos - 1] == b'\n' {
            return Some(pos - 1);
        }
        from = pos + delimiter.len();
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// The staging extension of one reference image, by
/// magic bytes: PNG, JPEG, GIF, or WebP. Anything else
/// is not a reference this surface stages.
pub fn image_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

/// The `fs.write` chunk bodies staging one file: chunks
/// of at most `chunk_bytes`, `overwrite` on the first
/// chunk and `append` after, `create_parent` set, and
/// cumulative offsets. An empty file still writes one
/// chunk, so the staged path exists.
pub fn write_chunks(path: &str, bytes: &[u8], chunk_bytes: usize) -> Vec<Value> {
    let chunk_bytes = chunk_bytes.max(1);
    let mut bodies = Vec::new();
    let mut offset = 0usize;
    loop {
        let end = (offset + chunk_bytes).min(bytes.len());
        bodies.push(serde_json::json!({
            "path": path,
            "offset": offset,
            "data_base64": STANDARD.encode(&bytes[offset..end]),
            "overwrite": offset == 0,
            "append": offset > 0,
            "create_parent": true,
        }));
        offset = end;
        if offset >= bytes.len() {
            return bodies;
        }
    }
}

/// The media references in one history value, in
/// first-seen order, deduplicated by path. Remote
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

/// Record one candidate string when it is a media
/// reference not seen yet: a blob reference or an
/// `imagine_media` image file. The `sandbox://` scheme
/// is stripped; anything else, remote URLs included,
/// is not a reference the harvest can fetch.
fn push_ref(candidate: &str, refs: &mut Vec<MediaRef>) {
    let trimmed = candidate
        .trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | ',' | '.'));
    let path = trimmed.strip_prefix("sandbox://").unwrap_or(trimmed);
    if !is_media_path(path) || refs.iter().any(|seen| seen.path == path) {
        return;
    }
    refs.push(MediaRef {
        path: path.to_string(),
    });
}

/// Whether one path is a harvestable media reference:
/// `workspace/blob:<id>` with a plain id, or
/// `workspace/imagine_media/<name>` with a plain image
/// file name. No path segment escapes the prefix.
fn is_media_path(path: &str) -> bool {
    if let Some(blob_id) = path.strip_prefix(BLOB_PREFIX) {
        return !blob_id.is_empty()
            && blob_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-');
    }
    let Some(name) = path.strip_prefix(IMAGINE_PREFIX) else {
        return false;
    };
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        && matches!(
            extension.to_ascii_lowercase().as_str(),
            "webp" | "png" | "jpg" | "jpeg" | "gif"
        )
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
                },
                MediaRef {
                    path: format!("workspace/blob:{BLOB_B}"),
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

    #[test]
    fn media_refs_imagine_media_form() {
        // The edit result form: an imagine_media file in
        // metadata and sandbox forms, deduplicated, with
        // a staged reference and a non-image file beside.
        let history = json!({"chat_events": [
            {"event_name": "message.user", "seq": 1,
             "payload": {"content":
                 "edit sandbox://workspace/user/files/ref.png"}},
            {"event_name": "delta.presentation", "seq": 2,
             "payload": {"resources": [
                 {"path": "workspace/imagine_media/edit-1.webp",
                  "mime_type": "image/webp", "width": 64,
                  "height": 64, "size_bytes": 11},
                 {"path": "sandbox://workspace/imagine_media/edit-1.webp",
                  "mime_type": "image/webp"},
                 {"path": "workspace/imagine_media/notes.txt"},
                 {"path": "workspace/imagine_media/../secret.png"},
             ]}},
        ]});
        assert_eq!(
            media_refs(&history),
            [MediaRef {
                path: "workspace/imagine_media/edit-1.webp".to_string(),
            }]
        );
    }

    #[test]
    fn edit_prompt_shapes() {
        let one = vec!["workspace/user/files/a.png".to_string()];
        assert_eq!(
            edit_prompt("make it blue", 1, None, &one, None),
            "Edit the reference image and generate exactly 1 edited image. \
             The reference images are:\n- sandbox://workspace/user/files/a.png\n\
             Reply with the edited image and a short caption.\n\nmake it blue"
        );
        let two = vec![
            "workspace/user/files/a.png".to_string(),
            "workspace/user/files/b.png".to_string(),
        ];
        let prompt = edit_prompt(
            "merge them",
            2,
            Some("1024x1024"),
            &two,
            Some("workspace/user/files/mask.png"),
        );
        assert!(
            prompt.contains("reference images and generate exactly 2"),
            "{prompt}"
        );
        assert!(prompt.contains("at size 1024x1024"), "{prompt}");
        assert!(
            prompt.contains("- sandbox://workspace/user/files/b.png"),
            "{prompt}"
        );
        assert!(
            prompt.contains("mask image is sandbox://workspace/user/files/mask.png"),
            "{prompt}"
        );
        assert!(prompt.ends_with("merge them"), "{prompt}");
    }

    #[test]
    fn parse_multipart_fixture() {
        let body = concat!(
            "--BOUNDARY\r\n",
            "Content-Disposition: form-data; name=\"prompt\"\r\n\r\n",
            "make it blue\r\n",
            "--BOUNDARY\r\n",
            "Content-Disposition: form-data; name=\"image[]\"; ",
            "filename=\"ref.png\"\r\n",
            "Content-Type: image/png\r\n\r\n",
        )
        .as_bytes()
        .iter()
        .chain(b"\x89PNG\r\n\x1a\nbytes".iter())
        .chain(b"\r\n--BOUNDARY--\r\n".iter())
        .copied()
        .collect::<Vec<u8>>();
        let fields = parse_multipart("multipart/form-data; boundary=BOUNDARY", &body).unwrap();
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0].name, "prompt");
        assert_eq!(fields[0].text(), Some("make it blue"));
        assert_eq!(fields[0].filename, None);
        assert_eq!(fields[1].name, "image[]");
        assert_eq!(fields[1].filename.as_deref(), Some("ref.png"));
        assert_eq!(fields[1].data, b"\x89PNG\r\n\x1a\nbytes");
        // Malformed shapes fail named, never partial.
        assert_eq!(
            parse_multipart("application/json", &body).unwrap_err(),
            "multipart boundary is missing"
        );
        assert!(
            parse_multipart(
                "multipart/form-data; boundary=BOUNDARY",
                b"--BOUNDARY\r\nContent-Disposition: form-data; name=\"x\"\r\n\r\ny",
            )
            .is_err()
        );
        assert!(
            parse_multipart(
                "multipart/form-data; boundary=BOUNDARY",
                b"--BOUNDARY\r\nX-Other: y\r\n\r\nz\r\n--BOUNDARY--",
            )
            .is_err()
        );
    }

    #[test]
    fn image_extension_by_magic() {
        assert_eq!(image_extension(b"\x89PNG\r\n\x1a\nrest"), Some("png"));
        assert_eq!(image_extension(&[0xff, 0xd8, 0xff, 0xe0]), Some("jpg"));
        assert_eq!(image_extension(b"GIF89a...."), Some("gif"));
        assert_eq!(image_extension(b"RIFF....WEBP.."), Some("webp"));
        assert_eq!(image_extension(b"plain text"), None);
        assert_eq!(image_extension(b""), None);
    }

    #[test]
    fn write_chunks_shapes() {
        let bodies = write_chunks("workspace/user/files/a.png", b"0123456789", 4);
        assert_eq!(bodies.len(), 3);
        assert_eq!(bodies[0]["offset"], 0);
        assert_eq!(bodies[0]["overwrite"], true);
        assert_eq!(bodies[0]["append"], false);
        assert_eq!(bodies[0]["create_parent"], true);
        assert_eq!(bodies[0]["data_base64"], STANDARD.encode(b"0123"));
        assert_eq!(bodies[1]["offset"], 4);
        assert_eq!(bodies[1]["overwrite"], false);
        assert_eq!(bodies[1]["append"], true);
        assert_eq!(bodies[2]["offset"], 8);
        assert_eq!(bodies[2]["data_base64"], STANDARD.encode(b"89"));
        // An empty file still writes one chunk.
        let empty = write_chunks("workspace/user/files/a.png", b"", 4);
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0]["data_base64"], "");
    }
}
