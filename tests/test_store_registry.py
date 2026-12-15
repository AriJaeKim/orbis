"""Ratchet raw Rust store access, including calls behind platform cfgs."""
import ast
from collections import Counter
from functools import cache
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
RUST = ROOT / "rust"
DAEMON = RUST / "crates/fw-daemon/src"
POLICY = RUST / "store-policy"
METHODS = {"std::fs::write", "std::fs::File::create", "rusqlite::Connection::open"}
RAW = re.compile(r"\b(?:fs\s*::\s*write|File\s*::\s*create|Connection\s*::\s*open)\b")
SPEC = re.compile(r'^\s*store!\("([^"]+)", "([^"]+)", (\w+), "([^"]+)", None\),$', re.M)


def stores():
    return SPEC.findall((DAEMON / "store_registry.rs").read_text(encoding="utf-8"))


def owners():
    paths = set()
    for _, _, _, module in stores():
        base = DAEMON.joinpath(*module.split("::"))
        source = base.with_suffix(".rs")
        if not source.exists():
            source = base / "mod.rs"
        if not source.is_file():
            raise AssertionError(f"Unknown store owner {module}")
        paths.add(source.relative_to(RUST).as_posix())
    return paths


def sites(source):
    # Preserve multiplicity and enclosing function, without tying debt to line numbers.
    function = ""
    for number, line in enumerate(source.splitlines(), 1):
        if match := re.search(r"\bfn\s+(\w+)\s*[(<]", line):
            function = match[1]
        for match in RAW.finditer(line):
            key = f"{function} {line.strip()}"
            yield number, match.start() + 1, hashlib.sha256(key.encode()).hexdigest()[:20]


@cache
def inventory():
    result = {}
    exempt = owners()
    for path in (RUST / "crates").rglob("*.rs"):
        name = path.relative_to(RUST).as_posix()
        if name not in exempt:
            found = list(sites(path.read_text(encoding="utf-8")))
            if found:
                result[name] = found
    return result


class StoreRegistry(unittest.TestCase):
    def test_seam_inventory(self):
        tree = ast.parse((ROOT / "tests/e2e/test_daemon_seams.py").read_text(encoding="utf-8"))
        expected = next(ast.literal_eval(node.value) for node in tree.body
                        if isinstance(node, ast.Assign) and node.targets[0].id == "STORES")
        paths = {path for _, path, authority, _ in stores() if authority != "BootstrapOnly"}
        # The harness observes transient companions and a single built-in console.
        paths.remove("sessions/threads/*")
        paths.remove("sessions/permission-ceilings/*")
        paths.update({"sessions/threads/.threads.lock", "sessions/threads/main-console.json",
                      "sessions/threads/main-console.messages.jsonl",
                      "sessions/permission-ceilings/main-console.json",
                      "schedules.json.lock", "schedules.worker.lock"})
        paths.update("backlog.sqlite3" + suffix for suffix in ("-wal", "-shm", "-journal"))
        self.assertEqual(paths, expected)

    def test_legacy_sites_only_shrink(self):
        baseline = json.loads((POLICY / "legacy.json").read_text(encoding="utf-8"))
        actual = inventory()
        changes = []
        for name in sorted(set(actual) | set(baseline)):
            allowed = Counter(baseline.get(name, []))
            for number, _, key in actual.get(name, []):
                if allowed[key]:
                    allowed[key] -= 1
                else:
                    changes.append(f"unregistered store access at {name}:{number}")
            if +allowed:
                changes.append(f"remove obsolete entries for {name}: {list(+allowed)}")
        self.assertFalse(changes, "\n".join(changes))

    def test_clippy_resolves_aliases(self):
        # Use a dedicated Clippy policy so normal -D warnings builds stay clean.
        # Every resolved call must also be accounted for by the static inventory.
        config = tomllib.loads((POLICY / "clippy.toml").read_text(encoding="utf-8"))
        self.assertEqual(set(config["disallowed-methods"]), METHODS)
        check = subprocess.run(
            ["cargo", "clippy", "--manifest-path", "rust/Cargo.toml", "--workspace",
             "--all-targets", "--message-format=json", "--", "--force-warn",
             "clippy::disallowed_methods"],
            cwd=ROOT, env={**os.environ, "CLIPPY_CONF_DIR": str(POLICY)},
            capture_output=True, text=True, encoding="utf-8", check=False,
        )
        self.assertEqual(check.returncode, 0, check.stderr + check.stdout[-4000:])
        exempt = owners()
        known = {(name, number, column) for name, calls in inventory().items()
                 for number, column, _ in calls}
        seen = False
        for record in check.stdout.splitlines():
            message = json.loads(record).get("message") or {}
            if (message.get("code") or {}).get("code") != "clippy::disallowed_methods":
                continue
            span = next(s for s in message["spans"] if s["is_primary"])
            name = Path(os.path.normpath(span["file_name"])).as_posix()
            seen = True
            if name in exempt:
                continue
            line = span["text"][0]
            expr = line["text"][line["highlight_start"] - 1:line["highlight_end"] - 1]
            match = RAW.search(expr)
            location = f"unregistered access at {name}:{span['line_start']}"
            self.assertIsNotNone(match, location)
            key = (name, span["line_start"], line["highlight_start"] + match.start())
            self.assertTrue(key in known, location)
        if known:
            self.assertTrue(seen, "Clippy policy did not run on legacy calls")

    def test_site_identity_ignores_line_shifts_but_counts_duplicates(self):
        call = '    fs::write(path, payload)?;'
        source = 'fn save() {\n' + call

        def keys(code):
            return Counter(key for _, _, key in sites(code))

        self.assertEqual(keys(source), keys('\n' + source))
        self.assertNotEqual(keys(source), keys(source + '\n' + call))
        self.assertNotEqual(keys(source), keys(source.replace('save', 'other')))


if __name__ == "__main__":
    unittest.main()
