"""Source-verified catalog notes for security and redaction capabilities."""


def redaction_and_spill(wiring_status):
    status = wiring_status((
        ("rust/crates/fw-core/src/redact/fail_closed.rs", "pub const REDACTED_UNAVAILABLE"),
        ("rust/crates/fw-core/src/redact/field_dumps.rs", "pub fn redact_labelled_fields"),
        ("rust/crates/fw-core/src/redact/exact_stream.rs", "pub struct ExactValueStreamScrubber"),
        ("rust/crates/fw-core/src/redact/url_filter.rs", "pub fn url_carries_secret"),
        ("rust/crates/fw-core/src/diagnostics.rs", "scrub_diagnostics_text_fail_closed"),
        ("rust/crates/fw-daemon/src/export_import_routes.rs", "serialize_diagnostics_json_fail_closed"),
        ("rust/crates/fw-daemon/src/subprocess_runner/redaction.rs", "ExactValueStreamScrubber"),
        ("rust/crates/fw-hooks/src/output_spill.rs", "pub fn spill_hook_envelope_context"),
        ("rust/crates/fw-hooks/src/usage_hook.rs", "output_spill::spill_if_oversized"),
        ("rust/crates/fw-hooks/src/rag_inject.rs", "output_spill::spill_hook_envelope_context"),
        ("rust/crates/fw-hooks/src/lesson_prompt_inject.rs", "output_spill::spill_hook_envelope_context"),
        ("rust/crates/fw-hooks/src/main.rs", "output_spill::spill_hook_envelope_context"),
    ))
    return (
        f"**Redaction hardening & hook output spill** \u00b7 {status}. "
        "Diagnostics export and feedback scrubbing fail closed with `[REDACTED_UNAVAILABLE]` on redaction or serialization failure. "
        "Labelled field dumps (`field password: CONCEALED = ...`, `db field ...`), exact-value streaming secrets on delegated subprocess output, "
        "and URL `sk-` path slug filtering share [fw-core redact](../rust/crates/fw-core/src/redact.rs). "
        "Hook `additionalContext` above `hooks.output_spill.max_chars` (default 10,000) redacts before writing to owner-only, "
        "symlink-refusing spill files in [output_spill](../rust/crates/fw-hooks/src/output_spill.rs) across "
        "`usage_hook`, `rag_inject`, `lesson_prompt_inject`, and `auto_refill`."
    )
