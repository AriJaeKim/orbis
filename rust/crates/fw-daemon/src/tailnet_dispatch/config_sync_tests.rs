use super::*;

#[test]
fn config_sync_required_get_retries_legacy_peer_once_without_prefix() {
    let plain = crate::peer_identity::config::TARGET;
    let hash = "ab".repeat(32);
    let tag = format!("W/\"old\", W/\"ref_prefix={hash}\"");
    let mut paths = Vec::new();
    let result = config_sync_request(Some(&tag), true, |path| {
        paths.push(path.to_owned());
        if path != plain {
            return Err(Failure::Refused);
        }
        Ok(ConfigSyncFetch::Body {
            body: b"full".to_vec(),
            etag: None,
        })
    });
    assert!(matches!(result, Ok(ConfigSyncFetch::Body { body, .. }) if body == b"full"));
    assert_eq!(
        paths,
        [format!("{plain}&ref_prefix={hash}"), plain.to_owned()]
    );
}

#[test]
fn config_sync_legacy_retry_preserves_refusal_and_skips_plain_requests() {
    let tag = format!("W/\"old\", W/\"ref_prefix={}\"", "ab".repeat(32));
    for (conditional, required, expected) in [
        (Some(tag.as_str()), true, 2),
        (None, true, 1),
        (Some(tag.as_str()), false, 1),
    ] {
        let mut calls = 0;
        let result = config_sync_request(conditional, required, |_| {
            calls += 1;
            Err(if calls == 1 {
                Failure::Refused
            } else {
                Failure::Unreachable
            })
        });
        assert_eq!(result.err(), Some(Failure::Refused));
        assert_eq!(calls, expected);
    }
    let mut calls = 0;
    let result = config_sync_request(Some(&tag), true, |_| {
        calls += 1;
        Err(Failure::Unreachable)
    });
    assert_eq!(result.err(), Some(Failure::Unreachable));
    assert_eq!(calls, 1);
}
