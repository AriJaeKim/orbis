use super::*;
use crate::threads::{NewThread, ThreadStore};

const SECRET: &str = "Use staging only";

fn fixture() -> (Arc<Store>, ThreadStore) {
    let dir = crate::storage::tests::temp_root("prompt-budget");
    let rows = json!([{"id":"demo","name":"Demo","rules":[{"enabled":true,"text":SECRET}]}]);
    std::fs::write(dir.join("projects.json"), rows.to_string()).unwrap();
    let threads = ThreadStore::open(&dir).unwrap();
    (Store::new(crate::project_rules::Source(dir, Default::default())), threads)
}

fn thread(threads: &ThreadStore, project: Option<&str>) -> ThreadRecord {
    let input = NewThread {
        id: None,
        title: "t".into(),
        provider: "claude".into(),
        model: "m".into(),
        project_id: project.map(str::to_owned),
    };
    threads.create_thread(input, chrono::Utc::now()).unwrap()
}

#[test]
fn measures_the_parts_the_send_path_builds_without_returning_them() {
    let (store, threads) = fixture();
    let thread = thread(&threads, Some("demo"));
    let body = budget(Some(&store), Some(&thread));
    let core = Core::load(Some(&store), Some("demo")).unwrap();
    let stable = &body["sections"]["stable"];
    assert_eq!(stable["status"], "measured");
    assert_eq!(stable["bytes"], core.text().len());
    let block = packet(&store, Some("demo"), core.text(), "").unwrap();
    assert_eq!(body["sections"]["context"]["bytes"], block.len());
    assert_eq!(body["sections"]["volatile"]["bytes"], 0);
    assert_eq!(body["total_bytes"], core.text().len() + block.len());
    let text = body.to_string();
    assert!(!text.contains(SECRET) && !text.contains("projects.json"), "{text}");
}

#[test]
fn absent_parts_are_not_applicable_and_unknown_parts_void_the_total() {
    let (store, threads) = fixture();
    let none = budget(Some(&store), None);
    let projectless = budget(None, Some(&thread(&threads, None)));
    for body in [none, projectless] {
        assert_eq!(body["sections"]["stable"]["status"], "not_applicable");
        assert!(body["sections"]["stable"]["bytes"].is_null());
        assert!(body["total_bytes"].is_null());
    }
    let parts = [Section::of("abc"), Section::Unknown, Section::NotApplicable];
    let body = report(None, parts);
    assert!(body["total_bytes"].is_null() && body["total_chars"].is_null());
    assert!(body["sections"]["context"]["bytes"].is_null());
}
