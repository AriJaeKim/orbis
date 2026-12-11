# Synthetic screen-reading fallback boundary

This is an experimental, provider-neutral parsing contract for synthetic text
fixtures only. It does not capture a screen, run OCR, store images or text, use
credentials, change permissions, or connect to an application or policy.
Actual screen reading and integration require separate approval and review.

The pure parser accepts one isolated ASCII percentage with optional ASCII spaces
only (no line breaks, tabs or other control characters) and an explicit caller
assertion that it represents either used or remaining capacity. It converts
remaining to used. Missing semantics, ambiguous text, multiple values, invalid
numbers and values outside 0–100 yield unknown, never zero by default. It
returns neither input text nor inferred identity, account, meter, window, reset,
time, model or token counts. A numeric result is only an unverified candidate;
it has unknown confidence and is not a fresh observation or an admission signal.

Before any real source can use this boundary, a separate reviewed design must
establish source and account identity, selected region, clear used/remaining and
window semantics, capture and receipt times, freshness and expiration, ambiguity
handling, consent, privacy, failure behavior, and user-visible controls. No
caller may fill these unknowns from assumptions or treat this candidate as a
verified provider reading.
