# Catalog Overrides

Optional JSON files (`*.json`) placed in this directory override the `status` or
`summary` of an existing entry defined in `docs/catalog/domains/*.json`.

## Format

Files are loaded in lexicographical filename order. Every JSON object must have
sorted keys:

```json
{
  "overrides": [
    {
      "id": "existing-entry-id",
      "reason": "Why this override is temporarily needed.",
      "status": "Partially Wired / Drifted"
    }
  ],
  "schema_version": 1
}
```

Each override must reference an existing entry `id`, must not duplicate another
override's `id`, and must use a valid status (`Live & Wired`,
`Built / Unwired`, `Partially Wired / Drifted`, or `Dead / Legacy`).
