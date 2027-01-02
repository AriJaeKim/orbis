"""Shared filesystem, policy, repository-index, and inference helpers for backlog file_scope."""
from dataclasses import dataclass
from functools import lru_cache
import json
import os
from pathlib import Path
import posixpath
import re
import stat
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
if not __package__:
    sys.path.insert(0, str(ROOT))
from tools import predict_wave_conflicts as pwc

MAX_JSON_BYTES = 16 * 1024 * 1024
MAX_SCOPE_PATHS = 64
MAX_PATH_BYTES = 512
SKIP_REPO_DIRS = frozenset({".git", "__pycache__", "node_modules", "target"})
GLOB_CHARS = frozenset("*?[{")
SOURCE_EXTS = frozenset({
    ".bat", ".cjs", ".cmd", ".css", ".cts", ".html", ".java", ".js", ".json",
    ".jsx", ".kt", ".lock", ".md", ".mjs", ".mts", ".ps1", ".py", ".rs", ".sh",
    ".sql", ".swift", ".toml", ".ts", ".tsx", ".xml", ".yaml", ".yml",
})
URL_RE = re.compile(r"\b(?:https?|file|wss?)://\S+", re.I)
BACKTICK_RE = re.compile(r"`([^`\r\n]+)`")
DOTTED_MOD_RE = re.compile(r"\b((?:tools|tests)(?:\.[A-Za-z_][A-Za-z0-9_]*)+)\b")
TOKEN_RE = re.compile(r"[A-Za-z0-9_.*?\[{\]}\\/-]+")


class FailClosedError(ValueError):
    """Raised on invalid JSON, schema errors, path escapes, or failed git probes."""


@dataclass(frozen=True)
class PolicyModel:
    rules: tuple
    declared_literals: dict
    declared_globs: frozenset
    concrete_hubs: tuple

    def classify(self, path):
        norm = safe_match_key(path)
        if norm is None:
            return "hard_source"
        for kind, pattern in self.rules:
            if glob_match(pattern, norm):
                return kind
        return "hard_source"


@dataclass(frozen=True)
class RepoIndex:
    root: Path
    files: frozenset
    files_lower: dict
    dirs: frozenset
    dirs_lower: dict
    unique_basenames: dict
    unique_suffixes: dict
    crates: dict
    escaped_symlinks: frozenset


def is_unc_or_control(raw):
    return not raw or any(ord(ch) < 32 for ch in raw) or raw.startswith(("\\\\", "//"))


def is_reparse_or_symlink(path):
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        return False
    except OSError as exc:
        raise FailClosedError(f"cannot stat {path}: {exc}") from exc
    if stat.S_ISLNK(st.st_mode):
        return True
    reparse_flag = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0)
    return bool(getattr(st, "st_file_attributes", 0) & reparse_flag)


def validate_fs_path(path, *, allow_missing_leaf=False):
    raw = str(path)
    if is_unc_or_control(raw):
        raise FailClosedError(f"unsafe filesystem path: {raw!r}")
    candidate = Path(path)
    if not candidate.is_absolute():
        candidate = Path.cwd() / candidate
    chain = [candidate, *candidate.parents]
    skip_leaf = allow_missing_leaf and not is_reparse_or_symlink(candidate) and not candidate.exists()
    for entry in chain[1 if skip_leaf else 0:]:
        if is_reparse_or_symlink(entry):
            raise FailClosedError(f"symlink or reparse point rejected: {entry}")
    return candidate.resolve()


def reject_json_constant(token):
    raise FailClosedError(f"non-standard JSON constant rejected: {token}")


def read_json_strict(path):
    resolved = validate_fs_path(path)
    if not resolved.is_file():
        raise FailClosedError(f"JSON file not found: {path}")
    try:
        if resolved.stat().st_size > MAX_JSON_BYTES:
            raise FailClosedError(f"JSON file exceeds {MAX_JSON_BYTES} bytes: {path}")
        raw = resolved.read_bytes()
    except OSError as exc:
        raise FailClosedError(f"failed reading {path}: {exc}") from exc
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise FailClosedError(f"invalid UTF-8 in {path}: {exc}") from exc
    try:
        return json.loads(text, object_pairs_hook=pwc.unique_object, parse_constant=reject_json_constant)
    except ValueError as exc:
        raise FailClosedError(f"invalid JSON in {path}: {exc}") from exc


def atomic_write_utf8(path, payload):
    target = validate_fs_path(path, allow_missing_leaf=True)
    if not target.parent.is_dir():
        raise FailClosedError(f"parent directory does not exist: {target.parent}")
    encoded = (json.dumps(payload, indent=2, ensure_ascii=False) + "\n").encode("utf-8")
    if target.is_file() and target.read_bytes() == encoded:
        return False
    tmp_path = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="wb", dir=target.parent, prefix=f".{target.name}.", suffix=".tmp", delete=False
        ) as handle:
            tmp_path = Path(handle.name)
            handle.write(encoded)
            handle.flush()
            os.fsync(handle.fileno())
        if is_reparse_or_symlink(target):
            raise FailClosedError(f"refusing to overwrite symlink: {target}")
        os.replace(tmp_path, target)
    except BaseException:
        if tmp_path is not None:
            tmp_path.unlink(missing_ok=True)
        raise
    return True


def has_glob(path):
    return any(ch in GLOB_CHARS for ch in path)


def validate_glob_syntax(pattern):
    if "***" in pattern or "[]" in pattern:
        raise FailClosedError(f"invalid glob syntax: {pattern!r}")
    bracket = brace = 0
    for ch in pattern:
        if ch == "[":
            bracket += 1
        elif ch == "]" and bracket > 0:
            bracket -= 1
        elif ch == "{" and not bracket:
            brace += 1
        elif ch == "}" and not bracket:
            brace -= 1
            if brace < 0:
                raise FailClosedError(f"unbalanced brace in glob: {pattern!r}")
    if bracket != 0 or brace != 0:
        raise FailClosedError(f"unclosed bracket or brace in glob: {pattern!r}")


def normalize_scope_entry(raw):
    if not isinstance(raw, str) or len(raw.encode("utf-8")) > MAX_PATH_BYTES:
        raise FailClosedError(f"invalid file_scope entry: {raw!r}")
    try:
        norm = pwc.normalized(raw)
    except ValueError as exc:
        raise FailClosedError(str(exc)) from exc
    if norm in {".", "**"}:
        raise FailClosedError(f"whole-repository wildcard rejected: {raw!r}")
    if has_glob(norm):
        validate_glob_syntax(norm)
    return norm


def normalize_scope_list(raw_scope):
    if not isinstance(raw_scope, list) or len(raw_scope) > MAX_SCOPE_PATHS:
        raise FailClosedError("file_scope must be a list of at most 64 paths")
    result, seen = [], set()
    for item in raw_scope:
        norm = normalize_scope_entry(item)
        key = norm.lower()
        if key not in seen:
            seen.add(key)
            result.append(norm)
    return result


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
        elif ch == "[":
            end = pattern.find("]", i + 1)
            body = pattern[i + 1:end]
            prefix = "^" if body.startswith(("!", "^")) else ""
            out.append(f"[{prefix}{re.escape(body[1:] if prefix else body)}]")
            i = end
        elif ch == "{":
            end = pattern.find("}", i + 1)
            alts = "|".join(re.escape(part) for part in pattern[i + 1:end].split(","))
            out.append(f"(?:{alts})")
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


def load_conflict_policy(policy_path):
    data = read_json_strict(policy_path)
    default_cls = data.get("default_class", "hard_source") if isinstance(data, dict) else None
    if not isinstance(data, dict) or data.get("version") != 1 or default_cls not in ("", "hard_source"):
        raise FailClosedError(f"unsupported conflict policy in {policy_path}")
    rules, literals, globs, raw_hubs = [], {}, set(), []
    for kind in ("hard_source", "generated_artifacts", "implicit_hub_locks"):
        entries = data.get(kind, [])
        if not isinstance(entries, list):
            raise FailClosedError(f"invalid {kind} list in {policy_path}")
        for raw in entries:
            if raw == "**" and kind == "hard_source":
                continue
            norm = normalize_scope_entry(raw)
            rules.append((kind, norm.lower()))
            if has_glob(norm):
                globs.add(norm.lower())
            else:
                literals.setdefault(norm.lower(), norm)
                if kind == "implicit_hub_locks":
                    raw_hubs.append(norm)
    model = PolicyModel(tuple(rules), literals, frozenset(globs), ())
    hubs = tuple(sorted({h for h in raw_hubs if model.classify(h) == "implicit_hub_locks"}))
    return PolicyModel(model.rules, literals, model.declared_globs, hubs)


def record_unique(table, key, value):
    table[key] = None if key in table and table[key] != value else value


def index_repository(repo_path, policy):
    root = validate_fs_path(repo_path)
    if not root.is_dir():
        raise FailClosedError(f"repository directory not found: {repo_path}")
    files, dirs, escaped = set(), set(), set()
    files_lower, dirs_lower, basenames, suffixes = {}, {}, {}, {}
    for current, dirnames, filenames in os.walk(root, followlinks=False):
        cur_path = Path(current)
        rel_dir = "" if cur_path == root else cur_path.relative_to(root).as_posix()
        kept_dirs = []
        for dname in sorted(dirnames):
            if dname in SKIP_REPO_DIRS:
                continue
            drel = f"{rel_dir}/{dname}" if rel_dir else dname
            if is_reparse_or_symlink(cur_path / dname):
                escaped.add(drel.lower())
                continue
            kept_dirs.append(dname)
            dirs.add(drel)
            dirs_lower[drel.lower()] = drel
        dirnames[:] = kept_dirs
        for fname in sorted(filenames):
            frel = f"{rel_dir}/{fname}" if rel_dir else fname
            if is_reparse_or_symlink(cur_path / fname):
                escaped.add(frel.lower())
                continue
            files.add(frel)
            files_lower[frel.lower()] = frel
            record_unique(basenames, fname.lower(), frel)
            parts = frel.split("/")
            for idx in range(1, len(parts) - 1):
                record_unique(suffixes, "/".join(parts[idx:]).lower(), frel)
    for hub in policy.concrete_hubs:
        canon = files_lower.get(hub.lower(), hub)
        parts = hub.split("/")
        record_unique(basenames, parts[-1].lower(), canon)
        for idx in range(1, len(parts) - 1):
            record_unique(suffixes, "/".join(parts[idx:]).lower(), canon)
    crates = {}
    for drel in sorted(dirs):
        if drel.startswith("rust/crates/") and drel.count("/") == 2:
            cname = drel.rsplit("/", 1)[1].lower()
            crates[cname] = f"{drel}/**"
            crates[cname.replace("-", "_")] = f"{drel}/**"
    return RepoIndex(
        root=root, files=frozenset(files), files_lower=files_lower, dirs=frozenset(dirs),
        dirs_lower=dirs_lower, unique_basenames=basenames, unique_suffixes=suffixes,
        crates=crates, escaped_symlinks=frozenset(escaped),
    )


def check_no_symlink_escape(entry, repo_index):
    parts = entry.lower().split("/")
    for idx in range(1, len(parts) + 1):
        prefix = "/".join(parts[:idx])
        if has_glob(prefix):
            break
        if prefix in repo_index.escaped_symlinks:
            raise FailClosedError(f"file_scope traverses symlink or reparse point: {entry}")


def validate_scope_against_repo(scope, repo_index, policy, *, allow_new_files=False):
    problems = []
    for entry in scope:
        check_no_symlink_escape(entry, repo_index)
        low = entry.lower()
        if has_glob(entry):
            matched = (
                low in policy.declared_globs
                or any(glob_match(entry, f) for f in repo_index.files)
                or any(glob_match(entry, d) for d in repo_index.dirs)
            )
            if not matched:
                problems.append(f"unmatched glob: {entry}")
            continue
        if low in repo_index.files_lower or low in repo_index.dirs_lower or low in policy.declared_literals:
            continue
        parent = posixpath.dirname(entry)
        if allow_new_files and parent and parent.lower() in repo_index.dirs_lower:
            continue
        problems.append(f"nonexistent repository path: {entry}")
    return problems


def clean_candidate_tokens(text):
    scrubbed = URL_RE.sub(" ", text)
    candidates = []
    for span in BACKTICK_RE.findall(scrubbed):
        trimmed = span.strip()
        if trimmed:
            candidates.append(trimmed)
            if " " in trimmed:
                candidates.extend(trimmed.split())
    candidates.extend(mod.replace(".", "/") for mod in DOTTED_MOD_RE.findall(scrubbed))
    candidates.extend(TOKEN_RE.findall(scrubbed))
    cleaned = []
    for raw in candidates:
        tok = raw.strip().strip("`'\"()[]<>.,;:!?")
        if tok.startswith("./"):
            tok = tok[2:]
        tok = tok.rstrip("/") if not tok.endswith("/**") else tok
        if tok:
            cleaned.append(tok)
    return cleaned


def resolve_single_token(tok, repo_index, policy, *, allow_new_files):
    try:
        norm = normalize_scope_entry(tok)
    except FailClosedError:
        return None, None
    check_no_symlink_escape(norm, repo_index)
    low = norm.lower()
    if has_glob(norm):
        if low in policy.declared_globs or any(glob_match(norm, f) for f in repo_index.files):
            prefix = posixpath.dirname(norm)
            if prefix.lower() in repo_index.dirs_lower:
                norm = f"{repo_index.dirs_lower[prefix.lower()]}/{posixpath.basename(norm)}"
            return ("direct", norm)
        return None, None
    if low in repo_index.files_lower:
        return ("direct", repo_index.files_lower[low])
    if low in policy.declared_literals:
        return ("direct", policy.declared_literals[low])
    if f"{low}.py" in repo_index.files_lower and tok.startswith(("tools/", "tests/")):
        return ("direct", repo_index.files_lower[f"{low}.py"])
    if low in repo_index.dirs_lower:
        return ("direct", f"{repo_index.dirs_lower[low]}/**")
    return resolve_fallback_token(norm, low, repo_index, allow_new_files=allow_new_files)


def resolve_fallback_token(norm, low, repo_index, *, allow_new_files):
    ext = posixpath.splitext(norm)[1].lower()
    if "/" in norm:
        if repo_index.unique_suffixes.get(low):
            return ("direct", repo_index.unique_suffixes[low])
        parent = posixpath.dirname(norm)
        if ext in SOURCE_EXTS and parent and parent.lower() in repo_index.dirs_lower:
            cparent = repo_index.dirs_lower[parent.lower()]
            if allow_new_files:
                return ("direct", f"{cparent}/{posixpath.basename(norm)}")
            return ("parent_glob", f"{cparent}/**")
        return None, None
    if low in repo_index.crates:
        return ("crate", repo_index.crates[low])
    if ext in SOURCE_EXTS and repo_index.unique_basenames.get(low):
        return ("direct", repo_index.unique_basenames[low])
    return None, None


def infer_item_file_scope(item, repo_index, policy, *, allow_new_files=False):
    parts = [item.get(field) for field in ("title", "notes", "description")]
    text = "\n".join(val for val in parts if isinstance(val, str) and val.strip())
    if not text:
        return []
    direct, parent_globs, crate_globs = set(), set(), set()
    for tok in clean_candidate_tokens(text):
        kind, value = resolve_single_token(tok, repo_index, policy, allow_new_files=allow_new_files)
        if kind == "direct":
            direct.add(value)
        elif kind == "parent_glob":
            parent_globs.add(value)
        elif kind == "crate":
            crate_globs.add(value)
    combined = set(direct) | parent_globs
    for cglob in crate_globs:
        crate_prefix = cglob.removesuffix("/**").lower() + "/"
        if not any(p.lower().startswith(crate_prefix) for p in combined):
            combined.add(cglob)
    return sorted(combined)


def item_hub_locks(scope, policy):
    hubs = set()
    for entry in scope:
        if not has_glob(entry) and policy.classify(entry) == "implicit_hub_locks":
            hubs.add(policy.declared_literals.get(entry.lower(), entry))
        entry_prefix = entry.rstrip("/").lower() + "/"
        for hub in policy.concrete_hubs:
            if glob_match(entry, hub) or (not has_glob(entry) and hub.lower().startswith(entry_prefix)):
                hubs.add(hub)
    return sorted(hubs)
