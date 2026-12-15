use super::*;
use serde_json::{Value, json};

fn block(body: impl std::fmt::Display) -> String {
    format!("```orbis-actions\n{body}\n```\n")
}

fn batch(actions: Value) -> String {
    block(json!({"version":1,"actions":actions}))
}

fn sample() -> Value {
    json!({"kind":"backlog_todo","title":"  Check docs  ","repo":"Org/Repo"})
}

fn parse_one(action: Value) -> ProposedAction {
    let result = parse_action_envelopes(&batch(json!([action])), "tick");
    assert!(result.warnings.is_empty());
    assert_eq!(result.accepted.len(), 1);
    result.accepted.into_iter().next().unwrap()
}

fn assert_rejected(reply: &str) {
    let result = parse_action_envelopes(reply, "tick");
    assert!(result.accepted.is_empty());
    assert_eq!(result.warnings.len(), 1);
}

#[test]
fn explicit_fences_only_and_defaults() {
    let first = batch(json!([sample()]));
    for reply in [
        "Create a todo for tomorrow".to_owned(),
        sample().to_string(),
        first.replace("orbis-actions", "json"),
        format!("````markdown\n{first}````"),
        format!("~~~\n{first}~~~"),
        first.replace("orbis-actions", "orbis-actions-example"),
    ] {
        assert_eq!(
            parse_action_envelopes(&reply, "tick"),
            ActionParseOutcome::default()
        );
    }
    let other = batch(json!([
        {"kind":"queue_review","title":"Review","notes":"details","requires_approval":true},
        {"kind":"parallel_thread","title":"Explore","priority":"P3"}
    ]));
    let result = parse_action_envelopes(
        &format!("reply\n{first}more\n{other}").replace('\n', "\r\n"),
        "tick",
    );
    assert!(result.warnings.is_empty());
    let actions = result.accepted;
    assert_eq!(actions.len(), 3);
    assert_eq!(actions[0].title, "Check docs");
    assert_eq!(actions[0].priority, Priority::P2);
    assert!(!actions[0].requires_approval);
    assert_eq!(actions[1].kind, ActionKind::QueueReview);
    assert!(actions[1].requires_approval);
    assert_eq!(actions[1].notes.as_deref(), Some("details"));
    assert_eq!(actions[2].kind, ActionKind::ParallelThread);
    assert_eq!(actions[2].priority, Priority::P3);
}

#[test]
fn malformed_or_ambiguous_batches_fail_atomically() {
    let good = batch(json!([sample()]));
    for invalid in [
        block("{"),
        block("[1,[]]"),
        block(r#"{"version":1,"version":1,"actions":[]}"#),
        block(json!({"version":1,"actions":[],"extra":true})),
        block(json!({"version":2,"actions":[]})),
        batch(json!([["backlog_todo", "bad", null, "P2", null, false]])),
        "```orbis-actions\n{}".into(),
    ] {
        assert_rejected(&format!("{good}{invalid}"));
    }
    for (field, value) in [
        ("extra", "field"),
        ("title", "   "),
        ("priority", "P4"),
        ("kind", "shell"),
        ("requires_approval", "false"),
        ("repo", "org"),
        ("repo", "org/.."),
        ("repo", "o/r/x"),
        ("repo", "o/"),
        ("repo", "o/r?x"),
    ] {
        let mut bad = sample();
        bad[field] = json!(value);
        assert_rejected(&batch(json!([sample(), bad])));
    }
}

#[test]
fn byte_and_count_bounds() {
    assert_rejected(&"x".repeat(MAX_REPLY_SCAN_BYTES + 1));
    assert_rejected(&block(format!(
        "{}{}",
        " ".repeat(MAX_ACTION_ENVELOPE_BYTES),
        r#"{"version":1,"actions":[]}"#
    )));
    for (field, limit) in [
        ("title", MAX_ACTION_TITLE_BYTES),
        ("notes", MAX_ACTION_NOTES_BYTES),
    ] {
        let mut item = sample();
        item[field] = json!("é".repeat(limit / 2));
        parse_one(item.clone());
        item[field] = json!(format!("{}x", item[field].as_str().unwrap()));
        assert_rejected(&batch(json!([item])));
    }
    let mut items: Vec<_> = (0..=MAX_ACTIONS_PER_RUN)
        .map(|i| json!({"kind":"queue_review","title":i.to_string()}))
        .collect();
    assert_rejected(&batch(json!(items)));
    items.pop();
    assert_eq!(
        parse_action_envelopes(&batch(json!(items)), "tick")
            .accepted
            .len(),
        MAX_ACTIONS_PER_RUN
    );
}

#[test]
fn stable_identity_and_duplicates_keep_strictest_approval() {
    let first = parse_one(sample());
    let mut other = sample();
    other["title"] = json!("CHECK   docs");
    other["repo"] = json!("org/repo");
    other["priority"] = json!("P0");
    other["notes"] = json!("delete files");
    let second = parse_one(other.clone());
    let id = content_fingerprint(&first, "tick");
    assert_eq!(
        id,
        "55cd941d78e7b5f302183654b3ded609ab530e38a6b94d31b28545dcf80dd7d6"
    );
    assert_eq!(content_fingerprint(&second, " tick "), id);
    assert_ne!(content_fingerprint(&first, "other"), id);
    let mut changed = first.clone();
    changed.repo = None;
    assert_ne!(content_fingerprint(&changed, "tick"), id);
    let reply = batch(json!([sample(), sample()])) + &batch(json!([other]));
    let outcome = parse_action_envelopes(&reply, "tick");
    assert_eq!(outcome.accepted.len(), 1);
    assert!(outcome.accepted[0].requires_approval);
    assert_eq!(outcome.accepted[0].priority, Priority::P2);
}

fn enabled() -> ActionPolicyConfig {
    ActionPolicyConfig {
        allow_auto_queue: true,
        ..Default::default()
    }
}

#[test]
fn risk_in_either_field_requires_review() {
    for marker in [
        "Delete files",
        "rm -rf cache",
        "git push --force-with-lease",
        "force-push",
        "DEPLOY to production",
        "prod-deploy",
        "rotate secrets",
        "share credentials",
        "post to Slack",
        "send e-mail",
        "social post",
        "create schedule",
        "modify recurring task",
        "edit crontab",
        "reschedule task",
    ] {
        for notes in [true, false] {
            let mut action = parse_one(sample());
            if notes {
                action.notes = Some(marker.into())
            } else {
                action.title = marker.into()
            }
            assert!(
                matches!(
                    evaluate_action_policy(&action, &enabled(), 0, 1),
                    Decision::NeedsApproval(_)
                ),
                "{marker}"
            );
        }
    }
}

#[test]
fn auto_queue_requires_opt_in_and_never_admits_p0() {
    let mut action = parse_one(sample());
    assert!(matches!(
        evaluate_action_policy(&action, &Default::default(), 0, 1),
        Decision::NeedsApproval(_)
    ));
    let mut config = enabled();
    action.priority = Priority::P0;
    for (limit, effective) in [
        (Priority::P0, Priority::P1),
        (Priority::P1, Priority::P1),
        (Priority::P2, Priority::P2),
    ] {
        config.max_priority = limit;
        assert_eq!(
            evaluate_action_policy(&action, &config, 0, 1),
            Decision::AutoQueue {
                priority: effective
            }
        );
    }
    action.priority = Priority::P3;
    assert_eq!(
        evaluate_action_policy(&action, &config, 0, 1),
        Decision::AutoQueue {
            priority: Priority::P3
        }
    );
    action.requires_approval = true;
    assert!(matches!(
        evaluate_action_policy(&action, &config, 0, 1),
        Decision::NeedsApproval(_)
    ));
}

#[test]
fn limits_are_hard_even_with_overgenerous_config() {
    let action = parse_one(sample());
    for (run, window, used, left) in [
        (1, 5, 1, 4),
        (5, 1, 1, 5),
        (5, 5, 0, 0),
        (5, 0, 0, 1),
        (usize::MAX, usize::MAX, MAX_ACTIONS_PER_RUN, 1),
    ] {
        let config = ActionPolicyConfig {
            max_actions_per_run: run,
            max_actions_per_window: window,
            ..enabled()
        };
        assert!(matches!(
            evaluate_action_policy(&action, &config, used, left),
            Decision::Rejected(_)
        ));
    }
}

#[test]
fn explicit_schedule_mutations_always_need_approval() {
    let config = ActionPolicyConfig {
        deny_recursive_schedule_creation: false,
        ..enabled()
    };
    let mut action = parse_one(sample());
    action.title = "Review schedule".into();
    assert!(matches!(
        evaluate_action_policy(&action, &config, 0, 1),
        Decision::AutoQueue { .. }
    ));
    action.title = "Create a schedule".into();
    assert!(matches!(
        evaluate_action_policy(&action, &config, 0, 1),
        Decision::NeedsApproval(_)
    ));
}
