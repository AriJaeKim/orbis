use super::{
    INVALID, Mode, Result,
    canonical::*,
    limits::*,
    require,
    suite::{self, Descriptor, Manifest, Suite},
};
use crate::{experiment_eval::freeze_heldout, storage};
use std::collections::{BTreeMap, BTreeSet};

/// No writes until the entire development bundle has passed validation.
pub struct DevelopmentBundle {
    pub manifest: Vec<u8>,
    pub cases: Vec<u8>,
    pub descriptor: Vec<u8>,
    pub search: Vec<u8>,
}

/// Seal canonical, independently labeled cases. Explicit membership is authoritative.
/// A missing group map asserts that each case is an independent interaction.
pub fn seal_development(
    bytes: &[u8],
    split_ratio: f64,
    groups: Option<BTreeMap<String, u64>>,
    heldout: Option<Vec<String>>,
    seed: u64,
    virtual_start_ms: u64,
) -> Result<DevelopmentBundle> {
    crate::experiment_eval::validate_split_ratio(split_ratio).map_err(|_| INVALID)?;
    require(
        groups.as_ref().is_none_or(|g| g.len() <= MAX_GOLDEN_CASES)
            && heldout.as_ref().is_none_or(|h| h.len() <= MAX_GOLDEN_CASES),
    )?;
    let cases = suite::decode(bytes)?;
    let ids: BTreeSet<_> = cases.keys().cloned().collect();
    let group_by_id = groups.unwrap_or_else(|| {
        ids.iter()
            .enumerate()
            .map(|(i, k)| (k.clone(), i as u64))
            .collect()
    });
    let mut heldout_ids = match heldout {
        Some(ids) => ids,
        None => {
            require(group_by_id.values().collect::<BTreeSet<_>>().len() == ids.len())?;
            freeze_heldout(&ids, split_ratio).map_err(|_| INVALID)?
        }
    };
    heldout_ids.sort();
    let search_ids = ids
        .into_iter()
        .filter(|id| heldout_ids.binary_search(id).is_err())
        .collect();
    let mut m = Manifest {
        version: VERSION,
        suite_id: storage::nonce().map_err(|_| INVALID)?,
        revision: 1,
        domain: DOMAIN.into(),
        adapter: ADAPTER.into(),
        redactor: VERSION,
        scorer: SCORER.into(),
        mode: "development".into(),
        split_ratio: bits(split_ratio),
        search_ids,
        heldout_ids,
        seed,
        virtual_start_ms,
        cases_sha256: hash(bytes),
        group_by_id,
        case_digests: cases
            .iter()
            .map(|(k, c)| (k.clone(), c.case().content_sha256.clone()))
            .collect(),
        suite_sha256: String::new(),
    };
    m.suite_sha256 = m.seal()?;
    let manifest = encode(&m)?;
    let checked = Suite::verify(
        sealed(&manifest, MAX_GOLDEN_BODY_BYTES)?,
        bytes,
        Mode::Evaluate,
    )?;
    let mut search = Vec::new();
    for id in &checked.manifest.search_ids {
        search.extend(encode(checked.cases[id].case())?);
        search.push(b'\n');
    }
    let descriptor = encode(&Descriptor {
        split_sha256: m.split()?,
        manifest: m,
        search_sha256: hash(&search),
    })?;
    let _: Descriptor = sealed(&descriptor, MAX_GOLDEN_BODY_BYTES)?;
    Ok(DevelopmentBundle {
        manifest,
        cases: bytes.to_vec(),
        descriptor,
        search,
    })
}
