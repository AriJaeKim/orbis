//! Audit source obligations independently of the projector. Only the directive
//! syntax, lexical boundaries and policy vocabulary are shared. In particular
//! we never consume classified items or their tier/category decisions.
use super::{
    INVARIANTS, PreservationReport, RuleTier, Tier0Category, directive, heading_level,
    heading_marker, is_bullet_start, normalize_newlines,
};
use std::collections::BTreeMap;

fn obligations(text: &str) -> Vec<Tier0Category> {
    // Search for each policy term at every word boundary, independent of the
    // projector's term matcher. Fold whitespace across wrapped clauses.
    let words = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    INVARIANTS
        .iter()
        .filter_map(|&(category, terms)| {
            terms
                .iter()
                .any(|term| {
                    words.match_indices(term).any(|(pos, _)| {
                        !words[..pos].ends_with(|c: char| c.is_ascii_alphanumeric())
                            && !words[pos + term.len()..]
                                .starts_with(|c: char| c.is_ascii_alphanumeric())
                    })
                })
                .then_some(category)
        })
        .collect()
}

pub(crate) fn verify_projection_preserves_tier0(
    source: &str,
    rendered: &str,
) -> PreservationReport {
    let source = normalize_newlines(source);
    let target = normalize_newlines(rendered);
    let mut remaining = target.as_str();
    let mut report = PreservationReport {
        total_tier0_rules: 0,
        preserved_tier0_rules: 0,
        missing_rules: Vec::new(),
        by_category: BTreeMap::new(),
    };
    let mut deferred = false;
    let mut locked = false;
    let mut sections = Vec::new();
    let mut lines = source.lines().peekable();
    let mut first = true;
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(tier) = directive(trimmed) {
            if !locked {
                deferred = tier != RuleTier::Tier0;
                locked = !deferred && !sections.is_empty();
                if let Some((_, state)) = sections.last_mut() {
                    *state = deferred;
                }
            }
            continue;
        }
        let title = first && trimmed.starts_with("# ");
        first = false;
        let heading = heading_level(trimmed);
        if let Some(level) = heading {
            let label = heading_marker(trimmed);
            let invariant = !obligations(trimmed).is_empty();
            if title {
                deferred = label.is_some_and(|t| t != RuleTier::Tier0);
            } else {
                while sections.last().is_some_and(|&(depth, _)| depth >= level) {
                    sections.pop();
                }
                let inherited = sections.last().map(|&(_, defer)| defer);
                locked = inherited == Some(false) || label == Some(RuleTier::Tier0) || invariant;
                deferred =
                    !locked && label.map_or(inherited.unwrap_or(false), |t| t != RuleTier::Tier0);
                sections.push((level, deferred));
            }
            if !invariant {
                continue;
            }
        }

        let mut clause = line.to_owned();
        if heading.is_some() {
            clause = trimmed.to_owned();
        } else if trimmed.starts_with("```") {
            for next in lines.by_ref() {
                clause.push('\n');
                clause.push_str(next);
                if next.trim_start().starts_with("```") {
                    break;
                }
            }
        } else if !trimmed.starts_with('|') {
            let parent = is_bullet_start(line).then(|| line.len() - line.trim_start().len());
            let mut blanks = Vec::new();
            while let Some(&next) = lines.peek() {
                let content = next.trim_start();
                if content.is_empty() {
                    blanks.push(lines.next().unwrap());
                    continue;
                }
                let nested = parent.is_some_and(|indent| next.len() - content.len() > indent);
                if !nested
                    && (!blanks.is_empty()
                        || is_bullet_start(next)
                        || content.starts_with(['#', '|'])
                        || content.starts_with("```")
                        || directive(next).is_some())
                {
                    break;
                }
                for blank in blanks.drain(..) {
                    clause.push('\n');
                    clause.push_str(blank);
                }
                clause.push('\n');
                clause.push_str(lines.next().unwrap());
            }
        }
        let categories = obligations(&clause);
        if deferred && categories.is_empty() {
            continue;
        }
        report.total_tier0_rules += 1;
        for category in categories {
            *report.by_category.entry(category).or_default() += 1;
        }
        // Consume a complete clause exactly once. Substrings, reordered clauses
        // and a single copy of a repeated rule cannot satisfy the audit.
        let found = remaining.match_indices(&clause).find(|&(pos, _)| {
            (pos == 0 || remaining[..pos].ends_with('\n'))
                && (pos + clause.len() == remaining.len()
                    || remaining[pos + clause.len()..].starts_with('\n'))
        });
        if let Some((pos, _)) = found {
            remaining = &remaining[pos + clause.len()..];
            report.preserved_tier0_rules += 1;
        } else {
            report.missing_rules.push(clause);
        }
    }
    report
}
