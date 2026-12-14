"""Manifest parsing and file integrity checks."""
from __future__ import annotations
import hashlib
from pathlib import Path
from typing import Any
from .doctor_common import (HEX64_RE, redact_text, _read_json_file)


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _parse_manifest_entries(data: Any) -> tuple[list[tuple[str, str]] | None, str | None]:
    """Validate rollback manifest JSON schema and extract (backup_path, sha256) pairs."""
    if not isinstance(data, dict):
        return None, "invalid_schema: manifest root must be a JSON object"

    if "schema_version" in data:
        sv = data["schema_version"]
        if isinstance(sv, bool) or not isinstance(sv, int) or sv < 1:
            return None, "invalid_schema: schema_version must be a positive integer"

    files = data.get("files")
    if files is None:
        return None, "invalid_schema: missing required 'files' field"

    entries: list[tuple[str, str]] = []
    if isinstance(files, list):
        if not files:
            return None, "invalid_schema: 'files' list must not be empty"
        for idx, item in enumerate(files):
            if not isinstance(item, dict):
                return None, f"invalid_schema: files[{idx}] must be an object"
            raw_path = item.get("backup_path", item.get("path"))
            raw_sha = item.get("sha256")
            if not isinstance(raw_path, str) or not raw_path.strip():
                return None, f"invalid_schema: files[{idx}] missing valid backup_path/path"
            if not isinstance(raw_sha, str) or not HEX64_RE.fullmatch(raw_sha.strip()):
                return None, f"invalid_schema: files[{idx}] missing valid 64-hex sha256"
            entries.append((raw_path.strip(), raw_sha.strip().lower()))
    elif isinstance(files, dict):
        if not files:
            return None, "invalid_schema: 'files' object must not be empty"
        for raw_path, spec in sorted(files.items(), key=lambda kv: str(kv[0])):
            if not isinstance(raw_path, str) or not raw_path.strip():
                return None, "invalid_schema: empty path key in 'files'"
            if isinstance(spec, str):
                raw_sha = spec
            elif isinstance(spec, dict):
                raw_sha = spec.get("sha256")
            else:
                return None, f"invalid_schema: invalid entry for {raw_path!r}"
            if not isinstance(raw_sha, str) or not HEX64_RE.fullmatch(raw_sha.strip()):
                return None, f"invalid_schema: invalid 64-hex sha256 for {raw_path!r}"
            entries.append((raw_path.strip(), raw_sha.strip().lower()))
    else:
        return None, "invalid_schema: 'files' must be a list or object"

    entries.sort(key=lambda pair: pair[0])
    return entries, None


def check_manifest(manifest_path: Path | None) -> dict[str, Any]:
    """Optionally validate rollback manifest JSON schema and backup SHA-256 digests."""
    if manifest_path is None:
        return {
            "status": "skipped",
            "path": None,
            "reason": "not_requested",
            "verified_count": 0,
            "total_count": 0,
            "entries": [],
        }

    data, err = _read_json_file(manifest_path)
    if err is not None:
        return {
            "status": "fail",
            "path": str(manifest_path),
            "reason": err,
            "verified_count": 0,
            "total_count": 0,
            "entries": [],
        }

    parsed, schema_err = _parse_manifest_entries(data)
    if schema_err is not None or parsed is None:
        return {
            "status": "fail",
            "path": str(manifest_path),
            "reason": schema_err or "invalid_schema",
            "verified_count": 0,
            "total_count": 0,
            "entries": [],
        }

    base_dir = manifest_path.resolve().parent
    checked: list[dict[str, Any]] = []
    verified_count = 0
    all_ok = True

    for raw_path, expected_sha in parsed:
        candidate = Path(raw_path).expanduser()
        if not candidate.is_absolute():
            candidate = base_dir / candidate

        if not candidate.exists():
            all_ok = False
            checked.append(
                {
                    "path": raw_path,
                    "expected_sha256": expected_sha,
                    "actual_sha256": None,
                    "ok": False,
                    "reason": "missing_backup_file",
                }
            )
            continue

        if not candidate.is_file():
            all_ok = False
            checked.append(
                {
                    "path": raw_path,
                    "expected_sha256": expected_sha,
                    "actual_sha256": None,
                    "ok": False,
                    "reason": "not_a_file",
                }
            )
            continue

        try:
            actual_sha = _sha256_file(candidate)
        except OSError as exc:
            all_ok = False
            checked.append(
                {
                    "path": raw_path,
                    "expected_sha256": expected_sha,
                    "actual_sha256": None,
                    "ok": False,
                    "reason": redact_text(f"read_error: {exc}"),
                }
            )
            continue

        if actual_sha == expected_sha:
            verified_count += 1
            checked.append(
                {
                    "path": raw_path,
                    "expected_sha256": expected_sha,
                    "actual_sha256": actual_sha,
                    "ok": True,
                    "reason": None,
                }
            )
        else:
            all_ok = False
            checked.append(
                {
                    "path": raw_path,
                    "expected_sha256": expected_sha,
                    "actual_sha256": actual_sha,
                    "ok": False,
                    "reason": "sha256_mismatch",
                }
            )

    return {
        "status": "pass" if all_ok else "fail",
        "path": str(manifest_path),
        "reason": None if all_ok else "manifest_verification_failed",
        "verified_count": verified_count,
        "total_count": len(parsed),
        "entries": checked,
    }
