//! Loop checks that the pair breaker cannot make: how far one message has been
//! passed along between bots, and whether a bot keeps sending the same thing.
use super::mailbox::NewMessage;
use fw_contract::delivery::LoopGuardSettings;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const MAX_CHAINS: usize = super::mailbox::MAX_MAILBOX_MESSAGES;
const MAX_REPEATS: usize = 256;
/// 128 bits identify a payload. Nothing here needs to resist a chosen collision.
const PAYLOAD_KEY_CHARS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopReason {
    Chain,
    Duplicate,
}

impl LoopReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chain => "chain",
            Self::Duplicate => "duplicate",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Chain {
    started_ms: i64,
    /// Replies between this message and the first one in the chain.
    hops: u32,
}

/// Saved with the mailbox. Holds message IDs, payload digests and times only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ChainGuard {
    #[serde(default)]
    chains: BTreeMap<String, Chain>,
    /// Send times of each recent payload, oldest first.
    #[serde(default)]
    repeats: BTreeMap<String, Vec<i64>>,
}

/// A checked send, recorded only once the mailbox accepts the message.
pub(super) struct Admitted {
    chain: Chain,
    payload: Option<String>,
}

fn window_ms(seconds: u32) -> i64 {
    i64::from(seconds) * 1000
}

/// An entry from the future means the clock moved back. It no longer counts.
fn active(at_ms: i64, window: i64, now_ms: i64) -> bool {
    at_ms <= now_ms && at_ms > now_ms.saturating_sub(window)
}

/// Same sender, recipient and content. Whitespace differences do not count.
fn payload_key(msg: &NewMessage, from: &str, to: &str) -> Option<String> {
    let normal = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let parts = (from, to, msg.kind, normal(&msg.subject), normal(&msg.body), &msg.refs);
    let digest = hex::encode(Sha256::digest(serde_json::to_vec(&parts).ok()?));
    Some(digest[..PAYLOAD_KEY_CHARS].to_owned())
}

impl ChainGuard {
    pub(super) fn is_empty(&self) -> bool {
        self.chains.is_empty() && self.repeats.is_empty()
    }

    /// Decide without changing anything. A refusal carries the wait in milliseconds.
    pub(super) fn check(
        &self,
        msg: &NewMessage,
        from: &str,
        to: &str,
        settings: &LoopGuardSettings,
        now_ms: i64,
    ) -> Result<Admitted, (LoopReason, i64)> {
        let fresh = Chain { started_ms: now_ms, hops: 0 };
        // The operator's own messages start a fresh chain and may repeat.
        if msg.operator_originated {
            return Ok(Admitted { chain: fresh, payload: None });
        }
        let window = window_ms(settings.chain_window_s);
        let parent = msg
            .reply_to
            .as_ref()
            .and_then(|id| self.chains.get(id))
            .filter(|parent| active(parent.started_ms, window, now_ms));
        let chain = parent.map_or(fresh, |parent| Chain {
            started_ms: parent.started_ms,
            hops: parent.hops.saturating_add(1),
        });
        if chain.hops > settings.max_chain_hops {
            let ends_ms = chain.started_ms.saturating_add(window);
            let wait = ends_ms.saturating_sub(now_ms).clamp(0, window);
            return Err((LoopReason::Chain, wait));
        }
        let payload = payload_key(msg, from, to);
        let window = window_ms(settings.repeat_window_s);
        let recent: Vec<i64> = payload
            .as_ref()
            .and_then(|key| self.repeats.get(key))
            .map(|sent| sent.iter().copied().filter(|&at| active(at, window, now_ms)).collect())
            .unwrap_or_default();
        let limit = usize::try_from(settings.max_identical_payloads).unwrap_or(usize::MAX);
        if recent.len() >= limit {
            // Another copy fits once only `limit - 1` remain inside the window.
            let frees = recent.get(recent.len() - limit).copied().unwrap_or(now_ms);
            let wait = frees.saturating_add(window).saturating_sub(now_ms).clamp(0, window);
            return Err((LoopReason::Duplicate, wait));
        }
        Ok(Admitted { chain, payload })
    }

    pub(super) fn record(
        &mut self,
        id: &str,
        admitted: Admitted,
        settings: &LoopGuardSettings,
        now_ms: i64,
    ) {
        let window = window_ms(settings.chain_window_s);
        self.chains.retain(|_, chain| active(chain.started_ms, window, now_ms));
        self.chains.insert(id.to_owned(), admitted.chain);
        let window = window_ms(settings.repeat_window_s);
        self.repeats.retain(|_, sent| {
            sent.retain(|&at| active(at, window, now_ms));
            !sent.is_empty()
        });
        if let Some(key) = admitted.payload {
            self.repeats.entry(key).or_default().push(now_ms);
        }
        self.trim();
    }

    /// Bound a saved or growing guard. The oldest entries go first.
    pub(super) fn trim(&mut self) {
        fn drop_oldest<V>(map: &mut BTreeMap<String, V>, max: usize, age: impl Fn(&V) -> i64) {
            while map.len() > max {
                let oldest = map.iter().min_by_key(|(_, value)| age(value)).map(|(key, _)| key.clone());
                let Some(key) = oldest else { break };
                map.remove(&key);
            }
        }
        drop_oldest(&mut self.chains, MAX_CHAINS, |chain| chain.started_ms);
        drop_oldest(&mut self.repeats, MAX_REPEATS, |sent| sent.last().copied().unwrap_or(0));
    }
}

#[cfg(test)]
#[path = "loop_chain_tests.rs"]
mod tests;
