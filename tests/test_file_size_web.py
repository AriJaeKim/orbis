import json
import unittest

from file_size_support import Graph, POLICY_DATA, blobs, graph
from file_size.reachability_js import resolve
from file_size.scan_cache import ScanCache


class Web(unittest.TestCase):
    def test_union_and_extension_swap(self):
        files = {"a.ts": 'export { x } from "./tests/x"; import "./tests/y.js";'}
        files.update({"tests/" + p: "" for p in ["x.js", "x.ts", "x.ios.ts", "x.android.tsx",
                      "x.native.mjs", "x/index.cts", "y.ts", "y.tsx"]})
        self.assertEqual(graph(files).seen, set(files))

    def test_template_expression_import(self):
        source = 'const x = `before ${condition ? import("./tests/a.js") : null} after`'
        files = {"x.js": source, "tests/a.js": 'require("./b")', "tests/b.cjs": ""}
        self.assertEqual(graph(files).seen, set(files))

    def test_skip_noise(self):
        source = """// import("./missing")
        /* require(bad) */
        const x = "require(expr)";
        const y = `import('./no')`;
        """
        graph({"live.ts": source, "fixture.test.ts": "import(expr)"})

    def test_regex_does_not_hide_imports(self):
        for expression in ["/`/", r"/[a/`]\//gi", "a / b / c"]:
            with self.subTest(expression=expression):
                code = f'const x = {expression}; import "./tests/helper"'
                self.assertIn("tests/helper.js", graph({"a.js": code, "tests/helper.js": ""}).seen)

    def test_regex_after_control_condition(self):
        for condition in ("if (ok)", "while (f(ok))", "for (;ok;)", "with (obj)"):
            source = condition + ' /`/; import "./tests/hidden.js"'
            with self.subTest(condition=condition):
                self.assertIn("tests/hidden.js", graph({"a.js": source, "tests/hidden.js": ""}).seen)

    def test_regex_after_keyword_or_statement_block(self):
        for expr in ("if (ok) {} else /'/", "do /`/; while (ok)", "await /`/", "delete /`/",
                     "key in /`/", "for (let x of /`/) {}", "if (ok) {} /`/",
                     "if (ok) { const x = {}; } /`/", "function f() {} /`/",
                     "async function f() {} /`/", "function* f() {} /`/",
                     "export async function* f() {} /`/", "class C {} /`/",
                     "class C extends B {} /`/", "switch (x) {} /`/",
                     "if (ok) { {} /`/; }", "export default /`/"):
            with self.subTest(expr=expr):
                source = expr + """; import "./tests/next.js"; /'/"""
                self.assertIn("tests/next.js", graph({"a.js": source, "tests/next.js": ""}).seen)

    def test_declarations_after_asi_and_for_await_regexes(self):
        for prefix in ("const x = 1\nclass C {}", "const x = 1\nfunction f() {}",
                       "call() /*\n*/ async function f() {}", "for await (x of xs)",
                       "for await (x of xs) {}", "for await (x of /`/) {}"):
            with self.subTest(prefix=prefix):
                source = prefix + ' /`/; import "./tests/next.js"'
                self.assertIn("tests/next.js", graph({"a.js": source, "tests/next.js": ""}).seen)

    def test_regex_after_restricted_production_and_declaration(self):
        for keyword in ("return", "throw", "break", "continue", "yield"):
            with self.subTest(keyword=keyword):
                source = keyword + '\nclass C {} /"/.test(x); import "./tests/next.js"'
                self.assertIn("tests/next.js", graph({"a.js": source, "tests/next.js": ""}).seen)

    def test_regex_after_arrow_block(self):
        source = 'const f = () => {}\n/"/.test(s); import("./tests/b.js")'
        self.assertIn("tests/b.js", graph({"app.js": source, "tests/b.js": ""}).seen)

    def test_division_does_not_hide_imports(self):
        for left in ("{}", "function() {}", "obj.of", "a++", "a--", "of",
                     "async function f() {}", "function* f() {}", "class C {}",
                     "\nclass C {}", "\nasync function f() {}"):
            source = f'const ratio = {left} / import("./tests/hidden.js") / n'
            with self.subTest(left=left):
                self.assertIn("tests/hidden.js", graph({"a.js": source, "tests/hidden.js": ""}).seen)

    def test_nested_template_braces_and_imports(self):
        for inner in ("`a}b`", "`{`", '`x${`y}`}`'):
            source = 'const s = `outer ${' + inner + '}`; import "./tests/hidden.js"'
            with self.subTest(inner=inner):
                self.assertIn("tests/hidden.js", graph({"a.js": source, "tests/hidden.js": ""}).seen)
        graph({"a.js": 'const s = `outer ${`{`}`;'})
        source = 'const s = `outer ${`x}${import("./tests/hidden.js")}`}`;'
        self.assertIn("tests/hidden.js", graph({"a.js": source, "tests/hidden.js": ""}).seen)

    def test_vite_async_and_block_callbacks(self):
        obj = '{build:{rollupOptions:{input:"tests/app.ts"}},test:{setup:()=>import(dynamic)}}'
        for callback in ("async ({ mode }) => (" + obj + ")", "({ mode }) => { return " + obj + "; }"):
            config = "export default defineConfig(" + callback + ")"
            with self.subTest(callback=callback):
                self.assertIn("tests/app.ts", graph({"vite.config.ts": config, "tests/app.ts": ""}).seen)

    def test_vite_unknown_return_is_dynamic(self):
        for body in ("{ return config; }", "{ if (mode) return {}; return config; }",
                     "({}) || other", "({ ...settings })", "{ return {} || config; }"):
            config = "export default defineConfig(async ({ mode }) => " + body + ")"
            with self.subTest(body=body), self.assertRaisesRegex(ValueError, "dynamic Vite config"):
                graph({"vite.config.ts": config})

    def test_vite_spread_can_hide_inputs(self):
        for build in ("{...opts}", "{rollupOptions:{...opts}}",
                      '{rollupOptions:{input:"app.js", ...opts}}'):
            with self.subTest(build=build), self.assertRaisesRegex(ValueError, "dynamic Vite config"):
                graph({"vite.config.ts": "export default {build:" + build + "}", "app.js": ""})

    def test_vite_requires_explicit_nested_fields(self):
        for obj in ("resolve:{...opts}", 'resolve:{["alias"]:aliases}', "build:{rollupOptions}",
                    "build:{get rollupOptions(){return opts}}", 'build:{rollupOptions:{["input"]:x}}'):
            with self.subTest(obj=obj), self.assertRaisesRegex(ValueError, "dynamic Vite config"):
                graph({"vite.config.ts": "export default {" + obj + "}"})

    def test_vite_alias_entry_spreads(self):
        for entry in ('...opts, find:"@", replacement:"./tests"',
                      'find:"@", replacement:"./tests", ...opts'):
            with self.subTest(entry=entry), self.assertRaisesRegex(ValueError, "dynamic Vite"):
                graph({"vite.config.js": "export default {resolve:{alias:[{" + entry + "}]}}"})

    def test_vite_callback_object(self):
        config = """export default defineConfig(({ mode }) => ({
          resolve: {alias: {"@": "./tests"}},
          build: {rollupOptions: {input: "tests/app.ts"}},
          test: {setup: () => import("./tests/setup.ts")}
        }))"""
        files = {"vite.config.ts": config, "tests/app.ts": 'import "@/helper"',
                 "tests/helper.ts": "", "tests/setup.ts": "import(dynamic)"}
        self.assertEqual(graph(files).seen, set(files) - {"tests/setup.ts"})

    def test_worker_urls_without_dot_are_relative(self):
        for worker in ("Worker", "SharedWorker"):
            for entry in ("web/entry.js", "web/index.html"):
                code = f'new {worker}("tests/worker.js?v=1")'
                if entry.endswith("html"):
                    code = f"<script>{code}</script>"
                with self.subTest(entry=entry, worker=worker):
                    files = {entry: code, "web/tests/worker.js": ""}
                    self.assertEqual(graph(files).seen, set(files))

    def test_external_worker_uses_script_and_document_bases(self):
        for worker in ("Worker", "SharedWorker"):
            for base, src, folder in (("", "assets/main.js", "web"),
                                      ('<base href="public/">', "../assets/main.js", "web/public")):
                files = {"web/index.html": f'{base}<script src="{src}"></script>',
                         "web/assets/main.js": f'new {worker}("tests/b.js?v=1")',
                         f"{folder}/tests/b.js": ""}
                with self.subTest(worker=worker, base=base):
                    self.assertEqual(graph(files).seen, set(files))
                    files["web/assets/tests/b.js"] = ""
                    self.assertEqual(graph(files).seen, set(files))

    def test_import_meta_worker_ignores_document_relative_decoy(self):
        for worker in ("Worker", "SharedWorker"):
            with self.subTest(worker=worker):
                files = {"web/index.html": '<script type="module" src="assets/main.js"></script>',
                         "web/assets/main.js": f'new {worker}(new URL("tests/w.js", import.meta.url))',
                         "web/tests/w.js": "", "web/assets/tests/w.js": ""}
                caps = graph(files).caps
                self.assertEqual(caps["web/assets/tests/w.js"], 500)
                self.assertEqual(caps["web/tests/w.js"], 1000)
                del files["web/assets/tests/w.js"]
                with self.assertRaisesRegex(ValueError, "unresolved worker"):
                    graph(files)

    def test_workers_in_transitive_modules_share_all_document_bases(self):
        for worker in ("Worker", "SharedWorker"):
            files = {"web/index.html": '<script src="assets/main.js"></script>',
                     "web/other.html": '<base href="public/"><script src="../assets/main.js"></script>',
                     "web/assets/main.js": 'import "./chain.js"',
                     "web/assets/chain.ts": 'export * from "./main.js"; import("./helper.js")',
                     "web/assets/helper.js": f'new {worker}("tests/b.js")',
                     "web/tests/b.js": "", "web/public/tests/b.js": ""}
            with self.subTest(worker=worker):
                self.assertEqual(graph(files).seen, set(files))
                files["web/assets/tests/b.js"] = ""
                self.assertEqual(graph(files).seen, set(files))

    def test_inline_module_passes_base_to_imported_worker(self):
        files = {"index.html": '<base href="web/"><script type="module">import "./lib/main.js"</script>',
                 "web/lib/main.js": 'new Worker("tests/w.js")', "web/tests/w.js": ""}
        self.assertEqual(graph(files).seen, set(files))
        del files["web/tests/w.js"]
        with self.assertRaisesRegex(ValueError, "unresolved worker"):
            graph(files)

    def test_nested_import_scripts_keeps_each_worker_base(self):
        files = {"app.js": 'new Worker("tests/a/run.js"); new SharedWorker("tests/b/run.js")',
                 "tests/a/run.js": 'importScripts("../shared.js")',
                 "tests/b/run.js": 'importScripts("../shared.js")',
                 "tests/shared.js": 'self.importScripts("live.js")',
                 "tests/a/live.js": "", "tests/b/live.js": ""}
        self.assertEqual(graph(files).seen, set(files))
        del files["tests/b/live.js"]
        with self.assertRaisesRegex(ValueError, "unresolved worker.*live.js from tests/b"):
            graph(files)

    def test_resolve_requeues_seen_script_once_for_new_bases(self):
        script = "shared.js"
        g = graph({script: ""})
        bases = ((g.document_bases, {"web"}), (g.worker_bases, {"jobs"}))
        resolve(g, script, bases=bases)
        self.assertEqual(g.document_bases[script], {"web"})
        self.assertEqual(g.worker_bases[script], {"jobs"})
        self.assertEqual(g.queue, [script])
        g.walk()
        resolve(g, script, bases=bases)
        self.assertFalse(g.queue)
        self.assertFalse(g.pending)

    def test_import_scripts_fallback_waits_for_worker_discovery(self):
        shared = "lib/shared.js"
        source = 'importScripts("tests/live.js")'
        cache = ScanCache()
        # Heap order visits the shared helper before or after the worker entry.
        for folder in ("a", "z"):
            with self.subTest(folder=folder):
                tree = blobs({"app.js": f'new Worker("{folder}/start.js")',
                              f"{folder}/start.js": 'importScripts("../lib/shared.js")',
                              shared: source, f"{folder}/tests/live.js": "", "lib/tests/live.js": ""})
                tree.cache = cache
                g = Graph(tree, POLICY_DATA).walk()
                self.assertEqual(g.caps[f"{folder}/tests/live.js"], 500)
                self.assertEqual(g.caps["lib/tests/live.js"], 1000)
        standalone = graph({shared: source, "lib/tests/live.js": ""})
        self.assertEqual(standalone.caps["lib/tests/live.js"], 500)

    def test_worker_location_in_an_imported_script_uses_the_worker_base(self):
        files = {"app.js": 'new Worker("tests/start.js")',
                 "tests/start.js": 'importScripts("lib/shared.js")',
                 "tests/lib/shared.js": 'new Worker(new URL("child.js", self.location.href))',
                 "tests/child.js": ""}
        self.assertEqual(graph(files).seen, set(files))

    def test_worker_bases_propagate_through_shared_module_cycle(self):
        files = {"app.js": 'new Worker("tests/a/run.js", {type:"module"});'
                           'new Worker("tests/b/run.js", {type:"module"})',
                 "tests/a/run.js": 'import "../shared.js"',
                 "tests/b/run.js": 'import("../shared.js")',
                 "tests/shared.js": 'export * from "./loader.js"',
                 "tests/loader.js": 'import "./shared.js"; new Worker("child.js")',
                 "tests/a/child.js": "", "tests/b/child.js": ""}
        self.assertEqual(graph(files).seen, set(files))

    def test_string_worker_cannot_resolve_missing_module_relative_worker(self):
        files = {"app.js": 'new Worker("tests/run.js", {type:"module"})',
                 "tests/run.js": 'import "./shared/loader.js"',
                 "tests/shared/loader.js": 'new Worker(new URL("child.js", import.meta.url));'
                                           'new Worker("child.js")',
                 "tests/child.js": ""}
        with self.assertRaisesRegex(ValueError, "unresolved worker child.js"):
            graph(files)

    def test_worker_import_scripts_rejects_dynamic_arguments(self):
        for args in ('url', '"first.js", choose(a, b)', '...urls'):
            files = {"app.js": 'new Worker("tests/worker.js")',
                     "tests/worker.js": f'self.importScripts({args})', "tests/first.js": ""}
            with self.subTest(args=args), self.assertRaisesRegex(ValueError, "unmapped dynamic JS dependency"):
                graph(files)

    def test_worker_and_glob(self):
        files = {"a.ts": 'new Worker(new URL("./tests/a.ts?worker",import.meta.url));'
                 'new SharedWorker("./tests/b.ts?sharedworker"); import.meta.globEager("./tests/*.js")',
                 "tests/a.ts": "", "tests/b.ts": "", "tests/c.js": ""}
        self.assertEqual(graph(files).seen, set(files))

    def test_fail_closed_and_data(self):
        for code in ["import(expr)", "require(foo)", "import.meta.glob(pattern)", "new Worker(expr)",
                     'require("./a.txt")', 'import("./missing")', 'require("#missing")',
                     'new Worker("./data.json")']:
            with self.subTest(code=code), self.assertRaises(ValueError):
                graph({"index.ts": code, "a.txt": "", "data.json": "{}"})
        graph({"x.ts": 'import data from "./data.json"', "data.json": "{}"})

    def test_node_imports(self):
        obj = {"imports": {"#impl": {"node": "./tests/helper.cjs", "default": "./tests/helper.js"},
                           "#foo/*": "./tests/*.mjs"}}
        files = {"package.json": json.dumps(obj), "x.js": 'require("#impl");import("#foo/y")',
                 "tests/helper.cjs": "", "tests/helper.js": "", "tests/y.mjs": ""}
        self.assertEqual(graph(files).seen, set(files) - {"package.json"})

    def test_paths_alias_and_vite_inputs(self):
        files = {"tsconfig.json": json.dumps({"extends": "expo/tsconfig.base", "compilerOptions": {
                     "paths": {"@/*": ["tests/*"]}}}),
                 "vite.config.ts": 'export default {resolve:{alias:{"~":"./tests"}},'
                 'build:{rollupOptions:{input:["tests/app.html"]}},test:{include:["bad"]}}',
                 "tests/app.html": '<script>import("@/helper"); require("~/other");</script>',
                 "tests/helper.ts": "", "tests/other.tsx": ""}
        self.assertEqual(graph(files).seen, set(files) - {"tsconfig.json"})
        for field in ["build:{rollupOptions:{input:dynamic}}", "resolve:{alias:{key:dynamic}}"]:
            with self.assertRaises(ValueError):
                graph({"vite.config.ts": "export default {" + field + "}"})

    def test_importmaps_precede_script_traversal(self):
        files = {"app.js": 'import "local"',
                 "z.html": '<script type="importmap">{"imports":{"local":"./tests/z.js"}}</script>',
                 "a.html": '<script type="importmap">{"imports":{"local":"./tests/a.js"}}</script>',
                 "tests/a.js": "", "tests/z.js": ""}
        for order in (files, dict(reversed(files.items()))):
            with self.subTest(first=next(iter(order))):
                self.assertEqual(graph(order).seen, set(files))
        files["package.json"] = json.dumps({"scripts": {"build": "node -e 'require(\"local\")'"}})
        del files["app.js"]
        self.assertIn("tests/a.js", graph(files).seen)

    def test_importmap_includes_all_scoped_targets(self):
        mapping = {"scopes": {"./a/": {"pkg/": "../tests/a/"}, "./b/": {"pkg/": "../tests/b/"}}}
        files = {"pages/a/app.js": 'import "pkg/x.js"', "tests/a/x.js": "", "tests/b/x.js": ""}
        for default in (False, True):
            if default:
                mapping["imports"] = {"pkg/": "../tests/default/"}
                files["tests/default/x.js"] = ""
            files["pages/index.html"] = f'<script type="importmap">{json.dumps(mapping)}</script>'
            with self.subTest(default=default):
                self.assertEqual(graph(files).seen, set(files))

    def test_importmap_remaps_relative_imports_before_lookup(self):
        mapping = {"imports": {"./a.js": "./tests/default.js"},
                   "scopes": {"./": {"./a.js": "./tests/scoped.js"}}}
        files = {"index.html": f'<script type="importmap">{json.dumps(mapping)}</script>',
                 "entry.js": 'import "./a.js"', "tests/default.js": "", "tests/scoped.js": ""}
        self.assertEqual(graph(files).seen, set(files))
        files["a.js"] = ""
        self.assertEqual(graph(files).seen, set(files))

    def test_importmap_root_paths_and_prefixes(self):
        for key, spec, target in (("/a.js", "./a.js", "/tests/a.js"),
                                  ("./a.js", "/a.js", "./tests/a.js"),
                                  ("./", "./a.js", "./tests/"),
                                  ("/", "./a.js", "/tests/"),
                                  ("pkg/", "pkg/a.js", "/tests/")):
            mapping = {"imports": {key: target}}
            files = {"index.html": f'<script type="importmap">{json.dumps(mapping)}</script>',
                     "entry.js": f'import "{spec}"', "tests/a.js": ""}
            with self.subTest(key=key):
                self.assertEqual(graph(files).seen, set(files))

    def test_importmap_matches_full_url_before_filesystem_lookup(self):
        for suffix in ("?v=1", "#part", "?v=1#part"):
            mapping = {"imports": {"./a.js" + suffix: "./tests/mapped.js?raw#x",
                                   "./a.js": "./tests/other.js"}}
            files = {"index.html": f'<script type="importmap">{json.dumps(mapping)}</script>',
                     "entry.js": f'import "./a.js{suffix}"', "a.js": "",
                     "tests/mapped.js": "", "tests/other.js": ""}
            with self.subTest(suffix=suffix):
                self.assertEqual(graph(files).seen, set(files) - {"tests/other.js"})

    def test_package_and_repository_root_urls_agree(self):
        for key, spec in (("/a.js", "../a.js"), ("../a.js", "/a.js")):
            mapping = {"imports": {key: "/tests/mapped.js"}}
            files = {"web/package.json": "{}", "web/pages/index.html":
                     f'<script type="importmap">{json.dumps(mapping)}</script>',
                     "web/lib/entry.js": f'import "{spec}"; import "/tests/plain.js#part"',
                     "web/tests/mapped.js": "", "web/tests/plain.js": ""}
            with self.subTest(key=key):
                seen = graph(files).seen
                self.assertIn("web/tests/mapped.js", seen)
                self.assertIn("web/tests/plain.js", seen)
        files = {"lib/entry.js": 'import "/tests/plain.js?v=1"', "tests/plain.js": ""}
        self.assertEqual(graph(files).seen, set(files))

    def test_nested_package_cannot_change_importmap_site_root(self):
        for key in ("/a.js", "./a.js", "/"):
            mapping = {"imports": {key: "/tests/" if key == "/" else "/tests/a.js"}}
            files = {"web/index.html": f'<script type="importmap">{json.dumps(mapping)}</script>',
                     "web/package.json": "{}", "web/lib/package.json": "{}",
                     "web/lib/entry.js": 'import "/a.js"', "web/lib/a.js": "",
                     "web/tests/a.js": ""}
            with self.subTest(key=key):
                self.assertIn("web/tests/a.js", graph(files).seen)

    def test_relative_importmap_key_uses_page_base(self):
        mapping = {"scopes": {"./lib/": {"./lib/a.js": "./tests/scoped.js"}}}
        files = {"web/index.html": f'<script type="importmap">{json.dumps(mapping)}</script>',
                 "web/lib/entry.js": 'import "./a.js"', "web/tests/scoped.js": ""}
        self.assertEqual(graph(files).seen, set(files))

    def test_importmap_applies_to_sibling_script_and_its_imports(self):
        files = {"pages/index.html": '<script type="importmap">{"imports":{"local":"../tests/x.js"}}'
                 '</script><script type="module" src="../scripts/main.js"></script>',
                 "scripts/main.js": 'import "./util.js"', "scripts/util.js": 'import "local"',
                 "tests/x.js": ""}
        self.assertEqual(graph(files).seen, set(files))

    def test_importmap_and_css(self):
        files = {"web/index.html": """
          <script type="importmap">{"imports":{"three":"https://cdn.example/three.js",
            "three/addons/":"./tests/", "local":"./tests/impl.js"}}</script>
          <script>import("three"); import("three/addons/controls/OrbitControls.js"); import("local")</script>
          <script type="application/json">import(expr)</script>
          <link rel="stylesheet" href="./tests/a.css"><script src="/tests/b.js"></script>
        """, "web/tests/controls/OrbitControls.js": "", "web/tests/impl.js": "",
                 "tests/b.js": "", "web/tests/a.css": '@import "./b.css";', "web/tests/b.css": ""}
        # Without a declared site root or a package, absolute URLs use the repository root.
        self.assertEqual(graph(files, site_roots=[]).seen, set(files))
        files["web/package.json"] = "{}"
        files["web/tests/b.js"] = files.pop("tests/b.js")
        self.assertEqual(graph(files).seen, set(files) - {"web/package.json"})

    def test_vitest_block_is_not_a_production_entry(self):
        config = 'export default {test:{setup:()=>import("./tests/setup.js")}}'
        g = graph({"vite.config.ts": config, "tests/setup.js": "import(dynamic)"})
        self.assertNotIn("tests/setup.js", g.seen)

    def test_node_alias_and_static_cwd(self):
        files = {"tools/app.cjs": 'const exe=process.execPath; const cp=require("child_process");'
                 'cp.spawn(exe, ["a.js"],{cwd:path.join(__dirname,"..","tests")})', "tests/a.js": ""}
        self.assertEqual(graph(files).seen, set(files))
        with self.assertRaises(ValueError):
            graph({"app.js": 'import cp from "child_process";const exe=process.execPath;cp.spawn(exe,[x])'})

    def test_exec_requires_child_process_binding(self):
        for binding, call in [('import { exec as run } from "node:child_process"', "run"),
                              ('const {exec} = require("child_process")', "exec"),
                              ('import * as cp from "child_process"', "cp.exec"),
                              ('const cp = require("child_process")', "cp.exec"),
                              ('const run = require("child_process").exec', "run"),
                              ('import cp, {exec} from "child_process"', "exec"),
                              ('const cp = require("child_process"); const {exec:run} = cp', "run"),
                              ('', 'require("child_process").exec')]:
            with self.subTest(binding=binding):
                source = f'{binding}; regex.exec(line); {call}("node tests/x.js")'
                self.assertIn("tests/x.js", graph({"app.js": source, "tests/x.js": ""}).seen)
        graph({"app.js": 'import {spawn} from "child_process"; exec(line); regex.exec(line)'})

    def test_child_process_literals_must_be_bound_individually(self):
        for expr in ('await import("node:child_process")', 'import("child_process").then(use)',
                     'createRequire(url)("child_process")', 'import "child_process"',
                     'require("child_process" + suffix)', 'const name = "node:child_process"',
                     'const {"child_process": other} = cp'):
            with self.subTest(expr=expr), self.assertRaisesRegex(ValueError, "dynamic child_process import"):
                graph({"app.js": 'import cp from "child_process"; ' + expr})

    def test_node_trailing_callback_preserves_arguments_and_options(self):
        for callback in ("(err, out) => log(out)", "function done(err) {}", "err => {}"):
            for call in ('execFile("node", ["tests/b.js"]', 'exec("node tests/b.js"',
                         'execFile("node", ["b.js"], {cwd:"tests"}',
                         'exec("node b.js", {cwd:"tests"}'):
                source = f'import cp from "child_process"; cp.{call}, {callback})'
                with self.subTest(source=source):
                    self.assertIn("tests/b.js", graph({"app.js": source, "tests/b.js": ""}).seen)
            graph({"app.js": f'import cp from "child_process"; cp.execFile("echo", {callback})'})
        for expr in ("opts", "function() {}()", "(() => opts)()"):
            source = f'import cp from "child_process"; cp.execFile("echo", {expr})'
            with self.subTest(expr=expr), self.assertRaisesRegex(ValueError, "dynamic child_process options"):
                graph({"app.js": source})

    def test_child_process_local_alias(self):
        for binding in ('import {exec} from "node:child_process"', 'const {exec}=require("child_process")'):
            source = binding + '; const run = exec; regex.exec(line); run("node tests/x.js")'
            with self.subTest(binding=binding):
                self.assertIn("tests/x.js", graph({"app.js": source, "tests/x.js": ""}).seen)

    def test_child_process_comma_declarations(self):
        for keyword in ("const", "let", "var"):
            for binding in ("run = cp.exec", "run = (cp.exec)", "run = ((cp.exec))",
                            "{exec: run} = cp", "exe = process.execPath, run = cp.spawn"):
                call = 'run(exe, ["tests/x.js"])' if "spawn" in binding else 'run("node tests/x.js")'
                source = f'{keyword} cp = require("child_process"), {binding}; {call}'
                with self.subTest(source=source):
                    self.assertIn("tests/x.js", graph({"app.js": source, "tests/x.js": ""}).seen)

    def test_node_parenthesized_receivers(self):
        for receiver in ('(cp)', '((cp))', '(require("child_process"))', '((require("node:child_process")))'):
            with self.subTest(receiver=receiver):
                source = f'const cp=require("child_process"); const run={receiver}.execFile;'
                source += 'run("node", ["tests/a.js"])'
                self.assertIn("tests/a.js", graph({"app.js": source, "tests/a.js": ""}).seen)
                direct = f'const cp=require("child_process"); {receiver}.execFile("node", ["tests/b.js"])'
                self.assertIn("tests/b.js", graph({"app.js": direct, "tests/b.js": ""}).seen)

    def test_parenthesized_process_methods(self):
        for callee in ("(cp.execFile)", "(((cp).execFile))", "((run))"):
            source = ('import cp, {execFile as run} from "child_process"; '
                      f'const result = {callee}("node", ["tests/child.js"])')
            with self.subTest(callee=callee):
                self.assertIn("tests/child.js", graph({"app.js": source, "tests/child.js": ""}).seen)

    def test_unanalyzed_process_references_require_mapping(self):
        for ref in ("cp.execFile", "run"):
            for expr in ("promisify({})", "{}.call(ctx, cmd)", "Reflect.apply({}, ctx, args)",
                         "({{r: {}}})", "let r; r = {}", "const r = {}.bind(cp)",
                         "promisify({})(cmd)", "const r = ({}) || fallback"):
                source = 'import cp, {execFile as run} from "child_process"; ' + expr.format(ref)
                with self.subTest(source=source), self.assertRaisesRegex(
                        ValueError, "dynamic child_process reference"):
                    graph({"app.js": source})

    def test_process_shell_options(self):
        for method in ("spawn", "execFile", "spawnSync", "execFileSync"):
            for option in ("true", '"/bin/sh"', "flag"):
                prefix = f'import cp from "child_process"; cp.{method}'
                with self.subTest(method=method, option=option):
                    source = prefix + f'("node tests/child.js", {{shell: {option}}})'
                    self.assertIn("tests/child.js", graph({"app.js": source, "tests/child.js": ""}).seen)
                    with self.assertRaisesRegex(ValueError, "dynamic"):
                        graph({"app.js": prefix + f'(cmd, [], {{shell: {option}}})'})
        source = 'import cp from "child_process"; cp.spawn("node", ["tests/child.js"], {shell:true})'
        self.assertIn("tests/child.js", graph({"app.js": source, "tests/child.js": ""}).seen)
        for options in ("{...opts}", "{[key]: true}"):
            source = 'import cp from "child_process"; cp.spawn("node tests/child.js", ' + options + ')'
            with self.subTest(options=options), self.assertRaisesRegex(ValueError, "dynamic child_process"):
                graph({"app.js": source})
        source = 'import cp from "child_process"; cp.spawn("node tests/child.js", {shell:false})'
        self.assertNotIn("tests/child.js", graph({"app.js": source, "tests/child.js": ""}).seen)

    def test_process_options_must_be_explicit(self):
        for method in ("spawn", "spawnSync", "execFile", "execFileSync"):
            for options in ("opts", "[], opts", "{get shell(){return true}}", "{shell}", "[], {...opts}",
                            '[], {["shell"]: true}', '{} && opts'):
                source = f'import cp from "child_process"; cp.{method}("node tests/b.js", {options})'
                with self.subTest(source=source), self.assertRaisesRegex(ValueError, "dynamic child_process options"):
                    graph({"app.js": source, "tests/b.js": ""})

    def test_process_module_and_destructuring(self):
        prefix = 'const cp = require("node:child_process"); '
        for ref in ('const {"execFile": run} = cp; run', 'cp.default.execFile',
                    'const m = cp; m.default.execFile', 'const run = cp.default.execFile; run'):
            source = prefix + ref + '("node", ["tests/b.js"])'
            with self.subTest(ref=ref):
                self.assertIn("tests/b.js", graph({"app.js": source, "tests/b.js": ""}).seen)
        for field in ('execFile = null', 'execFile: run = null', '...rest', '["execFile"]: run'):
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, "dynamic child_process destructuring"):
                graph({"app.js": prefix + f'const {{{field}}} = cp'})
        for escape in ('let m; m = cp', 'run(cp)', 'run((cp))', 'const m = cp || other',
                       'run(require("child_process"))', 'run(cp).execFile("node", args)'):
            with self.subTest(escape=escape), self.assertRaisesRegex(ValueError, "dynamic child_process reference"):
                graph({"app.js": prefix + escape})

    def test_indirect_child_process_access_requires_mapping(self):
        for receiver in ('cp', '((cp))', 'require("child_process")', '(require("node:child_process"))'):
            for access in ('?.execFile', '["execFile"]', '[expr]', '?.[expr]', '.execFile?.'):
                source = f'import cp from "child_process"; {receiver}{access}("node", ["tests/b.js"])'
                with self.subTest(source=source), self.assertRaisesRegex(ValueError, "dynamic child_process"):
                    graph({"app.js": source, "tests/b.js": ""})

    def test_node_requires_complete_stable_executable(self):
        prefix = 'import cp from "node:child_process"; '
        for code in ('cp.spawnSync(getNode(), ["-e", code])', 'cp.execFileSync(...a)',
                     'cp.execFileSync(exe, ["tests/helper.cjs"])',
                     'const exe = "no" + "de"; cp.spawn(exe)',
                     'const exe = "no"\n + "de"; cp.spawn(exe)',
                     'let exe = "echo"; exe = "node"; cp.spawn(exe)',
                     'let exe = "no"; exe += "de"; cp.spawn(exe)',
                     'let exe = "echo"; (exe) = "node"; cp.spawn(exe)',
                     'const exe = "echo"; function go(exe) { cp.spawn(exe) }',
                     'let exe = "echo"; [exe] = config; cp.spawn(exe)',
                     'const exe = process.execPath.slice(1); cp.spawn(exe, ["tests/a.js"])'):
            with self.subTest(code=code), self.assertRaisesRegex(ValueError, "dynamic executable"):
                graph({"app.js": prefix + code, "tests/a.js": "", "tests/helper.cjs": ""})
        for binding in ('const exe = "node"\n', 'let exe = process.execPath, arg = 1;'):
            source = prefix + binding + 'cp.spawn(exe, ["-e", \'require("./tests/a")\'])'
            self.assertIn("tests/a.js", graph({"app.js": source, "tests/a.js": ""}).seen)

    def test_child_process_preload_options(self):
        for call in ('fork("main.js", ', 'spawn("node", ["main.js"], ',
                     'execFile("node", ["main.js"], ', 'exec("node main.js", '):
            with self.subTest(call=call):
                opts = ('{execArgv:["-r","./tests/a","--require=./tests/b","--import","./tests/c"],'
                        'env:{MODE:"test"}}')
                files = {"app.js": 'import cp from "child_process"; cp.' + call + opts + ")",
                         "main.js": "", "tests/a.js": "", "tests/b.cjs": "", "tests/c.mjs": ""}
                self.assertEqual(graph(files).seen, set(files))
        source = 'require("child_process").fork("main.js", [], {execArgv:["-r","./helper"], cwd:"tests"})'
        files = {"app.js": source, "tests/main.js": "", "tests/helper.js": ""}
        self.assertIn("tests/helper.js", graph(files).seen)

    def test_fork_dispatches_the_effective_interpreter_and_flags(self):
        for options, target in (
            ("""execArgv:["-e","require('./tests/a')"]""", "tests/a.js"),
            ("""execPath:process.execPath, execArgv:["--print=require('./tests/a')"]""", "tests/a.js"),
            ('execArgv:["--loader","./tests/a.mjs"]', "tests/a.mjs"),
            ('execPath:"python", execArgv:["-c","import tests.a"]', "tests/a.py"),
            ('execPath:"python3", execArgv:["-mtests.a"]', "tests/a/__main__.py"),
        ):
            for child_args in ("", '["payload"], '):
                source = 'require("child_process").fork("main.js", ' + child_args + "{" + options + "})"
                with self.subTest(source=source):
                    self.assertIn(target, graph({"app.js": source, "main.js": "", target: ""}).seen)

    def test_fork_rejects_unknown_exec_path(self):
        for expr in ("binary", "process.execPath || other", '"node" + suffix'):
            source = 'require("child_process").fork("main.js", [], {execPath:' + expr + '})'
            with self.subTest(expr=expr), self.assertRaisesRegex(ValueError, "dynamic child_process execPath"):
                graph({"app.js": source, "main.js": ""})

    def test_child_process_dynamic_preload_options(self):
        for options in ("execArgv: flags", "execArgv: [...flags]", 'execArgv: ["-r", mod]',
                        'execArgv: [] || flags', 'env: {NODE_OPTIONS: "--require ./a"}',
                        'env: {"NODE_OPTIONS": value}', 'env: {...process.env}', 'execArgv: [], env: vars',
                        'env: {[key]: value}', 'env: vars'):
            with self.subTest(options=options), self.assertRaisesRegex(ValueError, "dynamic child_process"):
                graph({"app.js": 'require("child_process").fork("main.js", {' + options + '})', "main.js": ""})
        with self.assertRaisesRegex(ValueError, "unresolved"):
            graph({"app.js": 'require("child_process").fork("main.js", {execArgv:["--import=./missing"]})',
                   "main.js": ""})
        prefix = 'require("child_process").spawnSync("cargo", [], '
        graph({"app.js": prefix + '{env:{...process.env, MODE:flag}})'})
        for fields in ("execArgv: [], env: {...process.env}", "env: {...process.env, NODE_OPTIONS: flag}"):
            with self.subTest(fields=fields), self.assertRaisesRegex(ValueError, "environment preload"):
                graph({"app.js": prefix + "{" + fields + "})"})

    def test_node_spawn_wrapper_vector(self):
        source = """import cp from "child_process";
                    cp.spawn("timeout", ["10", "node", "-e", "require('./tests/a')"])"""
        self.assertIn("tests/a.js", graph({"app.js": source, "tests/a.js": ""}).seen)

    def test_node_preloads(self):
        for option in ("-r ", "--require ", "--import ", "--require=", "--import=",
                       "--loader ", "--loader=", "--experimental-loader ", "--experimental-loader="):
            for ext in (".js", ".cjs", ".mjs", ".ts"):
                files = {"build.sh": f"node {option}./tests/helper main.js", "main.js": "",
                         "tests/helper" + ext: ""}
                with self.subTest(option=option, ext=ext):
                    self.assertEqual(graph(files).seen, set(files))
        for preload in ("$MODULE", "./tests/missing"):
            with self.assertRaises(ValueError):
                graph({"build.sh": f"node -r {preload} main.js", "main.js": ""})

    def test_escaped_node_bindings_options_and_code(self):
        source = (r'const {"exec\u0046ile": run} = require("node:\u0063hild_process");'
                  r'run("n\x6fde tests/\u{61}.js", {"sh\u0065ll":true})')
        self.assertIn("tests/a.js", graph({"app.js": source, "tests/a.js": ""}).seen)
        source = (r'''require('child_process').spawn("node", ["-e", '''
                  r'''"require(\"./tests/a\")\n\t\rrequire(\'./tests/b\')"])''')
        files = {"app.js": source, "tests/a.js": "", "tests/b.js": ""}
        self.assertEqual(graph(files).seen, set(files))
        source = r'''require("./tests/\\u0061.js")'''
        self.assertIn("tests/u0061.js", graph({"app.js": source, "tests/u0061.js": ""}).seen)

    def test_node_named_callback(self):
        prefix = 'const cp = require("child_process")\nfunction done(err) {} '
        for call in ('exec("node tests/a.js", done)', 'execFile("node", ["tests/a.js"], done)',
                     'execFile("node", ["a.js"], {cwd:"tests"}, done)'):
            self.assertIn("tests/a.js", graph({"app.js": prefix + "cp." + call, "tests/a.js": ""}).seen)
        for code in ("done = opts; cp.execFile('echo', done)", "cp.exec('echo', opts, done)",
                     "function go(done) { cp.exec('echo', done) }"):
            with self.assertRaisesRegex(ValueError, "dynamic child_process options"):
                graph({"app.js": prefix + code})

    def test_dot_base_preserves_document_directory(self):
        for base in (".", ".?v=1#fragment", "./", "child/.."):
            with self.subTest(base=base):
                page = f'<base href="{base}"><script src="tests/a.js"></script>'
                files = {"web/index.html": page, "web/tests/a.js": "", "tests/a.js": ""}
                self.assertEqual(graph(files).seen, {"web/index.html", "web/tests/a.js"})

    def test_html_base_applies_to_importmaps_and_links(self):
        page = ('<base href="app/"><script type="importmap">'
                '{"imports":{"helper":"../tests/mapped.js"}}</script>'
                '<script type="module">import "helper"</script>'
                '<link rel="modulepreload" href="../tests/linked.js">'
                '<link rel="stylesheet" href="../tests/style.css">')
        files = {"web/index.html": page, "web/tests/mapped.js": "", "web/tests/linked.js": "",
                 "web/tests/style.css": ""}
        self.assertEqual(graph(files).seen, set(files))

    def test_node_processes(self):
        for code in ['spawnSync(process.execPath, ["tests/helper.cjs"])', 'fork("tests/helper.cjs")',
                     'spawn("node", ["helper.cjs"], {cwd:"tests"})',
                     'execFileSync("node", ["tests/helper.cjs"])', 'exec("node tests/helper.cjs")',
                     'run("node", ["tests/helper.cjs"])']:
            binding = "spawn:run" if code.startswith("run(") else code.partition("(")[0]
            source = f'const {{{binding}}}=require("node:child_process");' + code
            with self.subTest(code=code):
                self.assertIn("tests/helper.cjs", graph({"x.js": source, "tests/helper.cjs": ""}).seen)
        for code in ['fork(foo)', 'spawn("node",[foo])', 'execFile("python",["a.py"],{cwd:x})',
                     'spawn("node",["missing.js"])', 'execSync(cmd)']:
            with self.assertRaises(ValueError):
                graph({"x.js": 'import cp from "child_process";cp.' + code})


class Commands(unittest.TestCase):
    def test_attached_interpreter_arguments(self):
        for program, arg, target in (
            ("node", "--eval=require('./tests/a')", "tests/a.js"),
            ("node", "--print=require('./tests/a')", "tests/a.js"),
            ("python3", "-cimport tests.a", "tests/a.py"),
            ("python", "-mtests.a", "tests/a/__main__.py"),
        ):
            for source in ({"build.sh": f'{program} "{arg}"'},
                           {"app.py": f"subprocess.run({[program, arg]!r})"}):
                with self.subTest(source=source):
                    self.assertIn(target, graph({**source, target: ""}).seen)
        for flag in ("-p ", "-pe ", "--print ", "--print=", "--eval="):
            with self.subTest(flag=flag):
                script = f"""node {flag}'require("./tests/a")'"""
                self.assertIn("tests/a.js", graph({"build.sh": script, "tests/a.js": ""}).seen)

    def test_environment_preloads_and_split_strings_require_mapping(self):
        for key in ("NODE_OPTIONS", "PYTHONPATH", "PYTHONSTARTUP"):
            assignment = f"{key}=value"
            for source in ({"build.sh": f"{assignment} python -c pass"},
                           {"build.sh": f"env -i {assignment} node -e 0"},
                           {"app.py": f'subprocess.run(["env", "{assignment}", "node", "-e", "0"])'}):
                with self.subTest(source=source), self.assertRaisesRegex(ValueError, "environment preload"):
                    graph(source)
        for flag in ("-S ", "-S", "--split-string ", "--split-string="):
            with self.subTest(flag=flag), self.assertRaisesRegex(ValueError, "split-string"):
                graph({"build.sh": f"env {flag}'python -c pass'"})
        with self.assertRaisesRegex(ValueError, "split-string"):
            graph({"app.py": 'subprocess.run(["env", "-S", "python -c pass"])'})

    def test_wrapper_stops_at_script_before_interpreter_argument(self):
        script = "timeout -k 1 5 ./tests/start.sh python -c pass"
        files = {"build.sh": script, "tests/start.sh": "python tests/a.py", "tests/a.py": ""}
        self.assertEqual(graph(files).seen, set(files))

    def test_command_lookup_does_not_execute_queries(self):
        for flag in ("-v", "-V"):
            with self.subTest(flag=flag):
                graph({"build.sh": f"if command {flag} python3; then echo ok; fi"})
                script = f"command {flag} python -c 'import tests.a'"
                self.assertNotIn("tests/a.py", graph({"build.sh": script, "tests/a.py": ""}).seen)
                graph({"app.py": f'subprocess.run(["command", "{flag}", "node"])'})

    def test_interpreter_specific_inline_flags(self):
        for shell in ("sh", "bash", "zsh", "dash"):
            with self.subTest(shell=shell):
                source = f'{shell} -e -c "python tests/a.py"'
                self.assertIn("tests/a.py", graph({"build.sh": source, "tests/a.py": ""}).seen)
        for shell in ("pwsh", "powershell.exe"):
            for flag in ("-e", "-EncodedCommand", "-EC"):
                with self.subTest(shell=shell, flag=flag), self.assertRaisesRegex(
                        ValueError, "dynamic powershell encoded command"):
                    graph({"build.sh": f"{shell} {flag} YQ=="})

    def test_absolute_wrappers_and_intervening_options(self):
        for prefix in ("/usr/bin/env -i", "timeout -k 1 5", "timeout -s TERM --kill-after=1 5",
                       "xargs -0 -n 1", "time -f %s", "time --format %s", "exec sudo -n nohup /usr/bin/env -i"):
            with self.subTest(prefix=prefix):
                script = f"{prefix} /usr/bin/python3 -B -c 'import tests.a'"
                self.assertIn("tests/a.py", graph({"build.sh": script, "tests/a.py": ""}).seen)

    def test_wrapped_interpreters(self):
        for wrapper in ("time -p", "exec --", "command -p",
                        "builtin", "nohup", "env -i -u OLD FOO=bar", "timeout 1m", "sudo -u user",
                        "time -p sudo -u user env -i VAR=x timeout 1m", "sudo -n -u user", "time -f %s"):
            script = f"""{wrapper} python3 -c 'import tests.helper'"""
            with self.subTest(wrapper=wrapper):
                self.assertIn("tests/helper.py", graph({"build.sh": script, "tests/helper.py": ""}).seen)
                with self.assertRaisesRegex(ValueError, "dynamic"):
                    graph({"build.sh": f"{wrapper} node -e $CODE"})
        for body in ("sh -c 'python tests/a.py'", "bash -c 'python tests/a.py'",
                     "pwsh -Command 'python tests/a.py'", "powershell -Command 'python tests/a.py'",
                     "python - <<'PY'\nimport tests.a\nPY"):
            script = "env -u OLD " + body
            self.assertIn("tests/a.py", graph({"build.sh": script, "tests/a.py": ""}).seen)
        with self.assertRaisesRegex(ValueError, "dynamic"):
            graph({"build.sh": "env -i $EXE -c 'pass'"})

    def test_cmd_alias(self):
        body = '@echo off\nset "SCRIPT_DIR=%~dp0"\npowershell.exe -NoProfile -File "%SCRIPT_DIR%install.ps1"'
        g = graph({"setup/install.cmd": body, "setup/install.ps1": "node ../tests/foo.js",
                   "tests/foo.js": ""})
        self.assertIn("tests/foo.js", g.seen)

    def test_cwd_workspace_and_subshell(self):
        for script in ['(cd tests && python a.py)\nnode tests/b.js',
                       'pushd tests\npython a.py\npopd\nnode tests/b.js',
                       'Set-Location tests\npython a.py\nnode b.js',
                       'build --arg=$GITHUB_WORKSPACE/tests/a.py --runner "${{ github.workspace }}/tests/b.js"']:
            files = {"build.sh": script, "tests/a.py": "", "tests/b.js": ""}
            with self.subTest(script=script):
                self.assertEqual(graph(files).seen, set(files))

    def test_workflow_working_directory(self):
        workflow = "jobs:\n  x:\n    steps:\n      - working-directory: tests\n        run: python a.py\n"
        files = {".github/workflows/release.yml": workflow, "tests/a.py": ""}
        self.assertEqual(graph(files).seen, set(files))

    def test_literal_heredocs_and_inline(self):
        for script in ["python3 - <<'PY'\nimport tests.support.usage_lock\nPY",
                       "python <<EOF\nimport tests.support.usage_lock\nEOF",
                       "SCHEME=\"$(python3 -I -B -X utf8 -c '\nimport tests.support.usage_lock\n')\""]:
            files = {"build.sh": script, "tests/support/usage_lock.py": "", "tests/__init__.py": ""}
            with self.subTest(script=script):
                self.assertEqual(graph(files).seen, set(files))
        for script in ["node - <<'JS'\nrequire('./tests/a.js')\nJS",
                       "node -e '\nrequire(\"./tests/a.js\")\n'"]:
            self.assertIn("tests/a.js", graph({"build.sh": script, "tests/a.js": ""}).seen)

    def test_heredoc_expansion_depends_on_delimiter_and_escapes(self):
        for body in ("$CODE", "`command`", r"\\$CODE"):
            script = f"python - <<PY\nprint('{body}')\nPY"
            with self.subTest(body=body), self.assertRaisesRegex(ValueError, "dynamic stdin"):
                graph({"build.sh": script})
        for delimiter, body in (("'PY'", "$CODE"), ('"PY"', "`command`"), (r"\PY", "$CODE"),
                                ("PY", r"\$CODE \`literal\`")):
            script = f"python - <<{delimiter}\n# {body}\nimport tests.helper\nPY"
            files = {"build.sh": script, "tests/helper.py": ""}
            with self.subTest(delimiter=delimiter):
                self.assertEqual(graph(files).seen, set(files))

    def test_chained_and_attached_shell_commands(self):
        for script in [f"echo ready {op} python -m tests.a" for op in ("&&", "||", ";", "|")] + [
            'bash -c"python3 tests/a.py"', "sh -c'python tests/a.py'"
        ]:
            with self.subTest(script=script):
                self.assertIn("tests/a.py", graph({"build.sh": script, "tests/a.py": ""}).seen)

    def test_package_script_variants(self):
        package = json.dumps({"scripts": {"check": "node tests/helper.js"}})
        for script in ["npm run check --prefix web", "npm run check --prefix=web -- -w other",
                       "npm run-script check -C web", "npm --prefix web run check", "npm --prefix=web run check",
                       "npm --silent --prefix=web run check", "npm -s --prefix web --loglevel=warn run check",
                       "cd web && npm --silent -s run check",
                       "npm -q -C web --quiet --no-audit --no-fund run check",
                       "cd web && npm run-script check",
                       "cd web && pnpm check"]:
            with self.subTest(script=script):
                files = {"build.sh": script, "web/package.json": package, "web/tests/helper.js": ""}
                self.assertIn("web/tests/helper.js", graph(files).seen)
        wrapper = 'subprocess.run(["npm", "--prefix", "web", "run", "check"])'
        self.assertIn("web/tests/helper.js", graph({"app.py": wrapper, "web/package.json": package,
                                                   "web/tests/helper.js": ""}).seen)

    def test_background_commands_and_last_npm_prefix(self):
        package = json.dumps({"scripts": {"check": "node tests/helper.js"}})
        for script in ("echo ready & npm run check --prefix web",
                       "echo ready&npm run check -C web",
                       "npm --prefix a run check --prefix=web",
                       "npm -C a -C web run check", "npm --prefix=a run check -C web"):
            with self.subTest(script=script):
                files = {"build.sh": script, "web/package.json": package, "web/tests/helper.js": "",
                         "a/web/package.json": '{"scripts":{"check":"echo unrelated"}}'}
                self.assertIn("web/tests/helper.js", graph(files).seen)

    def test_background_directory_is_private_to_command_list(self):
        for script in ("cd web & npm run check", "cd web && echo ready & npm run check",
                       "cd web & if npm run check; then echo ready; fi",
                       "(cd web; echo ready) & npm run check", "cd web | cat; npm run check",
                       "cd web | npm run check", "echo ready | cd web; npm run check",
                       "(pushd web; cd sub) | cat; npm run check",
                       "cd web &&\n  echo ready & npm run check", "cd web ||\n echo ready & npm run check",
                       "cd web && echo ready |\n cat & npm run check"):
            files = {"build.sh": script, "web/package.json": '{"scripts":{"check":"echo unrelated"}}',
                     "package.json": '{"scripts":{"check":"node tests/helper.js"}}', "tests/helper.js": ""}
            with self.subTest(script=script):
                self.assertIn("tests/helper.js", graph(files).seen)

    def test_brace_group_cwd_depends_on_pipeline_or_background(self):
        root, sub = "tests/root.js", "web/tests/sub.js"
        for script, expected in (("{ cd web; echo ready; } | cat; npm run check", {root}),
                                 ("{ cd web; echo ready; } & npm run check", {root}),
                                 ("echo ready | { cd web; echo done; }; npm run check", {root}),
                                 ("{ { cd web; }; npm run check; } | cat; npm run check", {root, sub}),
                                 ("{ cd web; }; npm run check", {sub})):
            files = {"build.sh": script, "web/package.json": '{"scripts":{"check":"node tests/sub.js"}}',
                     "package.json": '{"scripts":{"check":"node tests/root.js"}}',
                     "web/tests/sub.js": "", "tests/root.js": ""}
            with self.subTest(script=script):
                self.assertEqual(graph(files).seen & {root, sub}, expected)

    def test_shell_condition_and_group_prefixes(self):
        for prefix in ("if", "then", "elif", "else", "do", "while", "until", "!", "{", "if !", "time", "exec"):
            suffix = " }" if prefix == "{" else ""
            files = {"build.sh": prefix + " npm run check;" + suffix,
                     "package.json": '{"scripts":{"check":"node tests/helper.js"}}', "tests/helper.js": ""}
            with self.subTest(prefix=prefix):
                self.assertIn("tests/helper.js", graph(files).seen)

    def test_ampersand_redirections_and_quotes_are_not_separators(self):
        from file_size.reachability_shell import pieces
        for op in ("2>&1", "<&0", "&>out", "&>>log", '"&"', "'&'", r"\&"):
            with self.subTest(op=op):
                script = f"echo ready {op}"
                self.assertEqual(list(pieces(script)), [script])

    def test_inline_flags_preserve_quoted_substitutions(self):
        for body in ('$(python tests/b.py)', '`python tests/b.py`', '$(python "tests/b.py")'):
            with self.subTest(body=body):
                files = {"build.sh": f'echo -e "{body}"', "tests/b.py": ""}
                self.assertEqual(graph(files).seen, set(files))
        graph({"build.sh": "echo -e '$(python missing.py)'"})

    def test_unsupported_npm_commands_are_dynamic(self):
        for args in ("run check -w web", "run check --workspace=web",
                     "--loglevel warn --prefix=web run check", "-w web run check",
                     "--unknown=web run check", "test", "start", "exec node"):
            with self.subTest(args=args), self.assertRaisesRegex(ValueError, "dynamic npm command"):
                graph({"build.sh": "npm " + args})

    def test_backtick_substitutions(self):
        for script in ("echo `python tests/a.py`", 'result="`python tests/a.py`"'):
            with self.subTest(script=script):
                self.assertIn("tests/a.py", graph({"build.sh": script, "tests/a.py": ""}).seen)
        graph({"build.sh": "echo '`python missing.py`'"})

    def test_quoted_substitutions_preserve_command_boundaries(self):
        for body in ('$(python "tests/a.py")', '`python tests/a.py`',
                     '$(echo "$(python tests/a.py)")', '$(cd tests && python a.py)'):
            for sep in ("&&", "||", "|", ";", "\n"):
                with self.subTest(body=body, sep=sep):
                    script = f'echo "{body} ; python missing.py" {sep} node "tests/b.js"'
                    files = {"build.sh": script, "tests/a.py": "", "tests/b.js": ""}
                    self.assertEqual(graph(files).seen, set(files))

    def test_multiline_quotes_and_powershell_escapes(self):
        for name, script in (("build.sh", 'echo "one\npython missing.py\nthree"'),
                             ("build.ps1", 'echo "`$var `" ; python missing.py"'),
                             ("build.ps1", 'echo "`$(python missing.py)"')):
            with self.subTest(script=script):
                files = {name: script + '; python "tests/a.py"', "tests/a.py": ""}
                self.assertIn("tests/a.py", graph(files).seen)

    def test_powershell_backslash_does_not_escape_expansion(self):
        with self.assertRaisesRegex(ValueError, "dynamic .*inline code"):
            graph({"build.ps1": r'node -e "void 0; \$CODE"'})

    def test_quoted_shell_separators_are_data(self):
        for message in ["'zsh or (bash)'", '"ready && bash"']:
            script = f"printf {message} && python tests/a.py"
            self.assertIn("tests/a.py", graph({"build.sh": script, "tests/a.py": ""}).seen)

    def test_shell_interpreters_fail_closed(self):
        graph({"build.sh": "pwsh -Command 'Compress-Archive -Path $env:DIR'"})
        for program in ("bash", "sh", "pwsh"):
            for arg in ("", " $SCRIPT", ' -c"$CODE"', " -c $CODE", ' -c"echo ready && $CMD"'):
                with self.subTest(program=program, arg=arg), self.assertRaises(ValueError):
                    graph({"build.sh": program + arg})

    def test_expansion_inside_double_quoted_inline_code(self):
        for script in ('''node -e "void 0; $CODE"''', '''python -c "print('$CODE')"''',
                       r'''node -e "void 0; \\$CODE"'''):
            with self.subTest(script=script), self.assertRaisesRegex(ValueError, "dynamic .*inline code"):
                graph({"build.sh": script})
        for script in (r'''node -e "const x = '\$CODE'"''', """python -c 'print("$CODE")'"""):
            graph({"build.sh": script})

    def test_command_substitution_and_batch_inline_expansion(self):
        for name, value in (("build.sh", "`command`"), ("build.cmd", "%CODE%")):
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "dynamic .*inline code"):
                graph({name: f"""python -c "print('{value}')" """})
        graph({"build.sh": r"""python -c "print('\`escaped\` %CODE%')" """})

    def test_dynamic_shell(self):
        for script in ["python -", "cat foo | node -", "cat foo | python3", "node -e $SCRIPT", "python -c \"$CODE\"",
                       "cd $DIR\npython a.py", "python -m $MODULE", "python $SCRIPT"]:
            with self.subTest(script=script), self.assertRaises(ValueError):
                graph({"build.sh": script})

    def test_npm_lifecycle(self):
        package = {"scripts": {"build": "npm run other", "preother": "node tests/pre.js",
                               "postother": "node tests/post.js", "other": "node tests/run.js",
                               "prepare": "node tests/install.js", "test": "node missing.js",
                               "dev": "node tests/dev.js"}, "main": "tests/main.js"}
        files = {"desktop/package.json": json.dumps(package),
                 "desktop/src-tauri/tauri.conf.json": '{"build":{"beforeDevCommand":"npm run dev"}}',
                 "build.sh": "cd desktop && npm ci"}
        files.update({"desktop/tests/" + n + ".js": "" for n in ["pre", "post", "run", "install", "dev", "main"]})
        self.assertEqual(graph(files).seen, {p for p in files if not p.endswith(".json")})
