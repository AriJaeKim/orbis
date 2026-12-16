"""Tests for the serde direction policy (strict on the way in, tolerant on disk) and the store fixtures.

The Rust side of the fixtures is rust/crates/fw-daemon/tests/store_compat.rs, which loads them through the
real stores. Here the sources are read without compiling them.
"""

import functools
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "tools" / "serde_compat.py"
SPEC = importlib.util.spec_from_file_location("serde_compat", SCRIPT)
serde = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(serde)

FIXTURES = ROOT / "tests" / "fixtures" / "store_compat"
RELEASE = FIXTURES / "v0.3.2"
RUST_TEST = ROOT / "rust" / "crates" / "fw-daemon" / "tests" / "store_compat.rs"
UNKNOWN_FIELD = "future_v040_flag"
PERSISTED_STORES = {"toggles.json", "schedules.json", "config.json", "balance_input.json"}
ROWS = "rust/crates/demo/src/rows.rs"

STORE = "rust/crates/demo/src/store.rs"
API = "rust/crates/demo/src/api.rs"


@functools.lru_cache(maxsize=None)
def repository():
    """The committed policy, the parsed sources and the audit result, read once for all tests."""
    policy, index = serde.load_policy(), serde.load_index()
    return policy, index, serde.audit(policy, index)


def parse(text, path=STORE):
    return serde.parse_source(path, text)


def by_name(items):
    return {item["name"]: item for item in items}


def policy(allow=(), dtos=(), root="State"):
    return {"schema_version": 1, "stores": {"state.json": {"roots": [{"file": STORE, "type": root}]}},
            "strict_persisted_allowlist": [{"store": "state.json", "file": STORE, "type": name} for name in allow],
            "strict_request_dtos": [{"file": API, "type": name} for name in dtos]}


def run(store_source, api_source="", **options):
    index = parse(store_source) + parse(api_source, API)
    return serde.audit(policy(**options), index)


def types(rows):
    return [row["type"] for row in rows]


class Parsing(unittest.TestCase):
    def test_strict_and_tolerant_structs_are_told_apart(self):
        items = by_name(parse("""
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            pub struct Strict { pub a: u8 }
            #[derive(Deserialize)]
            pub struct Tolerant { pub a: u8 }
        """))
        self.assertTrue(items["Strict"]["strict"])
        self.assertFalse(items["Tolerant"]["strict"])

    def test_the_attribute_is_found_among_other_serde_options_and_attributes(self):
        items = by_name(parse("""
            #[serde(rename_all = "snake_case", deny_unknown_fields)]
            #[derive(Debug, Deserialize)]
            #[allow(dead_code)]
            pub(crate) struct Mixed { a: u8 }
            #[serde(
                deny_unknown_fields,
                tag = "kind"
            )]
            enum Tagged { One { a: u8 } }
        """))
        self.assertTrue(items["Mixed"]["strict"])
        self.assertTrue(items["Tagged"]["strict"])

    def test_an_attribute_belongs_only_to_the_item_right_below_it(self):
        items = by_name(parse("""
            #[serde(deny_unknown_fields)]
            struct First { a: u8 }

            struct Second { a: u8 }
        """))
        self.assertTrue(items["First"]["strict"])
        self.assertFalse(items["Second"]["strict"])

    def test_comments_and_literals_do_not_count(self):
        items = by_name(parse('''
            // #[serde(deny_unknown_fields)]
            /* #[serde(deny_unknown_fields)] /* nested */ still a comment */
            /// Docs may say deny_unknown_fields too.
            struct Quiet { a: u8 }
            const NOTE: &str = "#[serde(deny_unknown_fields)] struct Fake { a: u8 }";
            const RAW: &[u8] = br##"{"a": "#[serde(deny_unknown_fields)]"}"##;
        '''))
        self.assertFalse(items["Quiet"]["strict"])
        self.assertNotIn("Fake", items)

    def test_braces_and_quotes_inside_literals_do_not_unbalance_an_item(self):
        items = by_name(parse(r'''
            fn noisy(c: char) -> bool {
                let text = "} \" {";
                let raw = r#"{"open": "{"#;
                matches!(c, '{' | '}' | '"' | '\'' | b'{')
            }
            struct After<'a> { name: &'a str, inner: Inner }
        '''))
        self.assertEqual(serde.used_names(items["After"]), ["Inner"])
        self.assertIn("matches!", items["noisy"]["body"])

    def test_whitespace_inside_an_attribute_does_not_hide_it(self):
        items = by_name(parse("# [serde(deny_unknown_fields)]\nstruct Spaced { a: u8 }\n"
                              "#\n  [ serde ( deny_unknown_fields ) ]\npub struct Split { a: u8 }\n"
                              "# [derive(Debug)]\nstruct Loose { a: u8 }\n"))
        self.assertEqual([items[name]["strict"] for name in ("Spaced", "Split", "Loose")], [True, True, False])

    def test_an_attribute_that_attaches_to_nothing_parsed_is_an_error(self):
        for source in ("#[serde(deny_unknown_fields)]\nimpl Thing {}\n",
                       "macro_rules! strict { () => { deny_unknown_fields }; }\n",
                       "#[serde(deny_unknown_fields)]\nfn build() {}\n",
                       "struct Holder {\n    #[serde(deny_unknown_fields)]\n    inner: u8,\n}\n"):
            with self.subTest(source=source), self.assertRaises(serde.AuditError):
                parse(source)

    def test_unbalanced_source_is_an_error_that_names_the_file(self):
        with self.assertRaises(serde.AuditError) as caught:
            parse("struct Open { a: u8\n")
        self.assertIn(STORE, str(caught.exception))

    def test_field_names_of_a_struct(self):
        item = by_name(parse("""
            pub struct State {
                pub schema_version: u8,
                #[serde(default = "default_true")]
                pub(crate) enabled: bool,
                providers: BTreeMap<String, Provider>,
                pub mode: crate::tls::Mode,
                r#type: Option<String>,
            }
        """))["State"]
        self.assertEqual(serde.field_names(item), ["schema_version", "enabled", "providers", "mode", "type"])

    def test_test_sources_are_left_out(self):
        for path in ("rust/crates/demo/tests/it.rs", "rust/crates/demo/src/store/tests.rs",
                     "rust/crates/demo/src/store_tests.rs", "rust/crates/demo/benches/hot.rs"):
            self.assertTrue(serde._is_test_file(path), path)
        self.assertFalse(serde._is_test_file("rust/crates/demo/src/store.rs"))


class Reachability(unittest.TestCase):
    def reach(self, source, root="State", extra=()):
        index = parse(source) + [item for path, text in extra for item in parse(text, path)]
        start = serde.find_item(index, STORE, root, ("struct", "enum", "type", "fn"))
        return {item["name"]: item for item in serde.reachable([start], index)}

    def test_nested_generic_and_aliased_types_are_followed(self):
        found = self.reach("""
            struct State { a: Option<Vec<Row>>, b: BTreeMap<String, Alias>, c: Kind }
            struct Row { leaf: Leaf }
            struct Leaf { v: u8 }
            type Alias = Wrapped;
            struct Wrapped(Inner);
            struct Inner { v: u8 }
            enum Kind { Plain, Carry(Payload), Named { item: Detail } }
            struct Payload { v: u8 }
            struct Detail { v: u8 }
            struct Unrelated { v: u8 }
        """)
        self.assertEqual(set(found), {"State", "Row", "Leaf", "Alias", "Wrapped", "Inner", "Kind", "Payload",
                                      "Detail"})
        self.assertEqual(found["Leaf"]["via"], "State > Row > Leaf")

    def test_enum_variant_names_are_not_types(self):
        found = self.reach("""
            struct State { status: Status }
            enum Status { Pending, Done }
            #[serde(deny_unknown_fields)]
            struct Pending { v: u8 }
        """)
        self.assertNotIn("Pending", found)

    def test_a_variant_path_in_a_function_is_not_a_type_but_a_module_path_is(self):
        found = self.reach("""
            fn load() -> Value {
                let state = Status::Pending;
                let doc: crate::model::Document = parse();
                doc.into()
            }
            enum Status { Pending }
            struct Pending { v: u8 }
            struct Document { v: u8 }
        """, root="load")
        self.assertIn("Document", found)
        self.assertNotIn("Pending", found)
        self.assertNotIn("load", found)

    def test_a_shared_name_resolves_to_the_same_file_then_the_same_crate_then_anywhere(self):
        other_file = ("rust/crates/demo/src/other.rs", "struct Row { v: u8 }\nstruct Near { v: u8 }\n")
        other_crate = ("rust/crates/else/src/lib.rs",
                       "struct Row { v: u8 }\nstruct Near { v: u8 }\nstruct Far { v: u8 }\n")
        index = parse("struct State { a: Row, b: Near, c: Far }\nstruct Row { v: u8 }\n")
        for path, text in (other_file, other_crate):
            index += parse(text, path)
        start = serde.find_item(index, STORE, "State", ("struct",))
        found = {(item["name"], item["file"]) for item in serde.reachable([start], index)}
        self.assertEqual(found, {("State", STORE), ("Row", STORE), ("Near", other_file[0]),
                                 ("Far", other_crate[0])})

    def test_recursive_types_end(self):
        found = self.reach("struct State { next: Option<Box<State>>, peer: Peer }\nstruct Peer { back: State }\n")
        self.assertEqual(set(found), {"State", "Peer"})


class Audit(unittest.TestCase):
    TOLERANT = "struct State { rows: Vec<Row> }\nstruct Row { v: u8 }\n"
    STRICT_NESTED = "struct State { rows: Vec<Row> }\n#[serde(deny_unknown_fields)]\nstruct Row { v: u8 }\n"

    def test_a_tolerant_store_passes_with_an_empty_allowlist(self):
        result = run(self.TOLERANT)
        self.assertTrue(result["ok"])
        self.assertEqual(result["found"], [])
        self.assertEqual(result["strict_roots"], {"state.json": False})

    def test_a_new_strict_persisted_type_fails(self):
        result = run(self.STRICT_NESTED)
        self.assertFalse(result["ok"])
        self.assertEqual(types(result["new_strict"]), ["Row"])
        self.assertEqual(result["new_strict"][0]["via"], "State > Row")

    def test_a_new_strict_root_fails(self):
        result = run("#[serde(deny_unknown_fields)]\nstruct State { v: u8 }\n")
        self.assertEqual(types(result["new_strict"]), ["State"])
        self.assertEqual(result["strict_roots"], {"state.json": True})

    def test_a_strict_type_persisted_through_an_import_alias_fails(self):
        strict = parse("#[serde(deny_unknown_fields)]\npub struct Row { v: u8 }\n", ROWS)
        export = parse("pub use crate::rows::Row as Kept;\n", "rust/crates/demo/src/lib.rs")
        for use, field in (("use crate::rows::Row as Stored;", "Stored"),
                           ("use crate::{api::Patch, rows::{self as R, Row as Stored}};", "Stored"),
                           ("pub(crate) use crate::rows::Row::{self as Stored};", "Stored"),
                           ("use crate::rows as R;", "R::Row"), ("", "crate::rows::Row"), ("", "Kept")):
            with self.subTest(use=use, field=field):
                store = parse("%s\nstruct Row { v: u8 }\nstruct State { rows: Vec<%s> }\n" % (use, field))
                result = serde.audit(policy(), store + strict + export)
                self.assertEqual([(row["file"], row["type"]) for row in result["new_strict"]], [(ROWS, "Row")])
        plain = parse("use crate::rows::Row as Stored;\nstruct Row { v: u8 }\nstruct State { rows: Vec<Row> }\n")
        self.assertTrue(serde.audit(policy(), plain + strict + export)["ok"])

    def test_a_baselined_strict_type_passes(self):
        result = run(self.STRICT_NESTED, allow=["Row"])
        self.assertTrue(result["ok"])
        self.assertEqual(types(result["found"]), ["Row"])

    def test_the_allowlist_only_shrinks_a_relaxed_type_must_leave_it(self):
        result = run(self.TOLERANT, allow=["Row"])
        self.assertFalse(result["ok"])
        self.assertEqual(types(result["stale_allowlist"]), ["Row"])

    def test_an_allowlist_row_for_another_store_does_not_cover_this_one(self):
        doc = policy()
        doc["strict_persisted_allowlist"] = [{"store": "other.json", "file": STORE, "type": "Row"}]
        result = serde.audit(doc, parse(self.STRICT_NESTED))
        self.assertEqual(types(result["new_strict"]), ["Row"])
        self.assertEqual(types(result["stale_allowlist"]), ["Row"])

    def test_request_dtos_stay_strict(self):
        api = "#[serde(deny_unknown_fields)]\nstruct Patch { v: Option<u8> }\n"
        self.assertTrue(run(self.TOLERANT, api, dtos=["Patch"])["ok"])
        result = run(self.TOLERANT, "struct Patch { v: Option<u8> }\n", dtos=["Patch"])
        self.assertFalse(result["ok"])
        self.assertEqual(types(result["loose_request_dtos"]), ["Patch"])

    def test_a_request_dto_must_not_also_be_persisted(self):
        store = "struct State { last: Patch }\n"
        api = "#[serde(deny_unknown_fields)]\nstruct Patch { v: Option<u8> }\n"
        index = parse(store) + parse(api, API)
        doc = policy(dtos=["Patch"])
        doc["strict_persisted_allowlist"] = [{"store": "state.json", "file": API, "type": "Patch"}]
        result = serde.audit(doc, index)
        self.assertFalse(result["ok"])
        self.assertEqual(result["persisted_request_dtos"], [{"file": API, "type": "Patch", "store": "state.json"}])

    def test_a_store_read_as_a_json_value_is_rooted_at_its_loader(self):
        doc = policy()
        doc["stores"]["state.json"]["roots"] = [{"file": STORE, "fn": "load"}]
        loose = "fn load(dir: &Path) -> Value { parse_strict(read(dir)) }\n"
        self.assertTrue(serde.audit(doc, parse(loose))["ok"])
        typed = ("fn load(dir: &Path) -> Typed { serde_json::from_slice::<Typed>(read(dir)) }\n"
                 "#[serde(deny_unknown_fields)]\nstruct Typed { v: u8 }\n")
        self.assertEqual(types(serde.audit(doc, parse(typed))["new_strict"]), ["Typed"])

    def test_malformed_policy_is_refused(self):
        index = parse(self.TOLERANT)
        missing_root = policy(root="Gone")
        no_roots = policy()
        no_roots["stores"]["state.json"]["roots"] = []
        repeated = policy(allow=["Row", "Row"])
        blank = policy()
        blank["strict_persisted_allowlist"] = [{"store": "state.json", "file": STORE}]
        missing_dto = policy(dtos=["Gone"])
        for name, doc in (("missing_root", missing_root), ("no_roots", no_roots), ("repeated", repeated),
                          ("blank", blank), ("missing_dto", missing_dto)):
            with self.subTest(name), self.assertRaises(serde.AuditError):
                serde.audit(doc, index)

    def test_a_policy_file_with_the_wrong_shape_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "policy.json"
            for text in ("", "[]", '{"schema_version": 2, "stores": {"a": {}}, "strict_persisted_allowlist": [],'
                         ' "strict_request_dtos": []}', '{"schema_version": 1, "stores": {},'
                         ' "strict_persisted_allowlist": [], "strict_request_dtos": []}'):
                path.write_text(text, encoding="utf-8")
                with self.subTest(text=text), self.assertRaises(serde.AuditError):
                    serde.load_policy(path)
            with self.assertRaises(serde.AuditError):
                serde.load_policy(Path(tmp) / "absent.json")


class AllowlistGuard(unittest.TestCase):
    def test_replacing_an_exception_at_equal_cardinality_fails(self):
        base, swapped = policy(allow=["Row", "Old"]), policy(allow=["New", "Row"])
        self.assertEqual(len(swapped["strict_persisted_allowlist"]), len(base["strict_persisted_allowlist"]))
        self.assertEqual(serde.allowlist_growth(swapped, base), [("state.json", STORE, "New")])
        self.assertEqual(serde.allowlist_growth(policy(allow=["Old"]), base), [])
        self.assertEqual(serde.allowlist_growth(base, base), [])

    def test_without_a_base_policy_only_the_adopted_allowlist_passes(self):
        base, swapped = policy(allow=["Row", "Old"]), policy(allow=["New", "Row"])
        with patch.object(serde, "INITIAL_SHA256", serde.allowlist_sha256(base)):
            self.assertEqual(serde.allowlist_growth(base, None), [])
            for other in (swapped, policy(allow=["Row"]), policy()):
                with self.assertRaises(serde.AuditError):
                    serde.allowlist_growth(other, None)

    def test_a_base_ref_that_does_not_resolve_is_an_error_not_a_pass(self):
        for ref in ("no-such/ref", "--all"):
            with self.subTest(ref=ref), self.assertRaises(serde.AuditError):
                serde.base_policy(ref=ref)


class Repository(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.policy, cls.index, cls.result = repository()

    def test_persisted_stores_add_no_new_strict_types(self):
        self.assertEqual(self.result["new_strict"], [],
                         "a persisted store type denies unknown fields; a downgrade would refuse the file")
        self.assertEqual(self.result["stale_allowlist"], [], "remove relaxed types from the allowlist")
        self.assertTrue(self.result["ok"])

    def test_every_persisted_store_is_covered(self):
        self.assertEqual(set(self.policy["stores"]), PERSISTED_STORES)

    def test_the_allowlist_only_shrinks(self):
        rows = self.policy["strict_persisted_allowlist"]
        keys = [(row["store"], row["file"], row["type"]) for row in rows]
        self.assertEqual(keys, sorted(set(keys)), "keep the allowlist sorted and free of repeats")
        for row in rows:
            self.assertEqual(set(row), {"store", "file", "type"})
        try:
            base = serde.base_policy()
        except serde.AuditError as error:
            if os.environ.get("CI") or os.environ.get("GITHUB_ACTIONS"):
                self.fail("the allowlist cannot be compared with its base: %s" % error)
            self.skipTest("no base to compare the allowlist with: %s" % error)
        self.assertEqual(serde.allowlist_growth(self.policy, base), [],
                         "the allowlist may only lose rows; relax the new type instead of listing it")

    def test_stores_read_as_json_values_stay_free_of_strict_types(self):
        strict_stores = {row["store"] for row in self.result["found"]}
        self.assertFalse(strict_stores & {"config.json", "balance_input.json"})

    def test_inbound_request_dtos_remain_strict(self):
        self.assertGreaterEqual(len(self.policy["strict_request_dtos"]), 10)
        self.assertEqual(self.result["loose_request_dtos"], [])
        self.assertEqual(self.result["persisted_request_dtos"], [])

    def test_the_parser_sees_every_deny_unknown_fields_in_the_sources(self):
        strict = sum(1 for item in self.index if item["strict"])
        mentions = 0
        for base in serde.SOURCE_ROOTS:
            for file in (ROOT / base).rglob("*.rs"):
                path = file.relative_to(ROOT).as_posix()
                if "/target/" not in path and not serde._is_test_file(path):
                    text = serde.strip_comments(file.read_text(encoding="utf-8"))
                    mentions += sum(serde.DENY in text[a:b] for a, b in serde._attributes(text))
        self.assertEqual(strict, mentions)
        self.assertGreater(strict, 100)

    def test_standalone_run_passes(self):
        done = subprocess.run([sys.executable, "-I", "-X", "utf8", str(SCRIPT)], capture_output=True, text=True,
                              cwd=str(ROOT.parent), timeout=120)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertIn("serde direction policy: ok", done.stdout)


class Fixtures(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.manifest = json.loads((RELEASE / "manifest.json").read_text(encoding="utf-8"))
        cls.policy, cls.index, cls.result = repository()

    def load(self, name):
        return json.loads((RELEASE / name).read_text(encoding="utf-8"))

    def root_fields(self, store):
        root = self.policy["stores"][store]["roots"][0]
        return serde.field_names(serde.find_item(self.index, root["file"], root["type"], ("struct",)))

    def test_manifest_covers_every_persisted_store(self):
        self.assertEqual(self.manifest["schema_version"], 1)
        self.assertEqual(self.manifest["release"], "0.3.2")
        self.assertEqual(self.manifest["unknown_field"], UNKNOWN_FIELD)
        self.assertEqual(set(self.manifest["stores"]), PERSISTED_STORES)

    def test_no_stray_fixture_files(self):
        named = {"manifest.json"}
        for entry in self.manifest["stores"].values():
            named |= {entry["base"], entry["forward"]}
        self.assertEqual({file.name for file in RELEASE.iterdir()}, named)

    def test_forward_fixture_is_the_base_plus_one_unknown_field(self):
        for store, entry in self.manifest["stores"].items():
            with self.subTest(store):
                base, forward = self.load(entry["base"]), self.load(entry["forward"])
                self.assertNotIn(UNKNOWN_FIELD, base)
                self.assertIs(forward.pop(UNKNOWN_FIELD), True)
                self.assertEqual(forward, base)

    def test_the_unknown_field_is_unknown_to_the_code(self):
        for file in (ROOT / "rust").rglob("*.rs"):
            if "target" not in file.parts and file != RUST_TEST:
                self.assertNotIn(UNKNOWN_FIELD, file.read_text(encoding="utf-8"), file)

    def test_typed_store_fixtures_use_only_fields_the_root_type_declares(self):
        toggles = self.root_fields("toggles.json")
        self.assertLessEqual(set(self.load("toggles.json")), set(toggles))
        for required in ("schema_version", "auto_clear", "auto_restore", "ad_hoc_mode", "gate_queue_enabled",
                         "providers", "updated_at_ms"):
            self.assertIn(required, self.load("toggles.json"))
        schedules = self.root_fields("schedules.json")
        self.assertLessEqual(set(self.load("schedules.json")), set(schedules))
        self.assertIn("orphan_retries", schedules)
        self.assertEqual(set(self.load("schedules.json")), {"version", "items"})
        for store in ("toggles.json", "schedules.json"):
            self.assertNotIn(UNKNOWN_FIELD, self.root_fields(store))

    def test_fixture_versions_match_the_stores(self):
        self.assertEqual(self.load("toggles.json")["schema_version"], 1)
        self.assertEqual(self.load("schedules.json")["version"], 1)
        self.assertEqual(self.load("balance_input.json")["v"], 1)
        self.assertEqual(len(self.load("schedules.json")["items"]), 2)

    def test_forward_compat_expectation_follows_the_root_type(self):
        """A store loads a file with an unknown top-level field exactly when its root does not deny them."""
        for store, entry in self.manifest["stores"].items():
            with self.subTest(store):
                expected = "rejects_baselined" if self.result["strict_roots"][store] else "accepts"
                self.assertEqual(entry["forward_compat"], expected)
                if expected == "rejects_baselined":
                    root = self.policy["stores"][store]["roots"][0]
                    self.assertIn({"store": store, "file": root["file"], "type": root["type"]},
                                  self.policy["strict_persisted_allowlist"])

    def test_the_rust_test_loads_every_store_that_has_a_typed_loader(self):
        text = RUST_TEST.read_text(encoding="utf-8")
        self.assertIn("tests/fixtures/store_compat/v0.3.2", text)
        for store, entry in self.manifest["stores"].items():
            with self.subTest(store):
                self.assertIn(entry["loader"], ("rust", "static"))
                self.assertEqual('check("%s"' % store in text, entry["loader"] == "rust")
        # balance_input.json is read by the fw-cli binary as a JSON object, so only the audit covers it.
        self.assertEqual([store for store, entry in self.manifest["stores"].items() if entry["loader"] == "static"],
                         ["balance_input.json"])


if __name__ == "__main__":
    unittest.main()
