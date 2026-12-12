# Custom Core v1

Fetch GET /v1/cores/template for the current schema and working examples.
Generate one JSON object matching the supplied schema. Return JSON alone.
Use a fresh user- slug. Leave Automatic targets empty. Never include secrets.
Paste into Settings > Engine > User Cores or POST to /v1/cores.
A trigger limits execution to matching tasks. Local-only takes precedence over target preferences.
Evidence checks answer format, not the truth of the supplied evidence.
Scheduled tasks cannot launch registered command harnesses.
