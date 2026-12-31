# Pinned packs and engine checksums

Orbis can record where a pack came from and notice when its content changes. It does not download anything to do this.

## Pin a pack

A pack can carry an optional `source`.

```json
{
  "source": {
    "repo": "https://github.com/owner/repo",
    "sha": "0123456789abcdef0123456789abcdef01234567",
    "subdir": "packs/review"
  }
}
```

`sha` is a full 40-character lowercase commit ID. `subdir` is optional and can hold printable ASCII only. The daemon adds `content_sha256`, a digest of the pack without its `source`, `enabled`, `built_in` and waivers.

The panel shows these packs as **Pinned (not fetched)**. A pin shows that the content is the same as when it was imported. It does not show that the repository contains it.

| Situation | Result |
| --- | --- |
| New content is saved under the same pin | 409 `pin_content_changed`. Update the commit ID with the content. |
| `content_sha256` does not match the content, and no pin is saved for the pack | 409 `pin_content_changed`. |
| `content_sha256` does not match the content, and the pack is already pinned. With a new commit ID, the last saved digest is also accepted | 400 `content_digest_mismatch`. |
| The stored pack no longer matches its digest | The pack is marked `modified` and left out of the loop prompt. |

Older Orbis versions reject a pack store that contains `source` or `waivers`. Remove those fields before you go back to an older version.

## Scan and waivers

Each pack asset, and the `name`, `domain` and `description` shown in loop prompts, is checked for common threats when the pack is saved. Connector targets, engine names and workflow presets are not checked.

| Finding | Local pack | Pinned pack |
| --- | --- | --- |
| Critical, or an incomplete scan | Blocked. Change the content. | Blocked. Change the content. |
| High | Shown | Blocked until waived |
| Medium or low | Shown | Shown |

A blocked pack returns 422 `pack_scan_blocked` with the rule and the asset and line, or the field. Matched text is never returned.

A pack saved before this check existed may be blocked too. It stays in the list, marked `blocked`, and is left out of the loop prompt. You can still turn it off without changing its content.

`PUT /v1/packs/{id}/waivers` replaces the waivers of a saved pack. Each waiver names one rule on one line of one `asset` or `field`, the digest of that text (`asset_sha256`) and a reason. A field counts as one line. An edit to the text ends its waivers. Critical findings and incomplete scans cannot be waived. Waivers of a removed pack return 409 `pack_removed`, and those of a `modified` pack return 409 `pin_content_changed`.

To use a pinned pack that needs a waiver, import it without `source`, add the waiver, then save it again with `source`. Exports leave waivers out, and imports that contain them return 400 `waivers_not_importable`.

## Removed packs

`GET` and `POST /v1/pack-removals` list and add packs that must not be used. `DELETE /v1/pack-removals/{id}` removes a local entry. Entries shipped with Orbis cannot be deleted.

- `id_only` matches the pack ID.
- `id_or_repo` also matches any pack pinned to the same repository.

A match blocks saving with 409 `pack_removed` and keeps the pack out of the loop prompt. If the local list cannot be read, pack changes return 503 `pack_removals_unavailable` and custom packs are not used until `pack-removals.json` is repaired. Built-in packs keep working.

## Check an engine binary

`POST /v1/cores/verify` accepts an optional `expected_sha256` next to `endpoint`.

```json
{"endpoint": "C:/tools/my-core.exe", "expected_sha256": "<64 lowercase hex characters>"}
```

The result gains a `sha256` check. When it fails, `reason` is `mismatch`, `too_large` (over 512 MiB) or `unreadable`. Unix sockets have no binary to hash and return 400 `digest_needs_binary`.
