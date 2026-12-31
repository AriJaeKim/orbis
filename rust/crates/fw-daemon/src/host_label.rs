//! Names the computer that runs a thread or delegate.
//!
//! The label is added to API replies only. Saved records never contain it, so a
//! copied or restored state directory cannot claim to run on its old computer.
use serde::Serialize;
use serde_json::{Value, json};
use std::{net::IpAddr, sync::OnceLock};

/// The first DNS label. A Tailscale peer name such as `desk.example.ts.net` reads as `desk`.
/// An IP address has no labels and is kept whole.
pub(crate) fn short(name: &str) -> Option<&str> {
    let name = name.trim();
    if name.parse::<IpAddr>().is_ok() {
        return Some(name);
    }
    let label = name.split('.').next()?;
    (!label.is_empty() && label.len() <= 63 && !label.chars().any(char::is_control)).then_some(label)
}

/// This computer's name. It is omitted when the system does not report a usable one.
pub(crate) fn local() -> Option<&'static str> {
    static NAME: OnceLock<Option<String>> = OnceLock::new();
    NAME.get_or_init(|| short(&sysinfo::System::host_name()?).map(str::to_owned)).as_deref()
}

#[derive(Serialize)]
pub(crate) struct OnHost<T> {
    #[serde(flatten)]
    row: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    host_name: Option<&'static str>,
}

/// Wraps a record that runs on this computer.
pub(crate) fn here<T>(row: T) -> OnHost<T> {
    OnHost { row, host_name: local() }
}

/// Labels a JSON row that runs on this computer.
pub(crate) fn stamp(row: &mut Value) {
    if let (Some(name), Some(fields)) = (local(), row.as_object_mut()) {
        fields.insert("host_name".into(), json!(name));
    }
}

/// Labels an encoded JSON object without decoding it. Thread histories can be large.
pub(crate) fn stamp_body(mut body: Vec<u8>) -> Vec<u8> {
    if let Some(name) = local()
        && body.first() == Some(&b'{')
        && let Some(next) = body.get(1).copied()
    {
        let comma = if next == b'}' { "" } else { "," };
        body.splice(1..1, format!("\"host_name\":{}{comma}", json!(name)).into_bytes());
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_use_the_first_dns_label() {
        assert_eq!(short("desk.example.ts.net"), Some("desk"));
        assert_eq!(short(" DESK-1 "), Some("DESK-1"));
        for ip in ["192.0.2.10", "2001:db8::1", "::ffff:192.0.2.10"] {
            assert_eq!(short(&format!(" {ip} ")), Some(ip));
        }
        for bad in ["", "  ", ".example", "a\nb"] {
            assert_eq!(short(bad), None, "{bad:?}");
        }
        assert_eq!(short(&"a".repeat(64)), None);
    }

    #[test]
    fn local_rows_name_this_computer() {
        let row = json!({"id":"thread_1"});
        let mut expected = row.clone();
        if let Some(name) = local() {
            expected["host_name"] = json!(name);
        }
        assert_eq!(json!(here(&row)), expected);
        let mut stamped = row.clone();
        stamp(&mut stamped);
        assert_eq!(stamped, expected);
        let body = stamp_body(row.to_string().into_bytes());
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), expected);
        assert!(serde_json::from_slice::<Value>(&stamp_body(b"{}".to_vec())).unwrap().is_object());
        assert_eq!(stamp_body(b"[]".to_vec()), b"[]");
    }
}
