#![forbid(unsafe_code)]

//! Private two-phase verdicts. POST /commit takes Commit, POST /reveal takes Reveal.
//! Hash compact UTF-8 JSON [review_id,pr_or_head_sha,canonical_author,canonical_reviewer,
//! verdict] followed immediately by the raw UTF-8 nonce. Use a fresh unpredictable
//! nonce. The receipt digest also binds the commitment and both server timestamps.
//! These records do not replace diff coverage receipts or authorize a merge.
use super::*;
use crate::reviews::{MAX_RECEIPTS, MAX_REVIEW_BODY_BYTES, valid_sha};
use crate::toggles::{ToggleStore, canonical_agent_family};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(super) const COMMIT: &str = "/v1/review-process/commit";
pub(super) const REVEAL: &str = "/v1/review-process/reveal";
pub(super) const PREFIX: &str = "/v1/review-process/receipts/";
const LEDGER: &str = "blind-review-receipts.json";
const MAX_LEDGER_BYTES: usize = MAX_RECEIPTS * 2048;
const MAX_ARCHIVED_RECEIPT_BYTES: usize = MAX_REVIEW_BODY_BYTES * 2;
const MAX_NONCE_BYTES: usize = 256;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Commit {
    review_id: String,
    pr_or_head_sha: String,
    author_family: String,
    reviewer_family: String,
    verdict_commitment_sha256: String,
}

#[derive(Deserialize, Serialize, Clone, Copy)]
#[serde(rename_all = "UPPERCASE")]
enum Verdict {
    Accept,
    Revise,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reveal {
    review_id: String,
    verdict: Verdict,
    nonce: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Revealed {
    verdict: Verdict,
    nonce: String,
    revealed_at: DateTime<Utc>,
    receipt_sha256: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    commit: Commit,
    committed_at: DateTime<Utc>,
    revealed: Option<Revealed>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    schema_version: u32,
    records: BTreeMap<String, Record>,
}

fn valid_target(target: &str) -> bool {
    valid_sha(target)
        || target.split_once('#').is_some_and(|(repo, number)| {
            (repo.is_empty() || crate::repo_updater::validate_repo_slug(repo))
                && number.bytes().all(|c| c.is_ascii_digit())
                && number.parse::<u64>().is_ok_and(|n| n > 0)
        })
}

fn valid_nonce(nonce: &str) -> bool {
    !nonce.trim().is_empty()
        && nonce.len() <= MAX_NONCE_BYTES
        && !nonce.chars().any(char::is_control)
}

impl Commit {
    fn validate(&self) -> Result<(&'static str, &'static str), Response> {
        if !crate::packs::valid_id(&self.review_id)
            || !valid_target(&self.pr_or_head_sha)
            || self.verdict_commitment_sha256.len() != 64
            || !valid_sha(&self.verdict_commitment_sha256)
        {
            return Err(error(400, "invalid_review_commitment"));
        }
        let family =
            |s: &str| canonical_agent_family(s).ok_or_else(|| error(400, "unknown_review_family"));
        let author = family(&self.author_family)?;
        let reviewer = family(&self.reviewer_family)?;
        if author == reviewer {
            return Err(error(409, "same_family_review"));
        }
        Ok((author, reviewer))
    }

    fn verifies(&self, verdict: Verdict, nonce: &str) -> bool {
        let payload = json!([
            self.review_id,
            self.pr_or_head_sha,
            self.author_family,
            self.reviewer_family,
            verdict
        ]);
        let digest = Sha256::new()
            .chain_update(payload.to_string())
            .chain_update(nonce)
            .finalize();
        valid_nonce(nonce) && self.verdict_commitment_sha256 == hex::encode(digest)
    }
}

impl Record {
    fn digest(&self, verdict: Verdict, revealed_at: DateTime<Utc>) -> String {
        let data = json!([
            "blind-review-v1",
            self.commit,
            self.committed_at,
            verdict,
            revealed_at
        ]);
        hex::encode(Sha256::digest(data.to_string()))
    }

    fn valid(&self, id: &str) -> bool {
        let c = &self.commit;
        c.review_id == id
            && c.validate()
                .is_ok_and(|(a, r)| a == c.author_family && r == c.reviewer_family)
            && self.revealed.as_ref().is_none_or(|r| {
                c.verifies(r.verdict, &r.nonce)
                    && self.digest(r.verdict, r.revealed_at) == r.receipt_sha256
            })
    }

    fn response(&self) -> Response {
        let mut view = json!(self.commit);
        view["committed_at"] = json!(self.committed_at);
        if let Some(r) = &self.revealed {
            view["verdict"] = json!(r.verdict);
            view["nonce"] = json!(r.nonce);
            view["revealed_at"] = json!(r.revealed_at);
            view["receipt_sha256"] = json!(r.receipt_sha256);
        }
        json_response(
            200,
            &json!({"schema_version": SCHEMA_VERSION, "receipt": view}),
        )
    }
}

fn load_ledger(path: &Path) -> Result<Ledger, Response> {
    if !regular_exists_no_follow(path).map_err(|_| unavailable())? {
        return Ok(Ledger {
            schema_version: SCHEMA_VERSION,
            records: BTreeMap::new(),
        });
    }
    let bytes = read(path, MAX_LEDGER_BYTES).map_err(|_| unavailable())?;
    let raw = parse_strict(
        &bytes,
        Limits {
            max_bytes: MAX_LEDGER_BYTES,
            ..Default::default()
        },
    )
    .map_err(|_| unavailable())?;
    let ledger: Ledger = serde_json::from_value(raw).map_err(|_| unavailable())?;
    if ledger.schema_version != SCHEMA_VERSION
        || ledger.records.len() > MAX_RECEIPTS
        || !ledger.records.iter().all(|(id, record)| record.valid(id))
    {
        return Err(unavailable());
    }
    Ok(ledger)
}

// Each immutable archive entry is indexed by the exact review ID, including on
// case-insensitive filesystems. Never use client input as a path component.
fn archive_path(dir: &Path, id: &str) -> std::path::PathBuf {
    let key = hex::encode(Sha256::digest(id.as_bytes()));
    dir.join(format!("blind-review-archive-{key}.json"))
}

fn archived(dir: &Path, id: &str) -> Result<Option<Record>, Response> {
    let path = archive_path(dir, id);
    if !regular_exists_no_follow(&path).map_err(|_| unavailable())? {
        return Ok(None);
    }
    let bytes = read(&path, MAX_ARCHIVED_RECEIPT_BYTES).map_err(|_| unavailable())?;
    let raw = parse_strict(&bytes, Limits::default()).map_err(|_| unavailable())?;
    let record: Record = serde_json::from_value(raw).map_err(|_| unavailable())?;
    if record.revealed.is_none() || !record.valid(id) {
        return Err(unavailable());
    }
    Ok(Some(record))
}

fn make_room(dir: &Path, ledger: &mut Ledger) -> Result<(), Response> {
    if ledger.records.len() < MAX_RECEIPTS {
        return Ok(());
    }
    let id = ledger.records.iter()
        .filter_map(|(id, record)| Some((id, record.revealed.as_ref()?.revealed_at)))
        .min_by_key(|(_, time)| *time)
        .map(|(id, _)| id.clone())
        .ok_or_else(|| error(409, "review_receipt_limit"))?;
    let record = ledger.records.remove(&id).ok_or_else(unavailable)?;
    // Publish before replacing the active ledger. A retry after interruption
    // may see both copies, but must never overwrite a conflicting receipt.
    let bytes = serde_json::to_vec(&record).map_err(|_| unavailable())?;
    if bytes.len() > MAX_ARCHIVED_RECEIPT_BYTES {
        return Err(unavailable());
    }
    if let Some(existing) = archived(dir, &id)? {
        if serde_json::to_vec(&existing).map_err(|_| unavailable())? != bytes {
            return Err(unavailable());
        }
    } else {
        atomic(&archive_path(dir, &id), &bytes, None).map_err(|_| unavailable())?;
    }
    Ok(())
}

pub(super) fn handle(dir: &Path, target: Target<'_>, body: &[u8]) -> Result<Response, Response> {
    let path = dir.join(LEDGER);
    let missing = || error(404, "review_commitment_not_found");
    if let Target::Receipt(id) = target {
        verify_dir_no_reparse(dir).map_err(|_| unavailable())?;
        if let Some(record) = load_ledger(&path)?.records.get(id) {
            return Ok(record.response());
        }
        return Ok(archived(dir, id)?.ok_or_else(missing)?.response());
    }
    let _guard = lock_writer(dir).map_err(|_| unavailable())?;
    let settings = ToggleStore::new(dir).load().map_err(|_| unavailable())?;
    if !settings
        .safety_guardrails
        .commit_reveal_blind_review_receipts
    {
        return Err(error(409, "blind_review_receipts_disabled"));
    }
    let mut ledger = load_ledger(&path)?;
    let now = Utc::now();
    let id = match target {
        Target::Commit => {
            let mut commit: Commit = parse_json_body_with_limit(body, MAX_REVIEW_BODY_BYTES)?;
            let (author, reviewer) = commit.validate()?;
            commit.author_family = author.into();
            commit.reviewer_family = reviewer.into();
            commit.verdict_commitment_sha256.make_ascii_lowercase();
            let id = commit.review_id.clone();
            if ledger.records.contains_key(&id) || archived(dir, &id)?.is_some() {
                return Err(error(409, "review_already_committed"));
            }
            make_room(dir, &mut ledger)?;
            ledger.records.insert(
                id.clone(),
                Record {
                    commit,
                    committed_at: now,
                    revealed: None,
                },
            );
            id
        }
        Target::Reveal => {
            let Reveal {
                review_id,
                verdict,
                nonce,
            } = parse_json_body_with_limit(body, MAX_REVIEW_BODY_BYTES)?;
            let Some(record) = ledger.records.get_mut(&review_id) else {
                if archived(dir, &review_id)?.is_some() {
                    return Err(error(409, "review_already_revealed"));
                }
                return Err(missing());
            };
            if record.revealed.is_some() {
                return Err(error(409, "review_already_revealed"));
            }
            if !record.commit.verifies(verdict, &nonce) {
                return Err(error(409, "review_commitment_mismatch"));
            }
            record.revealed = Some(Revealed {
                verdict,
                nonce,
                revealed_at: now,
                receipt_sha256: record.digest(verdict, now),
            });
            review_id
        }
        _ => return Err(error(405, "method_not_allowed")),
    };
    let bytes = serde_json::to_vec(&ledger).map_err(|_| unavailable())?;
    if bytes.len() > MAX_LEDGER_BYTES {
        return Err(error(409, "review_receipt_limit"));
    }
    atomic(&path, &bytes, None).map_err(|_| unavailable())?;
    Ok(ledger.records[&id].response())
}
