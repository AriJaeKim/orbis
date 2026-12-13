import json
import unittest

from file_size_support import graph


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

    def test_importmap_and_css(self):
        files = {"web/index.html": """
          <script type="importmap">{"imports":{"three":"https://cdn.example/three.js",
            "three/addons/":"./tests/", "local":"./tests/impl.js"}}</script>
          <script>import("three"); import("three/addons/controls/OrbitControls.js"); import("local")</script>
          <script type="application/json">import(expr)</script>
          <link rel="stylesheet" href="./tests/a.css"><script src="/tests/b.js"></script>
        """, "web/tests/controls/OrbitControls.js": "", "web/tests/impl.js": "",
                 "web/tests/b.js": "", "web/tests/a.css": '@import "./b.css";', "web/tests/b.css": ""}
        self.assertEqual(graph(files).seen, set(files))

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

    def test_node_processes(self):
        for code in ['spawnSync(process.execPath, ["tests/helper.cjs"])', 'fork("tests/helper.cjs")',
                     'spawn("node", ["helper.cjs"], {cwd:"tests"})',
                     'execFileSync(exe, ["tests/helper.cjs"])', 'exec("node tests/helper.cjs")',
                     'run("node", ["tests/helper.cjs"])']:
            source = 'const {spawn:run}=require("node:child_process");' + code
            with self.subTest(code=code):
                self.assertIn("tests/helper.cjs", graph({"x.js": source, "tests/helper.cjs": ""}).seen)
        for code in ['fork(foo)', 'spawn("node",[foo])', 'execFile("python",["a.py"],{cwd:x})',
                     'spawn("node",["missing.js"])', 'execSync(cmd)']:
            with self.assertRaises(ValueError):
                graph({"x.js": 'import cp from "child_process";cp.' + code})


class Commands(unittest.TestCase):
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
