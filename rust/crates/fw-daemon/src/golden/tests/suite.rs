use super::*;
use crate::golden::suite::{Manifest, Suite};
use std::collections::BTreeMap;

#[test]
fn semantic_equivalence_and_order_counterexamples() {
    let mut a: crate::thread_rank::Inputs =
        serde_json::from_value(vector()["inputs"].clone()).unwrap();
    a.df.push(1);
    for (i, d) in a.docs.iter_mut().enumerate() {
        d.tf.push(i);
        d.title_hit.push(i > 0);
    }
    let fp = |input: &crate::thread_rank::Inputs| {
        rank::inputs(input).unwrap();
        fingerprint::semantic(input).unwrap()
    };
    let original = fp(&a);
    a.docs.reverse();
    a.docs[0].alias = "d-999999".into();
    assert_eq!(original, fp(&a));
    let mut b = a.clone();
    b.docs[0].tie_order = 0;
    b.docs[1].tie_order = 1;
    assert_ne!(original, fp(&b));
    a.df.reverse();
    for d in &mut a.docs {
        d.tf.reverse();
        d.title_hit.reverse();
    }
    assert_ne!(original, fp(&a));
}

#[test]
fn manual_partitions_and_group_integrity() {
    let groups = BTreeMap::from([
        ("c-000001".into(), 0),
        ("c-000002".into(), 0),
        ("c-000003".into(), 1),
    ]);
    let seal = |ids| seal_development(&rows(3), 0.1, Some(groups.clone()), ids, 1, 1);
    assert!(seal(None).is_err());
    for ids in [
        vec![],
        vec!["c-000001"],
        vec!["c-000003", "c-000003"],
        vec!["c-000004"],
    ] {
        assert!(seal(Some(ids.into_iter().map(str::to_owned).collect())).is_err());
    }
    let b = seal(Some(vec!["c-000003".into()])).unwrap();
    let m: Manifest = serde_json::from_slice(&b.manifest).unwrap();
    assert_eq!(m.search_ids, ["c-000001", "c-000002"]);
    let auto = seal_development(&rows(3), 0.1, None, None, 1, 1).unwrap();
    let auto: Manifest = serde_json::from_slice(&auto.manifest).unwrap();
    assert_eq!(auto.heldout_ids.len(), 2);
}

#[test]
fn relabeling_and_renaming_cannot_cross_a_split() {
    let mut v = vector();
    v["trace_id"] = json!("c-000002");
    v["inputs"]["docs"].as_array_mut().unwrap().reverse();
    v["inputs"]["docs"][0]["ref"] = json!("d-123456");
    v["expected"]["relevant"] = json!([]);
    let mut bytes = rows(1);
    bytes.extend(resign(v));
    bytes.push(b'\n');
    assert!(seal_development(&bytes, 0.5, None, None, 0, 0).is_err());
}

#[test]
fn byte_order_label_and_bounds_fail_closed() {
    let mut missing = vector();
    missing["expected"] = Value::Null;
    let mut line = resign(missing);
    line.push(b'\n');
    let mut no_lf = rows(2);
    no_lf.pop();
    for bad in [
        line,
        no_lf,
        [rows(2), vec![b'\n']].concat(),
        rows(1),
        [rows(2), rows(1)].concat(),
        vec![b' '; limits::MAX_SUITE_BYTES + 1],
        rows(limits::MAX_GOLDEN_CASES + 1),
    ] {
        assert!(seal_development(&bad, 0.5, None, None, 0, 0).is_err());
    }
}

#[test]
fn search_never_needs_full_files_and_checks_both_digests() {
    let b = bundle();
    let path = std::env::temp_dir().join(crate::storage::nonce().unwrap());
    std::fs::create_dir(&path).unwrap();
    let write = |name: &str, data: &[u8]| std::fs::write(path.join(name), data).unwrap();
    let load = || Suite::load(&path, Mode::Search);
    write("descriptor.json", &b.descriptor);
    write("search.jsonl", &b.search);
    for _ in 0..2 {
        assert_eq!(load().unwrap().cases.len(), 2);
    }
    assert!(Suite::load(&path, Mode::Evaluate).is_err());
    let mut d: Value = serde_json::from_slice(&b.descriptor).unwrap();
    d["search_sha256"] = json!(hash(&b.cases));
    write("descriptor.json", &encode(&d).unwrap());
    write("search.jsonl", &b.cases);
    assert!(load().is_err());
    let mut row = vector();
    row["expected"]["relevant"] = json!([]);
    let mut changed = resign(row);
    changed.push(b'\n');
    changed.extend_from_slice(&b.search[rows(1).len()..]);
    d["search_sha256"] = json!(hash(&changed));
    write("descriptor.json", &encode(&d).unwrap());
    write("search.jsonl", &changed);
    assert!(load().is_err());
    write("manifest.json", &b.manifest);
    write("cases.jsonl", &b.cases);
    assert!(Suite::load(&path, Mode::Evaluate).is_ok());
    let out = cli::execute(
        [
            "validate".into(),
            "--bundle".into(),
            path.clone().into_os_string(),
        ]
        .into_iter(),
    )
    .unwrap();
    let summary = String::from_utf8(out).unwrap();
    assert!(!summary.contains("c-000") && !summary.contains("d-000"));
    let mut m: Manifest = serde_json::from_slice(&b.manifest).unwrap();
    m.mode = "blind".into();
    m.suite_sha256 = m.seal().unwrap();
    write("manifest.json", &encode(&m).unwrap());
    assert!(Suite::load(&path, Mode::Evaluate).is_err());
    std::fs::remove_dir_all(path).unwrap();
}
