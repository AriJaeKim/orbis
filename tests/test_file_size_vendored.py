import hashlib
import json
import unittest

from file_size_support import ROOT, POLICY_DATA, blobs, graph
from file_size import diff_check
from file_size.vendored import MANIFEST, verify

VENDOR = "web/vendor/three"
MINIFIED = "export const REVISION='170';" + "x" * 400 + "\n"
CONTROLS = 'import { Vector3 } from "three";\n' * 600
UPSTREAM = {"three.module.min.js": MINIFIED, "OrbitControls.js": CONTROLS, "LICENSE": "MIT\n"}
PAGE = """<script type="importmap">{"imports":{"three":"/vendor/three/three.module.min.js",
"three/addons/controls/OrbitControls.js":"/vendor/three/OrbitControls.js"}}</script>
<script type="module">import * as THREE from "three";
import { OrbitControls } from "three/addons/controls/OrbitControls.js";</script>"""


def sha(text):
    return hashlib.sha256(text.encode()).hexdigest()


def manifest(listed):
    entries = [dict(name=name, sha256=sha(source)) for name, source in listed.items()]
    return json.dumps(dict(package="three", version="0.170.0", files=entries))


def fixture(files=UPSTREAM, listed=UPSTREAM):
    """Return a tree and the policy pin for the manifest that lists `listed`."""
    document = manifest(listed)
    tree = {f"{VENDOR}/{name}": source for name, source in files.items()}
    tree.update({f"{VENDOR}/{MANIFEST}": document, "web/index.html": PAGE})
    return tree, {VENDOR: {"manifest_sha256": [sha(document)]}}


def walk(tree, pins, sites=("web",)):
    return graph(tree, vendored_roots=pins, site_roots=list(sites))


class Vendored(unittest.TestCase):
    def rejects(self, message, tree, pins):
        with self.assertRaisesRegex(ValueError, message):
            walk(tree, pins)

    def test_valid_manifest_replaces_source_caps(self):
        tree, pins = fixture()
        g = walk(tree, pins)
        names = {f"{VENDOR}/{name}" for name in UPSTREAM}
        self.assertEqual(g.vendored, names)
        self.assertFalse(names & g.caps.keys())
        self.assertFalse(names & g.lines.keys())
        self.assertIn("web/index.html", g.caps)
        # The same bytes break both source budgets when the root is not listed.
        unlisted = walk(tree, {})
        self.assertEqual(unlisted.vendored, frozenset())
        self.assertGreater(unlisted.lines[f"{VENDOR}/OrbitControls.js"], POLICY_DATA["caps"][".js"])
        with self.assertRaisesRegex(ValueError, "chars"):
            diff_check.enforce("three.module.min.js", MINIFIED.split("\n"))

    def test_only_listed_roots_are_exempt(self):
        tree, pins = fixture()
        tree["web/vendor/other/big.js"] = MINIFIED
        g = walk(tree, pins)
        self.assertNotIn("web/vendor/other/big.js", g.vendored)
        self.assertIn("web/vendor/other/big.js", g.caps)

    def test_tampered_file_fails_closed(self):
        for name in UPSTREAM:
            tree, pins = fixture()
            tree[f"{VENDOR}/{name}"] += "// local edit\n"
            with self.subTest(name=name):
                self.rejects(f"{name}: vendored SHA-256 mismatch", tree, pins)

    def test_unlisted_file_fails_closed(self):
        for name in ("extra.js", "nested/extra.js", "notes.txt", "MANIFEST.json.bak"):
            tree, pins = fixture()
            tree[f"{VENDOR}/{name}"] = "export default 1\n"
            with self.subTest(name=name):
                self.rejects(f"{name}: unlisted file under vendored root", tree, pins)

    def test_missing_manifest_fails_closed(self):
        tree, pins = fixture()
        del tree[f"{VENDOR}/{MANIFEST}"]
        self.rejects("missing vendored manifest", tree, pins)

    def test_missing_listed_file_fails_closed(self):
        tree, pins = fixture()
        del tree[f"{VENDOR}/LICENSE"]
        self.rejects("LICENSE: missing vendored file", tree, pins)

    def test_rewritten_manifest_needs_a_new_policy_pin(self):
        _, pins = fixture()
        edited = dict(UPSTREAM, **{"three.module.min.js": MINIFIED + "// local edit\n"})
        tree, repinned = fixture(edited, edited)
        self.assertNotEqual(pins, repinned)
        self.rejects("MANIFEST.json: SHA-256 is not pinned by the policy", tree, pins)
        self.assertEqual(len(walk(tree, repinned).vendored), len(UPSTREAM))
        both = {VENDOR: {"manifest_sha256": pins[VENDOR]["manifest_sha256"]
                         + repinned[VENDOR]["manifest_sha256"]}}
        self.assertEqual(len(walk(tree, both).vendored), len(UPSTREAM))

    def test_invalid_manifest_fails_closed(self):
        digest = sha(MINIFIED)
        for files in ("three.module.min.js", [], [1], [dict(name="LICENSE")],
                      [dict(name="../index.html", sha256=digest)],
                      [dict(name="/LICENSE", sha256=digest)],
                      [dict(name="a\\b.js", sha256=digest)],
                      [dict(name=MANIFEST, sha256=digest)],
                      [dict(name="LICENSE", sha256=digest.upper())],
                      [dict(name="LICENSE", sha256=digest)] * 2):
            document = json.dumps(dict(files=files))
            tree = {f"{VENDOR}/{MANIFEST}": document, f"{VENDOR}/LICENSE": MINIFIED}
            with self.subTest(files=files):
                self.rejects("invalid|duplicate", tree, {VENDOR: {"manifest_sha256": [sha(document)]}})
        tree, pins = fixture()
        tree[f"{VENDOR}/{MANIFEST}"] = "{"
        self.rejects("not pinned", tree, pins)

    def test_invalid_policy_fails_closed(self):
        tree, pins = fixture()
        pin = pins[VENDOR]["manifest_sha256"]
        for roots in ([VENDOR], {VENDOR: pin}, {VENDOR: {}}, {VENDOR: {"manifest_sha256": []}},
                      {VENDOR: {"manifest_sha256": pin[0]}}, {VENDOR + "/": pins[VENDOR]},
                      {"web/vendor/*": pins[VENDOR]}, {"../vendor": pins[VENDOR]},
                      {".": pins[VENDOR]}, {"": pins[VENDOR]}):
            with self.subTest(roots=roots):
                self.rejects("invalid vendored", tree, roots)

    def test_non_regular_entry_fails_closed(self):
        tree, pins = fixture()
        snapshot = blobs(tree)
        snapshot.entries[f"{VENDOR}/LICENSE"] = ("120000", b"MIT\n")
        with self.assertRaisesRegex(ValueError, "LICENSE: forbidden vendored mode"):
            verify(snapshot, dict(POLICY_DATA, vendored_roots=pins))

    def test_absent_root_exempts_nothing(self):
        _, pins = fixture()
        g = walk({"web/index.html": "<p>no viewer</p>", "web/vendor.js": MINIFIED}, pins)
        self.assertEqual(g.vendored, frozenset())
        self.assertIn("web/vendor.js", g.caps)

    def test_site_root_resolves_absolute_vendor_urls(self):
        tree, pins = fixture()
        g = walk(tree, pins)
        self.assertLessEqual({f"{VENDOR}/three.module.min.js", f"{VENDOR}/OrbitControls.js"}, g.seen)
        self.assertNotIn(f"{VENDOR}/LICENSE", g.seen)
        with self.assertRaisesRegex(ValueError, "web/index.html: unresolved"):
            walk(tree, pins, sites=())

    def test_site_root_resolves_scripts_assets_and_vendored_imports(self):
        controls = 'import { Vector3 } from "/vendor/three/three.module.min.js";\n'
        files = dict(UPSTREAM, **{"OrbitControls.js": controls})
        tree, pins = fixture(files, files)
        tree["web/index.html"] = (
            '<script type="module" src="/vendor/three/OrbitControls.js"></script>'
            '<script src="/assets/app.js"></script><link rel="stylesheet" href="/assets/app.css">'
            '<script type="module">import "/assets/pages/view.js"</script>')
        tree.update({"web/assets/app.js": "", "web/assets/app.css": "",
                     "web/assets/pages/view.js": 'import "/assets/app.js"'})
        self.assertEqual(walk(tree, pins).seen, set(tree) - {f"{VENDOR}/{MANIFEST}", f"{VENDOR}/LICENSE"})
        tree["web/index.html"] = '<script src="/vendor/three/missing.js"></script>'
        with self.assertRaisesRegex(ValueError, "web/index.html: unresolved"):
            walk(tree, pins)

    def test_site_root_is_scoped_to_its_documents(self):
        files = {"docs/site/index.html": '<script src="/tests/b.js"></script>', "tests/b.js": ""}
        self.assertEqual(graph(files, site_roots=["web"]).seen, set(files))

    def test_repository_policy_pins_the_committed_three_build(self):
        self.assertEqual(POLICY_DATA["site_roots"], ["web"])
        folder = ROOT / VENDOR
        files = {f"{VENDOR}/{p.relative_to(folder).as_posix()}": p.read_bytes()
                 for p in folder.rglob("*") if p.is_file()}
        expected = {f"{VENDOR}/{name}" for name in ("three.module.min.js", "OrbitControls.js", "LICENSE")}
        self.assertEqual(verify(blobs(files), POLICY_DATA), expected)
        files[f"{VENDOR}/three.module.min.js"] += b"\n"
        with self.assertRaisesRegex(ValueError, "vendored SHA-256 mismatch"):
            verify(blobs(files), POLICY_DATA)


if __name__ == "__main__":
    unittest.main()
