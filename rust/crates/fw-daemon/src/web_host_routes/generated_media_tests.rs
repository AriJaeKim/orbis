use super::super::prompt_inputs::{append_prompt_with_metadata, prompt_message};
use crate::http::{BearerToken, Snapshot, route_with_live_services};
use crate::live_routes::LiveServices;
use crate::threads::{NewThread, ThreadStore};
use chrono::Utc;
use serde_json::json;

use super::*;

#[test]
fn capture_limits_count_and_path_bytes() {
    let mut images = Vec::new();
    let mut add = |path: String| {
        let event = serde_json::json!({"type":"item.completed","item":{"type":"imageGeneration","savedPath":path}});
        collect(&mut images, event.as_object().unwrap());
    };
    add("x".repeat(MAX_PATH_BYTES + 1));
    for i in 0..=MAX_IMAGES {
        add(format!("{i}.png"));
    }
    assert_eq!(images.len(), MAX_IMAGES);
    assert_eq!(images[0], Path::new("0.png"));
}

#[test]
fn image_only_reply_persists_without_exposing_codex_paths() {
    let temp = storage::tests::TempDir::new("generated");
    let base = temp.path().join(".codex/generated_images");
    let src = base.join("thread/one.png");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    let bytes = b"\x89PNG\r\n\x1a\n";
    std::fs::write(&src, bytes).unwrap();
    let event = serde_json::json!({"method":"item/completed","params":{"item":{"type":"imageGeneration","savedPath":src}}});
    let mut images = Vec::new();
    collect(&mut images, event.as_object().unwrap());
    let reply = merge(
        Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into())),
        &images,
        &base,
        temp.path(),
    )
    .unwrap();
    assert!(!reply.contains(".codex"));
    let path = reply
        .strip_prefix("![Generated image](")
        .unwrap()
        .strip_suffix(')')
        .unwrap();
    assert_eq!(fetch(temp.path(), path), bytes);
    let mixed = serde_json::json!({"type":"item.completed","item":{"type":"image_generation","saved_path":src}});
    images.clear();
    collect(&mut images, mixed.as_object().unwrap());
    let markdown = format!("Cat\n![cat]({})", src.display());
    let saved = merge(Ok(markdown), &images, &base, temp.path()).unwrap();
    assert_eq!(saved, format!("Cat\n![cat]({path})"));
    let normalized = src.to_string_lossy().replace('\\', "/");
    let uri = format!("file:///{}", normalized.trim_start_matches('/'));
    let markdown = format!("![cat]({uri})");
    let saved = merge(Ok(markdown), &images, &base, temp.path()).unwrap();
    assert_eq!(saved, format!("![cat]({path})"));
    assert!(stage(&src, temp.path(), temp.path()).is_none());
    let unrelated = serde_json::json!({"type":"item.completed","item":{"type":"agent_message","savedPath":"x"}});
    assert!(output(unrelated.as_object().unwrap()).is_none());
    let outside = storage::tests::TempDir::new("outside");
    let state = storage::tests::TempDir::new("redirected");
    let _guard = storage::tests::RedirectGuard::new(state.path().join("media"), outside.path());
    assert!(stage(&src, &base, state.path()).is_none());
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    std::fs::write(&src, b"not an image").unwrap();
    assert!(stage(&src, &base, temp.path()).is_none());
}

#[test]
fn staged_links_round_trip_special_paths_and_keep_each_image_once() {
    let temp = storage::tests::TempDir::new("generated-links");
    let state = temp.path().join("Orbis (東京) 100% + %20");
    let base = state.join(".codex/generated_images");
    let images = [base.join("thread/one.png"), base.join("thread/two.png")];
    std::fs::create_dir_all(base.join("thread")).unwrap();
    let bytes = [b"\x89PNG\r\n\x1a\n1", b"\x89PNG\r\n\x1a\n2"];
    for (src, data) in images.iter().zip(bytes) {
        std::fs::write(src, data).unwrap();
    }
    let uri = url::Url::from_file_path(&images[0]).unwrap();
    let reply = merge(Ok(format!("![first]({uri})")), &images, &base, &state).unwrap();
    assert!(!reply.contains(".codex"));
    let (first, second) = reply.split_once("\n\n").unwrap();
    for (link, label, data) in [
        (first, "![first](", bytes[0]),
        (second, "![Generated image](", bytes[1]),
    ] {
        let path = link.strip_prefix(label).unwrap().strip_suffix(')').unwrap();
        assert!(!path.contains([' ', '(', ')']));
        assert!(path.starts_with(&format!("{}?path=media%2F", fw_contract::ROUTE_MEDIA_LOCAL)));
        assert_eq!(fetch(&state, path), data);
    }
}

#[test]
fn codex_extension_image_gen_event_captures_saved_path() {
    let direct = serde_json::json!({
        "type": "item.completed",
        "item": {
            "type": "Extension",
            "kind": "image_gen.generation",
            "status": "completed",
            "savedPath": "C:/tmp/a.png"
        }
    });
    assert_eq!(output(direct.as_object().unwrap()), Some("C:/tmp/a.png"));
    let wrapped = serde_json::json!({
        "type": "event_msg",
        "payload": {
            "type": "item_completed",
            "item": {
                "type": "Extension",
                "kind": "image_gen.generation",
                "status": "completed",
                "savedPath": "C:/tmp/b.png"
            }
        }
    });
    assert_eq!(output(wrapped.as_object().unwrap()), Some("C:/tmp/b.png"));
    let other_ext = serde_json::json!({
        "type": "item.completed",
        "item": {
            "type": "Extension",
            "kind": "other.tool",
            "status": "completed",
            "savedPath": "C:/tmp/c.png"
        }
    });
    assert!(output(other_ext.as_object().unwrap()).is_none());
}

// Exercise the query parser and daemon-relative resolution, not a simulated decode.
fn fetch(state: &Path, url: &str) -> Vec<u8> {
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let services = LiveServices::new().with_daemon_dir(state);
    const TOKEN: &str = "generated-media-test-token-0123456789";
    let token = BearerToken::new(TOKEN).unwrap();
    let raw =
        format!("GET {url} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n");
    let response = route_with_live_services(
        raw.as_bytes(),
        &snap,
        Some(&services),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(response.status, 200);
    response.body
}

#[test]
fn five_tool_images_survive_long_reply_and_thread_reopen() {
    let temp = storage::tests::TempDir::new("five-tool-images");
    let state = temp.path();
    let base = state.join(".codex/generated_images");
    std::fs::create_dir_all(base.join("thread")).unwrap();
    let mut images = Vec::new();
    for i in 0..5u8 {
        let source = base.join(format!("thread/{i}.png"));
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.push(i);
        std::fs::write(&source, bytes).unwrap();
        let event = json!({"type":"event_msg", "payload":{"type":"item_completed",
            "item":{"type":"Extension","kind":"image_gen.generation","status":"completed","savedPath":source}}});
        collect(&mut images, event.as_object().unwrap());
        collect(&mut images, event.as_object().unwrap());
    }
    assert_eq!(images.len(), 5);
    let text = format!(
        "Plan\n![one]({})\n{}\n[second]({})\n![upload](/v1/uploads/att-a.jpg)",
        images[0].display(),
        "猫".repeat(MAX_MESSAGE_CONTENT_BYTES / 3 + 8),
        images[1].display()
    );
    let reply = merge(Ok(text), &images, &base, state).unwrap();
    assert!(!reply.contains(".codex"));
    assert_eq!(reply.matches("![Generated image]").count(), 3);
    let store = ThreadStore::open(state).unwrap();
    let now = Utc::now();
    let thread = store
        .create_thread(
            NewThread {
                id: None,
                title: "Images".into(),
                provider: "codex".into(),
                model: "gpt-6.3-astra".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    append_prompt_with_metadata(
        &store,
        &thread.id,
        "assistant",
        &reply,
        Some(json!({"provider":"codex"})),
        now,
    )
    .unwrap();
    drop(store);
    let saved = ThreadStore::open(state)
        .unwrap()
        .get_thread(&thread.id)
        .unwrap();
    let message = &saved.messages[0];
    assert!(message.partial);
    assert!(message.content.len() <= MAX_MESSAGE_CONTENT_BYTES);
    assert!(message.content.starts_with("Plan\n![one]("));
    assert!(message.content.contains("![second]("));
    assert!(message.content.contains("![upload](/v1/uploads/att-a.jpg)"));
    assert_eq!(message.metadata.as_ref().unwrap()["provider"], "codex");
    let mut count = 0u8;
    for after in message.content.split("](").skip(1) {
        let url = after.split_once(')').unwrap().0;
        if url.starts_with(fw_contract::ROUTE_MEDIA_LOCAL) {
            assert_eq!(fetch(state, url).last(), Some(&count));
            count += 1;
        }
    }
    assert_eq!(count, 5);
}

#[test]
fn reserved_source_names_and_escaped_links_use_one_managed_url() {
    let temp = storage::tests::TempDir::new("reserved-source");
    let state = temp.path().join("state # (東京) & + %20");
    let base = state.join(".codex/generated_images");
    let src = base.join("thread/猫 (#1) + & %20.png");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    let bytes = b"\x89PNG\r\n\x1a\n";
    std::fs::write(&src, bytes).unwrap();
    let uri = url::Url::from_file_path(&src).unwrap();
    let raw = src.to_str().unwrap().replace('\\', "/");
    let encoded: String = url::form_urlencoded::byte_serialize(raw.as_bytes()).collect();
    let query = format!(
        "{}?path={}",
        fw_contract::ROUTE_MEDIA_LOCAL,
        encoded.replace('+', "%20")
    );
    let expected = stage(&src, &base, &state).unwrap();
    assert_eq!(fetch(&state, &expected), bytes);
    for spelling in [
        raw,
        uri.to_string(),
        escape_parentheses(uri.as_str()),
        query.replace("%2F", "%2f").replace("%20", "+"),
        query,
    ] {
        let markdown = format!("![other](/v1/uploads/att-b.png)\n[render]({spelling})\nplain");
        let saved = merge(Ok(markdown), std::slice::from_ref(&src), &base, &state).unwrap();
        assert_eq!(
            saved,
            format!("![other](/v1/uploads/att-b.png)\n![render]({expected})\nplain")
        );
    }
}

#[test]
fn bounded_reply_preserves_crossing_link_and_skips_unmanaged_targets() {
    let first = "![edge](media/first.png)";
    let second = "![after](/v1/uploads/att-after.webp)";
    let prefix = "x".repeat(MAX_MESSAGE_CONTENT_BYTES - 7);
    let raw = format!(
        "{prefix}{first}\n![bad](media/../a.png)\n![remote](https://example.org/img.png)\n\
        ![local](/tmp/local.png)\n```\n![sample](media/sample.png)\n```\n{second}"
    );
    let message = prompt_message("assistant", &raw);
    assert!(message.partial);
    assert!(message.content.len() <= MAX_MESSAGE_CONTENT_BYTES);
    assert!(message.content.ends_with(&format!("{first}\n\n{second}")));
    assert_eq!(message.content.matches("![").count(), 2);
    assert_eq!(
        prompt_message("user", &raw).content,
        message.content
    );
    let short = format!("{first}\n{second}");
    assert_eq!(prompt_message("assistant", &short).content, short);
}

#[test]
fn persisted_images_stay_outside_truncated_code_fence() {
    let code = "x".repeat(MAX_MESSAGE_CONTENT_BYTES);
    let raw = format!("```rust\n{code}\n```\n![result](media/plot.png)");
    let message = prompt_message("assistant", &raw);
    assert!(message.partial);
    assert!(message.content.len() <= MAX_MESSAGE_CONTENT_BYTES);
    assert!(
        message
            .content
            .ends_with("\n```\n\n![result](media/plot.png)")
    );
}

#[test]
fn private_outputs_survive_home_cleanup_without_importing_invalid_or_deep_files() {
    let temp = storage::tests::TempDir::new("private-outputs");
    let state = temp.path();
    for (program, leaf, ext, bytes) in [
        ("agy", ".gemini/antigravity/brain", "jpeg", &b"\xff\xd8\xff\xe0jpeg"[..]),
        ("gemini", ".gemini/antigravity-cli/brain", "gif", b"GIF89a123456"),
        ("codex", "generated_images", "webp", b"RIFF1234WEBP"),
    ] {
        let home = crate::t3_provider::PrivateHome::create(state, if program == "codex" { "codex" } else { "gemini" }).unwrap();
        let dir = home.path().join(leaf);
        let nested = dir.join("a/b/c");
        std::fs::create_dir_all(nested.join("d")).unwrap();
        let src = nested.join(format!("shot.{ext}"));
        std::fs::write(&src, bytes).unwrap();
        std::fs::write(dir.join("spoof.png"), bytes).unwrap();
        std::fs::write(nested.join("d/deep.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        let outputs = Outputs::new(program, None, Some(home.path()));
        let reply = outputs.merge(Ok(format!("![shot]({})", src.display())), &[], Some(state)).unwrap();
        drop(home);
        assert!(!src.exists());
        let url = reply.strip_prefix("![shot](").unwrap().strip_suffix(')').unwrap();
        assert!(url.ends_with(ext));
        assert_eq!(fetch(state, url), bytes);
    }
}

#[test]
fn long_user_prompts_keep_complete_managed_uploads() {
    let link = "![Attached image](/v1/uploads/att-one.png)";
    let text = format!("{}\n\n{link}", "a ".repeat(MAX_MESSAGE_CONTENT_BYTES));
    for stored in [prompt_message("user", &text).content, super::super::passive_thread_log::stored_text(&text)] {
        assert!(stored.len() <= MAX_MESSAGE_CONTENT_BYTES);
        assert!(stored.ends_with(link));
    }
}
