//! Threat screening of pack text before it is saved, and the exact-line waivers that
//! accept a single finding. It covers the assets and the labels used in loop prompts. Matched text is never returned or stored.
use super::{MAX_BODY_BYTES, Pack, one_line, provenance, text};
use fw_core::skills_guard::{
    SkillGuardCategory, SkillGuardFinding, SkillGuardSeverity, SkillTrustTier, scan_skill,
};
use fw_http_proto::{Response, error, json_response, parse_json_body_with_limit};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::borrow::Cow;

pub(super) const MAX_WAIVERS: usize = 32;
const MAX_REASON_BYTES: usize = 512;
/// Every string in a waiver at its limit, with each reason byte escaped as `\u00xx`.
pub(super) const MAX_WAIVER_BYTES: usize = MAX_WAIVERS * (MAX_REASON_BYTES * 6 + 640);
/// Matching lines listed for one rule in one asset. The last one cannot be waived, so
/// an asset with more matches than this stays blocked.
const MAX_LINES_PER_RULE: usize = 32;

/// A pack label that the loop prompt shows.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Field {
    Name,
    Domain,
    Description,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Waiver {
    /// Position of the asset in the pack. A waiver names an asset or a field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    asset: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    field: Option<Field>,
    rule_id: String,
    line: usize,
    /// Digest of the whole asset or field, so any edit to it ends the waiver.
    asset_sha256: String,
    reason: String,
}

impl Waiver {
    pub(super) fn valid(&self) -> bool {
        self.asset.is_some() != self.field.is_some()
            && self.asset.is_none_or(|n| n < super::MAX_ITEMS)
            && self.line > 0
            && text(&self.rule_id, 64)
            && provenance::is_sha256(&self.asset_sha256)
            && text(&self.reason, MAX_REASON_BYTES)
    }

    fn covers(&self, finding: &Finding) -> bool {
        finding.waivable && self.names(finding)
    }

    fn names(&self, finding: &Finding) -> bool {
        (self.asset, self.field) == (finding.asset, finding.field)
            && self.rule_id == finding.rule_id
            && Some(self.line) == finding.line
            && self.asset_sha256 == finding.asset_sha256
    }
}

#[derive(Serialize)]
pub(super) struct Finding {
    #[serde(skip_serializing_if = "Option::is_none")]
    asset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<Field>,
    rule_id: String,
    severity: &'static str,
    line: Option<usize>,
    message: String,
    asset_sha256: String,
    waivable: bool,
    waived: bool,
    #[serde(skip)]
    level: SkillGuardSeverity,
    #[serde(skip)]
    coverage: bool,
}

impl Finding {
    fn new(part: &Part, found: &SkillGuardFinding) -> Self {
        use SkillGuardSeverity::{Critical, High, Low, Medium};
        let coverage = found.category == SkillGuardCategory::ScanCoverage;
        Self {
            asset: part.asset,
            field: part.field,
            rule_id: found.rule_id.clone(),
            severity: match found.severity {
                Low => "low",
                Medium => "medium",
                High => "high",
                Critical => "critical",
            },
            line: found.line,
            message: found.message.clone(),
            asset_sha256: part.digest.clone(),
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

/// One scanned text of a pack.
struct Part<'a> {
    asset: Option<usize>,
    field: Option<Field>,
    digest: String,
    text: Cow<'a, str>,
}

/// Every asset, then the labels. A label is scanned as the single line that the loop
/// prompt shows, so a line break cannot split a match.
fn parts(pack: &Pack) -> impl Iterator<Item = Part<'_>> {
    let assets = pack.assets.iter().enumerate().map(|(index, asset)| Part {
        asset: Some(index),
        field: None,
        digest: provenance::sha256(asset.content.as_bytes()),
        text: Cow::Borrowed(asset.content.as_str()),
    });
    let labels = [
        (Field::Name, &pack.name),
        (Field::Domain, &pack.domain),
        (Field::Description, &pack.description),
    ];
    assets.chain(labels.into_iter().map(|(field, text)| Part {
        asset: None,
        field: Some(field),
        digest: provenance::sha256(text.as_bytes()),
        text: Cow::Owned(one_line(text, usize::MAX)),
    }))
}

/// Every matching line in the pack's assets and labels. The scanner reports the first match of a
/// rule, so each reported line is blanked and the text scanned again for that rule.
pub(super) fn findings(pack: &Pack) -> Vec<Finding> {
    let tier = tier(pack);
    let mut out = Vec::new();
    for part in parts(pack) {
        for first in scan_skill(part.text.as_bytes(), tier).findings {
            let mut lines: Vec<&str> = part.text.split('\n').collect();
            let mut next = Some(first);
            for left in (0..MAX_LINES_PER_RULE).rev() {
                let Some(found) = next.take() else { break };
                let mut finding = Finding::new(&part, &found);
                let line = found.line.and_then(|n| lines.get_mut(n - 1));
                // A line that is already blank cannot be told apart from the last match.
                let line = line.filter(|text| left > 0 && !text.is_empty());
                finding.waivable &= line.is_some();
                finding.waived = pack.waivers.iter().any(|w| w.covers(&finding));
                let again = finding.waivable;
                out.push(finding);
                let Some(line) = line.filter(|_| again) else {
                    break;
                };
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

/// Whether any of the pack's findings keeps it from being used.
pub(super) fn blocked(pack: &Pack, findings: &[Finding]) -> bool {
    let tier = tier(pack);
    findings.iter().any(|f| f.blocks(tier))
}

/// Refuse a pack with a blocking finding, unless the save only turns off a stored pack.
/// Waivers already stored for the pack still apply when the text they name is unchanged,
/// and the others are dropped.
pub(super) fn admit(pack: &mut Pack, old: Option<&Pack>) -> Result<(), Response> {
    pack.waivers = old.map(|p| p.waivers.clone()).unwrap_or_default();
    let found = findings(pack);
    pack.waivers.retain(|w| found.iter().any(|f| w.covers(f)));
    let tier = tier(pack);
    let blocking: Vec<_> = found.iter().filter(|f| f.blocks(tier)).collect();
    let turned_off = !pack.enabled && old.is_some_and(|old| same_content(pack, old));
    if blocking.is_empty() || turned_off {
        return Ok(());
    }
    Err(json_response(
        422,
        &json!({
            "schema_version": fw_http_proto::SCHEMA_VERSION,
            "error": {"code": "pack_scan_blocked", "findings": blocking},
        }),
    ))
}

/// The same content under the same pin, or under none.
fn same_content(pack: &Pack, old: &Pack) -> bool {
    let same_source = match (&pack.source, &old.source) {
        (None, None) => true,
        (Some(new), Some(old)) => new.same_pin(old),
        _ => false,
    };
    same_source && provenance::content_sha256(pack) == provenance::content_sha256(old)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WaiverRequest {
    waivers: Vec<Waiver>,
}

pub(super) fn parse_waivers(body: &[u8]) -> Result<Vec<Waiver>, Response> {
    let req: WaiverRequest = parse_json_body_with_limit(body, MAX_BODY_BYTES)?;
    let repeated = |i: usize, w: &Waiver| {
        req.waivers[..i].iter().any(|o| {
            (o.asset, o.field, o.line, &o.rule_id) == (w.asset, w.field, w.line, &w.rule_id)
        })
    };
    if req.waivers.len() > MAX_WAIVERS
        || req
            .waivers
            .iter()
            .enumerate()
            .any(|(i, w)| !w.valid() || repeated(i, w))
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
        match found.iter().find(|f| waiver.names(f)) {
            None => return Err(error(400, "waiver_not_matched")),
            Some(f) if !f.waivable => return Err(error(400, "waiver_not_allowed")),
            Some(_) => {}
        }
    }
    pack.waivers = next;
    if blocked(pack, &findings(pack)) {
        pack.enabled = false;
    }
    Ok(())
}
