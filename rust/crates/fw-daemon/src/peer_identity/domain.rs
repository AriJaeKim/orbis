//! The daemon signs a versioned protocol prefix followed by fw-core's complete
//! canonical envelope. Derive the prefix locally, never from a wire header.
//! Upgrade both ends together. There is no legacy peer verification fallback.
use ed25519_dalek::{Signer, SigningKey};
use fw_core::{
    peer_envelope::{
        CanonicalRequest, NONCE_BYTES, PeerEnvelope, PeerEnvelopeError as Error,
        canonical_signing_bytes, constant_time_eq_slice, sha256_raw, validate_peer_public_key,
    },
    signing::verify_ed25519,
};

fn prefix(method: &str, path: &str) -> &'static [u8] {
    let scope = path
        .strip_prefix("/v1/peers?scope=")
        .and_then(|query| query.split('&').next());
    match (method, path, scope) {
        ("REPLY", _, Some("reconcile")) | ("REPLY", "/v1/peers/reconcile", _) => {
            b"orbis:peer:v1:reconcile-reply:"
        }
        ("REPLY", _, Some("config_sync")) => b"orbis:peer:v1:config-reply:",
        ("REPLY", _, _) => b"orbis:peer:v1:reply:",
        (_, "/v1/peers/estop", _) => b"orbis:peer:v1:estop:",
        (_, _, Some("lease")) => b"orbis:peer:v1:lease:",
        (_, _, Some("lease_handoff")) => b"orbis:peer:v1:lease-handoff:",
        (_, _, Some("backlog_claim")) => b"orbis:peer:v1:claim:",
        (_, _, Some("reconcile")) | (_, "/v1/peers/reconcile", _) => b"orbis:peer:v1:reconcile:",
        ("GET", _, Some("config_sync")) => b"orbis:peer:v1:config-pull:",
        (_, _, Some("config_sync")) => b"orbis:peer:v1:config-push:",
        (_, _, Some("delegate")) => b"orbis:peer:v1:delegate:",
        (_, _, Some("schedule")) => b"orbis:peer:v1:schedule:",
        (_, _, Some("handoff")) => b"orbis:peer:v1:handoff:",
        (_, _, Some("handoff_preflight")) => b"orbis:peer:v1:preflight:",
        (_, _, Some("thread_send")) => b"orbis:peer:v1:thread-send:",
        (_, _, Some("thread_inspect")) => b"orbis:peer:v1:thread-inspect:",
        (_, _, Some("t3_checkpoints")) => b"orbis:peer:v1:checkpoints:",
        (_, _, Some("local")) => b"orbis:peer:v1:report:",
        (_, _, Some("result")) => b"orbis:peer:v1:result:",
        (_, _, Some("projects")) => b"orbis:peer:v1:projects:",
        (_, _, Some(_)) => b"orbis:peer:v1:unknown-scope:",
        _ => b"orbis:peer:v1:auth:",
    }
}

fn message(env: &PeerEnvelope) -> Result<Vec<u8>, Error> {
    let canonical = canonical_signing_bytes(
        &env.method,
        &env.path,
        &env.body_sha256,
        &env.sender_peer_id,
        &env.receiver_peer_id,
        &env.key_id,
        env.timestamp_secs,
        &env.nonce,
    )?;
    let kind = if env.key_id.starts_with(super::session::PREFIX) {
        b"session:".as_slice()
    } else {
        b"host:".as_slice()
    };
    Ok([prefix(&env.method, &env.path), kind, &canonical].concat())
}

pub(super) fn sign(
    request: CanonicalRequest<'_>,
    sender: &str,
    receiver: &str,
    key_id: &str,
    timestamp_secs: u64,
    nonce: [u8; NONCE_BYTES],
    key: &SigningKey,
) -> Result<PeerEnvelope, Error> {
    validate_peer_public_key(&key.verifying_key().to_bytes())?;
    let mut env = PeerEnvelope {
        method: request.method.into(),
        path: request.path.into(),
        body_sha256: sha256_raw(request.raw_body),
        sender_peer_id: sender.into(),
        receiver_peer_id: receiver.into(),
        key_id: key_id.into(),
        timestamp_secs,
        nonce,
        signature: [0; 64],
    };
    env.signature = key.sign(&message(&env)?).to_bytes();
    Ok(env)
}

pub(super) fn verify(
    env: &PeerEnvelope,
    request: CanonicalRequest<'_>,
    receiver: &str,
    public: &[u8; 32],
) -> Result<(), Error> {
    validate_peer_public_key(public)?;
    if env.receiver_peer_id != receiver {
        return Err(Error::WrongReceiver);
    }
    if env.method != request.method {
        return Err(Error::WrongMethod);
    }
    if env.path != request.path {
        return Err(Error::WrongPath);
    }
    if !constant_time_eq_slice(&env.body_sha256, &sha256_raw(request.raw_body)) {
        return Err(Error::BodyHashMismatch);
    }
    verify_ed25519(public, &message(env)?, &env.signature)
        .then_some(())
        .ok_or(Error::BadSignature)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_peer_scopes_have_explicit_domains() {
        for (method, scope, domain) in [
            ("GET", "local", "report"),
            ("GET", "projects", "projects"),
            ("GET", "result&id=1", "result"),
            ("GET", "lease", "lease"),
            ("GET", "config_sync", "config-pull"),
            ("POST", "config_sync", "config-push"),
            ("POST", "delegate", "delegate"),
            ("POST", "schedule", "schedule"),
            ("POST", "handoff", "handoff"),
            ("POST", "handoff_preflight", "preflight"),
            ("POST", "lease_handoff", "lease-handoff"),
            ("POST", "t3_checkpoints", "checkpoints"),
            ("POST", "backlog_claim", "claim"),
            ("POST", "thread_inspect", "thread-inspect"),
            ("POST", "thread_send", "thread-send"),
            ("POST", "reconcile", "reconcile"),
            ("REPLY", "reconcile", "reconcile-reply"),
            ("REPLY", "config_sync", "config-reply"),
        ] {
            let path = format!("/v1/peers?scope={scope}");
            assert_eq!(
                prefix(method, &path),
                format!("orbis:peer:v1:{domain}:").as_bytes()
            );
        }
        assert_ne!(
            prefix("POST", "/v1/peers?scope=future"),
            prefix("POST", "/v1/auth/login")
        );
    }

    #[test]
    fn session_and_host_transcripts_are_distinct_even_for_the_same_scope() {
        let key = SigningKey::from_bytes(&[8; 32]);
        let req = CanonicalRequest {
            method: "GET",
            path: "/v1/peers?scope=lease",
            raw_body: b"",
        };
        let public = key.verifying_key().to_bytes();
        let mut env = sign(req, "a", "b", "svid.test", 1, [3; 16], &key).unwrap();
        verify(&env, req, "b", &public).unwrap();
        let bytes = message(&env).unwrap();
        let canonical = bytes.strip_prefix(b"orbis:peer:v1:lease:session:").unwrap();
        env.signature = key
            .sign(&[b"orbis:peer:v1:lease:host:".as_slice(), canonical].concat())
            .to_bytes();
        assert_eq!(verify(&env, req, "b", &public), Err(Error::BadSignature));
    }

    #[test]
    fn each_domain_rejects_every_other_prefix_on_identical_canonical_bytes() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let public = key.verifying_key().to_bytes();
        let routes = [
            ("POST", "/v1/auth/login"),
            ("POST", "/v1/peers/estop"),
            ("GET", "/v1/peers?scope=lease"),
            ("POST", "/v1/peers?scope=lease_handoff"),
            ("POST", "/v1/peers?scope=backlog_claim"),
            ("POST", super::super::config::RECONCILE),
            ("REPLY", super::super::config::RECONCILE),
            ("GET", super::super::config::TARGET),
            ("POST", super::super::config::TARGET),
            ("REPLY", super::super::config::TARGET),
        ];
        for (method, path) in routes {
            let request = CanonicalRequest {
                method,
                path,
                raw_body: b"same",
            };
            let mut env = sign(request, "a", "b", "key", 1, [2; 16], &key).unwrap();
            verify(&env, request, "b", &public).unwrap();
            let bytes = message(&env).unwrap();
            let rest = bytes.strip_prefix(prefix(method, path)).unwrap();
            for (other_method, other_path) in routes {
                if (method, path) == (other_method, other_path) {
                    continue;
                }
                env.signature = key
                    .sign(&[prefix(other_method, other_path), rest].concat())
                    .to_bytes();
                assert_eq!(
                    verify(&env, request, "b", &public),
                    Err(Error::BadSignature)
                );
            }
            let legacy = PeerEnvelope::sign(request, "a", "b", "key", 1, [2; 16], &key).unwrap();
            assert_eq!(
                verify(&legacy, request, "b", &public),
                Err(Error::BadSignature)
            );
        }
    }
}
