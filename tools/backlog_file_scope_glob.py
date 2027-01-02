"""Glob syntax, glob matching, and hub-lock coverage for backlog file_scope."""
from functools import lru_cache
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
if not __package__:
    sys.path.insert(0, str(ROOT))
from tools import predict_wave_conflicts as pwc

GLOB_CHARS = frozenset("*?[{")
GLOB_CLOSERS = {"[": "]", "{": "}"}
EMPTY_CLASS_BODIES = frozenset({"", "!", "^"})


class FailClosedError(ValueError):
    """Raised on invalid JSON, schema errors, path escapes, or failed git probes."""


def has_glob(path):
    return any(ch in GLOB_CHARS for ch in path)


def is_whole_repo_wildcard(norm):
    """True for patterns with no literal text, which reserve the entire repository."""
    return norm == "." or all(set(segment) <= {"*", "?"} for segment in norm.split("/"))


def validate_glob_syntax(pattern):
    """Check brackets and braces one path segment at a time; neither may span '/' or nest."""
    if "***" in pattern:
        raise FailClosedError(f"invalid glob syntax: {pattern!r}")
    for segment in pattern.split("/"):
        idx = 0
        while idx < len(segment):
            ch = segment[idx]
            if ch in "]}":
                raise FailClosedError(f"unmatched {ch!r} in glob: {pattern!r}")
            if ch in GLOB_CLOSERS:
                end = segment.find(GLOB_CLOSERS[ch], idx + 1)
                if end == -1:
                    raise FailClosedError(f"unclosed bracket or brace in glob: {pattern!r}")
                body = segment[idx + 1:end]
                if "[" in body or "{" in body or (ch == "{" and "]" in body):
                    raise FailClosedError(f"nested bracket or brace in glob: {pattern!r}")
                if ch == "[" and body in EMPTY_CLASS_BODIES:
                    raise FailClosedError(f"empty character class in glob: {pattern!r}")
                idx = end
            idx += 1


def safe_match_key(path):
    try:
        return pwc.normalized(path).lower()
    except ValueError:
        return None


@lru_cache(maxsize=512)
def segment_regex(pattern):
    out = ["^"]
    i, n = 0, len(pattern)
    while i < n:
        ch = pattern[i]
        if ch == "*":
            out.append(".*")
        elif ch == "?":
            out.append(".")
        elif ch in GLOB_CLOSERS:
            end = pattern.find(GLOB_CLOSERS[ch], i + 1)
            body = pattern[i + 1:end]
            # A missing closer would rewind the scan and loop forever.
            if end == -1 or (ch == "[" and body in EMPTY_CLASS_BODIES):
                raise FailClosedError(f"invalid glob segment: {pattern!r}")
            if ch == "[":
                prefix = "^" if body.startswith(("!", "^")) else ""
                out.append(f"[{prefix}{re.escape(body[1:] if prefix else body)}]")
            else:
                out.append(f"(?:{'|'.join(re.escape(part) for part in body.split(','))})")
            i = end
        else:
            out.append(re.escape(ch))
        i += 1
    out.append("$")
    return re.compile("".join(out), re.I)


def glob_match(pattern, candidate):
    p_key, c_key = safe_match_key(pattern), safe_match_key(candidate)
    if not p_key or not c_key:
        return False
    p_segs, c_segs = p_key.split("/"), c_key.split("/")
    prev = [True] + [False] * len(c_segs)
    for seg in p_segs:
        curr = [False] * (len(c_segs) + 1)
        if seg == "**":
            curr[0] = prev[0]
            for j in range(1, len(c_segs) + 1):
                curr[j] = prev[j] or curr[j - 1]
        else:
            matcher = segment_regex(seg)
            for j in range(1, len(c_segs) + 1):
                curr[j] = prev[j - 1] and bool(matcher.fullmatch(c_segs[j - 1]))
        prev = curr
    return prev[len(c_segs)]


def reaches_subtree(entry, root_segments):
    """True when entry can name the subtree root, an ancestor of it, or something under it."""
    for segment, wanted in zip(entry.split("/"), root_segments):
        if segment == "**":
            return True
        if not segment_regex(segment).fullmatch(wanted):
            return False
    return True


def item_hub_locks(scope, policy):
    hubs = set()
    subtrees = [rule for kind, rule in policy.rules if kind == "implicit_hub_locks" and rule.endswith("/**")]
    for entry in scope:
        low = entry.lower()
        if not has_glob(entry) and policy.classify(entry) == "implicit_hub_locks":
            hubs.add(policy.declared_literals.get(low, entry))
        entry_prefix = entry.rstrip("/").lower() + "/"
        for hub in policy.concrete_hubs:
            if glob_match(entry, hub) or (not has_glob(entry) and hub.lower().startswith(entry_prefix)):
                hubs.add(hub)
        for rule in subtrees:
            root = rule.removesuffix("/**")
            if low.startswith(root + "/"):
                if has_glob(entry):
                    hubs.add(entry)  # a narrower glob locks only what it can match
            elif reaches_subtree(low, root.split("/")):
                hubs.add(rule)
    return sorted(hubs)


def shared_hub_locks(left, right):
    """Locks held by both sides; a glob lock also covers each narrower lock it matches."""
    def covered(hub, locks):
        return any(
            hub.lower() == lock.lower() or (has_glob(lock) and glob_match(lock, hub)) for lock in locks
        )

    return {hub for hub in left if covered(hub, right)} | {hub for hub in right if covered(hub, left)}
