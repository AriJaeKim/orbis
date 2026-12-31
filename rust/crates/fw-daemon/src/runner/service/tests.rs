use super::*;
use crate::threads::MAX_MESSAGE_CONTENT_BYTES;

fn thread(id: &str) -> NewThread {
    NewThread {
        id: Some(id.into()),
        title: "First".into(),
        provider: "bonsai".into(),
        model: "Auto".into(),
        project_id: None,
    }
}

#[test]
fn initial_message_is_written_with_the_thread_redacted_and_bounded() {
    let root = crate::storage::tests::temp_root("fw-service-initial-message");
    let svc = SessionService::without_runner(ThreadStore::open(&root).unwrap());
    let now = Utc::now();
    let secret = ["sk-", "ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789"].concat();

    let seeded = svc
        .create_thread_with_initial_message(
            thread("thr_seeded"),
            Some(&format!("use {secret}")),
            now,
        )
        .unwrap();
    assert_eq!(seeded.messages.len(), 1);
    assert_eq!(seeded.messages[0].role, "user");
    assert!(seeded.messages[0].content.starts_with("use "));
    assert!(!seeded.messages[0].content.contains(&secret));
    assert_eq!(svc.get_thread("thr_seeded").unwrap().messages.len(), 1);

    let long = "x".repeat(MAX_MESSAGE_CONTENT_BYTES + 10);
    let bounded = svc
        .create_thread_with_initial_message(thread("thr_long"), Some(&long), now)
        .unwrap();
    assert_eq!(bounded.messages[0].content.len(), MAX_MESSAGE_CONTENT_BYTES);
    assert!(bounded.messages[0].partial);

    let blank = svc
        .create_thread_with_initial_message(thread("thr_blank"), Some("   "), now)
        .unwrap();
    assert!(blank.messages.is_empty());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn omitted_titles_follow_the_first_user_message_only() {
    let root = crate::storage::tests::temp_root("fw-service-placeholder");
    let svc = SessionService::without_runner(ThreadStore::open(&root).unwrap());
    let now = Utc::now();
    let empty = |id| NewThread {
        title: "Orbis thread 1".into(),
        ..thread(id)
    };
    let seeded = svc
        .create_chat(
            empty("seed"),
            Some(&"\u{754c}".repeat(100)),
            true,
            None,
            now,
        )
        .unwrap();
    assert_eq!(seeded.title, "\u{754c}".repeat(85));
    svc.create_chat(empty("later"), None, true, None, now)
        .unwrap();
    let svc = SessionService::without_runner(ThreadStore::open(&root).unwrap());
    for content in ["First line\nmore", "Second"] {
        svc.append_message(
            "later",
            NewMessage {
                id: None,
                role: "user".into(),
                content: content.into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
        assert_eq!(svc.get_thread("later").unwrap().title, "First line");
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn caller_title_survives_first_user_message() {
    let root = crate::storage::tests::temp_root("fw-service-explicit-title");
    let svc = SessionService::without_runner(ThreadStore::open(&root).unwrap());
    let input = NewThread {
        title: "Fix login thread 2".into(),
        ..thread("explicit")
    };
    let record = svc
        .create_thread_with_initial_message(input, Some("First"), Utc::now())
        .unwrap();
    assert_eq!(record.title, "Fix login thread 2");
    assert_eq!(svc.get_thread("explicit").unwrap().title, record.title);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn patched_title_survives_first_user_message_and_reload() {
    let root = crate::storage::tests::temp_root("fw-service-patched-title");
    let svc = SessionService::without_runner(ThreadStore::open(&root).unwrap());
    let input = NewThread {
        title: "Orbis thread 1".into(),
        ..thread("patched")
    };
    svc.create_chat(input, None, true, None, Utc::now())
        .unwrap();
    svc.patch_thread(
        "patched",
        ThreadPatch {
            title: Some("Review thread 3".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let (_, record) = svc
        .append_message(
            "patched",
            NewMessage {
                id: None,
                role: "user".into(),
                content: "First".into(),
                finish_reason: None,
                partial: false,
            },
            Utc::now(),
        )
        .unwrap();
    assert_eq!(record.title, "Review thread 3");
    let store = ThreadStore::open(&root).unwrap();
    assert_eq!(store.get_thread("patched").unwrap().title, record.title);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn secrets_in_a_new_thread_title_are_redacted() {
    let root = crate::storage::tests::temp_root("fw-service-title-redaction");
    let svc = SessionService::without_runner(ThreadStore::open(&root).unwrap());
    let now = Utc::now();
    let secret = ["sk-", "ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789"].concat();
    let titled = |id: &str| NewThread {
        title: format!("use {secret} please"),
        ..thread(id)
    };

    let plain = svc.create_thread(titled("thr_plain"), now).unwrap();
    let seeded = svc
        .create_thread_with_initial_message(
            titled("thr_seeded"),
            Some(&format!("use {secret}")),
            now,
        )
        .unwrap();
    for record in [plain, seeded] {
        assert!(!record.title.contains(&secret), "{}", record.title);
        assert!(record.title.starts_with("use "), "{}", record.title);
        let stored = svc.get_thread(&record.id).unwrap();
        assert!(!stored.title.contains(&secret), "{}", stored.title);
    }
    let _ = std::fs::remove_dir_all(root);
}
