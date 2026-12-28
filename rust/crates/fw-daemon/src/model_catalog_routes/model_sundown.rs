use super::DiscoveredModel;
use std::collections::BTreeMap;

// Only compare recognized product lines. A different size or suffix is not an upgrade.
fn generation(id: &str) -> Option<(&str, (u32, u32))> {
    if let Some(rest) = id.strip_prefix("gpt-") {
        let (version, line) = rest.split_once('-')?;
        if !matches!(line, "astra" | "sol" | "luna" | "terra") {
            return None;
        }
        let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
        return Some((line, (major.parse().ok()?, minor.parse().ok()?)));
    }
    let (line, version) = id.strip_prefix("claude-")?.split_once('-')?;
    if !matches!(line, "opus" | "sonnet" | "haiku") {
        return None;
    }
    let (major, minor) = version.split_once('-')?;
    Some((line, (major.parse().ok()?, minor.parse().ok()?)))
}

pub(crate) fn successors<'a>(ids: impl Iterator<Item = &'a str>) -> BTreeMap<&'a str, &'a str> {
    let ids: Vec<_> = ids.collect();
    let mut latest = BTreeMap::new();
    for &id in &ids {
        if let Some((line, version)) = generation(id) {
            let entry = latest.entry(line).or_insert((version, id));
            if version > entry.0 {
                *entry = (version, id);
            }
        }
    }
    ids.into_iter()
        .filter_map(|id| {
            let (line, version) = if id == "claude-fable-5-2" {
                ("sonnet", (5, 5))
            } else {
                generation(id)?
            };
            let &(newer, replacement) = latest.get(line)?;
            (newer > version).then_some((id, replacement))
        })
        .collect()
}

pub(crate) fn reconcile(models: &mut [DiscoveredModel]) {
    let replacements: Vec<_> = {
        let map = successors(models.iter().map(|m| m.id.as_str()));
        models
            .iter()
            .map(|m| map.get(m.id.as_str()).map(|s| s.to_string()))
            .collect()
    };
    for (model, replacement) in models.iter_mut().zip(replacements) {
        model.sundowned = replacement.is_some();
        model.superseded_by = replacement;
    }
}

#[test]
fn dominance_is_numeric_and_scoped_to_served_models() {
    let pairs = [
        ("claude-opus-5-5", "claude-opus-5-6"),
        ("claude-sonnet-5-5", "claude-sonnet-5-6"),
        ("claude-fable-5-2", "claude-sonnet-5-6"),
        ("gpt-5.6-luna", "gpt-6-luna"),
        ("gpt-6-astra", "gpt-6.3-astra"),
        ("gpt-6-sol", "gpt-6.2-sol"),
    ];
    let map = successors(pairs.iter().flat_map(|&(a, b)| [a, b]));
    assert_eq!(map, BTreeMap::from(pairs));
    assert!(successors(["claude-opus-5-5", "claude-sonnet-5-6"].into_iter()).is_empty());
    assert_eq!(
        successors(["gpt-6.10-astra", "gpt-6.3-astra"].into_iter())["gpt-6.3-astra"],
        "gpt-6.10-astra"
    );
}
