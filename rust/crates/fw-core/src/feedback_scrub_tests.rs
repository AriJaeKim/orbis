use super::*;
use crate::redact::REDACTED_UNAVAILABLE;

#[test]
fn scrub_feedback_fail_closed_scrubs_secrets_respects_cap_and_never_returns_sentinel_on_ok() {
    let sk = ["sk-", "proj-Zx9Qm2Lp7Wv4Rt8Yb3Nc6"].concat();
    let res = scrub_feedback_fail_closed(&format!("err key={sk} ok"), &[], 100);
    assert!(!res.cut);
    assert!(!res.text.contains(&sk));
    assert_ne!(res.text, REDACTED_UNAVAILABLE);
    assert_eq!(res.text, "err key=[redacted] ok");

    let long = "z".repeat(80);
    let capped = scrub_feedback_fail_closed(&long, &[], 32);
    assert!(capped.cut);
    assert_eq!(capped.text.chars().count(), 32);
}

#[test]
fn feedback_scrub_excuses_legitimate_sk_url_path_slugs_only() {
    for ok_url in [
        "See https://www.example-news.com/sk-hynix-to-build-new-fab for details",
        "Read https://www.reuters.com/technology/sk-hynix-earnings-2026-12-04/",
        "Open https://example.com/2026/sk-hynix-to-build-new-fab.html?utm=x.y",
    ] {
        assert_eq!(
            scrub_feedback(ok_url, &[]),
            ok_url,
            "corrupted legitimate URL slug: {ok_url}"
        );
    }

    let proj = ["sk-", "proj-Zx9Qm2Lp7Wv4Rt8Yb3Nc6"].concat();
    let ant = ["sk-", "ant-api03-A1b2C3d4E5f6G7h8"].concat();
    let sk_or = ["sk-", "or-alpha-beta-gamma"].concat();
    let slug = ["sk-", "hynix-to-build-new-fab"].concat();

    for (case, canary) in [
        (format!("https://evil.example/x?k={proj}"), proj.as_str()),
        (format!("https://evil.example/x?k={slug}"), "hynix-to-build"),
        (format!("https://evil.example/x#{slug}"), "hynix-to-build"),
        (
            format!("https://evil.example/x?next=https://news.example/{slug}"),
            "hynix-to-build",
        ),
        (format!("https://evil.example/{proj}"), proj.as_str()),
        (format!("https://evil.example/{ant}"), ant.as_str()),
        (format!("https://evil.example/{sk_or}"), "alpha-beta-gamma"),
        (format!("plain text {slug} token"), "hynix-to-build"),
    ] {
        let out = scrub_feedback(&case, &[]);
        assert!(
            !out.contains(canary),
            "feedback_scrub leaked {canary:?} in {case:?} -> {out:?}"
        );
        assert!(out.contains(REDACTED), "missing marker: {out:?}");
    }
}
