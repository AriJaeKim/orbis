use super::{
    INVALID, Mode, Result,
    canonical::*,
    fingerprint,
    limits::*,
    require,
    schema::{ValidatedTrace, id},
};
use crate::storage;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub version: u32,
    pub suite_id: String,
    pub revision: u64,
    pub domain: String,
    pub adapter: String,
    pub redactor: u32,
    pub scorer: String,
    pub mode: String,
    pub split_ratio: String,
    pub search_ids: Vec<String>,
    pub heldout_ids: Vec<String>,
    pub seed: u64,
    pub virtual_start_ms: u64,
    pub cases_sha256: String,
    pub case_digests: BTreeMap<String, String>,
    pub group_by_id: BTreeMap<String, u64>,
    pub suite_sha256: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Descriptor {
    pub manifest: Manifest,
    pub split_sha256: String,
    pub search_sha256: String,
}

impl Manifest {
    pub fn split(&self) -> Result<String> {
        digest(&(&self.search_ids, &self.heldout_ids))
    }
    pub fn seal(&self) -> Result<String> {
        Ok(hash(&excluding(self, "suite_sha256")?))
    }
    pub fn verify(&self) -> Result<()> {
        require(
            self.version == VERSION
                && self.revision > 0
                && self.redactor == VERSION
                && self.mode == "development"
                && self.domain == DOMAIN
                && self.adapter == ADAPTER
                && self.scorer == SCORER
                && hex_string(&self.suite_id, SUITE_ID_HEX_LEN)
                && hex_string(&self.cases_sha256, DIGEST_HEX_LEN)
                && self.seal()? == self.suite_sha256,
        )?;
        ratio(&self.split_ratio)?;
        let mut ids = BTreeSet::new();
        let mut groups = BTreeMap::new();
        for (side, split) in [&self.search_ids, &self.heldout_ids]
            .into_iter()
            .enumerate()
        {
            require(!split.is_empty() && split.windows(2).all(|w| w[0] < w[1]))?;
            for key in split {
                require(id(key) && ids.insert(key) && ids.len() <= MAX_GOLDEN_CASES)?;
                let group = self.group_by_id.get(key).ok_or(INVALID)?;
                require(*groups.entry(group).or_insert(side) == side)?;
                require(
                    self.case_digests
                        .get(key)
                        .is_some_and(|h| hex_string(h, DIGEST_HEX_LEN)),
                )?;
            }
        }
        require(ids.len() == self.case_digests.len() && ids.len() == self.group_by_id.len())
    }
}

pub type Cases = BTreeMap<String, ValidatedTrace>;
pub struct Suite {
    pub manifest: Manifest,
    pub cases: Cases,
    pub mode: Mode,
}

pub fn decode(bytes: &[u8]) -> Result<Cases> {
    require(bytes.len() <= MAX_SUITE_BYTES)?;
    let mut cases = Cases::new();
    let body = bytes.strip_suffix(b"\n").ok_or(INVALID)?;
    let mut fixture = None;
    for line in body.split(|&b| b == b'\n') {
        require(cases.len() < MAX_GOLDEN_CASES && !line.is_empty())?;
        let row = ValidatedTrace::read(line)?;
        let case = row.case();
        require(case.expected.is_some())?;
        let is_fixture = case.metadata.origin == "fixture";
        require(*fixture.get_or_insert(is_fixture) == is_fixture)?;
        require(
            cases
                .last_key_value()
                .is_none_or(|(k, _)| k < &case.trace_id),
        )?;
        cases.insert(case.trace_id.clone(), row);
    }
    Ok(cases)
}

impl Suite {
    pub fn verify(m: Manifest, bytes: &[u8], mode: Mode) -> Result<Self> {
        m.verify()?;
        let cases = decode(bytes)?;
        match mode {
            Mode::Search => require(cases.keys().eq(&m.search_ids))?,
            Mode::Evaluate => {
                require(hash(bytes) == m.cases_sha256 && cases.keys().eq(m.case_digests.keys()))?
            }
        }
        let mut partitions = BTreeMap::new();
        for (key, row) in &cases {
            require(m.case_digests[key] == row.case().content_sha256)?;
            let search = m.search_ids.binary_search(key).is_ok();
            let fp = fingerprint::semantic(&row.case().inputs)?;
            require(*partitions.entry(fp).or_insert(search) == search)?;
        }
        Ok(Self {
            manifest: m,
            cases,
            mode,
        })
    }

    pub fn load(dir: &Path, mode: Mode) -> Result<Self> {
        let read = |name: &str, limit| storage::read(&dir.join(name), limit).map_err(|_| INVALID);
        match mode {
            Mode::Search => {
                // Never even stat the full bundle in search mode.
                let d: Descriptor = sealed(
                    &read("descriptor.json", MAX_GOLDEN_BODY_BYTES)?,
                    MAX_GOLDEN_BODY_BYTES,
                )?;
                require(d.split_sha256 == d.manifest.split()?)?;
                let bytes = read("search.jsonl", MAX_SUITE_BYTES)?;
                require(hash(&bytes) == d.search_sha256)?;
                Self::verify(d.manifest, &bytes, mode)
            }
            Mode::Evaluate => {
                let m: Manifest = sealed(
                    &read("manifest.json", MAX_GOLDEN_BODY_BYTES)?,
                    MAX_GOLDEN_BODY_BYTES,
                )?;
                Self::verify(m, &read("cases.jsonl", MAX_SUITE_BYTES)?, mode)
            }
        }
    }
}
