//! Standard Webhooks v1. Sign the exact bytes sent, including the attempt time and message ID.
//! The schedule endpoint retains its normal authentication, body limits and admission checks.
use crate::webhook_triggers::{DedupeOutcome, DedupeStore, constant_time_eq, hmac_sha256};
use std::sync::{LazyLock, Mutex};
use zeroize::Zeroizing;

const WINDOW_SECONDS: u64 = 300;
const NAMES: [&str; 3] = ["webhook-id", "webhook-timestamp", "webhook-signature"];

pub(crate) struct Key(Zeroizing<Vec<u8>>);

pub(crate) fn catalog_key() -> Option<Key> {
    let secret = Zeroizing::new(std::env::var("ORBIS_CATALOG_WEBHOOK_SECRET").ok()?);
    Key::parse(&secret)
}

impl Key {
    pub(crate) fn parse(secret: &str) -> Option<Self> {
        let key = Zeroizing::new(
            crate::uploads::decode_base64_bounded(secret.strip_prefix("whsec_")?, 64).ok()?,
        );
        (key.len() >= 24).then_some(Self(key))
    }

    fn tag(&self, id: &str, timestamp: &str, body: &[u8]) -> [u8; 32] {
        let mut message = format!("{id}.{timestamp}.").into_bytes();
        message.extend_from_slice(body);
        hmac_sha256(&self.0, &message)
    }

    pub(crate) fn sign(&self, body: &[u8]) -> Option<Vec<(String, String)>> {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).ok()?;
        let id = format!("msg_{}", hex::encode(random));
        let time = chrono::Utc::now().timestamp().to_string();
        let tag = crate::uploads::base64_encode(&self.tag(&id, &time, body));
        Some(
            NAMES
                .into_iter()
                .map(String::from)
                .zip([id, time, format!("v1,{tag}")])
                .collect(),
        )
    }

    fn verify(&self, id: &str, time: &str, signatures: &str, body: &[u8], now: u64) -> bool {
        if id.is_empty()
            || id.len() > 256
            || !id.bytes().all(|b| b.is_ascii_graphic() && b != b'.')
            || !time.bytes().all(|b| b.is_ascii_digit())
            || !time
                .parse::<u64>()
                .is_ok_and(|ts| ts.abs_diff(now) <= WINDOW_SECONDS)
        {
            return false;
        }
        let expected = self.tag(id, time, body);
        signatures
            .split(' ')
            .filter_map(|item| item.strip_prefix("v1,"))
            .filter_map(|tag| crate::uploads::decode_base64_bounded(tag, 32).ok())
            .any(|tag| tag.len() == 32 && constant_time_eq(&tag, &expected))
    }
}

static SEEN: LazyLock<Mutex<DedupeStore>> = LazyLock::new(|| Mutex::new(DedupeStore::default()));

/// An admitted run request. A signed one carries the replay key that now blocks its ID.
#[derive(Debug)]
#[must_use]
pub(crate) struct Delivery(Option<String>);

impl Delivery {
    /// Call only when no run was recorded, so the sender can retry with the same ID.
    pub(crate) fn release(self) {
        self.release_from(&SEEN);
    }

    fn release_from(self, seen: &Mutex<DedupeStore>) {
        if let (Some(key), Ok(mut store)) = (self.0, seen.lock()) {
            store.release(&key);
        }
    }
}

#[cfg(test)]
thread_local! {
    /// A schedule on this test thread that requires [`test_secret`], in place of process-wide env.
    pub(crate) static TEST_SIGNED_SCHEDULE: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// None refuses the request.
pub(crate) fn admit_run(
    schedule: &str,
    headers: &[u8],
    body: &[u8],
    now_ms: i64,
) -> Option<Delivery> {
    // Hex preserves case-sensitive schedule identities even on Windows. A configured
    // schedule cannot downgrade to a manual run by stripping all three headers.
    let name = format!("ORBIS_WEBHOOK_RUN_{}", hex::encode(schedule));
    let secret = match std::env::var(name) {
        Ok(value) => Some(Zeroizing::new(value)),
        Err(std::env::VarError::NotPresent) => None,
        Err(_) => return None,
    };
    #[cfg(test)]
    let secret = if TEST_SIGNED_SCHEDULE.with_borrow(|id| id.as_deref() == Some(schedule)) {
        Some(Zeroizing::new(test_secret()))
    } else {
        secret
    };
    receive(
        schedule,
        secret.as_ref().map(|s| s.as_str()),
        headers,
        body,
        now_ms,
        &SEEN,
    )
}

fn receive(
    schedule: &str,
    secret: Option<&str>,
    headers: &[u8],
    body: &[u8],
    now_ms: i64,
    seen: &Mutex<DedupeStore>,
) -> Option<Delivery> {
    let raw = std::str::from_utf8(headers).ok()?;
    let mut fields = [None; 3];
    for line in raw.split("\r\n").skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if let Some(i) = NAMES
            .iter()
            .position(|field| field.eq_ignore_ascii_case(name))
            && fields[i].replace(value.trim_matches([' ', '\t'])).is_some()
        {
            return None;
        }
    }
    let Some(secret) = secret else {
        return (fields == [None; 3]).then_some(Delivery(None));
    };
    let [Some(id), Some(time), Some(signatures)] = fields else {
        return None;
    };
    let key = Key::parse(secret)?;
    let ms = u64::try_from(now_ms).ok()?;
    if !key.verify(id, time, signatures, body, ms / 1000) {
        return None;
    }
    let replay_key = format!("{schedule}\0{id}");
    let outcome = seen.lock().ok()?.check_and_insert(&replay_key, ms);
    (outcome == DedupeOutcome::Fresh).then_some(Delivery(Some(replay_key)))
}

#[cfg(test)]
pub(crate) fn test_secret() -> String {
    format!("whsec_{}", "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=")
}

#[cfg(test)]
mod tests;
