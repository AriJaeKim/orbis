//! Resolve only raster IDs still referenced by a visible bridge message.
use super::{ACTIVE, Value, open};
use std::path::Path;

pub(super) fn names(raw: Option<&str>) -> Vec<String> {
    let Some(Value::Array(items)) = raw.and_then(|s| serde_json::from_str(s).ok()) else {
        return Vec::new();
    };
    items
        .iter()
        .take(16)
        .filter_map(|item| {
            let id = item["id"].as_str()?;
            if item["type"] != "image"
                || id.is_empty()
                || id.len() > 240
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            {
                return None;
            }
            let ext = match item["mimeType"].as_str()? {
                "image/png" => "png",
                "image/jpeg" => "jpg",
                "image/webp" => "webp",
                "image/gif" => "gif",
                _ => return None,
            };
            Some(format!("{id}.{ext}"))
        })
        .collect()
}

pub(crate) fn image_file<'a>(dir: &Path, reference: &'a str) -> Option<&'a str> {
    let (seq, name) = reference.split_once('/')?;
    let db = open(dir).ok()?;
    let raw: String = db
        .query_row(
            &format!(
                "SELECT substr(json_extract(payload_json,'$.attachments'),1,16384)
        FROM orchestration_v2_projection_messages m WHERE m.rowid=?1
        AND m.role IN ('user','assistant') AND EXISTS
        (SELECT 1 {ACTIVE} AND t.thread_id=m.thread_id)"
            ),
            [seq.parse::<i64>().ok()?],
            |row| row.get(0),
        )
        .ok()?;
    names(Some(&raw)).iter().any(|n| n == name).then_some(name)
}
