"""Small Rust fixtures and a pinned historical daemon for the production SCC guard."""
import contextlib
import io
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch
import zipfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))
import verify_rust
from scc_ratchet import main, scan, report, tarjan


class Ratchet(unittest.TestCase):
    def graph(self, lib, **children):
        files = {"lib.rs": lib, **children}
        return scan(None, lambda p: files.get(p.as_posix()))

    def check(self, lib, status):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / "lib.rs").write_text(lib, encoding="utf-8")
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(main(["--check"], root), status)

    def test_current_daemon_stays_within_budget(self):
        result = subprocess.run(
            [sys.executable, "-I", "-B", "-X", "utf8", "tools/scc_ratchet.py", "--check"],
            cwd=ROOT, capture_output=True, encoding="utf-8", check=False,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_dag(self):
        for source, size in [("", 0), ("mod a {} mod b {}", 1),
                             ("mod a {use crate::b;} mod b {}", 1)]:
            self.assertEqual(report(self.graph(source))["largest"], size)

    def test_joined(self):
        edges = ["ab", "ba", "bc", "cd", "dc"]
        for order in (edges, edges[::-1]):
            self.assertEqual(tarjan("abcd", order)[0], [["a", "b"], ["c", "d"]])

    def test_boundary(self):
        for n in (88, 89):
            lib = "".join(f"mod m{i} {{use crate::m{(i+1)%n};}}" for i in range(n))
            self.check(lib, int(n > 88))

    def test_use(self):
        graph = self.graph("mod a {pub use crate::{b::{c as x, d}, c as y};} mod b {} mod c {}")
        self.assertEqual(set(graph.edges), {("a", "b"), ("a", "c")})

    def test_crate_aliases_and_root_reexports(self):
        graph = self.graph('''
            mod a { use crate as root; use root::{next, call}; }
            mod b { fn run() { alias::a::go(); } use crate::{self as alias}; }
            mod c { #[cfg(test)] use crate as root; use root::a; }
            pub use crate::b::{self as other, run as call};
            pub use self::other as next;
        ''')
        self.assertEqual(set(graph.edges), {("a", "b"), ("b", "a")})

    def test_alias_ring_cannot_bypass_budget(self):
        lib = "".join(
            f"mod m{i} {{use crate as root; use root::next{i};}}"
            f"pub use crate::m{(i+1)%89} as next{i};" for i in range(89)
        )
        self.assertEqual(report(self.graph(lib))["largest"], 89)
        self.check(lib, 1)

    def test_path_and_include(self):
        lib = 'mod a; mod b {} mod c {}'
        files = {"a.rs": '#[path="nested/part.rs"] mod child;',
                 "nested/part.rs": 'include!("body.rs");',
                 "nested/body.rs": 'use super::super::b; use crate::c;'}
        g = self.graph(lib, **files)
        self.assertEqual(g.edges, {("a", "b"): "nested/body.rs:1", ("a", "c"): "nested/body.rs:1"})
        other = self.graph(lib, **dict(reversed(files.items())))
        self.assertEqual(report(g), report(other))
        self.assertEqual(g.edges, other.edges)

    def test_exclusions(self):
        graph = self.graph('''
        mod a {
            #[cfg(test)] mod absent;
            struct Foo { #[cfg(test)] no: crate::c::X, yes: crate::b::X }
            #[cfg(all(test, windows))] fn x() { crate::c::call(); }
            fn y() { #[cfg(test)] crate::c::call(); let _ = r##"crate::c"##;
                let _ = "crate::c"; /* /* */ crate::c */ let _ = b'}'; }
            #[cfg(unix)] use crate::u;
            #[cfg(any(test, windows))] use crate::w;
        }
        mod b {} mod c {} mod u {} mod w {}
        ''')
        self.assertEqual(set(graph.edges), {("a", "b"), ("a", "u"), ("a", "w")})

    def test_invalid(self):
        for lib in ("mod missing;", 'mod a {include!(concat!("a", "b"));}', "mod a {"):
            self.check(lib, 2)
        with self.assertRaises(ValueError):
            self.graph('mod a; #[path="a.rs"] mod b;', **{"a.rs": ""})

    def test_core_stops_before_cargo_on_invalid_or_oversized_graph(self):
        for code in (1, 2):
            with patch.object(verify_rust.subprocess, "run") as run:
                run.return_value.returncode = code
                self.assertEqual(verify_rust.main(), code)
                run.assert_called_once()
                self.assertEqual(run.call_args.args[0][-2:], ["tools/scc_ratchet.py", "--check"])

    def test_core_propagates_cargo_result(self):
        with patch.object(verify_rust.subprocess, "run") as run:
            run.side_effect = [subprocess.CompletedProcess([], code) for code in (0, 7)]
            self.assertEqual(verify_rust.main(), 7)
            self.assertEqual(run.call_args.args[0], ["cargo", "test", "--workspace", "--locked"])
            self.assertEqual(run.call_args.kwargs["cwd"], ROOT / "rust")

    def test_core_cargo_ignores_host_decision_model(self):
        seen = []

        def record(argv, **_):
            seen.append((argv[:2], "FW_DECISION_MODEL_DIR" in os.environ))
            return Mock(returncode=0)

        with patch.object(verify_rust.subprocess, "run", record), \
                patch.dict("os.environ", {"FW_DECISION_MODEL_DIR": "host-model"}):
            self.assertEqual(verify_rust.main(), 0)
        self.assertEqual(seen[-1], (["cargo", "test"], False))

    def test_historical_graph(self):
        rev = "e517d0098755f2be0e2fe757a023c7cd6ef446a7"
        if subprocess.run(["git", "cat-file", "-e", rev], cwd=ROOT, stderr=subprocess.PIPE).returncode:
            self.skipTest("baseline object absent from this clone")
        data = subprocess.check_output(["git", "archive", "--format=zip",
                                        rev + ":rust/crates/fw-daemon/src"], cwd=ROOT)
        with zipfile.ZipFile(io.BytesIO(data)) as archive:
            files = {n: archive.read(n).decode() for n in archive.namelist() if n.endswith(".rs")}
        graph = scan(None, lambda p: files.get(p.as_posix()))
        stats = report(graph)
        self.assertEqual((stats["vertices"], stats["edges"], stats["largest"], stats["back_edges"]),
                         (187, 1148, 152, 471))
        self.assertEqual(graph.digest, "d1370756a6b85d5cdc7940b6059d1426f59c095ea3f44114a344753958355541")
