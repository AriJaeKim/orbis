use fw_daemon::{
    http::{BearerToken, Snapshot, route_with_toggles},
    tls::{
        Mode::{self, *},
        negotiated_group,
    },
    toggles::ToggleStore,
};
use rustls::{ClientConnection, NamedGroup, ProtocolVersion, RootCertStore, ServerConnection};
use serde_json::json;
use std::io::Cursor;

fn handshake(server: Mode, client: Mode) -> Result<(NamedGroup, &'static str), rustls::Error> {
    let id = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let cert = id.cert.der().clone();
    let mut roots = RootCertStore::empty();
    roots.add(cert.clone())?;
    let config = server.server(
        vec![cert],
        rustls::pki_types::PrivatePkcs8KeyDer::from(id.signing_key.serialize_der()).into(),
    )?;
    let mut s = ServerConnection::new(config.into())?;
    let mut c = ClientConnection::new(
        client.client(roots)?.into(),
        "localhost".try_into().unwrap(),
    )?;
    assert_eq!(negotiated_group(&s), "unknown");
    for _ in 0..8 {
        let mut wire = Vec::new();
        while c.wants_write() {
            c.write_tls(&mut wire).unwrap();
        }
        let mut wire = Cursor::new(wire);
        while s.read_tls(&mut wire).unwrap() != 0 {
            s.process_new_packets()?;
            if wire.position() == wire.get_ref().len() as u64 {
                break;
            }
        }
        let mut wire = Vec::new();
        while s.wants_write() {
            s.write_tls(&mut wire).unwrap();
        }
        let mut wire = Cursor::new(wire);
        while wire.position() < wire.get_ref().len() as u64 {
            assert!(c.read_tls(&mut wire).unwrap() > 0);
            c.process_new_packets()?;
        }
        if !s.is_handshaking() && !c.is_handshaking() {
            assert_eq!(s.protocol_version(), Some(ProtocolVersion::TLSv1_3));
            let group = s.negotiated_key_exchange_group().unwrap().name();
            assert_eq!(c.negotiated_key_exchange_group().unwrap().name(), group);
            return Ok((group, negotiated_group(&s)));
        }
    }
    panic!("TLS handshake stalled")
}
#[test]
fn preferred_hybrid() {
    assert_eq!(
        handshake(HybridPreferred, HybridPreferred).unwrap(),
        (NamedGroup::X25519MLKEM768, "X25519MLKEM768")
    );
}
#[test]
fn preferred_classical_fallback() {
    assert_eq!(
        handshake(HybridPreferred, Standard).unwrap(),
        (NamedGroup::X25519, "X25519")
    );
}
#[test]
fn required_hybrid() {
    assert_eq!(
        handshake(HybridRequired, HybridPreferred).unwrap(),
        (NamedGroup::X25519MLKEM768, "X25519MLKEM768")
    );
}
#[test]
fn required_rejects_classical_in_both_directions() {
    for (s, c) in [(HybridRequired, Standard), (Standard, HybridRequired)] {
        assert!(matches!(
            handshake(s, c),
            Err(rustls::Error::PeerIncompatible(
                rustls::PeerIncompatible::NoKxGroupsInCommon
            ))
        ));
    }
}
#[test]
fn standard_classical() {
    assert_eq!(
        handshake(Standard, HybridPreferred).unwrap(),
        (NamedGroup::X25519, "X25519")
    );
}
#[test]
fn authenticated_policy_persists_and_plain_http_is_unknown() {
    let dir = std::env::temp_dir().join(format!(
        "orbis-pq-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    std::fs::create_dir(&dir).unwrap();
    let store = ToggleStore::new(&dir);
    let secret = "0123456789abcdef0123456789abcdef";
    let bearer = BearerToken::new(secret).unwrap();
    let snap = Snapshot {
        status: &json!({}).into(),
        providers: &json!({}),
    };
    let post = |auth: &str, mode: &str| {
        let body = json!({"pq_tls":mode}).to_string();
        let raw = format!(
            "POST /v1/toggles HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        route_with_toggles(
            raw.as_bytes(),
            &snap,
            Some(&store),
            Some(&bearer),
            chrono::Utc::now(),
        )
    };
    assert_eq!(post("", "hybrid_required").status, 401);
    assert_eq!(store.load().unwrap().pq_tls, HybridPreferred);
    let auth = format!("Authorization: Bearer {secret}\r\n");
    let r = post(&auth, "hybrid_required");
    assert_eq!(r.status, 200);
    let body: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(body["tls_group"], "unknown");
    assert_eq!(body["toggles"]["pq_tls"], "hybrid_required");
    assert_eq!(post(&auth, "typo").status, 400);
    assert_eq!(ToggleStore::new(dir).load().unwrap().pq_tls, HybridRequired);
}
