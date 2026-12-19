//! Import only completed Codex image outputs. No client-supplied source path.
use super::{CLI_EMPTY_OUTPUT, PromptError};
use crate::{
    file_policy,
    html_render_safety::{MIME_PNG, image_mime_from_bytes},
    storage,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const MAX_IMAGES: usize = 4;
const MAX_BYTES: usize = 15 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 4096;

pub(super) fn collect(images: &mut Vec<PathBuf>, event: &serde_json::Map<String, Value>) {
    if images.len() < MAX_IMAGES
        && let Some(path) = output(event)
        && path.len() <= MAX_PATH_BYTES
        && !images.iter().any(|p| p == Path::new(path))
    {
        images.push(path.into());
    }
}

fn output(event: &serde_json::Map<String, Value>) -> Option<&str> {
    let item = match event.get("type").or_else(|| event.get("method"))?.as_str()? {
        "item.completed" | "item_completed" => event.get("item")?,
        "item/completed" => event.get("params")?.get("item")?,
        "event_msg" => {
            let payload = event.get("payload")?;
            if !matches!(payload.get("type")?.as_str()?, "item_completed" | "item.completed") {
                return None;
            }
            payload.get("item")?
        }
        _ => return None,
    };
    let is_image = matches!(
        item["type"].as_str()?,
        "imageGeneration" | "image_generation" | "image_generation_call"
    ) || (item["type"].as_str()? == "Extension"
        && matches!(
            item.get("kind").and_then(Value::as_str),
            Some("image_gen.generation" | "image_generation")
        ));
    if !is_image || item.get("status").is_some_and(|v| v != "completed") {
        return None;
    }
    item.get("savedPath").or_else(|| item.get("saved_path"))?.as_str()
}

fn stage(src: &Path, base: &Path, state: &Path) -> Option<PathBuf> {
    storage::verify_local_path(src, false).ok()?;
    let policy = file_policy::load(Some(state)).ok()?;
    if !file_policy::visible_path(src, &policy) {
        return None;
    }
    storage::verify_file_no_reparse(src).ok()?;
    let canonical = std::fs::canonicalize(src).ok()?;
    let canonical_base = std::fs::canonicalize(base).ok()?;
    let rel = canonical.strip_prefix(&canonical_base).ok()?;
    if rel.components().count() != 2
        || !canonical
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("png"))
        || rel.iter().any(|s| {
            s.to_str().is_none_or(|name| {
                name.starts_with('.')
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            })
        })
        || !file_policy::visible_path(&canonical, &policy)
    {
        return None;
    }
    let file = storage::open_local_file(&canonical).ok()?;
    let bytes = storage::read_bounded(file, MAX_BYTES).ok()?;
    if image_mime_from_bytes(&bytes) != Some(MIME_PNG) {
        return None;
    }
    let dir = state.join("media");
    storage::ensure_dir_no_reparse(&dir).ok()?;
    let dst = dir.join(format!("{:x}.png", Sha256::digest(&bytes)));
    storage::verify_local_path(&dst, false).ok()?;
    if !file_policy::visible_path(&dst, &policy) {
        return None;
    }
    storage::atomic_private_local(&dst, &bytes).ok()?;
    Some(dst)
}

pub(super) fn merge(
    reply: Result<String, PromptError>,
    images: &[PathBuf],
    base: &Path,
    state: &Path,
) -> Result<String, PromptError> {
    if matches!(&reply, Err(e) if !matches!(e, PromptError::Backend(s) if s == CLI_EMPTY_OUTPUT)) {
        return reply;
    }
    let mut text = reply.as_ref().ok().cloned().unwrap_or_default();
    let mut changed = false;
    for src in images {
        let Some(dst) = stage(src, base, state) else {
            continue;
        };
        let Some(path) = dst.to_str() else { continue };
        let path = path.replace('\\', "/");
        if path.contains([')', '\n', '\r']) {
            continue;
        }
        let original = src.to_string_lossy();
        let normalized = original.replace('\\', "/");
        let uri = format!("file:///{}", normalized.trim_start_matches('/'));
        text = text
            .replace(&uri.replace(' ', "%20"), &path)
            .replace(&uri, &path)
            .replace(original.as_ref(), &path)
            .replace(&normalized, &path);
        if !text.contains(&format!("]({path})")) {
            text.push_str(&format!("\n\n![Generated image]({path})"));
        }
        changed = true;
    }
    if changed {
        Ok(text.trim().to_owned())
    } else {
        reply
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capture_limits_count_and_path_bytes() {
        let mut images = Vec::new();
        let mut add = |path: String| {
            let event = serde_json::json!({"type":"item.completed","item":{"type":"imageGeneration","savedPath":path}});
            collect(&mut images, event.as_object().unwrap());
        };
        add("x".repeat(MAX_PATH_BYTES + 1));
        for i in 0..=MAX_IMAGES {
            add(format!("{i}.png"));
        }
        assert_eq!(images.len(), MAX_IMAGES);
        assert_eq!(images[0], Path::new("0.png"));
    }

    #[test]
    fn image_only_reply_persists_without_exposing_codex_paths() {
        let temp = storage::tests::TempDir::new("generated");
        let base = temp.path().join(".codex/generated_images");
        let src = base.join("thread/one.png");
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        let bytes = b"\x89PNG\r\n\x1a\n";
        std::fs::write(&src, bytes).unwrap();
        let event = serde_json::json!({"method":"item/completed","params":{"item":{"type":"imageGeneration","savedPath":src}}});
        let mut images = Vec::new();
        collect(&mut images, event.as_object().unwrap());
        let reply = merge(
            Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into())),
            &images,
            &base,
            temp.path(),
        )
        .unwrap();
        assert!(!reply.contains(".codex"));
        let path = reply
            .strip_prefix("![Generated image](")
            .unwrap()
            .strip_suffix(')')
            .unwrap();
        assert_eq!(std::fs::read(path).unwrap(), bytes);
        let mixed = serde_json::json!({"type":"item.completed","item":{"type":"image_generation","saved_path":src}});
        images.clear();
        collect(&mut images, mixed.as_object().unwrap());
        let markdown = format!("Cat\n![cat]({})", src.display());
        let saved = merge(Ok(markdown), &images, &base, temp.path()).unwrap();
        assert_eq!(saved, format!("Cat\n![cat]({path})"));
        let normalized = src.to_string_lossy().replace('\\', "/");
        let uri = format!("file:///{}", normalized.trim_start_matches('/'));
        let markdown = format!("![cat]({uri})");
        let saved = merge(Ok(markdown), &images, &base, temp.path()).unwrap();
        assert_eq!(saved, format!("![cat]({path})"));
        assert!(stage(&src, temp.path(), temp.path()).is_none());
        let unrelated = serde_json::json!({"type":"item.completed","item":{"type":"agent_message","savedPath":"x"}});
        assert!(output(unrelated.as_object().unwrap()).is_none());
        let outside = storage::tests::TempDir::new("outside");
        let state = storage::tests::TempDir::new("redirected");
        let _guard = storage::tests::RedirectGuard::new(state.path().join("media"), outside.path());
        assert!(stage(&src, &base, state.path()).is_none());
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
        std::fs::write(&src, b"not an image").unwrap();
        assert!(stage(&src, &base, temp.path()).is_none());
    }

    #[test]
    fn codex_extension_image_gen_event_captures_saved_path() {
        let direct = serde_json::json!({
            "type": "item.completed",
            "item": {
                "type": "Extension",
                "kind": "image_gen.generation",
                "status": "completed",
                "savedPath": "C:/tmp/a.png"
            }
        });
        assert_eq!(output(direct.as_object().unwrap()), Some("C:/tmp/a.png"));
        let wrapped = serde_json::json!({
            "type": "event_msg",
            "payload": {
                "type": "item_completed",
                "item": {
                    "type": "Extension",
                    "kind": "image_gen.generation",
                    "status": "completed",
                    "savedPath": "C:/tmp/b.png"
                }
            }
        });
        assert_eq!(output(wrapped.as_object().unwrap()), Some("C:/tmp/b.png"));
        let other_ext = serde_json::json!({
            "type": "item.completed",
            "item": {
                "type": "Extension",
                "kind": "other.tool",
                "status": "completed",
                "savedPath": "C:/tmp/c.png"
            }
        });
        assert!(output(other_ext.as_object().unwrap()).is_none());
    }
}
