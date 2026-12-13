"""Environment references must be proven safe before leaving the launcher scanner."""
import hashlib
import unittest

from file_size_support import graph


class Environment(unittest.TestCase):
    def reject(self, name, *sources, reason="environment preload"):
        for source in sources:
            with self.subTest(name=name, source=source), self.assertRaisesRegex(ValueError, reason):
                graph({name: source})

    def test_inherited_python_mapping_needs_a_known_consumer(self):
        for ref in ("os.environ", "os.environb", "posix.environ", "nt.environ"):
            self.reject("app.py", f"C().configure({ref})", f"u = {ref}.update",
                        f"getattr({ref}, method)", f"operator.setitem({ref}, key, value)",
                        f"for e in [{ref}]: pass", f"read = {ref}[key]", f"save = {ref}",
                        f"{{**{ref}, 'PYTHONPATH': x}}", f"{ref}.pop(key)")
        self.reject("app.py", "from os import environ as e\nconfigure(e)", "os.environ = {}",
                    "def dict(e): e.update(BASH_ENV=x)\ndict(os.environ)",
                    "u = os.environ.__ior__({})", "configure(os.environ.__ior__({}))")
        graph({"app.py": """
import os
from os import environ as e
x = (e.get(key), e.copy(), e["PATH"], "MODE" in e, e.items(), e.keys(), e.values())
y = {**os.environ, "MODE": "test"}
os.environ.update({"MODE": value})
"""})

    def test_child_mapping_cannot_escape_through_arguments(self):
        for use in ("C().configure(child)", "obj.configure(env=child)", "configure(**{'env': child})",
                    "configure(**options)", "configure(child)", "configure(*[alias])",
                    "def configure(**kw): pass\nconfigure(**{'env': child})"):
            self.reject("app.py", f"""
child = os.environ.copy()
alias = child
options = {{"env": child}}
{use}
subprocess.run(["echo"], env=child)
""")
        graph({"app.py": 'other = {}\nC().configure(other)\nsubprocess.run(["echo"], env={"MODE": "1"})'})

    def test_node_environment_consumers(self):
        for declaration, ref in (
            ("", "process.env"), ("", 'process["env"]'), ("", "globalThis.process.env"),
            ("", "(process.env)"), ("", "(process.env as any)"), ("", "process.env!"),
            ('import { env } from "node:process";', "env"), ('import { env as e } from "process";', "e"),
            ('import * as proc from "node:process";', "proc.env"),
            ('import proc from "process";', "proc.env"), ('const p = require("process");', "p.env"),
            ('const {env: e} = require("node:process");', "e"), ("", 'require("node:process").env'),
        ):
            self.reject("app.ts", *(declaration + use for use in (
                f"{ref}.MODE = flag", f"configure({ref})", f"let alias = {ref}",
                f"Object.assign({ref}, {{MODE: flag}})", f"Object.defineProperties({ref}, descriptors)",
                f"Object.defineProperty({ref}, 'MODE', desc)", f"Reflect.set({ref}, 'MODE', v)",
                f"Reflect.defineProperty({ref}, 'MODE', desc)", f"delete {ref}.MODE",
                f"({ref}.MODE)++", f"const copy = {{ ...{ref}, BASH_ENV: flag }}")))
            graph({"app.ts": declaration + f"""
const mode = {ref}.MODE
const {{ CI }} = {ref};
const copy = {{ ...{ref}, SAFE: "1" }};
if ({ref}.MODE != null) log({ref}["NODE_PATH"]);
"""})

    def test_node_opaque_references(self):
        self.reject("app.js", "process.env = {}", "for (process.env.MODE of values) {}",
                    "for (process.env.MODE in values) {}", "process.env.MODE! = x", "send(...process.env)", "const x = [process.env]",
                    "const p = require('process'); send(p)", "configure(require('node:process'))",
                    "const copy = {...process.env, [key]: value}", "process.env.set(key, value)",
                    "const { env } = process; mutate(env)", "export {env} from 'node:process'")

    def test_unrecognized_github_env_consumers(self):
        run = "jobs:\n  build:\n    steps:\n      - run: |\n          "
        cases = {
            "app.py": ['open(os.environ["GITHUB_ENV"], "a").write(payload)', 'os.getenv("GITHUB_ENV")'],
            "app.js": ["fs.appendFileSync(process.env.GITHUB_ENV, data)", 'process.env["GITHUB_ENV"]'],
            "build.sh": ['cp payload "$GITHUB_ENV"', 'dd of="${GITHUB_ENV}"', 'send "$GITHUB_ENV"',
                         'echo "MODE=ok" >> "$GITHUB_ENV"; cp bad "$GITHUB_ENV"',
                         'echo "MODE=$(cat bad)" >> "$GITHUB_ENV"'],
            "build.ps1": ["[IO.File]::AppendAllText($env:GITHUB_ENV, $text)"],
            "build.cmd": ["copy payload %GITHUB_ENV%"],
            "build.bat": ["copy payload !GITHUB_ENV!"],
        }
        for name, sources in cases.items():
            self.reject(name, *sources, reason="GITHUB_ENV write")
            self.reject(".github/workflows/ci.yml", *(run + s for s in sources), reason="GITHUB_ENV write")

    def test_wrappers_and_windows_key_resolution(self):
        for flags in ("--yes", "-y", "--no", "-q", "--quiet", "--no-install", "--yes -q"):
            for wrapper in ("cross-env", "cross-env-shell"):
                self.reject("build.sh", f"npx {flags} {wrapper} NODE_OPTIONS=x node app.js")
        for suffix in ("cmd", "bat"):
            self.reject("build." + suffix, 'if defined COMSPEC set "key=PYTHONPATH"\nset "%key%=tests"')
        self.reject("build.ps1", 'Set-Item -Path "Env:$k" -Value val', 'Set-Item Env:MODE$k val')
        for quote in ("'", '"'):
            graph({"build.ps1": f"if ($line -match {quote}set PYTHONPATH=tests{quote}) {{ Write-Output 'ok' }}"})

    def test_rust_requires_proven_literal_environment_keys(self):
        for setter in ("std::env::set_var", "env :: set_var", 'Command::new("echo").env', "cmd.env", "cmd.env::<_, _>",
                       "std::env::set_var::<_, _>"):
            self.reject("build.rs", f'{setter}(key, "x");', f'{setter}("BASH_ENV", value);',
                        f'{setter}("MODE".to_string(), value);')
            graph({"build.rs": f'{setter}("MODE", "NODE_PATH");'})
        for arg in ("vars", "&self.vars", "make_env()", '[(key, value)]', '[("MODE", x), pair]',
                    '[("MODE", x), (r#"NODE_OPTIONS"#, y)]', '[("MODE", x)].into_iter().chain(other)'):
            self.reject("src/lib.rs", f'Command::new("echo").envs({arg});', f'cmd.envs({arg});')
        graph({"src/lib.rs": """
// env::set_var(key, x);
let example = r#"cmd.envs(vars)"#;
cmd.envs([("MODE", make(x, y)), (r"TAG", "PYTHONPATH"),]);
"""})

    def test_existing_dynamic_rust_commands_are_bound_to_reviewed_content(self):
        name = "src/example.rs"
        source = "cmd.envs(&self.env);"
        digest = hashlib.sha256(source.encode()).hexdigest()
        mappings = {name: {"targets": [], "environment_sha256": [digest]}}
        graph({name: source}, dynamic_loads=mappings)
        with self.assertRaisesRegex(ValueError, "environment preload"):
            graph({name: source + 'cmd.env("PYTHONPATH", path);'}, dynamic_loads=mappings)
        other = "include!(unknown);"
        mappings[name]["environment_sha256"] = [hashlib.sha256(other.encode()).hexdigest()]
        with self.assertRaisesRegex(ValueError, "Rust include"):
            graph({name: other}, dynamic_loads=mappings)
