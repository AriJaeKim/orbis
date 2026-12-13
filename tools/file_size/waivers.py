"""Append-only waiver journals. Active values are copies of the last grant."""
from datetime import datetime, timedelta, timezone
from .constants import require

MAX_ALLOWANCE = 50
INITIAL_TERM = timedelta(days=14)
TOTAL_TERM = timedelta(days=28)
FRESHNESS = timedelta(hours=24)
SKEW = timedelta(minutes=5)
RATCHET = {"kind", "pre_waiver_ceiling"}
GRANT = RATCHET | {"original_issued_at", "issued_at", "expires_at", "allowance"}


def timestamp(value):
    stamp = datetime.fromisoformat(value)
    require(stamp.tzinfo is not None, "waiver requires timezone")
    return stamp.astimezone(timezone.utc)


def minimum(history, default):
    return min([default, *(e["pre_waiver_ceiling"] for e in history)])


def grants(history):
    return [e for e in history if e["kind"] != "ratchet"]


def validate_history(history):
    original = None
    previous = None
    for event in history:
        kind = event["kind"]
        ceiling = event["pre_waiver_ceiling"]
        require(type(ceiling) is int and ceiling >= 0, "invalid waiver ceiling")
        if kind == "ratchet":
            require(set(event) == RATCHET and original, "invalid ratchet")
            continue
        require(set(event) == GRANT and kind in {"issue", "renew"}, "invalid waiver event")
        require(type(event["allowance"]) is int and 0 < event["allowance"] <= MAX_ALLOWANCE,
                "invalid allowance")
        if kind == "issue":
            require(not previous, "second initial waiver")
            original = event["issued_at"]
            limit = INITIAL_TERM
        else:
            require(previous == "issue", "renewal requires one previous issue")
            limit = TOTAL_TERM
        require(event["original_issued_at"] == original, "changed original issuance")
        start = timestamp(event["issued_at"])
        expires = timestamp(event["expires_at"])
        require(timestamp(original) <= start < expires <= timestamp(original) + limit, "invalid term")
        previous = kind


def allowance(active, now):
    return active["allowance"] if active and timestamp(active["expires_at"]) > now else 0


def retired_import(old, new, source):
    """Only append the outstanding main events. Retirement grants no allowance."""
    validate_history(new)
    missing = [event for event in source if event not in old]
    events = iter(new)
    return bool(missing and new == old + missing and all(event in events for event in source))


def transition(old, new, before, active, source, ceiling, lines, tip, now, eligible):
    require(new[:len(old)] == old, "waiver history erased")
    validate_history(new)
    additions = new[len(old):]
    prior = minimum(old, ceiling)
    target = min(prior, lines)
    imported = [e for e in source if e not in old]
    bundle = bool(imported and additions[:len(imported)] == imported)
    local = additions[len(imported):] if bundle else additions
    if bundle:
        require(eligible, "hotfix waiver requires strict baseline")
        if any(e["pre_waiver_ceiling"] > target for e in imported):
            require(local == [{"kind": "ratchet", "pre_waiver_ceiling": target}],
                    "hotfix import needs compensating ratchet")
    require(len(local) <= 1, "only one local waiver event per PR")
    if local:
        event = local[0]
        kind = event["kind"]
        if kind == "ratchet":
            require(event["pre_waiver_ceiling"] == target, "incorrect ratchet")
            require(bundle or old and target < minimum(old, float("inf")), "unnecessary ratchet")
        else:
            require(eligible and active == event, "waiver requires active strict entry")
            issued = timestamp(event["issued_at"])
            require(now - FRESHNESS <= issued <= now + SKEW and timestamp(event["expires_at"]) > now,
                    "stale issuance or expired waiver")
            if kind == "issue":
                require(lines > ceiling, "unnecessary initial waiver")
            else:
                require(grants(old), "renewal must be a separate PR")
            require(event["pre_waiver_ceiling"] == target, "wrong pre-waiver ceiling")
    if active is not None:
        require(eligible and grants(new) and active == grants(new)[-1], "invalid active waiver")
        require(active == before or active in additions, "reactivated waiver")
    elif before:
        require(lines <= ceiling or lines < tip, "premature revocation")
    if eligible and new:
        require(minimum(new, float("inf")) <= target, "missing downward ratchet")
    return allowance(active, now)
