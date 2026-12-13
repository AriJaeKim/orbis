"""Receipt identity and sidecar binding rules."""
import hashlib
from .receipt_input import (SIDECAR_SCHEMA_VERSION, FULL_SHA, HEX, DIGEST, MIN_HEAD_PREFIX,
    IDENTITY_KEYS, BINDING_DEFAULTS, InputError, _valid_repo, _valid_slot, _valid_sha_prefix)
from .receipt_scope import (required_suite_scope, _valid_required_scope)


# ---------------------------------------------------------------- receipt binding

def receipt_digest(data):
    """The content digest a sidecar records for the receipt bytes it describes."""
    return hashlib.sha256(data).hexdigest()


def binding_options(gate_queue_config):
    """gate_queue.receipt_binding merged over BINDING_DEFAULTS; ValueError names a malformed setting."""
    if gate_queue_config is not None and not isinstance(gate_queue_config, dict):
        raise ValueError("workflow_rules.gate_queue must be an object")
    raw = (gate_queue_config or {}).get("receipt_binding", {})
    if not isinstance(raw, dict):
        raise ValueError("workflow_rules.gate_queue.receipt_binding must be an object")
    options = dict(BINDING_DEFAULTS)
    for key in BINDING_DEFAULTS:
        if key in raw:
            if type(raw[key]) is not bool:
                raise ValueError("workflow_rules.gate_queue.receipt_binding.%s must be true or false" % key)
            options[key] = raw[key]
    return options


def build_sidecar(inspected, *, repo, pr, pr_head, tested_base, tested_merge, slot, suite):
    """The versioned sidecar for a complete receipt inspected with include_digest. The legacy inspect_gate fields
    stay as they were, so older readers keep working, and the identity fields are added beside them."""
    doc = {key: value for key, value in inspected.items() if key not in ("suite_totals", "receipt_sha256")}
    doc.update(schema_version=SIDECAR_SCHEMA_VERSION, repo=repo, pr=pr, pr_head=pr_head.lower(),
               tested_base=tested_base.lower(), tested_merge=tested_merge.lower(), slot=slot,
               required_suite_scope=required_suite_scope(suite), receipt_sha256=inspected["receipt_sha256"])
    return doc


def _identity(doc):
    """The identity fields of a versioned sidecar; InputError for a malformed one or an unknown version."""
    version = doc.get("schema_version")
    if type(version) is not int or version < 1:
        raise InputError("invalid_sidecar")
    if version != SIDECAR_SCHEMA_VERSION:
        raise InputError("unsupported_sidecar_version")
    if (not _valid_repo(doc.get("repo"))
            or type(doc.get("pr")) is not int or doc["pr"] <= 0
            or any(not isinstance(doc.get(key), str) or not FULL_SHA.fullmatch(doc[key])
                   for key in ("pr_head", "tested_base", "tested_merge"))
            or not _valid_slot(doc.get("slot"))
            or not _valid_required_scope(doc.get("required_suite_scope"))
            or not isinstance(doc.get("receipt_sha256"), str) or not DIGEST.fullmatch(doc["receipt_sha256"])):
        raise InputError("invalid_sidecar")
    return {key: doc[key] for key in IDENTITY_KEYS}


def sha_matches(full, expected):
    """A full expected SHA must equal `full`; an abbreviated one (MIN_HEAD_PREFIX hex or more) must prefix it."""
    if not isinstance(full, str) or not _valid_sha_prefix(expected):
        return False
    expected = expected.lower()
    if FULL_SHA.fullmatch(expected):
        return full == expected
    return len(expected) >= MIN_HEAD_PREFIX and bool(HEX.fullmatch(expected)) and full.startswith(expected)


def _bound(ok, provenance=None, reason=None, identity=None, totals=None, suite_scope=None):
    return {"ok": ok, "provenance": provenance, "reason": reason, "identity": identity,
            "suite_totals": totals, "suite_scope": suite_scope}
