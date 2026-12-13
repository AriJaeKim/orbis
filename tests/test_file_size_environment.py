"""Environment references must be proven safe before leaving the launcher scanner."""
import hashlib
import unittest

from file_size_support import graph


class Environment(unittest.TestCase):
    def test_child_preload_needs_environment_pin(self):
        source = 'require("child_process").spawn("echo", [], {env: {NODE_OPTIONS: opts}})'
        with self.assertRaisesRegex(ValueError, "child_process environment preload"):
            graph({"app.js": source}, dynamic_loads={"app.js": {"targets": []}})

    def test_eval_redirection_and_assignment(self):
        self.reject("build.sh", ">| log eval 'code'", "<<< data eval 'code'", "eval>/dev/null 'code'",
                    "eval<<<data 'code'", reason="shell eval")
        self.reject("build.ps1", "*> log iex 'code'", "$result = Invoke-Expression 'code'",
                    "$result = iex 'code'", "$result=iex 'code'", reason="shell eval")
        graph({"build.ps1": "$result = Write-Output 'iex'"})

    def test_eval_in_powershell_expressions_and_named_bash_redirects(self):
        self.reject("build.sh", '{fd}>log eval "$code"', '{out_2}>> log eval "$code"', reason="shell eval")
        self.reject("build.sh", "pwsh -Command '. iex $code'", reason="shell eval")
        self.reject("build.ps1", "& 'iex'", "& 'Invoke-Expression' $code", reason="shell eval")
        self.reject(".github/workflows/release.yml",
                    "jobs:\n  ship:\n    steps:\n      - shell: pwsh\n        run: . iex $code", reason="shell eval")
        for prefix in (". ", "$x += ", "$script:x = ", "${x} = ", "[string]$x = ", "$a, $b = "):
            self.reject("build.ps1", prefix + "iEx $code",
                        prefix + r"Microsoft.PowerShell.Utility\Invoke-Expression $code", reason="shell eval")
        graph({"build.ps1": """Write-Output 'don''t use iex' "Invoke-Expression" myiex iexample
$message = 'iex' # Invoke-Expression
"iex"
"""})

    def test_quoted_and_escaped_eval(self):
        self.reject("build.ps1", "$script:x = i`ex $code", ". Invoke-`Expression $code",
                    ". 'iex' $code", '. "Invoke-Expression" $code', "$x += . 'iex' $code",
                    "$x=. 'Invoke-Expression' $code", reason="shell eval")
        self.reject("build.sh", "$'eval' code", 'builtin $"eval" code', "$'eval'>log code", reason="shell eval")
        graph({"build.ps1": """Write-Output ". 'iex' $code" 'i`ex'""", "build.sh": "echo $'eval'"})

    def test_batch_jumps_invalidate_current_and_saved_bindings(self):
        for name in ("build.cmd", "build.bat"):
            for jump in (":target", "call goto target", "call :target", "call other.cmd",
                         "if defined X call other.cmd"):
                block = f"set key=SAFE\nsetlocal\nset key=MODE\n{jump}\n"
                self.reject(name, block + "set %key%=x", block + "endlocal\nset %key%=x")
            self.reject(name, "set key=NODE_PATH\ngoto target\nset key=MODE\n:target\nset %key%=x",
                        "set key=NODE_PATH\nsetlocal\nset key=MODE\ncall endlocal\nset %key%=x")

    def test_batch_guard_preserves_fallthrough_until_label(self):
        guard = 'set "dir=%~dp0"\nif not exist "%dir%tests/run.ps1" goto :missing\n'
        run = 'powershell -File "%dir%tests/run.ps1"'
        files = {"tests/run.ps1": ""}
        for extra in ("", "echo Installing Orbis...\n"):
            self.assertIn("tests/run.ps1", graph({**files, "install.cmd": guard + extra + run}).seen)
        with self.assertRaisesRegex(ValueError, "dynamic script"):
            graph({**files, "install.cmd": guard + ":missing\n" + run})
        source = 'set "ROOT=%~dp0"\nif errorlevel 1 goto :fail\nnode "%ROOT%scripts/build.js"'
        graph({"build.cmd": source, "scripts/build.js": ""})

    def test_rust_grouped_setter_imports(self):
        for group in ("set_var, var", "self, set_var"):
            source = f'use std::env::{{{group}}}; set_var("MODE", "1");'
            graph({"build.rs": source})
            graph({"build.rs": "fn f() -> ! { " + source + " loop {} }"})
            self.reject("build.rs", f"apply!({source})", source.replace("MODE", "NODE_PATH"))
        self.reject("build.rs", "use std::env::{set_var as s, var};")

    def test_inherited_union_and_delete(self):
        source = 'subprocess.run(["echo"], env=os.environ | {"FOO": "1"})'
        graph({"app.py": source + '\ndel os.environ["PYTHONPATH"]'})
        self.reject("app.py", source.replace("FOO", "PYTHONPATH"))
        self.reject("app.py", 'env = os.environ | {}\nenv.get(key)', reason="GITHUB_ENV write")

    def test_conditional_child_alias_mutations(self):
        for choice in ("child if child is not None else {}", "{} if flag else child"):
            source = f'child = {{}}\ncfg = {choice}\ncfg["NODE_PATH"] = x\nsubprocess.run(["echo"], env=child)'
            self.reject("app.py", source)
            graph({"app.py": source.replace("NODE_PATH", "MODE")})

    def test_batch_scope_spelling_and_control_flow(self):
        for name in ("build.bat", "build.cmd"):
            for suffix in (",", ";", "=", "<nul", ">nul", ".", "/", "+", "[", ":", "\\", ""):
                block = f"\nset^local{suffix}\nset key=MODE\nend^local{suffix}\nset %key%=x"
                self.reject(name, "set key=NODE_PATH" + block)
                graph({name: "set key=SAFE" + block})
                self.reject(name, "set key=NODE_PATH" + block.replace("^", ""))
            for prefix in ("for %%i in (1) do", "for/l %%i in (1,1,1) do", "if/i a==b",
                           "if defined X (echo ok) else", "for/f %%i in ('echo ok') do"):
                for scope in ("endlocal", "set^local"):
                    self.reject(name, f"set key=SAFE\nsetlocal\nset key=MODE\n{prefix} {scope},\nset %key%=x")

    def test_redirected_and_conditional_batch_scopes(self):
        for name in ("build.cmd", "build.bat"):
            for enter, leave in (("setlocal>nul", "endlocal"), ("setlocal", "endlocal>nul"),
                                 (">nul setlocal", ">nul endlocal")):
                block = f"\n{enter}\nset key=MODE\n{leave}\nset %key%=tests"
                self.reject(name, "set key=NODE_PATH" + block)
                graph({name: "set key=SAFE" + block})
            self.reject(name, "set key=NODE_PATH\nsetlocal\nset key=MODE\nif defined COMSPEC endlocal\nset %key%=x",
                        "set key=MODE\nif defined COMSPEC setlocal\nset %key%=x",
                        "if defined COMSPEC set NODE_PATH=tests else endlocal")

    def test_global_value_of(self):
        for root in ("globalThis.valueOf()", 'global["valueOf"]()'):
            self.reject("app.js", root, f"const g = {root}; g.process.env.NODE_PATH = path")
        graph({"app.js": "console.log(obj.valueOf(), globalThis.process.env.MODE)"})

    def test_folded_github_key_on_environment_copies(self):
        for copied in ("os.environ.copy()", "dict(os.environ)", "{**os.environ}"):
            for expr in (copied, f"env = {copied}\nenv", f"env = {copied}\nother = env\nother"):
                for lookup in ('["GITHUB_" + "ENV"]', '.get("GITHUB_" + "ENV")', '.get(key)',
                               '.setdefault("GITHUB_" + "ENV", "")'):
                    self.reject("app.py", expr + lookup, reason="GITHUB_ENV write")
                graph({"app.py": expr + '.get("GITHUB_" + "WORKSPACE")'})
        graph({"app.py": 'data = {}\ndata.get("GITHUB_" + "ENV")'})
        graph({"app.py": 'env = os.environ.copy()\ndef other(env, key): return env.get(key)'})

    def test_dynamic_keys_on_environment_copies(self):
        for copied in ("os.environ.copy()", "dict(os.environ)", "{**os.environ}", "os.environ.copy() | {}",
                       "{} | dict(os.environ)", "os.environ.copy() if flag else {}", "{} if flag else {**os.environ}"):
            source = f"child = {copied}\nother = child\n"
            for lookup in ("[key]", ".get(key)", ".setdefault(key, '')", ".pop(key)", ".__getitem__(key)"):
                self.reject("app.py", source + "other" + lookup, f"({copied})" + lookup, reason="GITHUB_ENV write")
            graph({"app.py": source + 'safe = {k: other[k] for k in ("MODE", "PATH")}\nother.pop("MODE")'})
        graph({"app.py": "data = {}\ndata[key]\ndata.pop(key)\ndata.__getitem__(key)"})

    def test_derived_environment_lookups(self):
        for expr in ("dict(os.environ.items())", "dict(**os.environ.copy())",
                     "{k: v for k, v in os.environ.items()}", "(c := os.environ.copy())",
                     "os.environ.copy() or {}", "flag and os.environ.copy()"):
            self.reject("app.py", f"({expr}).get(key)", f'child = {expr}\nchild["GITHUB_" + "ENV"]',
                        reason="GITHUB_ENV write")
            graph({"app.py": f"({expr}).get('MODE')"})
        graph({"app.py": "data = {}\n{k: v for k, v in data.items()}.get(key)"})

    def test_rust_imports_in_token_trees(self):
        self.reject("build.rs", "apply!(use std::env::set_var;)", "apply!{use ::std::env::set_var;}",
                    "#[m(use Command::env)] fn f() {}", "#![m(use std::env::set_var;)]",
                    "#[m([use Command::envs])] fn f() {}")
        graph({"build.rs": "#[cfg(unix)] use std::env::set_var; set_var(\"MODE\", value);"})

    def test_rust_use_cannot_hide_environment_setters(self):
        for path in ("Cmd::env", "Command::envs"):
            self.reject("build.rs", f"consume!(use x then {path});", f"m!(use {path});",
                        f"m!(use x::{{y}} {path});", f"m!(use x {path});", f"m!{{use {path};}}",
                        f"use x::{{y}} {path};", f"use x then {path};", f"m!([{{use {path}}}]);",
                        f"macro_rules! m {{ () => {{ use {path}; }} }}")
        graph({"build.rs": "use crate::{a::{b as c, d}, e::env as f, g::envs}; use std::env as process_env;"})

    def test_rust_use_inside_macro_ends_at_brace_or_comma(self):
        self.reject("build.rs", "consume!(stringify!{use x} then Cmd::env);",
                    "consume!(use x, Cmd::envs);", "consume!(use a::{b, c}, Cmd::env);")
        graph({"build.rs": "use crate::{a::{b, c}, d::env, e::envs};"})

    def test_general_mapping_cannot_authorize_environment_or_eval(self):
        cases = (("app.py", 'os.getenv("GITHUB_ENV")', "GITHUB_ENV write"),
                 ("build.sh", 'eval "$code"', "shell eval"),
                 ("app.js", "process.env.X = value", "environment preload"))
        for name, source, reason in cases:
            for pins in ({}, {"environment_sha256": [hashlib.sha256(source.encode()).hexdigest()]}):
                with self.subTest(source=source, pins=pins), self.assertRaisesRegex(ValueError, reason):
                    graph({name: source}, dynamic_loads={name: {"targets": [], **pins}})

    def test_rust_generic_setters_and_macro_use_boundaries(self):
        self.reject("build.rs", "let set = Cmd::env::<&str, &str>;",
                    "let set = Cmd::envs :: < Vec<(&str, &str)> >;",
                    "stringify!(use x), Command::env", "stringify![use x], Cmd::envs",
                    "let _ = stringify!{use x} == Cmd::env;")
        for generic in ("::<[(&str, &str); 1], _, _>", "::<Vec<(&str, &str)>, _, _>"):
            for call in ("cmd.envs", "Cmd::envs"):
                receiver = "&mut cmd, " if call.startswith("Cmd") else ""
                prefix = f"{call}{generic}({receiver}"
                self.reject("build.rs", prefix + '[("NODE_PATH", v)]);', prefix + "vars);")
                graph({"build.rs": prefix + '[("MODE", v)]);'})

    def test_global_chains_and_opaque_root_uses(self):
        for root in ("globalThis.globalThis", "global.self.globalThis", 'globalThis["global"]', "self.global"):
            self.reject("app.ts", f"{root}.process.env.NODE_OPTIONS = opts", f"send({root}.process.env)")
            graph({"app.ts": f"console.log({root}.process.env.MODE)"})
        for root in ("globalThis", "global"):
            self.reject("app.ts", *(expr + "; root.process.env.NODE_PATH = value" for expr in (
                f"const root: typeof {root} = ({root})", f"let root; root = {root}",
                f"const root = f({root})", f"const root = (0, {root})", f"const root = {root}[field]",
                f"const root = {root}.self", f"const root = <any>{root}", f"const root = () => {root}")))
        graph({"app.ts": """
if (typeof globalThis !== 'undefined' && 'process' in globalThis && globalThis === global) {
    console.log(globalThis.crypto, globalThis.process.env.MODE, globalThis.self['process'].env.CI);
}
if (typeof (globalThis) !== 'undefined' && 'localStorage' in (globalThis)) log(globalThis.localStorage);
"""})
        graph({"app.js": "f(globalThis)"})

    def test_redirected_shell_eval(self):
        for prefix in ("2>/dev/null", ">/dev/null", "<in", "1>&2", "2> log < input", "builtin 2>&1"):
            self.reject("build.sh", f'{prefix} eval "$code"', reason="shell eval")
        self.reject("build.ps1", "IEX $code", "2>log Invoke-Expression $code", reason="shell eval")
        graph({"build.ps1": "<#\nExample | iex\n#>\nWrite-Output ok"})
        self.reject("build.ps1", "<# example #> iex $code", "echo '<#'; iex $code; echo '#>'",
                    reason="shell eval")
        graph({"build.sh": "2>/dev/null echo eval\n> log command -v eval"})
        graph({"build.cmd": "echo Example ^| iex >&2"})
        self.reject("build.cmd", "echo Example ^^| iex", reason="shell eval")

    def test_batch_rebinding_and_local_scopes(self):
        for name in ("build.cmd", "build.bat"):
            for assignment in ('set/p key=prompt', 'set/A "KEY=1"', 'set key="value"'):
                self.reject(name, f'set "key=MODE"\n{assignment}\nset "%key%=tests"')
            self.reject(name, 'set/p "NODE_PATH="', 'set/a PYTHONPATH=1')
            local = "SETLOCAL EnableExtensions\nset key=MODE\nsetlocal\nset key=OTHER\nendlocal\n"
            self.reject(name, "set key=NODE_PATH\n" + local + "ENDLOCAL\nset %key%=tests")
            graph({name: "set key=MODE\nsetlocal\nset key=NODE_PATH\nendlocal\nset %key%=tests"})
            graph({name: "set key=NODE_PATH\n" + local + "set %key%=tests"})

    def test_python_lookup_escapes_and_setdefault(self):
        for func in ("getenv", "getenvb"):
            self.reject("app.py", f"lookup = os.{func}", f"from os import {func} as lookup\nf(lookup)")
        for attr, prefix in (("environ", ""), ("environb", "b")):
            key = f'{prefix}"GITHUB_" + {prefix}"ENV"'
            self.reject("app.py", f"os.{attr}.setdefault({key}, value)",
                        f"from os import {attr} as e\ne.setdefault({key})", reason="GITHUB_ENV write")
            graph({"app.py": f'os.{attr}.setdefault({prefix}"MODE", value)'})

    def test_rust_environment_function_pointers(self):
        for receiver in ("Cmd", "<Command>", "<std::process::Command>"):
            for method in ("env", "envs"):
                ref = f"{receiver} :: {method}"
                self.reject("build.rs", f"let set = {ref};", f"({ref})(&mut cmd, args);")
        graph({"build.rs": """
use std::env;
pub use crate::{foo::env as e, bar::envs};
let mode = std::env :: var("MODE");
let path = std::env!("PATH");
"""})
        self.reject("build.rs", 'use std::env; let example = "use"; let f = Cmd::env;')

    def test_shell_eval_requires_review(self):
        self.reject("build.sh", "eval 'export PYTHONPATH=tests'", 'eval "$(generate)"',
                    "builtin eval \"$payload\"", reason="shell eval")
        graph({"build.sh": "echo 'eval command'\ncommand -v eval"})

    def test_batch_input_and_arithmetic_invalidate_bindings(self):
        for name in ("build.cmd", "build.bat"):
            for assignment in ('/p "key="', '/P key=', '/p key=prompt', '/a "key=1"', '/A key=1'):
                self.reject(name, f'set "key=SAFE"\nset {assignment}\nset "%KEY%=tests"')
            self.reject(name, 'set /p "NODE_PATH="', 'set /a PYTHONPATH=1',
                        'set /a "count=1,NODE_PATH=2"',
                        'set "key=SAFE"\nset /a "count=1,key=2"\nset "%key%=tests"')
            graph({name: 'set /p "key="\nset /a count=1\nset "key=MODE"\nset "%key%=tests"'})

    def test_batch_percent_expansion_uses_line_start(self):
        for name in ("build.cmd", "build.bat"):
            self.reject(name, 'set "key=PYTHONPATH"\nset "key=SAFE" & set "%key%=tests"',
                        'set "key=SAFE" & set "%key%=tests"')
            graph({name: 'set "key=SAFE"\nset "key=NODE_PATH" & set "%key%=tests"'})
            self.reject(name, 'set "key=SAFE"\nset "key=NODE_PATH" & echo ok\nset "%key%=tests"')

    def test_windows_shims_and_call_prefixes(self):
        self.reject("build.cmd", "CALL npx.cmd cross-env NODE_PATH=x node app.js")
        self.reject("build.ps1", "& npx.ps1 cross-env PYTHONPATH=x node app.js",
                    "cross-env.PS1 BASH_ENV=x node app.js")

    def test_bytes_and_unresolved_environment_keys(self):
        self.reject("app.py", 'open(os.path.expandvars(b"$GITHUB_" + b"ENV"), "a")',
                    'os.getenvb(b"GITHUB_" + b"ENV")', 'os.environb[b"GITHUB_" + b"ENV"]',
                    'os.environ.get(dyn)', 'os.environb.get(dyn)',
                    'os.getenv(key=compute())', 'os.getenv(dyn, "default")',
                    'from os import environ as e\ne.get(key)', 'os.getenv(**options)',
                    reason="GITHUB_ENV write")
        graph({"app.py": 'key = "MODE"\nos.environ.get(key)\nos.getenvb(b"HOME" + b"DIR")\n'
                         'os.environb[b"PA" + b"TH"]'})

    def test_grouped_global_aliases(self):
        for obj in ("globalThis", "global"):
            prefix = f"const root = ({obj}); let alias = ((root)); "
            self.reject("app.js", prefix + "root.process.env.PYTHONPATH = 'tests'",
                        prefix + "alias.process.env.NODE_PATH = path")
            self.reject("app.js", prefix + "console.log(alias.process.env.MODE)")
        graph({"app.js": "const other = (globalThis).other; other.process.env.MODE = value"})

    def test_nested_rust_comments_preserve_calls_and_includes(self):
        comment = '/* /* */ " */'
        self.reject("build.rs", comment + ' cmd.env("NODE_PATH", v);')
        for literal in ('"/*"', 'b"*/ /*"', """'"'""", 'r##"/* " */ /*"##'):
            source = f'let _ = {literal}; {comment} include!("tests/x.rs");'
            with self.subTest(literal=literal):
                self.assertIn("tests/x.rs", graph({"app.rs": source, "tests/x.rs": ""}).seen)
        graph({"build.rs": '/* /* nested */ cmd.envs(vars); include!(unknown); */'})
        self.reject("build.rs", "/* /* nested */", reason="unterminated Rust block comment")

    def test_rust_qualified_command_calls(self):
        self.reject("build.rs", "let setter = Command::env;")
        for receiver in ("Cmd", "<Command>", "<std::process::Command>"):
            for generic in ("", "::<_, _>", "<_, _>"):
                self.reject("build.rs", f'{receiver} :: env {generic} (&mut c, "PYTHONPATH", v);',
                            f'{receiver}::envs{generic}(&mut c, vars);')
            graph({"build.rs": f'{receiver}::env(&mut c, "MODE", std::env::var("NODE_PATH"));'
                               f'{receiver}::envs(&mut c, [("MODE", v)]);'})

    def test_shell_declarations_and_windows_wrappers(self):
        self.reject("build.sh", "export pythonPath=x", "declare -x node_options=x")
        for ext in ("cmd", "bat"):
            name = "build." + ext
            prefix = f"npx.{ext} -y cross-env "
            self.reject(name, prefix + "NODE_PATH=x node app.js")
            files = {name: prefix + "MODE=ok python tests/helper.py", "tests/helper.py": ""}
            self.assertIn("tests/helper.py", graph(files).seen)
            for op in ("&&", "||"):
                self.reject(name, f'set "key=PYTHONPATH"\nwhere missing {op} set "key=SAFE"\nset "%key%=x"')
            graph({name: 'set "key=PYTHONPATH"\nwhere missing && echo ok & set "key=SAFE"\nset "%key%=x"'})

    def test_folded_environment_paths(self):
        self.reject("app.py", 'os.path.expandvars("$GITHUB_" + "ENV")',
                    'from os.path import expandvars\nexpandvars(path="${GITHUB_" + "ENV}")',
                    reason="GITHUB_ENV write")
        graph({"app.py": 'os.path.expandvars("$GITHUB_" + "WORKSPACE")'})

    def test_global_object_aliases(self):
        for obj in ("globalThis", "global"):
            prefix = f"const root = {obj}; "
            self.reject("app.js", prefix + "root.process.env.PYTHONPATH = path",
                        prefix + 'let alias = root; configure(alias["process"].env)')
            self.reject("app.js", prefix + "console.log(root.process.env.NODE_PATH)")

    def test_general_dynamic_load_cannot_authorize_preload(self):
        name = "build.rs"
        mapping = {name: {"targets": []}}
        graph({name: "include!(unknown);"}, dynamic_loads=mapping)
        with self.assertRaisesRegex(ValueError, "environment preload"):
            graph({name: 'cmd.env("NODE_OPTIONS", x);'}, dynamic_loads=mapping)

    def test_putenv_references_and_expanded_paths(self):
        for module in ("os", "posix", "nt"):
            self.reject("app.py", f"f = {module}.putenv", f"apply({module}.putenv)",
                        f"from {module} import putenv as put\napply(put)")
        self.reject("app.py", 'open(os.path.expandvars("$GITHUB_ENV"), "a")',
                    'open("dir/$GITHUB_ENV", "a")', 'Path("${GITHUB_ENV}").write_text(data)',
                    'Path("prefix_GITHUB_ENV_suffix")',
                    reason="GITHUB_ENV write")

    def test_child_mapping_escapes_and_ambiguous_helpers(self):
        for use in ("def configure(*args): pass\nconfigure(child)",
                    "def configure(**kw): pass\nconfigure(env=child)",
                    "def configure(e): pass\nfrom other import configure\nconfigure(child)",
                    "def outer():\n def configure(e): pass\nconfigure(child)",
                    "def configure(e): pass\ndef outer(configure): configure(child)",
                    "def configure(e): pass\ndef configure(e): pass\nconfigure(child)",
                    "box = [child]", "box = {'env': child}", "b.e = child", "box[0] = child",
                    "box = [child for _ in items]"):
            self.reject("app.py", f'child = os.environ.copy()\n{use}\nsubprocess.run(["echo"], env=child)')
        graph({"app.py": """
def configure(*, env): env["MODE"] = "ok"
child, mode = os.environ.copy(), "ok"
configure(env=child)
subprocess.run(["echo"], env=child)
"""})

    def test_process_data_and_unrelated_exports(self):
        for source in ('export type Kind = "thread" | "process" | "agent";', '<Badge kind="process" />',
                       'log("node:process", globalThis)', 'if (typeof process !== "undefined") log(process.pid)',
                       'const opts = { process: true }', 'interface Config { id: string; process: boolean }',
                       'const env = "prod"; export { env };', 'export { env }'):
            with self.subTest(source=source):
                graph({"app.tsx": source})
        self.reject("app.js", 'import "process"', 'await import("process")',
                    'createRequire(url)("node:process")', 'process.getBuiltinModule("process")',
                    'const load = createRequire(url); load("process")',
                    'typeof process.env.NODE_OPTIONS++', 'use(flag ? process : other)')

    def test_node_process_paths_and_exports(self):
        for ref in ("global.process", "(globalThis).process", 'module.require("process")',
                    'module.require("node:process")'):
            self.reject("app.js", f"{ref}.env.NODE_OPTIONS = opts", f"configure({ref}.env)")
            graph({"app.js": f"console.log({ref}.env.MODE)"})
        self.reject("app.js", "export const { env } = process", "export const { env: shared } = process",
                    "export { env }; const { env } = process", "const { env } = process; export { env }",
                    "const { env } = module.require('process'); export { env }",
                    "import { env as e } from 'process'; export { e as shared }")

    def test_node_destructuring_targets(self):
        for prefix in ("if (cond)", "if (cond) foo(); else", "cond ?", "cond ? x :", "() =>"):
            suffix = " : x" if prefix.endswith("?") else ""
            self.reject("app.js", f"{prefix} [process.env.NODE_OPTIONS] = values{suffix}")
        for op in ("of", "in"):
            for pattern in ("[process.env.NODE_OPTIONS]", "{path: process.env.NODE_PATH}"):
                self.reject("app.js", f"for ({pattern} {op} values) {{}}")
        graph({"app.js": "table[process.env.MODE] = values; lookup()[process.env.MODE] = value"})

    def test_rust_setters_and_ufcs(self):
        self.reject("build.rs", 'use std::env::set_var; set_var("NODE_PATH", v);',
                    'use std::env::set_var as set; set(key, v);', 'e::set_var(key, v);',
                    '(std::env::set_var)("PYTHONPATH", v);', 'let s = std::env::set_var;',
                    'std::env::set_var::<(&str), &str>("BASH_ENV", v);',
                    'Command::env(&mut cmd, "NODE_PATH", v);', 'Command::envs(&mut cmd, vars);',
                    'Command::envs(&mut cmd, [("BASH_ENV", v)]);')
        graph({"build.rs": """
Command::env(&mut cmd, "MODE", v);
Command::envs(&mut cmd, [("MODE", value)]);
let keys = input.env.iter();
use std::env::set_var;
set_var("MODE", v);
std::env::set_var::<(&str), &str>("MODE", v);
"""})

    def test_npx_option_operands_and_versioned_commands(self):
        for flags in ("--", "--yes=true", "-yq", "-p cross-env", "--package cross-env",
                      "--package=cross-env@7 --", "--unknown value"):
            self.reject("build.sh", f"npx {flags} cross-env@7 NODE_PATH=bad node -e 0")
        self.reject("build.sh", 'npx -p cross-env -c "cross-env NODE_OPTIONS=x node -e 0"',
                    "npx -c 'cross-env-shell BASH_ENV=x echo ok'")
        self.reject("app.py", 'subprocess.run(["npx", option, "cross-env", "NODE_OPTIONS=x", "echo"])')
        for cmd in ("npx -yq cross-env@7", "npx --package=cross-env -- cross-env-shell"):
            files = {"build.sh": cmd + " MODE=ok python tests/helper.py", "tests/helper.py": ""}
            self.assertIn("tests/helper.py", graph(files).seen)

    def test_dynamic_shell_keys_and_quoted_powershell(self):
        self.reject("build.cmd", 'set "key=PYTHONPATH"\nif defined X set "key=SAFE"\nset "%key%=x"',
                    'setx "%1" val')
        self.reject("build.ps1", "setx $key val")
        self.reject("build.sh", 'export "$k=x"', 'declare -x "${k}=x"')
        graph({"build.sh": 'export MODE="$value"', "build.cmd": 'set "key=SAFE"\nsetx "%key%" val'})
        for quote in ("'", '"'):
            graph({"build.ps1": f"if ($line -match {quote}Set-Item Env:PYTHONPATH tests{quote}) {{ echo ok }}"})
        self.reject("build.ps1", """if ($line -match 'ok') { Set-Item "Env:PYTHONPATH" tests }""")

    def test_github_script_persistent_environment(self):
        name = ".github/workflows/ci.yml"
        prefix = ("jobs:\n  build:\n    steps:\n      - uses: actions/github-script@v7\n"
                  "        with:\n          script: |\n            ")
        self.reject(name, prefix + "fs.appendFileSync(process.env.GITHUB_ENV, data)", reason="GITHUB_ENV write")
        self.reject(name, prefix + "core.exportVariable('NODE_OPTIONS', value)")
        graph({name: prefix + "core.exportVariable('MODE', 'ok')"})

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
key = "MODE"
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

    def test_folded_github_env_keys(self):
        for key in ('"GITHUB_" + "ENV"', 'f"GITHUB_{\'ENV\'}"'):
            self.reject("app.py", f"os.environ[{key}]", f"os.environ.get({key})", f"os.getenv({key})",
                        f"os.getenv(key={key})", reason="GITHUB_ENV write")
        graph({"app.py": 'os.environ.get("GITHUB_" + "WORKSPACE")'})

    def test_workflow_github_env_context(self):
        step = "jobs:\n  build:\n    steps:\n      - "
        run = step + "run: |\n          "
        script = step + "with:\n          script: |\n            "
        for workflow in ("ci", "release"):
            name = f".github/workflows/{workflow}.yml"
            self.reject(name, run + 'echo "NODE_OPTIONS=x" >> ${{ github.env }}',
                        run + 'cat data >> "${{github.env}}"',
                        script + "write('${{ github.env }}')", reason="GITHUB_ENV write")
            graph({name: run + 'echo "MODE=ok" >> "${{ github.env }}"'})
            for target in ("${{ github['env'] }}", '${{ github["env"] }}'):
                self.reject(name, run + "echo NODE_OPTIONS=x >> " + target,
                            script + "write(" + target + ")", reason="GITHUB_ENV write")
                graph({name: run + "echo MODE=ok >> " + target})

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
        source = 'cmd.envs(&self.env); std::env::set_var(k, "a  b");'
        digest = hashlib.sha256(b'. envs ( & self . env )\nset_var ( k , "a  b" )').hexdigest()
        mappings = {name: {"targets": [], "environment_sha256": [digest]}}
        graph({name: source}, dynamic_loads=mappings)
        reordered = 'std::env::set_var(k,"a  b");\ncmd.envs( /* note */ &self.env );'
        graph({name: reordered}, dynamic_loads=mappings)
        nested = reordered.replace("/* note */", '/* /* note */ " // /* nested */ */')
        graph({name: nested}, dynamic_loads=mappings)
        for changed in (source + 'cmd.env("PYTHONPATH", path);', source.replace("a  b", "a b"),
                        source.replace("self.env", "self.other"), source + "let setter = env::set_var;"):
            with self.subTest(changed=changed), self.assertRaisesRegex(ValueError, "environment preload"):
                graph({name: changed}, dynamic_loads=mappings)
        with self.assertRaisesRegex(ValueError, "Rust include"):
            graph({name: source + "include!(unknown);"}, dynamic_loads=mappings)
