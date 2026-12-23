//! A skill from outside stays external after it is removed and added again.
use super::{provenance::MAX_REMOVED, *};
use crate::storage::tests::TempDir;

const EXTERNAL: Option<SkillTrustTier> = Some(SkillTrustTier::UntrustedExternal);
const LOCAL: Option<SkillTrustTier> = Some(SkillTrustTier::TrustedLocal);

/// One skill in a request: its id, name, body and the tier that the request names.
type Sent<'a> = (&'a str, &'a str, &'a str, Option<&'a str>);

fn request(skills: &[Sent]) -> Settings {
    let list: Vec<_> = skills
        .iter()
        .map(|(id, name, _, tier)| {
            let mut skill = json!({"id": id, "name": name, "enabled": false,
                "path": format!(".agents/skills/{name}/SKILL.md"), "triggerDescription": "Use it."});
            if let Some(tier) = tier {
                skill["trustTier"] = json!(tier);
            }
            skill
        })
        .collect();
    let bodies: BTreeMap<_, _> = skills
        .iter()
        .filter(|(_, _, body, _)| !body.is_empty())
        .map(|(id, _, body, _)| (id, body))
        .collect();
    let request = json!({"skills": list, "instructions": bodies});
    parse_for_put(request.to_string().as_bytes()).unwrap()
}

/// Saves like `PUT /v1/skills`. Returns the tiers, or `None` when the request is refused.
fn put(dir: &Path, skills: &[Sent]) -> Option<Vec<Option<SkillTrustTier>>> {
    let mut next = request(skills);
    let saved = load_for_put(&dir.join("skills.json")).unwrap();
    if !saved.keep_external(&mut next) {
        return None;
    }
    save(dir, &next).unwrap();
    let loaded = load(&dir.join("skills.json")).unwrap().unwrap();
    let tiers = |settings: &Settings| -> Vec<_> {
        let skills = settings.skills.iter();
        skills.map(Skill::effective_trust_tier).collect()
    };
    assert_eq!(tiers(&loaded), tiers(&next));
    Some(next.skills.iter().map(|skill| skill.trust_tier).collect())
}

const EXT: Sent = ("id-ext", "ext", "Do the outside thing.", None);

/// A state folder where the external skill `EXT` was saved and then removed.
fn removed(label: &str) -> TempDir {
    let temp = TempDir::new(label);
    let ext = (EXT.0, EXT.1, EXT.2, Some("untrusted_external"));
    assert_eq!(put(temp.path(), &[ext]), Some(vec![EXTERNAL]));
    assert_eq!(put(temp.path(), &[]), Some(vec![]));
    temp
}

#[test]
fn a_removed_external_skill_is_external_when_it_returns() {
    for (label, skill, tier) in [
        ("same", EXT, EXTERNAL),
        ("id", ("id-ext", "other", "Something else.", None), EXTERNAL),
        ("name", ("id-new", "EXT", "Something else.", None), EXTERNAL),
        ("installed", ("id-new", "ext", "", None), EXTERNAL),
        (
            "body",
            ("id-new", "other", "Do the\r\noutside  thing.\n", None),
            EXTERNAL,
        ),
        (
            "unrelated",
            ("id-new", "other", "Something else.", None),
            None,
        ),
    ] {
        let temp = removed(&format!("skills-removed-{label}"));
        // Other saves in between do not matter.
        let plain = ("id-plain", "plain", "Plain.", None);
        assert_eq!(put(temp.path(), &[plain]), Some(vec![None]));
        assert_eq!(
            put(temp.path(), &[plain, skill]),
            Some(vec![None, tier]),
            "{label}"
        );
    }
}

#[test]
fn a_trusted_skill_cannot_take_the_name_of_a_removed_external_one() {
    let temp = removed("skills-removed-rename");
    assert_eq!(
        put(temp.path(), &[("id-plain", "plain", "", None)]),
        Some(vec![None])
    );
    assert_eq!(
        put(temp.path(), &[("id-plain", "ext", "", None)]),
        Some(vec![EXTERNAL])
    );
}

#[test]
fn a_removed_external_skill_is_trusted_only_when_the_request_says_so() {
    let temp = removed("skills-removed-approved");
    let approved = (EXT.0, EXT.1, EXT.2, Some("trusted_local"));
    assert_eq!(put(temp.path(), &[approved]), Some(vec![LOCAL]));
    // The approval lasts.
    assert_eq!(put(temp.path(), &[EXT]), Some(vec![None]));
    assert_eq!(put(temp.path(), &[]), Some(vec![]));
    assert_eq!(put(temp.path(), &[EXT]), Some(vec![None]));
}

#[test]
fn one_request_cannot_replace_an_external_skill_with_a_trusted_copy() {
    let temp = TempDir::new("skills-removed-swap");
    let ext = (EXT.0, EXT.1, EXT.2, Some("untrusted_external"));
    assert_eq!(put(temp.path(), &[ext]), Some(vec![EXTERNAL]));
    let copy = |tier| ("id-new", "other", EXT.2, tier);
    assert_eq!(put(temp.path(), &[copy(Some("trusted_local"))]), None);
    assert_eq!(put(temp.path(), &[copy(None)]), Some(vec![EXTERNAL]));
    // The old name and id are remembered, too.
    assert_eq!(
        put(temp.path(), &[("id-3", "ext", "", None)]),
        Some(vec![EXTERNAL])
    );
}

#[test]
fn skills_of_a_lost_list_are_remembered() {
    let temp = TempDir::new("skills-removed-lost");
    let ext = (EXT.0, EXT.1, EXT.2, Some("untrusted_external"));
    assert_eq!(put(temp.path(), &[ext]), Some(vec![EXTERNAL]));
    std::fs::remove_file(temp.path().join("skills.json")).unwrap();
    assert_eq!(put(temp.path(), &[]), Some(vec![]));
    assert_eq!(put(temp.path(), &[EXT]), Some(vec![EXTERNAL]));

    // Without a sidecar every saved skill counts as external.
    let temp = TempDir::new("skills-removed-no-sidecar");
    assert_eq!(put(temp.path(), &[EXT]), Some(vec![None]));
    std::fs::remove_file(temp.path().join(SKILLS_PROVENANCE_FILE)).unwrap();
    assert_eq!(put(temp.path(), &[]), Some(vec![]));
    assert_eq!(put(temp.path(), &[EXT]), Some(vec![EXTERNAL]));
}

#[test]
fn new_skills_are_external_when_too_many_were_removed() {
    let temp = TempDir::new("skills-removed-many");
    let kept = ("id-kept", "kept", "Kept.", None);
    for round in 0..=MAX_REMOVED / (MAX_SKILLS - 1) {
        let names: Vec<_> = (0..MAX_SKILLS - 1)
            .map(|i| format!("s{round}-{i}"))
            .collect();
        let mut skills: Vec<Sent> = names
            .iter()
            .map(|name| {
                (
                    name.as_str(),
                    name.as_str(),
                    name.as_str(),
                    Some("untrusted_external"),
                )
            })
            .collect();
        skills.push(kept);
        assert!(put(temp.path(), &skills).is_some());
    }
    assert_eq!(put(temp.path(), &[kept]), Some(vec![None]));
    let new = |tier| ("id-new", "new", "New.", tier);
    assert_eq!(
        put(temp.path(), &[kept, new(Some("trusted_local"))]),
        Some(vec![None, LOCAL])
    );
    assert_eq!(put(temp.path(), &[kept]), Some(vec![None]));
    assert_eq!(
        put(temp.path(), &[kept, new(None)]),
        Some(vec![None, EXTERNAL])
    );
}

#[test]
fn only_well_formed_records_of_removed_skills_load() {
    let parse = |removed: Value| {
        let file = json!({"skillsSha256": "", "removed": removed});
        provenance::parse_provenance_file(file.to_string().as_bytes()).is_some()
    };
    let digest = "a".repeat(64);
    assert!(parse(
        json!({"ids": ["a"], "names": ["a"], "bodySha256": [digest]})
    ));
    assert!(provenance::parse_provenance_file(br#"{"skillsSha256": ""}"#).is_some());
    for broken in [
        json!({"ids": ["../a"]}),
        json!({"names": ["A"]}),
        json!({"bodySha256": ["A"]}),
        json!({"unknown": []}),
        json!({"ids": (0..=MAX_REMOVED).map(|i| format!("i{i}")).collect::<Vec<_>>()}),
    ] {
        assert!(!parse(broken.clone()), "{broken}");
    }
}
