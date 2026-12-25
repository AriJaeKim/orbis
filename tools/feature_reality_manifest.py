"""Validated manifest gap overrides and scope advisories for feature_reality."""
from pathlib import Path
import re

from tools import generate_architecture_map as atlas

ROOT = atlas.ROOT
LIVE, BUILT, PARTIAL, DEAD = ("Live & Wired", "Built / Unwired", "Partially Wired / Drifted", "Dead / Legacy")
ADVISORY_CLASSES = ("Built / Unwired", "Partially Wired / Drifted", "Dead / Legacy")


def _validate_entry(entry, allowed_statuses, registered, sources, kind):
    surface, status, names = entry["surface"], entry["status"], entry["items"]
    note, path = entry["note"], entry["source"]
    if (status not in allowed_statuses or not names or not note.strip()
            or any(char in note for char in "|\n\r[]<>`") or Path(path).is_absolute() or ".." in Path(path).parts
            or not re.fullmatch(r"[\w./-]+", path) or not (ROOT / path).is_file()
            or not (ROOT / path).resolve().is_relative_to(ROOT)
            or ("route" in entry and entry["route"] not in registered)):
        raise ValueError(f"Invalid reality {kind}: {entry}")
    if path not in sources:
        sources[path] = atlas.read(ROOT / path)
    token = entry.get("source_token", entry.get("route"))
    if not isinstance(token, str) or not token.strip() or token not in sources[path]:
        raise ValueError(f"Missing or stale reality evidence in {path}: {token!r}")
    return surface, status, names, path, note


def apply_gaps(matrix, gaps, registered, bindings=()):
    changes, evidence, sources = {}, {}, {}
    for gap in gaps:
        surface, status, names, path, note = _validate_entry(
            gap, (BUILT, PARTIAL, DEAD), registered, sources, "gap")
        for name in names:
            if name not in matrix.get(surface, {}) or (surface, name) in changes:
                raise ValueError(f"Stale or duplicate reality override: {surface} / {name}")
            # Losing a mount or handler must remain visible even for a known gap.
            current = matrix[surface][name]
            if current == status:
                raise ValueError(f"No-effect reality override: {surface} / {name}")
            untracked_setting = surface == "Settings groups" and name not in bindings
            applies = status == DEAD or current == LIVE or (untracked_setting and current == BUILT)
            changes[surface, name] = status if applies else current
        evidence.setdefault((surface, status, path, note), []).extend(names)
    for (surface, name), status in changes.items():
        matrix[surface][name] = status
    rows = []
    for (surface, _, path, note), names in evidence.items():
        affected = atlas.codes(n.lstrip("/") for n in names) if len(names) <= 6 else f"{len(names)} entries"
        rows.append([surface, affected, f"[{Path(path).name}](../{path}) · {note}"])
    return rows


def apply_advisories(matrix, advisories, registered):
    """Validate source-backed scope/local-only advisories without altering ratchet debt."""
    seen, evidence, sources = set(), {}, {}
    for entry in advisories:
        surface, status, names, path, note = _validate_entry(
            entry, ADVISORY_CLASSES, registered, sources, "advisory")
        for name in names:
            if name not in matrix.get(surface, {}) or (surface, name) in seen:
                raise ValueError(f"Stale or duplicate reality advisory: {surface} / {name}")
            if matrix[surface][name] != LIVE:
                raise ValueError(
                    f"Conflicting or non-live reality advisory: {surface} / {name} ({matrix[surface][name]})"
                )
            seen.add((surface, name))
        evidence.setdefault((surface, status, path, note), []).extend(names)
    rows = []
    for (surface, status, path, note), names in evidence.items():
        affected = atlas.codes(n.lstrip("/") for n in names) if len(names) <= 6 else f"{len(names)} entries"
        rows.append([surface, affected, status, f"[{Path(path).name}](../{path}) · {note}"])
    return rows
