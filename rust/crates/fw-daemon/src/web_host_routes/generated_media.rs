//! Import completed provider images from events and disposable homes. No client-supplied source path.
use super::{CLI_EMPTY_OUTPUT, MAX_MESSAGE_CONTENT_BYTES, PromptError, truncate_utf8_bytes};
use crate::{
    file_policy,
    storage,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

// Use the same per-turn image budget as prompt attachments. Only paths
// survive collection. Staging reads one bounded raster at a time.
const MAX_IMAGES: usize = super::MAX_PROMPT_ATTACHMENTS;
const MAX_BYTES: usize = 15 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 4096;

pub(super) fn collect(images: &mut Vec<PathBuf>, event: &serde_json::Map<String, Value>) {
    if images.len() < MAX_IMAGES
        && let Some(path) = output(event)
        && !path.is_empty()
        && path.len() <= MAX_PATH_BYTES
        && !images.iter().any(|p| p == Path::new(path))
    {
        images.push(path.into());
    }
}

fn output(event: &serde_json::Map<String, Value>) -> Option<&str> {
    let item = match event
        .get("type")
        .or_else(|| event.get("method"))?
        .as_str()?
    {
        "item.completed" | "item_completed" => event.get("item")?,
        "item/completed" => event.get("params")?.get("item")?,
        "event_msg" => {
            let payload = event.get("payload")?;
            if !matches!(
                payload.get("type")?.as_str()?,
                "item_completed" | "item.completed"
            ) {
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
    item.get("savedPath")
        .or_else(|| item.get("saved_path"))?
        .as_str()
}

fn stage(src: &Path, base: &Path, state: &Path) -> Option<String> {
    storage::verify_local_path(src, false).ok()?;
    let policy = file_policy::load(Some(state)).ok()?;
    if !file_policy::visible_path(src, &policy) {
        return None;
    }
    storage::verify_file_no_reparse(src).ok()?;
    let canonical = std::fs::canonicalize(src).ok()?;
    let canonical_base = std::fs::canonicalize(base).ok()?;
    let rel = canonical.strip_prefix(&canonical_base).ok()?;
    let ext = canonical.extension()?.to_str()?.to_ascii_lowercase();
    if !(1..=4).contains(&rel.components().count())
        || !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp")
        || rel.iter().any(|s| {
            s.to_str().is_none_or(|name| {
                name.starts_with('.')
                    || name.chars().any(char::is_control)
                    || name.contains([':', '/', '\\'])
            })
        })
        || !file_policy::visible_path(&canonical, &policy)
    {
        return None;
    }
    let file = storage::open_local_file(&canonical).ok()?;
    let bytes = storage::read_bounded(file, MAX_BYTES).ok()?;
    if !super::bytes_match_ext(if ext == "jpeg" { "jpg" } else { &ext }, &bytes) {
        return None;
    }
    let dir = state.join("media");
    storage::ensure_dir_no_reparse(&dir).ok()?;
    let name = format!("{:x}.{ext}", Sha256::digest(&bytes));
    let dst = dir.join(&name);
    storage::verify_local_path(&dst, false).ok()?;
    if !file_policy::visible_path(&dst, &policy) {
        return None;
    }
    storage::atomic_private_local(&dst, &bytes).ok()?;
    // local_media resolves this relative to the daemon, even with no workspace roots.
    Some(format!(
        "{}?path=media%2F{name}",
        fw_contract::ROUTE_MEDIA_LOCAL
    ))
}

// File URI spellings are accepted only for a source already staged above.
fn local_path(url: &url::Url) -> &str {
    let path = url.path();
    #[cfg(windows)]
    let path = path.strip_prefix('/').unwrap_or(path);
    path
}

fn escape_parentheses(encoded: &str) -> String {
    encoded.replace('(', "%28").replace(')', "%29")
}

// Match escaped Markdown destinations by decoding once, including lower-case
// percent escapes. A query treats '+' as space, a file path treats it literally.
fn rewrite_destinations(text: &mut String, source: &str, dst: &str) {
    let mut rewritten = String::new();
    let mut copied = 0;
    for (at, _) in text.match_indices("](") {
        let start = at + 2;
        let rest = &text[start..];
        let Some(end) = rest.find([')', ']', '\n']) else {
            continue;
        };
        if !rest[end..].starts_with(')') || end > MAX_PATH_BYTES * 3 {
            continue;
        }
        let raw = &rest[..end];
        let decoded = if let Some(query) = raw
            .strip_prefix(fw_contract::ROUTE_MEDIA_LOCAL)
            .and_then(|tail| tail.strip_prefix("?path="))
        {
            crate::workspace_routes::percent_decode(query)
        } else {
            let path = raw.strip_prefix("file://").unwrap_or(raw);
            crate::workspace_routes::percent_decode(&path.replace('+', "%2B"))
        };
        let Ok(path) = decoded else { continue };
        let path = path.replace('\\', "/");
        #[cfg(windows)]
        let path = path.strip_prefix('/').unwrap_or(&path);
        if path == source {
            rewritten.push_str(&text[copied..start]);
            rewritten.push_str(dst);
            copied = start + end;
        }
    }
    if copied != 0 {
        rewritten.push_str(&text[copied..]);
        *text = rewritten;
    }
}

fn replace_source(text: &mut String, src: &Path, dst: &str) {
    let original = src.to_string_lossy();
    let normalized = original.replace('\\', "/");
    let uri = format!("file:///{}", normalized.trim_start_matches('/'));
    rewrite_destinations(text, &normalized, dst);
    let mut rewrite = |from: &str| {
        if text.contains(from) {
            *text = text.replace(from, dst);
        }
    };
    // Also cover bare paths and unescaped parentheses in provider prose.
    rewrite(&uri);
    rewrite(&uri.replace(' ', "%20"));
    if let Ok(url) = url::Url::from_file_path(src) {
        rewrite(url.as_str());
        rewrite(&escape_parentheses(url.as_str()));
        rewrite(local_path(&url));
        rewrite(&escape_parentheses(local_path(&url)));
    }
    rewrite(&normalized.replace('(', "\\(").replace(')', "\\)"));
    rewrite(&original);
    rewrite(&normalized);
}

mod outputs;
pub(super) use outputs::Outputs;

#[cfg(test)]
fn merge(
    reply: Result<String, PromptError>,
    images: &[PathBuf],
    base: &Path,
    state: &Path,
) -> Result<String, PromptError> {
    merge_images(reply, images.iter().map(|src| (src.as_path(), base)), state)
}

fn merge_images<'a>(
    reply: Result<String, PromptError>,
    images: impl Iterator<Item = (&'a Path, &'a Path)>,
    state: &Path,
) -> Result<String, PromptError> {
    let empty_output = reply.is_err();
    let mut text = match reply {
        Ok(text) => text,
        Err(PromptError::Backend(s)) if s == CLI_EMPTY_OUTPUT => String::new(),
        Err(err) => return Err(err),
    };
    let mut changed = false;
    let mut staged = 0;
    for (src, base) in images {
        if staged >= MAX_IMAGES {
            break;
        }
        let Some(path) = stage(src, base, state) else {
            continue;
        };
        staged += 1;
        replace_source(&mut text, src, &path);
        let target = format!("]({path})");
        if let Some((before, _)) = text.split_once(&target)
            && let Some(start) = before.rfind('[')
            && !before[start..].contains(['\n', ']'])
            && open_fence(before).is_none()
        {
            // Older clients display managed URLs only in image Markdown.
            if !before[..start].ends_with('!') {
                text.insert(start, '!');
            }
        } else {
            if let Some(marker) = open_fence(&text) {
                text.push('\n');
                text.push_str(marker);
            }
            text.push_str(&format!("\n\n![Generated image]({path})"));
        }
        changed = true;
    }
    if changed {
        Ok(text.trim().to_owned())
    } else if empty_output {
        Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()))
    } else {
        Ok(text)
    }
}

// Only promote references that already address managed rasters. Never open
// a Markdown destination or turn an arbitrary path or URL into a thumbnail.
fn managed_target(target: &str) -> bool {
    if target.len() > MAX_PATH_BYTES || target.contains(['#', '&', '\r', '\n', '(', ')']) {
        return false;
    }
    let decoded;
    let path = if let Some(query) = target
        .strip_prefix(fw_contract::ROUTE_MEDIA_LOCAL)
        .and_then(|rest| rest.strip_prefix("?path="))
    {
        let Ok(raw) = crate::workspace_routes::percent_decode(query) else {
            return false;
        };
        decoded = raw;
        decoded.as_str()
    } else {
        target
    };
    let name = if let Some(name) = path.strip_prefix("media/") {
        name
    } else if let Some(id) = path.strip_prefix("/v1/uploads/") {
        if id.len() > 96 || !id.starts_with(super::UPLOAD_ID_PREFIX) {
            return false;
        }
        id
    } else {
        return false;
    };
    !name.starts_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        && name.rsplit_once('.').is_some_and(|(_, ext)| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp"
            )
        })
}

struct Link<'a> {
    start: usize,
    end: usize,
    label: &'a str,
    target: &'a str,
}

fn update_fence(fence: &mut Option<&'static str>, line: &str) -> bool {
    let line = line.trim_start();
    if let Some(marker) = ["```", "~~~"].into_iter().find(|&m| line.starts_with(m)) {
        if fence.is_none() || *fence == Some(marker) {
            *fence = fence.is_none().then_some(marker);
        }
        return true;
    }
    fence.is_some()
}

fn open_fence(text: &str) -> Option<&'static str> {
    let mut fence = None;
    for line in text.lines() {
        update_fence(&mut fence, line);
    }
    fence
}

pub(crate) fn managed_image_targets(
    text: &str,
    extra: fn(&str) -> bool,
) -> impl Iterator<Item = &str> {
    scan_links(text, extra).into_iter().map(|link| link.target)
}

fn managed_links(text: &str) -> Vec<Link<'_>> {
    scan_links(text, |_| false)
}

fn scan_links(text: &str, extra: fn(&str) -> bool) -> Vec<Link<'_>> {
    let mut links = Vec::<Link<'_>>::new();
    let mut offset = 0;
    let mut fence = None;
    for line in text.split_inclusive('\n') {
        let base = offset;
        offset += line.len();
        if update_fence(&mut fence, line) {
            continue;
        }
        let mut previous = 0;
        for (at, _) in line.match_indices("](") {
            let before = &line[previous..at];
            previous = at + 2;
            let Some((_, label)) = before.rsplit_once('[') else {
                continue;
            };
            let Some(end) = line[previous..].find([')', ']']).map(|n| previous + n) else {
                continue;
            };
            let target = &line[previous..end];
            if !line[end..].starts_with(')')
                || label.contains(']')
                || !(managed_target(target) || extra(target))
                || links.iter().any(|link| link.target == target)
            {
                continue;
            }
            let start = at - label.len() - 1;
            let start = start - usize::from(line[..start].ends_with('!'));
            links.push(Link {
                start: base + start,
                end: base + end + 1,
                label,
                target,
            });
            // A turn can contain both its input uploads and generated outputs.
            if links.len() > MAX_IMAGES + super::MAX_PROMPT_ATTACHMENTS {
                links.remove(0);
            }
        }
    }
    links
}

// Reserve space only for complete links that would otherwise be cut off.
// Borrow destinations from the already-redacted reply, never a provider payload.
pub(super) fn bounded_content(mut clean: String) -> String {
    if clean.len() <= MAX_MESSAGE_CONTENT_BYTES {
        return clean;
    }
    const MAX_LABEL_BYTES: usize = 256;
    const CLOSE_FENCE_BYTES: usize = 4; // newline plus a three-byte marker
    let mut limit = MAX_MESSAGE_CONTENT_BYTES;
    let mut suffix = String::new();
    for link in managed_links(&clean).into_iter().rev() {
        if link.end <= limit {
            break;
        }
        if suffix.is_empty() {
            limit -= CLOSE_FENCE_BYTES;
        }
        let label = if link.label.len() <= MAX_LABEL_BYTES {
            link.label
        } else {
            "Image"
        };
        let image = format!("\n\n![{label}]({})", link.target);
        limit = link.start.min(limit.saturating_sub(image.len()));
        suffix.insert_str(0, &image);
    }
    clean.truncate(truncate_utf8_bytes(&clean, limit).len());
    if !suffix.is_empty()
        && let Some(marker) = open_fence(&clean)
    {
        clean.push('\n');
        clean.push_str(marker);
    }
    clean.push_str(&suffix);
    clean.shrink_to_fit();
    clean
}

#[cfg(test)]
#[path = "generated_media_tests.rs"]
mod tests;
