//! Threat screening of pack assets before they are saved, and the exact-line waivers
//! that accept a single finding. Matched text is never returned or stored.
use super::{MAX_BODY_BYTES, Pack, provenance, text};
use crate::http::{Response, error, json_response, parse_json_body_with_limit};
use fw_core::skills_guard::{
    SkillGuardCategory, SkillGuardFinding, SkillGuardSeverity, SkillTrustTier, scan_skill,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub(super) const MAX_WAIVERS: usize = 32;
const MAX_REASON_BYTES: usize = 512;
/// Every string in a waiver at its limit, with each reason byte escaped as `\u00xx`.
pub(super) const MAX_WAIVER_BYTES: usize = MAX_WAIVERS * (MAX_REASON_BYTES * 6 + 512);
/// Matching lines listed for one rule in one asset. The last one cannot be waived, so
/// an asset with more matches than this stays blocked.
const MAX_LINES_PER_RULE: usize = 32;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Waiver {
    /// Position of the asset in the pack.
    asset: usize,
    rule_id: String,
    line: usize,
    /// Digest of the whole asset, so any edit to it ends the waiver.
    asset_sha256: String,
    reason: String,
}

impl Waiver {
    pub(super) fn valid(&self) -> bool {
        self.asset < super::MAX_ITEMS
            && self.line > 0
            && text(&self.rule_id, 64)
            && provenance::is_sha256(&self.asset_sha256)
            && text(&self.reason, MAX_REASON_BYTES)
    }

    fn covers(&self, finding: &Finding) -> bool {
        finding.waivable
            && self.asset == finding.asset
            && self.rule_id == finding.rule_id
            && Some(self.line) == finding.line
            && self.asset_sha256 == finding.asset_sha256
    }
}

#[derive(Serialize)]
pub(super) struct Finding {
    asset: usize,
    rule_id: &'static str,
    severity: &'static str,
    line: Option<usize>,
    message: &'static str,
    asset_sha256: String,
    waivable: bool,
    waived: bool,
    #[serde(skip)]
    level: SkillGuardSeverity,
    #[serde(skip)]
    coverage: bool,
}

impl Finding {
    fn new(asset: usize, digest: &str, found: &SkillGuardFinding) -> Self {
        use SkillGuardSeverity::{Critical, High, Low, Medium};
        let coverage = found.category == SkillGuardCategory::ScanCoverage;
        Self {
            asset,
            rule_id: found.rule_id,
            severity: match found.severity {
                Low => "low",
                Medium => "medium",
                High => "high",
                Critical => "critical",
            },
            line: found.line,
            message: found.message,
            asset_sha256: digest.to_owned(),
            waivable: !coverage && found.severity != Critical && found.line.is_some(),
            waived: false,
            level: found.severity,
            coverage,
        }
    }

    fn blocks(&self, tier: SkillTrustTier) -> bool {
        !self.waived
            && (self.coverage
                || self.level == SkillGuardSeverity::Critical
                || (self.level == SkillGuardSeverity::High
                    && tier == SkillTrustTier::UntrustedExternal))
    }
}

fn tier(pack: &Pack) -> SkillTrustTier {
    if pack.source.is_some() {
        SkillTrustTier::UntrustedExternal
    } else {
        SkillTrustTier::TrustedLocal
    }
}

/// Every matching line in the pack's assets. The scanner reports the first match of a
/// rule, so each reported line is blanked and the asset scanned again for that rule.
pub(super) fn findings(pack: &Pack) -> Vec<Finding> {
    let tier = tier(pack);
    let mut out = Vec::new();
    for (index, asset) in pack.assets.iter().enumerate() {
        let digest = provenance::sha256(asset.content.as_bytes());
        for first in scan_skill(asset.content.as_bytes(), tier).findings {
            let mut lines: Vec<&str> = asset.content.split('\n').collect();
            let mut next = Some(first);
            for left in (0..MAX_LINES_PER_RULE).rev() {
                let Some(found) = next.take() else { break };
                let mut finding = Finding::new(index, &digest, &found);
                let line = found.line.and_then(|n| lines.get_mut(n - 1));
                // A line that is already blank cannot be told apart from the last match.
                let line = line.filter(|text| left > 0 && !text.is_empty());
                finding.waivable &= line.is_some();
                finding.waived = pack.waivers.iter().any(|w| w.covers(&finding));
                let again = finding.waivable;
                out.push(finding);
                let Some(line) = line.filter(|_| again) else { break };
                *line = "";
                next = scan_skill(lines.join("\n").as_bytes(), tier)
                    .findings
                    .into_iter()
                    .find(|f| f.rule_id == found.rule_id);
            }
        }
    }
    out
}

/// Refuse a pack with a blocking finding. Waivers already stored for the pack still
/// apply when the asset they name is unchanged, and the others are dropped.
pub(super) fn admit(pack: &mut Pack, old: Option<&Pack>) -> Result<(), Response> {
    pack.waivers = old.map(|p| p.waivers.clone()).unwrap_or_default();
    let found = findings(pack);
    pack.waivers.retain(|w| found.iter().any(|f| w.covers(f)));
    let tier = tier(pack);
    let blocking: Vec<_> = found.iter().filter(|f| f.blocks(tier)).collect();
    if blocking.is_empty() {
        return Ok(());
    }
    Err(json_response(
        422,
        &json!({
            "schema_version": crate::http::SCHEMA_VERSION,
            "error": {"code": "pack_scan_blocked", "findings": blocking},
        }),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WaiverRequest {
    waivers: Vec<Waiver>,
}

pub(super) fn parse_waivers(body: &[u8]) -> Result<Vec<Waiver>, Response> {
    let req: WaiverRequest = parse_json_body_with_limit(body, MAX_BODY_BYTES)?;
    let repeated = |i: usize, w: &Waiver| {
        req.waivers[..i]
            .iter()
            .any(|o| (o.asset, o.line, &o.rule_id) == (w.asset, w.line, &w.rule_id))
    };
    if req.waivers.len() > MAX_WAIVERS
        || req.waivers.iter().enumerate().any(|(i, w)| !w.valid() || repeated(i, w))
    {
        return Err(error(400, "invalid_waivers"));
    }
    Ok(req.waivers)
}

/// Replace a pack's waivers. Each one must name a current finding. Dropping a waiver
/// that the pack still needs turns the pack off.
pub(super) fn set_waivers(pack: &mut Pack, next: Vec<Waiver>) -> Result<(), Response> {
    let found = findings(pack);
    for waiver in &next {
        let same_place = |f: &&Finding| {
            f.asset == waiver.asset
                && f.rule_id == waiver.rule_id
                && f.line == Some(waiver.line)
                && f.asset_sha256 == waiver.asset_sha256
        };
        match found.iter().find(same_place) {
            None => return Err(error(400, "waiver_not_matched")),
            Some(f) if !f.waivable => return Err(error(400, "waiver_not_allowed")),
            Some(_) => {}
        }
    }
    pack.waivers = next;
    let tier = tier(pack);
    if findings(pack).iter().any(|f| f.blocks(tier)) {
        pack.enabled = false;
    }
    Ok(())
}
