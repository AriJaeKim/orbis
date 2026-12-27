"""Check pairwise file ownership before dispatch, without checking out branches.

From the repository root:
  python -I -B tools/predict_wave_conflicts.py --base origin/dev slice-a slice-b
  python -I -B tools/predict_wave_conflicts.py --scopes wave.json

Scopes are a JSON object such as {"a":["src/a"],"b":["src/b","docs/**"]}.
A scope named after a supplied ref adds to its actual changes. Other scopes are
plans only. Directory and wildcard prefixes reserve entire subtrees. Git probes
use one pinned common base. Exit 0 allows dispatch (regenerate generated-only
overlaps at integration), 1 blocks on source ownership or conflict, 2 means
an invalid plan or failed probe. No regenerator is executed.
"""
import argparse
from collections import defaultdict
from itertools import combinations
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

POLICY = Path(__file__).resolve().with_name("conflict_policy.json")
GIT_TIMEOUT_SECONDS = 30
OID = re.compile(r"(?:[0-9a-f]{40}|[0-9a-f]{64})")


def unique_object(items):
    result = {}
    for key, value in items:
        if key in result:
            raise ValueError(f"duplicate JSON key: {key}")
        result[key] = value
    return result


def normalized(path):
    if not isinstance(path, str) or not path.strip() or not path.isprintable():
        raise ValueError(f"invalid path: {path!r}")
    path = path.strip().replace("\\", "/")
    if path.startswith("/") or ":" in path or ".." in path.split("/"):
        raise ValueError(f"expected a repository-relative path: {path!r}")
    return "/".join(p for p in path.split("/") if p and p != ".") or "."


def load_policy():
    data = json.loads(POLICY.read_text(encoding="utf-8"), object_pairs_hook=unique_object)
    if not isinstance(data, dict) or data.get("version") != 1 or data.get("default_class") != "hard_source":
        raise ValueError("unsupported conflict policy")
    rules = []
    # Same precedence as fw-daemon's ConflictPolicy. Reject unfamiliar patterns
    # instead of silently widening the set of exempt paths.
    for kind in ("hard_source", "generated_artifacts", "implicit_hub_locks"):
        if not isinstance(data.get(kind), list):
            raise ValueError(f"invalid {kind} rules")
        for pattern in data[kind]:
            path = normalized(pattern).lower()
            prefix = path.removesuffix("/**")
            if prefix == "." or re.search(r"[*?\[{]", prefix):
                raise ValueError(f"unsupported policy pattern: {pattern}")
            rules.append((kind, prefix, path != prefix))
    return rules


def classify(rules, path):
    key = path.lower()
    for kind, prefix, subtree in rules:
        if key == prefix or (subtree and key.startswith(prefix + "/")):
            return kind
    return "hard_source"


def read_scopes(filename):
    if not filename:
        return {}
    data = json.loads(filename.read_text(encoding="utf-8-sig"), object_pairs_hook=unique_object)
    if not isinstance(data, dict):
        raise ValueError("expected a mapping of names to file scopes")
    scopes = {}
    for name, paths in data.items():
        if not name.strip() or not isinstance(paths, list) or not paths:
            raise ValueError(f"expected a name and nonempty file scope: {name!r}")
        scopes[name] = {normalized(p) for p in paths}
    return scopes


def scope_index(paths):
    # Match the daemon's conservative fixed-prefix rule for planned globs.
    index = defaultdict(set)
    for path in paths:
        parts = []
        for part in path.lower().split("/"):
            if part == "." or re.search(r"[*?\[{]", part):
                break
            parts.append(part)
        index[tuple(parts)].add(path)
    return index


def overlaps(left, right):
    """Report the narrower path, looking up ancestors instead of a Cartesian product."""
    found = set()
    for first, second in ((left, right), (right, left)):
        for parts, paths in first.items():
            if any(parts[:i] in second for i in range(len(parts) + 1)):
                found.update(paths)
    return found


def git(*args, cwd=None, data=b"", alternate=None):
    env = {key: os.environ[key] for key in ("PATH", "SystemRoot", "TEMP", "TMP", "TMPDIR")
           if key in os.environ}
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
               GIT_NO_REPLACE_OBJECTS="1", GIT_NO_LAZY_FETCH="1")
    if alternate:
        env["GIT_ALTERNATE_OBJECT_DIRECTORIES"] = alternate
    result = subprocess.run(["git", *args], input=data, capture_output=True, cwd=cwd,
                            env=env, timeout=GIT_TIMEOUT_SECONDS)
    if result.returncode:
        detail = result.stderr.decode("utf-8", "replace").strip()
        raise ValueError(f"git {args[0]} failed ({result.returncode}): {detail}")
    return result.stdout.decode("utf-8")


def resolve(ref):
    oid = git("rev-parse", "--verify", "--end-of-options", ref + "^{commit}").strip()
    if not OID.fullmatch(oid):
        raise ValueError(f"could not pin {ref!r}")
    return oid


def parse_probes(output, pairs):
    # --stdin -z: success flag, tree OID, zero or more paths, empty field.
    records = output.split("\0\0")
    if len(records) != len(pairs) + 1 or records[-1]:
        raise ValueError("incomplete merge-tree output")
    probes = {}
    for pair, record in zip(pairs, records):
        status, tree, *paths = record.split("\0")
        if not OID.fullmatch(tree) or status != ("0" if paths else "1"):
            raise ValueError(f"invalid merge-tree result for {pair}")
        probes[pair] = set(paths)
    return probes


def probe_branches(base, heads, scopes):
    """Keep merge objects and driver configuration isolated from the source repo."""
    objects = git("rev-parse", "--path-format=absolute", "--git-path", "objects").rstrip("\r\n")
    if not objects or os.pathsep in objects:
        raise ValueError("unsupported Git objects path")
    with tempfile.TemporaryDirectory() as directory:
        fmt = "sha1" if len(base) == 40 else "sha256"
        git("init", "--bare", "--quiet", "--template=", "--object-format=" + fmt, cwd=directory)

        def run(*args, data=b""):
            return git(*args, cwd=directory, alternate=objects, data=data)

        for name, oid in heads.items():
            if run("merge-base", base, oid).strip() != base:
                raise ValueError(f"{name} does not descend from the requested base")
            # Include both sides of renames. A declared scope cannot hide actual changes.
            changes = run("diff-tree", "--no-commit-id", "--no-renames", "--name-only",
                          "-r", "-z", base, oid)
            scopes.setdefault(name, set()).update(changes.split("\0")[:-1])

        pairs = list(combinations(heads, 2))
        if not pairs:
            return {}
        # One Git process for the entire wave, including directory-rename conflicts
        # where no individual filenames intersect.
        requests = "".join(f"{base} -- {heads[a]} {heads[b]}\n" for a, b in pairs)
        output = run("merge-tree", "--write-tree", "--stdin", "--name-only",
                     "--no-messages", "-z", data=requests.encode("ascii"))
        return parse_probes(output, pairs)


def predict(args):
    rules = load_policy()
    scopes = read_scopes(args.scopes)
    if len(set(args.refs)) != len(args.refs) or len(set(args.refs) | scopes.keys()) < 2:
        raise ValueError("supply at least two distinct candidates without duplicate refs")
    base = resolve(args.base) if args.refs else None
    heads = {name: resolve(name) for name in sorted(args.refs)}
    probes = probe_branches(base, heads, scopes) if heads else {}
    indexes = {name: scope_index(paths) for name, paths in scopes.items()}
    pairs = []
    for a, b in combinations(sorted(indexes), 2):
        conflict = probes.get((a, b))
        shared = overlaps(indexes[a], indexes[b])
        classes = {"hard_source": [], "implicit_hub_locks": [], "generated_artifacts": []}
        for path in sorted(shared.union(conflict or ())):
            classes[classify(rules, path)].append(path)
        blocked = bool(classes["hard_source"] or classes["implicit_hub_locks"])
        status = "source_conflict" if blocked else "generated_only" if classes["generated_artifacts"] else "clean"
        pairs.append({"left": a, "right": b, "status": status,
                      "merge_conflicts": None if conflict is None else sorted(conflict),
                      "overlaps": sorted(shared), **classes})
    ready = all(p["status"] != "source_conflict" for p in pairs)
    if args.compact:
        non_clean = [pair for pair in pairs if pair["status"] != "clean"]
        return {"base": base, "heads": heads,
                "candidates": sorted(indexes), "total_pairs": len(pairs),
                "clean_count": len(pairs) - len(non_clean), "probed_pairs": len(probes),
                "ready": ready, "pairs": non_clean}
    return {"base": base, "heads": heads, "pairs": pairs, "ready": ready}


class Parser(argparse.ArgumentParser):
    def error(self, message):
        raise ValueError(message)


def main():
    parser = Parser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--base", default="origin/dev", help="common ancestor of all refs (default origin/dev)")
    parser.add_argument("--scopes", type=Path, help="JSON mapping of candidate names to file scopes")
    parser.add_argument("--compact", action="store_true",
                        help="summarize clean pairs and probe coverage, retaining every non-clean pair")
    parser.add_argument("refs", nargs="*", help="local Git refs or commit IDs")
    try:
        report = predict(parser.parse_args())
    except (OSError, ValueError, subprocess.TimeoutExpired) as exc:
        print(json.dumps({"ready": False, "error": str(exc)}))
        return 2
    print(json.dumps(report, sort_keys=True))
    return 0 if report["ready"] else 1


if __name__ == "__main__":
    sys.exit(main())
