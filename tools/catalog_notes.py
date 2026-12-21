"""Source-verified catalog notes for security and redaction capabilities."""


def redaction_and_spill(wiring_status):
    status = wiring_status((
        ("rust/crates/fw-core/src/redact.rs", "field_dumps::redact_labelled_fields_cow(out)"),
        ("rust/crates/fw-core/src/redact.rs", "url_filter::redact_tokens_cow(out,"),
        ("rust/crates/fw-core/src/diagnostics.rs", "message: scrub_diagnostics_text_fail_closed("),
        ("rust/crates/fw-core/src/feedback_scrub.rs", "scrub_feedback_fail_closed(text, sensitive,"),
        ("rust/crates/fw-cli/src/diagnostics.rs", "feedback_scrub::scrub_feedback_fail_closed("),
        ("rust/crates/fw-daemon/src/export_import_routes.rs", "redact::serialize_diagnostics_json_fail_closed("),
        ("rust/crates/fw-daemon/src/subprocess_runner/runner.rs", "log_sanitizer: LineSanitizer::with_exact_secrets("),
        ("rust/crates/fw-daemon/src/subprocess_runner/redaction.rs", "self.exact.feed("),
        ("rust/crates/fw-hooks/src/output_spill.rs", "write_spill_file_exclusive(&dir, &redacted)"),
        ("rust/crates/fw-hooks/src/usage_hook.rs", "output_spill::spill_if_oversized("),
        ("rust/crates/fw-hooks/src/rag_inject.rs", "output_spill::spill_hook_envelope_context("),
        ("rust/crates/fw-hooks/src/lesson_prompt_inject.rs", "output_spill::spill_hook_envelope_context("),
        ("rust/crates/fw-hooks/src/main.rs", "output_spill::spill_hook_envelope_context("),
    ))
    return (
        f"**Redaction hardening & hook output spill** \u00b7 {status}. "
        "Diagnostics export and feedback scrubbing fail closed with `[REDACTED_UNAVAILABLE]` on redaction or serialization failure. "
        "Labelled field dumps (`field password: CONCEALED = ...`, `db field ...`), exact-value streaming secrets on delegated subprocess output, "
        "and URL `sk-` path slug filtering share [fw-core redact](../rust/crates/fw-core/src/redact.rs). "
        "Hook `additionalContext` above `hooks.output_spill.max_chars` (default 10,000) is redacted before "
        "[output_spill](../rust/crates/fw-hooks/src/output_spill.rs) writes it for "
        "`usage_hook`, `rag_inject`, `lesson_prompt_inject`, and `auto_refill`. "
        "Spill files use exclusive creation. Unix requests owner-only mode `0600` and `O_NOFOLLOW`. "
        "Windows uses `FILE_FLAG_OPEN_REPARSE_POINT` for no-follow creation and inherits permissions "
        "without enforcing an owner-only DACL."
    )
