import json
import unittest
from file_size_support import graph


class InterpreterCommands(unittest.TestCase):
    def test_non_launcher_arguments_and_cwd(self):
        for exe in ("git", "cargo", "adb"):
            source = f'def probe(branch, repo): subprocess.run(["{exe}", "rev-parse", branch], cwd=repo)'
            with self.subTest(exe=exe):
                graph({"app.py": source})
        graph({"app.py": 'def probe(repo): subprocess.run(args=["git", "status"], cwd=repo, shell=0)'})
        for args in ('[arg]', '[]', '["git", arg], shell=True', '["git", arg], executable="git"',
                     *(f'["{exe}", arg]' for exe in ("python", "cmd.exe", "env", "npm", "pnpm", "yarn"))):
            with self.subTest(args=args), self.assertRaisesRegex(ValueError, "dynamic"):
                graph({"app.py": f"def probe(arg): subprocess.run({args})"})

    def test_subprocess_utilities_and_types(self):
        graph({"app.py": """import subprocess as sp
sp.list2cmdline(args)
isinstance(p, sp.Popen)
issubclass(cls, sp.Popen)
"""})
        with self.assertRaisesRegex(ValueError, "subprocess reference"):
            graph({"app.py": "send(p, subprocess.Popen)"})

    def test_path_exec_readers(self):
        for code in ('exec(compile(p.read_bytes(), str(p), "exec"))', 'with p.open() as f: exec(f.read())'):
            with self.subTest(code=code):
                source = 'from pathlib import Path\np = Path("tests/a.py")\n' + code
                self.assertIn("tests/a.py", graph({"app.py": source, "tests/a.py": ""}).seen)

    def test_batch_comments_and_apostrophes(self):
        for line in ("REM don't edit", "  @Rem Step (1", "rem Step (1", ":: don't edit", ':: "(',
                     "echo don't fail", "echo don't & python tests/a.py & echo done"):
            with self.subTest(line=line):
                source = line if "&" in line else line + "\npython tests/a.py"
                self.assertIn("tests/a.py", graph({"build.cmd": source, "tests/a.py": ""}).seen)

    def test_powershell_null_redirects(self):
        for exe in ("pwsh", "python"):
            for redirect in ("2>$null", "2> $NULL"):
                with self.subTest(exe=exe, redirect=redirect):
                    graph({"build.ps1": f"{exe} --version {redirect}"})

    def test_interpreter_information(self):
        for args in ("node -v", "node --version", "python3 -V", "python3 -VV", "python3 --version",
                     "python --help", "node -h"):
            with self.subTest(args=args):
                graph({"build.sh": args})
        with self.assertRaisesRegex(ValueError, "interpreter stdin"):
            graph({"build.sh": "python -v"})

    def test_redirected_information_queries(self):
        for query in ("python3 -V", "node --version", *(f"{shell} {flag}"
                      for shell in ("bash", "sh", "pwsh", "powershell")
                      for flag in ("--version", "-v", "-V", "--help"))):
            for redirect in ("", "2>&1", ">/dev/null", "2>/dev/null", ">nul", "1>&2", ">&2", "> out 2>&1"):
                with self.subTest(query=query, redirect=redirect):
                    graph({"build.sh": f"{query} {redirect}"})
        with self.assertRaisesRegex(ValueError, "missing script"):
            graph({"build.sh": "bash -v missing.sh 2>&1"})

    def test_guarded_shell_bindings(self):
        for block in ("false && SCRIPT=x.py", "true || SCRIPT=x.py", "if ok; then SCRIPT=x.py; fi",
                      "if ok; then :; elif test x; then SCRIPT=x.py; else :; fi",
                      "for x in a; do SCRIPT=x.py; done", "while ok; do SCRIPT=x.py; done",
                      "until ok; do SCRIPT=x.py; done", "case $x in a) SCRIPT=x.py;; esac",
                      "case $x in\na) SCRIPT=x.py;;\nesac", "unset SCRIPT",
                      *(f"{cmd} SCRIPT=x.py" for cmd in ("export", "declare", "local", "readonly", "typeset"))):
            with self.subTest(block=block), self.assertRaisesRegex(ValueError, "dynamic script"):
                graph({"build.sh": f'SCRIPT=tests/helper.py; {block}; python3 "$SCRIPT"',
                       "tests/helper.py": "", "x.py": ""})
        for block in ('if ($flag) { $script = "x.py" }', 'false && $script = "x.py"', 'true || $script = "x.py"'):
            with self.subTest(block=block), self.assertRaisesRegex(ValueError, "dynamic script"):
                graph({"build.ps1": f'$script = "tests/helper.py"; {block}; python $script',
                       "tests/helper.py": "", "x.py": ""})

    def test_powershell_literal_arguments(self):
        for cmd, script in (("python", "tests/run.py"), ("pwsh -File", "tests/run.ps1")):
            with self.subTest(cmd=cmd):
                source = f'$script = "{script}"; {cmd} $Script'
                self.assertIn(script, graph({"build.ps1": source, script: ""}).seen)

    def test_powershell_option_case(self):
        for args in ("-executionpolicy bypass -file tests/run.ps1",
                     '-EP bypass -windowstyle Hidden -Command "pwsh -File tests/run.ps1"'):
            result = graph({"build.sh": "powershell " + args, "tests/run.ps1": ""})
            self.assertIn("tests/run.ps1", result.seen)

    def test_shell_boundaries_and_quotes(self):
        graph({"build.sh": "cleanup() {\npopd\n}\npushd .",
               "build.ps1": 'Write-Output "Do not run \u0060"iex\u0060" directly"'})
        graph({"build.sh": "case $x in\nfoo\n)\necho ok;;\nesac"})

    def test_literal_shell_launchers(self):
        for name, source in (
            ("build.sh", 'PYTHON=python3; SCRIPT=tests/helper.py; "$PYTHON" "$SCRIPT"'),
            ("build.ps1", '$python = "python3"; $scriptPath = "tests/helper.py"; & $Python $scriptPath'),
        ):
            with self.subTest(name=name):
                self.assertIn("tests/helper.py", graph({name: source, "tests/helper.py": ""}).seen)

    def test_aliased_rust_command(self):
        source = 'use std::process::Command as Cmd; Cmd::new("python").arg("tests/helper.py");'
        self.assertIn("tests/helper.py", graph({"build.rs": source, "tests/helper.py": ""}).seen)

    def test_grouped_rust_command(self):
        for group in ("Command as Cmd, Stdio", "Stdio, Command as Cmd,"):
            source = f'use std::process::{{{group}}}; Cmd::new("python").arg("tests/helper.py");'
            self.assertIn("tests/helper.py", graph({"build.rs": source, "tests/helper.py": ""}).seen)

    def test_python_scoped_reads(self):
        for source in ('with open("tests/helper.py") as f: exec(f.read())',
                       'f = open("tests/helper.py")\nexec(f.read())',
                       'def run():\n    with open("tests/helper.py") as f: exec(f.read())',
                       'exec(Path("tests", "helper.py").read_text())',
                       'exec((Path(__file__).parent / "tests/helper.py").read_text())'):
            with self.subTest(source=source):
                self.assertIn("tests/helper.py", graph({"app.py": source, "tests/helper.py": ""}).seen)

    def test_subprocess_annotations(self):
        graph({"app.py": """import subprocess as sp
def start(p: sp.Popen) -> Optional[sp.Popen]: pass
async def run() -> list[sp.Popen[bytes]]: pass
children: list[sp.Popen[bytes]] = []
other: sp.CustomType
"""})
        with self.assertRaisesRegex(ValueError, "subprocess reference"):
            graph({"app.py": "p: subprocess.Popen = subprocess.Popen"})

    def test_environment_copies_and_or(self):
        graph({"app.py": """import os, subprocess
os.environ.pop("PYTHONPATH", None)
os.environ.clear()
def f(custom=None):
    env = custom or os.environ.copy()
    subprocess.run(["echo"], env=env)
    subprocess.run(["echo"], env=dict(env))
    subprocess.run(["echo"], env=dict(env, BAR="2"))
    subprocess.run(["echo"], env=custom or os.environ.copy())
"""})
        with self.assertRaisesRegex(ValueError, "GITHUB_ENV"):
            graph({"app.py": 'os.environ.pop("GITHUB_ENV", None)'})
        with self.assertRaisesRegex(ValueError, "environment preload"):
            graph({"app.py": 'child = {}; cfg = child or {}; cfg["NODE_PATH"] = "x"; '
                             'subprocess.run(["echo"], env=child)'})

    def test_python_literal_execution(self):
        for reader in ('open("tests/helper.py").read()', 'Path("tests/helper.py").read_text()'):
            for source in (f"exec({reader})", f'compile({reader}, "<code>", "exec")'):
                with self.subTest(source=source):
                    self.assertIn("tests/helper.py", graph({"app.py": source, "tests/helper.py": ""}).seen)

    def test_subprocess_values(self):
        graph({"app.py": "import subprocess as sp\nf = sp.PIPE\ntry:\n    sp.run(['echo'], stdout=sp.PIPE, stderr=sp.STDOUT)"
                         "\nexcept (sp.CalledProcessError, sp.TimeoutExpired):\n    pass"})
        with self.assertRaisesRegex(ValueError, "subprocess reference"):
            graph({"app.py": "launch = subprocess.Popen"})

    def test_inline_arguments_across_launchers(self):
        for program, flags, target in (
            ("node", ["-pe", "require('./tests/a')"], "tests/a.js"),
            ("python", ["-Bcimport tests.a"], "tests/a.py"),
            ("python", ["-IBc", "import tests.a"], "tests/a.py"),
            ("python3", ["-uBc", "import tests.a"], "tests/a.py"),
            ("python", ["-Bmtests.a"], "tests/a/__main__.py"),
            ("python", ["-IBm", "tests.a"], "tests/a/__main__.py"),
        ):
            options = json.dumps({"execPath": program, "execArgv": flags})
            for source in ({"app.py": f"subprocess.run({[program, *flags]!r})"},
                           {"app.js": f'require("child_process").fork("main.js", {options})', "main.js": ""}):
                with self.subTest(source=source):
                    self.assertIn(target, graph({**source, target: ""}).seen)

    def test_python_short_flags_in_shell(self):
        for args, target in (("-Bc'import tests.a'", "tests/a.py"), ("-IBc 'import tests.a'", "tests/a.py"),
                             ("-uBc 'import tests.a'", "tests/a.py"), ("-Bmtests.a", "tests/a/__main__.py"),
                             ("-IBm tests.a", "tests/a/__main__.py")):
            with self.subTest(args=args):
                script = f"exec -a name python {args}"
                self.assertIn(target, graph({"build.sh": script, target: ""}).seen)
        graph({"build.sh": "python -Xdev -Wignore::DeprecationWarning -c pass"})

    def test_node_short_flags_do_not_consume_attached_code(self):
        for flag in ("-p", "-e"):
            with self.subTest(flag=flag), self.assertRaisesRegex(ValueError, "interpreter stdin"):
                graph({"build.sh": f"""node {flag}'require("./tests/a")'""", "tests/a.js": ""})

    def test_environment_preloads_across_launchers(self):
        for key in ("NODE_OPTIONS", "PYTHONPATH", "PYTHONSTARTUP", "NODE_PATH", "BASH_ENV"):
            for name, source in (
                ("build.sh", f"export MODE=ok {key}=value"),
                ("build.cmd", f"set {key}=value"),
                ("build.cmd", f'@SET "{key.lower()}=value"'),
                ("build.ps1", f"$env:{key} = 'value'"),
                ("build.ps1", f"$Env:{key.lower()}='value'"),
                ("app.js", f'require("child_process").spawn("python", ["-c", "pass"], {{env:{{{key}:flag}}}})'),
                ("app.py", f'import subprocess as sp\nsp.run(["echo"], env={{**os.environ, "{key}": value}})'),
                ("app.py", f'import os\nos.environ["{key}"] = value'),
                ("app.py", f'from os import environ as env\nenv["{key}"] = value'),
            ):
                with self.subTest(source=source), self.assertRaisesRegex(ValueError, "environment preload"):
                    graph({name: source})

    def test_ordinary_environment_access_is_safe(self):
        graph({"build.sh": 'export MODE=NODE_OPTIONS\necho "export PYTHONPATH=value"',
               "build.cmd": 'set "MODE=PYTHONSTARTUP"',
               "build.ps1": "$env:MODE = $env:NODE_OPTIONS",
               "app.py": 'import os\nos.environ["MODE"] = os.environ["PYTHONPATH"]\n'
                         'subprocess.run(["echo"], env={"MODE": "NODE_OPTIONS"})'})


class EnvironmentPreloads(unittest.TestCase):
    def reject(self, name, *sources):
        for source in sources:
            reason = "GITHUB_ENV write" if "GITHUB_ENV" in source else "environment preload"
            with self.subTest(source=source), self.assertRaisesRegex(ValueError, reason):
                graph({name: source})

    def test_python_inherited_environment(self):
        for key in ('"NODE_PATH"', 'get_key()'):
            self.reject("app.py", f'os.environ[{key}] = value', f'os.environ.update({{{key}: value}})',
                        f'os.environ.update([({key}, value)])', f'os.environ.setdefault({key}, value)',
                        f'os.environ |= {{{key}: value}}', f'os.putenv({key}, value)')
        self.reject("app.py", 'os.environ.update(BASH_ENV=x)', 'os.environ.update(**options)',
                    'import os as o\no.environ.update(dict(PYTHONPATH=x))',
                    'from os import putenv as write\nwrite("PYTHONSTARTUP", value)',
                    'env = os.environ\nenv.update(NODE_OPTIONS=x)')

    def test_python_subprocess_mappings(self):
        for expr in ('dict(os.environ, NODE_OPTIONS=x)', '{**os.environ, "PYTHONPATH": x}',
                     'dict([("BASH_ENV", x)])', '{key: value}', 'dict(**options)',
                     '{k: v for k, v in items}', '{"NODE_PATH": v for v in items}',
                     'os.environ | {"PYTHONSTARTUP": x}'):
            self.reject("app.py", f'subprocess.run(["echo"], env={expr})',
                        f'child = {expr}\nsubprocess.Popen(["echo"], env=child)')
        for write in ('env["BASH_ENV"] = x', 'env.update(NODE_PATH=x)', 'env.setdefault(key, x)',
                      'env |= {"PYTHONPATH": x}', 'alias = env\nalias[key] = x'):
            self.reject("app.py", f'env = os.environ.copy()\n{write}\nsubprocess.call(["echo"], env=env)',
                        f'env = {{}}\n{write}\nchild = env.copy()\nsubprocess.run(["echo"], env=child)')
        self.reject("app.py", 'def launch(e): subprocess.run(["echo"], env=e)\nlaunch(dict(NODE_PATH=x))')
        self.reject("app.py", 'def launch(e=dict(BASH_ENV=x)): subprocess.run(["echo"], env=e)\nlaunch()')

    def test_python_environment_call_aliases(self):
        configure = 'def configure(env): env["NODE_PATH"] = value\n'
        self.reject("app.py", configure + "configure(os.environ)",
                    configure + "configure(env=os.environ)",
                    configure + 'child = {}\nconfigure(child)\nsubprocess.run(["echo"], env=child)',
                    configure + 'def outer(e): configure(e)\nouter(os.environ)',
                    'def configure(env=os.environ): env.update(BASH_ENV=x)\nconfigure()')
        graph({"app.py": configure + "configure(os.environ.copy())"})

    def test_python_platform_mapping_writes(self):
        self.reject("app.py", 'os.environb[b"PYTHONPATH"] = b"x"',
                    'from os import environb as env\nenv.__ior__({b"BASH_ENV": b"x"})',
                    'os.environ.__setitem__("NODE_OPTIONS", value)',
                    'child = {}\nchild.__ior__({"NODE_PATH": x})\nsubprocess.run(["echo"], env=child)')
        for module in ("posix", "nt"):
            self.reject("app.py", f'import {module} as m\nm.environ["NODE_OPTIONS"] = x',
                        f'from {module} import putenv as put\nput("PYTHONSTARTUP", x)')
        graph({"app.py": 'os.environb[b"MODE"] = b"NODE_PATH"\nnt.putenv("MODE", x)'})

    def test_python_scope_rebindings(self):
        self.reject("app.py", """
child = {}
def change():
    global child
    child = {"PYTHONPATH": x}
change()
subprocess.run(["echo"], env=child)
""", """
def launch():
    child = {}
    def change():
        nonlocal child
        child = {"NODE_OPTIONS": x}
    change()
    subprocess.run(["echo"], env=child)
launch()
""")

    def test_python_safe_environment(self):
        graph({"app.py": """
import os, subprocess
def launch(e):
    subprocess.run(["echo"], env=e)
def unrelated():
    env = {"PYTHONPATH": value}
os.putenv("MODE", value)
os.environ.update([("MODE", value)], PATH=path)
os.environ.setdefault("MODE", value)
os.environ |= {"HOME": home}
env = os.environ.copy()
env["JAVA_HOME"] = home
env.update(PATH=path)
launch(env)
subprocess.run(["echo"], env=dict(os.environ, MODE=value))
subprocess.run(["echo"], env={**env, "PATH": path})
subprocess.run(["echo"], env={k: os.environ[k] for k in ("PATH", "TEMP")})
"""})

    def test_node_inherited_environment(self):
        for key in ("NODE_OPTIONS", "PYTHONPATH", "PYTHONSTARTUP", "NODE_PATH", "BASH_ENV"):
            self.reject("app.js", f'process.env.{key} = x', f'process.env["{key}"] += x',
                        f'Object.assign(process.env, {{MODE:x}}, {{"{key}": value}})')
        self.reject("app.js", 'Object.assign(process.env, options)', 'process.env[key] = x',
                    'Object.assign(process.env, {...options})', 'Object.assign(process.env, {[key]: value})')
        graph({"app.js": """const mode = process.env.NODE_OPTIONS
if (process.env["PYTHONPATH"] === x) log(mode)
const copy = {...process.env, PATH: path}
"""})

    def test_node_alias_writes_and_mutators(self):
        for setup, target in (("", 'process["env"]'), ("const env = process.env;", "env"),
                              ("let env; env = process['env'];", "env"), ("const { env } = process;", "env"),
                              ("const { env: e } = process; const alias = e;", "alias")):
            for write in ('.NODE_OPTIONS = flag', '["BASH_ENV"] ||= x', '[key] = x'):
                self.reject("app.js", setup + target + write)
            self.reject("app.js", setup + f'[{target}.NODE_PATH] = list',
                        setup + f'Reflect.set({target}, "PYTHONPATH", path)',
                        setup + f'Object.defineProperty({target}, "PYTHONSTARTUP", desc)',
                        setup + f'Object.assign({target}, {{NODE_OPTIONS: flag}})')
        self.reject("app.js", '[process.env.NODE_OPTIONS] = values', 'Reflect.set(process.env, key, x)',
                    'process.env.NODE_PATH++', '++process.env.BASH_ENV',
                    'Object.defineProperty(process.env, "BASH_ENV", desc)')
        graph({"app.js": """const {env} = process;
const flags = [env.NODE_OPTIONS];
table[env.NODE_PATH] = flags;
const { HOME } = env;
const copy = {...env}; copy.NODE_PATH = path;
"""})

    def test_shell_declarations_and_windows(self):
        for cmd in ("export", "declare -x", "typeset", "readonly", "local", "cross-env"):
            self.reject("build.sh", f"{cmd} MODE=ok NODE_PATH=x", f"{cmd} PYTHONPATH+=tests")
        self.reject("build.sh", "BASH_ENV=file; export BASH_ENV", "NODE_OPTIONS+=x", "export PYTHONSTARTUP")
        self.reject("build.ps1", "$env:node_path += 'x'", "Set-Item env:BASH_ENV x",
                    'Set-Item -Path "Env:PYTHONPATH" -Value x',
                    "[Environment]::SetEnvironmentVariable('NODE_OPTIONS', $options)")
        self.reject("build.cmd", "set NODE_PATH=tests", 'set "BASH_ENV=file"')
        graph({"build.ps1": """Set-Item env:MODE $env:NODE_OPTIONS
[Environment]::SetEnvironmentVariable("MODE", "PYTHONPATH")
"""})

    def test_conditional_windows_writes_and_expanded_keys(self):
        self.reject("build.cmd", 'if defined COMSPEC set "NODE_OPTIONS=x"', 'if exist f setx NODE_PATH x',
                    'set "key=PYTHONPATH"\nset "%key%=tests"', 'set key=BASH_ENV\nsetx "%key%" file')
        self.reject("build.ps1", "if ($true) { $env:NODE_OPTIONS = 'x' }",
                    "if ($true) { ${env:PYTHONPATH} += 'x' }",
                    "return [System.Environment]::SetEnvironmentVariable('NODE_PATH', $options)")
        for cmd in ("Set-Item", "New-Item", "Set-Content"):
            self.reject("build.ps1", f'if ($true) {{ {cmd} -Path "Env:\\BASH_ENV" -Value x }}')
        self.reject("build.ps1", 'New-Item -Force -Path Env: -Name NODE_OPTIONS -Value x')
        graph({"build.ps1": '$ok = $line -match "pattern"\n$line -match "pattern"',
               "build.cmd": 'if defined COMSPEC set "MODE=NODE_OPTIONS"'})

    def test_cross_env_commands(self):
        for wrapper in ("cross-env", "npx cross-env", "/bin/npx ./node_modules/.bin/cross-env"):
            self.reject("build.sh", f'{wrapper} MODE=ok NODE_OPTIONS=x node -e 0')
            with self.subTest(wrapper=wrapper), self.assertRaisesRegex(ValueError, "dynamic executable"):
                graph({"build.sh": f'{wrapper} MODE=ok "$PYTHON" -Bm tests.hook'})
            target = "tests/hook.py"
            self.assertIn(target, graph({"build.sh": f"{wrapper} MODE=ok python -Bm tests.hook", target: ""}).seen)
        graph({"build.sh": "npx eslint --version"})

    def test_persistent_environment_writes_in_scripts_and_workflows(self):
        for name, target in (("build.sh", "$GITHUB_ENV"), ("build.sh", "${GITHUB_ENV}"),
                             ("build.ps1", "$env:GITHUB_ENV"), ("build.ps1", "${env:GITHUB_ENV}"),
                             ("build.cmd", "%GITHUB_ENV%")):
            bad = f'echo "NODE_OPTIONS=x" >> "{target}"'
            self.reject(name, bad)
            run = "jobs:\n  build:\n    steps:\n      - run: |\n          "
            self.reject(".github/workflows/ci.yml", run + bad)
        self.reject("build.sh", 'out="$GITHUB_ENV"\necho "NODE_PATH=x" >> "$out"',
                    'echo "MODE=ok\nOTHER=x" >> "$GITHUB_ENV"', 'echo "$line" >> "$GITHUB_ENV"')
        self.reject("build.ps1", '"MODE=ok`nBASH_ENV=x" | Out-File $env:GITHUB_ENV',
                    '$out = ${env:GITHUB_ENV}\nAdd-Content $out "BASH_ENV=x"')
        self.reject("build.cmd", 'set "out=%GITHUB_ENV%"\necho NODE_PATH=x>>"%out%"')
        graph({"build.sh": 'echo "MODE=$TAG" >> "$GITHUB_ENV"', "build.cmd": "echo MODE=ok>>%GITHUB_ENV%"})

    def test_variable_executable_python_entry_flags(self):
        graph({"build.ps1": "if ($line -match 'pattern' -and $line -contains $key) { echo ok }"})
        for args in ("-Bc 'pass'", "-IBm tests.app", "-Bmtests.app", "-uBc'pass'"):
            with self.subTest(args=args), self.assertRaisesRegex(ValueError, "dynamic executable"):
                graph({"build.sh": f'PYTHON=$unknown; "$PYTHON" {args}'})
            source = f'PYTHON=python; "$PYTHON" {args}'
            result = graph({"build.sh": source, "tests/app.py": ""})
            self.assertEqual("tests/app.py" in result.seen, args in ("-IBm tests.app", "-Bmtests.app"))

    def test_workflow_environment_scopes_and_persistence(self):
        name = ".github/workflows/release.yml"
        jobs = "jobs:\n  build:\n"
        steps = "    steps:\n"
        run = jobs + steps + "      - run: |\n          "
        self.reject(name, "env:\n  BASH_ENV: x\n" + run + "echo ok",
                    jobs + "    env: {NODE_PATH: x}\n" + steps + "      - run: echo ok",
                    jobs + steps + "      - env:\n          PYTHONPATH: x\n        uses: example/action")
        for target in ("$GITHUB_ENV", "${GITHUB_ENV}", "$env:GITHUB_ENV"):
            self.reject(name, run + f'echo "NODE_OPTIONS=x" >> "{target}"',
                        run + f'echo "$line" >> {target}', run + f'echo "$key=x" >> {target}')
        self.reject(name, run + '"BASH_ENV=x" | Out-File -Append $env:GITHUB_ENV',
                    run + 'echo "OK=x"; echo "BASH_ENV=x" >> "$GITHUB_ENV"',
                    run + 'echo "PYTHONSTARTUP=x" | tee -a "$GITHUB_ENV"')
        self.reject(".github/workflows/build.yaml", "env: {NODE_PATH: x}\n" + run + "echo ok")
        graph({name: "env: {MODE: NODE_OPTIONS}\n" + run + 'echo "RELEASE_TAG=$TAG" >> "$GITHUB_ENV"'})


class Rust(unittest.TestCase):
    def test_command_environment(self):
        for key in ("NODE_OPTIONS", "PYTHONPATH", "PYTHONSTARTUP", "NODE_PATH", "BASH_ENV"):
            for source in (f'Command::new("echo").env("{key}", x).spawn();',
                           f'let mut cmd = Command::new("echo"); cmd.envs([("MODE", x), ("{key}", y)]);'):
                with self.subTest(source=source), self.assertRaisesRegex(ValueError, "environment preload"):
                    graph({"build.rs": source})
        self.assertRaisesRegex(ValueError, "environment preload", graph,
                               {"build.rs": 'Command::new("echo").env(r#"NODE_PATH"#, x).spawn()'})
        graph({"build.rs": 'Command::new("echo").env("MODE", "NODE_PATH").envs([("TAG", "BASH_ENV")]).spawn();'})

    def test_roots_and_modules(self):
        files = {"Cargo.toml": '[package]\nname="x"\n', "src/lib.rs": "mod rag_rebuild;",
                 "src/rag_rebuild.rs": "mod nested;", "src/rag_rebuild/nested.rs": "",
                 "tests/x.rs": "mod common;", "tests/common/mod.rs": "mod child;",
                 "tests/common/child.rs": "", "src/main.rs": '#[path="../tests/x.rs"] mod demo;'}
        self.assertEqual(graph(files).caps["tests/common/child.rs"], 800)

    def test_explicit_path_overrides_conventional_sibling(self):
        for literal in ('"../tests/live.rs"', r'"\x2e\u{2e}/tests/live.rs"',
                        'r"../tests/live.rs"', 'r##"../tests/live.rs"##'):
            files = {"Cargo.toml": '[package]\nname="x"\n',
                     "src/lib.rs": f'#[path = {literal}] mod live;',
                     "src/live.rs": "", "tests/live.rs": ""}
            with self.subTest(literal=literal):
                self.assertEqual(graph(files).caps["tests/live.rs"], 800)

    def test_module_path_can_contain_a_closing_bracket(self):
        for literal in ('"../tests/[v2]/live.rs"', 'r"../tests/[v2]/live.rs"', 'r#"../tests/[v2]/live.rs"#'):
            files = {"Cargo.toml": '[package]\nname="x"\n',
                     "src/lib.rs": f'#[path = {literal}] pub mod live;',
                     "src/live.rs": "", "tests/[v2]/live.rs": "fn f() {}\n" * 801}
            with self.subTest(literal=literal):
                self.assertEqual(graph(files).caps["tests/[v2]/live.rs"], 800)

    def test_attribute_examples_in_doc_strings_are_not_module_attributes(self):
        for doc in ('"Avoid #[cfg(test)]"', 'r"Example #[cfg(test)]"',
                    'r##"Example #[path = r#"../tests/decoy.rs"#]"##'):
            files = {"Cargo.toml": '[package]\nname="x"',
                     "src/lib.rs": f'#[doc = {doc}]\n#[path = "../tests/live.rs"]\nmod live;',
                     "tests/live.rs": "// code\n" * 801, "tests/decoy.rs": ""}
            with self.subTest(doc=doc):
                caps = graph(files).caps
                self.assertEqual(caps["tests/live.rs"], 800)
                self.assertEqual(caps["tests/decoy.rs"], 1000)

    def test_module_examples_outside_module_declarations_do_not_change_caps(self):
        for example in ('const DOC: &str = "#[cfg(test)] mod support;";',
                        'const RAW: &str = r##"#[cfg(test)] #[path = r#"support.rs"#] mod example;"##;',
                        '#[doc = r##"#[cfg(test)] #[path = r#"support.rs"#] mod example;"##] fn demo() {}'):
            with self.subTest(example=example):
                files = {"Cargo.toml": '[package]\nname="x"',
                         "src/lib.rs": example + '\n#[path = "../tests/real.rs"] mod real;',
                         "src/support.rs": "// production\n" * 801, "tests/real.rs": ""}
                caps = graph(files).caps
                self.assertEqual(caps["src/support.rs"], 800)
                self.assertEqual(caps["tests/real.rs"], 800)

    def test_cfg_is_item_scoped(self):
        files = {"Cargo.toml": '[package]\nname="x"',
                 "src/lib.rs": '#[cfg(test)]\n#[path="a.rs"]\nmod tests;\npub mod regression;',
                 "src/a.rs": "mod unresolved;", "src/regression.rs": ""}
        g = graph(files)
        self.assertEqual(g.caps["src/a.rs"], 1000)
        self.assertEqual(g.caps["src/regression.rs"], 800)

    def test_cargo_targets(self):
        manifest = ('[package]\nname="x"\nbuild="tests/custom.rs"\n[lib]\npath="tests/lib.rs"\n'
                    '[[bin]]\npath="tests/bin.rs"\n[[bench]]\npath="tests/bench.rs"\n'
                    '[[test]]\npath="tests/check.rs"')
        files = {"Cargo.toml": manifest}
        files.update({"tests/" + item + ".rs": "" for item in ["custom", "lib", "bin", "bench", "check"]})
        self.assertEqual(graph(files).seen, set(files) - {"Cargo.toml", "tests/check.rs"})

    def test_include_and_data(self):
        for bad in ['include!("x.txt");', 'include_str!(concat!("x", ".txt"));',
                    '#[path="x.txt"] mod bad;', "mod unknown;"]:
            with self.assertRaises(ValueError):
                graph({"src/lib.rs": bad, "src/x.txt": ""})
        g = graph({"x.rs": 'include_str!("docs/a.html"); include_bytes!("x.pub");',
                   "docs/a.html": "", "x.pub": ""})
        self.assertEqual(g.caps["docs/a.html"], 500)
        self.assertNotIn("x.pub", g.caps)

    def test_rust_literals_and_include_delimiters(self):
        for prefix in ['r"//"', 'br"/*"', 'cr"//"', """'"'"""]:
            for macro, arg in [('include', '["tests/x.rs"]'), ('include_str', '{"tests/x.rs"}'),
                               ('include_bytes', '(r"tests/x.rs")')]:
                with self.subTest(prefix=prefix, macro=macro):
                    code = f"let _ = {prefix}; {macro}!{arg};"
                    self.assertIn("tests/x.rs", graph({"app.rs": code, "tests/x.rs": ""}).seen)

    def test_build_and_runtime_commands(self):
        helper = "tests/support/usage_lock.py"
        build = "desktop/src-tauri/build.rs"
        snippet = 'std::process::Command::new("python").arg("../../tests/support/usage_lock.py").status();'
        self.assertIn(helper, graph({build: snippet, helper: ""}).seen)
        for name, exe in [("build.rs", '"python"'), ("src/foo.rs", "exe")]:
            code = f'tokio::process::Command::new({exe}).args(["-m","tests.support.usage_lock"]).spawn();'
            g = graph({name: code, helper: "", "tests/__init__.py": ""})
            self.assertIn(helper, g.seen)
            self.assertIn("tests/__init__.py", g.seen)
        with self.assertRaisesRegex(ValueError, "dynamic executable"):
            graph({"build.rs": 'Command::new(exe).args(["-m", "tests.support.usage_lock"]).spawn();',
                   helper: ""})
        for code in ['Command::new("python").arg(script).spawn();',
                     'Command::new("node").current_dir(dir).arg("x.js").spawn();']:
            with self.assertRaises(ValueError):
                graph({"build.rs": code})
            graph({"src/rag_rebuild.rs": code})


class Python(unittest.TestCase):
    def test_modules(self):
        for code in ["import tests.support.usage_lock", "from tests.support import usage_lock",
                     'runpy.run_module("tests.support.usage_lock")',
                     'importlib.import_module("tests.support.usage_lock")',
                     '__import__("tests.support.usage_lock")',
                     'subprocess.run(["python", "-m", "tests.support.usage_lock"])']:
            with self.subTest(code=code):
                files = {"entry.py": code, "tests/__init__.py": "", "tests/support/usage_lock.py": ""}
                self.assertEqual(graph(files).seen, set(files))

    def test_package_main(self):
        files = {"entry.py": 'runpy.run_module("tests.a")', "tests/a/__init__.py": "",
                 "tests/a/__main__.py": "", "tests/__init__.py": ""}
        self.assertEqual(graph(files).seen, set(files))

    def test_inherited_search_paths_and_aliases(self):
        for mutation in ['import sys; sys.path.append("tests")',
                         'import sys as s; s.path.insert(0, "tests")',
                         'from sys import path; path.insert(0, "tests")']:
            with self.subTest(mutation=mutation):
                files = {"entry.py": mutation + "; import pkg.middle",
                         "pkg/middle.py": "from . import leaf",
                         "pkg/leaf.py": "import helper", "tests/helper.py": ""}
                self.assertIn("tests/helper.py", graph(files).seen)
        with self.assertRaisesRegex(ValueError, "dynamic sys.path"):
            graph({"entry.py": "from sys import path as p; p.append(expr)"})

    def test_alias_import_in_nested_statement_precedes_mutation(self):
        for mutation in ('s.path += ["tests"]', 's.path = ["tests"]'):
            with self.subTest(mutation=mutation), self.assertRaisesRegex(ValueError, "dynamic sys.path"):
                graph({"entry.py": "if True: import sys as s\n" + mutation})

    def test_local_import_does_not_hide_module_search_path_alias(self):
        for binding, target in (("import sys as s", "s.path"), ("from sys import path as s", "s")):
            source = f"{binding}\ndef helper(): import string as s\n{target}.append"
            with self.subTest(binding=binding):
                files = {"entry.py": source + '("tests")\nimport leaf', "tests/leaf.py": ""}
                self.assertEqual(graph(files).seen, set(files))
                with self.assertRaisesRegex(ValueError, "dynamic sys.path"):
                    graph({"entry.py": source + "(expr)"})

    def test_local_imports_cannot_hide_process_or_loader_aliases(self):
        for binding, call in (("import subprocess as sp", 'sp.run(["python", "tests/a.py"])'),
                              ("from subprocess import run as sp", 'sp(["python", "tests/a.py"])'),
                              ("from runpy import run_path as sp", 'sp("tests/a.py")')):
            source = f"{binding}\ndef helper(): import math as sp\n{call}"
            with self.subTest(binding=binding):
                self.assertIn("tests/a.py", graph({"app.py": source, "tests/a.py": ""}).seen)

    def test_local_alias_does_not_mask_builtin_loader(self):
        source = 'def helper(): import math as __import__\n__import__("tests.leaf")'
        self.assertIn("tests/leaf.py", graph({"entry.py": source, "tests/leaf.py": ""}).seen)

    def test_path_assignments_stay_in_their_function(self):
        source = """import sys as s
root = "tests"
script = "tests/a.py"
def other():
    root = "elsewhere"
    script = "tests/b.py"
    runpy.run_path(script)
s.path.append(root)
import leaf
subprocess.run(["python", script])
"""
        files = {"app.py": source, "tests/a.py": "", "tests/b.py": "", "tests/leaf.py": ""}
        self.assertEqual(graph(files).seen, set(files))

    def test_ambiguous_paths_require_mapping(self):
        for writes in ('p = "tests/a.py"\np = "tests/b.py"',
                       'p = "tests/a.py"; p = "tests/b.py"',
                       'if flag: p = "tests/a.py"\nelse: p = "tests/b.py"',
                       'if flag: p = "tests/a.py"',
                       'for item in items: p = "tests/a.py"',
                       'p = "tests/a.py"\np += suffix'):
            for call in ('runpy.run_path(p)', 'subprocess.run(["python", p])', 'sys.path.append(p)'):
                with self.subTest(writes=writes, call=call), self.assertRaisesRegex(ValueError, "dynamic"):
                    graph({"app.py": writes + "\n" + call, "tests/a.py": "", "tests/b.py": ""})

    def test_mutated_subprocess_arguments_require_mapping(self):
        for mutation in ('args[1] = "tests/b.py"', 'args[:] = other', 'args.append(path)',
                         'args.extend(extra)', 'args.insert(1, path)', 'args.pop()',
                         'args.__setitem__(1, path)', 'del args[1]', 'args.reverse()'):
            source = f'args = ["python", "tests/a.py"]\n{mutation}\nsubprocess.run(args)'
            with self.subTest(mutation=mutation), self.assertRaisesRegex(ValueError, "dynamic subprocess"):
                graph({"app.py": source, "tests/a.py": "", "tests/b.py": ""})

    def test_mutation_and_escape_invalidate_every_alias_across_scopes(self):
        for mutation in ('def change(): args[1] = path', 'def change(): args.extend(extra)',
                         'other = args\nother[1] = path', 'other = args\nthird = other\nthird.pop()',
                         'other = args\ndef change(): other += extra',
                         'other = args\nchange(other)', 'change(argv=args)', 'helper.change(args)',
                         'def change(items): items.clear()\nchange(args)',
                         'def len(items): items.clear()\nlen(args)', 'def change(): global args'):
            source = f'args = ["python", "tests/a.py"]\n{mutation}\nsubprocess.run(args)'
            with self.subTest(mutation=mutation), self.assertRaisesRegex(ValueError, "dynamic subprocess"):
                graph({"app.py": source, "tests/a.py": ""})
        source = ('def outer():\n    s = "tests/a.py"\n    def inner():\n'
                  '        nonlocal s\n        s = path\n    runpy.run_path(s)')
        with self.assertRaisesRegex(ValueError, "dynamic run_path"):
            graph({"app.py": source, "tests/a.py": ""})

    def test_immutable_path_and_read_only_builtin_remain_static(self):
        source = ('s = "tests/a.py"\nreport(s)\nargs = ["python", s]\n'
                  'print(len(args))\nsubprocess.run(args)')
        self.assertIn("tests/a.py", graph({"app.py": source, "tests/a.py": ""}).seen)
        source = 'args = ("python", "tests/a.py")\nreport(args)\nsubprocess.run(args)'
        self.assertIn("tests/a.py", graph({"app.py": source, "tests/a.py": ""}).seen)

    def test_escape_of_derived_and_wrapper_lists_is_dynamic(self):
        for source in ('a = ["python"]\nb = ["tests/a.py"]\nargs = a + b\nchange(args)\nsubprocess.run(args)',
                       'def go(args): change(args); subprocess.run(args)\ngo(["python", "tests/a.py"])'):
            with self.subTest(source=source), self.assertRaisesRegex(ValueError, "dynamic subprocess"):
                graph({"app.py": source, "tests/a.py": ""})

    def test_nested_scope_cannot_reuse_shadowed_global_path(self):
        for binding in ('s = "tests/b.py"', 's, = other', 'import s', 'def s(): pass'):
            for nested in ('def inner(): runpy.run_path(s)', 'inner = lambda: runpy.run_path(s)'):
                source = f's = "tests/a.py"\ndef outer():\n    {binding}\n    {nested}'
                with self.subTest(source=source), self.assertRaisesRegex(ValueError, "dynamic run_path"):
                    graph({"app.py": source, "tests/a.py": "", "tests/b.py": ""})
        source = 's = "tests/a.py"\nclass C:\n    s = None\n    def go(self): runpy.run_path(s)'
        self.assertIn("tests/a.py", graph({"app.py": source, "tests/a.py": ""}).seen)

    def test_mutator_capture_and_container_escape(self):
        for escape in ('push = args.append', 'other, = (args,)', 'box = [args]', 'box = {"k": args}',
                       'other = args if flag else []', 'other = args or []', 'def edit(a=args): pass',
                       'edit = lambda *, a=args: a', 'setattr(obj, "argv", args)', 'edit(*args)'):
            source = f'args = ["python", "tests/a.py"]\n{escape}\nsubprocess.run(args)'
            with self.subTest(escape=escape), self.assertRaisesRegex(ValueError, "dynamic subprocess"):
                graph({"app.py": source, "tests/a.py": ""})

    def test_other_shell_launchers(self):
        for binding, call in (("import subprocess as sp", "sp.getoutput"),
                              ("from subprocess import getstatusoutput as launch", "launch"),
                              ("import os", "os.system"), ("from os import popen", "popen")):
            with self.subTest(call=call):
                source = f'{binding}\n{call}("echo ready; python tests/b.py")'
                self.assertIn("tests/b.py", graph({"app.py": source, "tests/b.py": ""}).seen)
                with self.assertRaisesRegex(ValueError, "dynamic"):
                    graph({"app.py": f"{binding}\n{call}(cmd)"})

    def test_unsupported_launchers_and_escaped_subprocess_references(self):
        for code in ('os.execvp("python", args)', 'os.spawnv(mode, exe, args)',
                     'from os import execl as run\nrun(exe, script)',
                     'asyncio.create_subprocess_exec(exe, path)', 'asyncio.create_subprocess_shell(cmd)',
                     'pty.spawn(args)', 'from subprocess import *', 'f = sp.run',
                     'functools.partial(subprocess.run)', 'getattr(sp, name)', 'other = sp',
                     'from subprocess import run as launch\nf = launch', 'f = sp.unknown',
                     'sp.run(["echo"], **opts)', 'sp.getoutput("echo ready", **opts)'):
            with self.subTest(code=code), self.assertRaisesRegex(ValueError, "dynamic"):
                graph({"app.py": "import subprocess as sp\n" + code})

    def test_process_modules_and_dynamic_launchers(self):
        for code in ('os.posix_spawn("python", argv, env)', 'os.posix_spawnp(exe, argv, env)',
                     'os.startfile("tests/a.py")', 'asyncio.subprocess.create_subprocess_exec(exe)',
                     'import asyncio.subprocess as aio\naio.create_subprocess_shell(cmd)',
                     'from asyncio import subprocess as aio\naio.create_subprocess_exec(exe)',
                     'import os as o\nops = o; ops.system(cmd)', 'import pty\np = pty; p.spawn(cmd)',
                     'a = asyncio; a.create_subprocess_shell(cmd)', 's = subprocess; s.run(cmd)',
                     'subprocess.run([shutil.which("python3"), "-c", code])'):
            with self.subTest(code=code), self.assertRaisesRegex(ValueError, "dynamic"):
                graph({"app.py": code})
        for loader in ("__import__", "importlib.import_module"):
            for name in ("subprocess", "os", "pty", "asyncio", "asyncio.subprocess"):
                with self.subTest(loader=loader, name=name), self.assertRaisesRegex(ValueError, "dynamic"):
                    graph({"app.py": f'ops = {loader}("{name}")'})

    def test_wrappers_in_subprocess_vectors(self):
        for argv in (["env", "bash", "-e", "-c", "python tests/a.py"],
                     ["/usr/bin/env", "-i", "time", "-p", "python3", "-B", "-c", "import tests.a"],
                     ("timeout", "-k", "1", "-s", "TERM", "5", "python", "-B", "-c", "import tests.a"),
                     ["xargs", "-n", "1", "/usr/bin/python3", "-B", "-c", "import tests.a"]):
            with self.subTest(argv=argv):
                source = f"subprocess.run({argv!r})"
                self.assertIn("tests/a.py", graph({"app.py": source, "tests/a.py": ""}).seen)
        with self.assertRaisesRegex(ValueError, "dynamic executable"):
            graph({"app.py": 'subprocess.run(["env", pick(), "-c", "pass"])'})

    def test_subprocess_positional_overrides(self):
        for call in ('Popen(["echo", "-c", "import tests.a"], -1, "python")',
                     'run(*[["echo"]])', 'getoutput("echo", extra)'):
            with self.subTest(call=call), self.assertRaisesRegex(ValueError, "subprocess positional arguments"):
                graph({"app.py": "import subprocess as sp\nsp." + call})

    def test_shell_executable_selects_interpreter(self):
        for exe, body in (("/usr/bin/python3", "import tests.a"), ("/bin/bash", "python tests/a.py")):
            with self.subTest(exe=exe):
                source = f"subprocess.run({body!r}, shell=True, executable={exe!r})"
                self.assertIn("tests/a.py", graph({"app.py": source, "tests/a.py": ""}).seen)
        for expr in ('"pass", shell=True, executable=pick()', 'code, shell=True, executable="python"',
                     '"pass", shell=True, executable="unknown"'):
            with self.subTest(expr=expr), self.assertRaisesRegex(ValueError, "dynamic"):
                graph({"app.py": f"subprocess.run({expr})"})

    def test_launcher_and_loader_wildcards_require_mapping(self):
        for module in ("subprocess", "os", "asyncio", "asyncio.subprocess", "pty", "runpy", "importlib",
                       "importlib.util", "importlib.machinery", "posix", "nt", "builtins"):
            with self.subTest(module=module), self.assertRaisesRegex(ValueError, "wildcard import"):
                graph({"app.py": f"from {module} import *"})
        graph({"app.py": "from math import *"})

    def test_platform_launchers_and_source_loaders(self):
        for module in ("posix", "nt"):
            source = f'import {module} as platform\nplatform.system("python tests/a.py")'
            with self.subTest(module=module):
                self.assertIn("tests/a.py", graph({"app.py": source, "tests/a.py": ""}).seen)
        for loader in ("SourceFileLoader", "from importlib.machinery import SourceFileLoader as load\nload",
                       "import importlib.machinery\nimportlib.machinery.SourceFileLoader"):
            with self.subTest(loader=loader), self.assertRaisesRegex(ValueError, "SourceFileLoader"):
                graph({"app.py": loader + '("a", "tests/a.py").exec_module(mod)', "tests/a.py": ""})

    def test_sensitive_module_dictionaries_require_mapping(self):
        for module, method in (("runpy", "run_path"), ("os", "system"), ("importlib.machinery", "SourceFileLoader"),
                               ("posix", "system"), ("nt", "system"), ("subprocess", "run")):
            with self.subTest(module=module), self.assertRaisesRegex(ValueError, "dynamic"):
                graph({"app.py": f'import {module} as mod\nmod.__dict__["{method}"](arg)'})
        with self.assertRaisesRegex(ValueError, "dynamic"):
            graph({"app.py": 'from os import __dict__ as attrs\nattrs["system"](cmd)'})
        graph({"app.py": "import math\nprint(math.__dict__)"})

    def test_loader_aliases_require_direct_calls(self):
        for module, method in (("runpy", "run_path"), ("runpy", "run_module"),
                               ("importlib.util", "spec_from_file_location"), ("importlib", "import_module"),
                               ("builtins", "__import__")):
            source = f"from {module} import {method} as load\nhelper(load)"
            with self.subTest(source=source), self.assertRaisesRegex(ValueError, "reference"):
                graph({"app.py": source})
        source = ('import importlib.util, builtins, runpy\n'
                  'print(builtins.str, runpy.__name__)\n'
                  'importlib.util.spec_from_file_location("a", "tests/a.py")')
        self.assertIn("tests/a.py", graph({"app.py": source, "tests/a.py": ""}).seen)

    def test_module_and_import_loader_values_require_mapping(self):
        for module in ("os", "pty", "asyncio", "asyncio.subprocess", "runpy", "importlib",
                       "importlib.util", "builtins"):
            for use in ("run(mod)", "getattr(mod, method)", "run(module=mod)"):
                with self.subTest(module=module, use=use), self.assertRaisesRegex(ValueError, "reference"):
                    graph({"app.py": f"import {module} as mod\n{use}"})
        for ref in ("importlib.import_module", "__import__", "builtins.__import__", "loader",
                    "runpy.run_path", "runpy.run_module", "importlib.util.spec_from_file_location",
                    "loader_obj.load_module"):
            for use in (f'load = {ref}; load("subprocess")', f"run({ref})"):
                with self.subTest(use=use), self.assertRaisesRegex(ValueError, "reference"):
                    graph({"app.py": "from importlib import import_module as loader\n" + use})
        graph({"app.py": "import os, asyncio, pty\nprint(os.path.join(os.getcwd(), os.sep), os.environ.get('MODE'))\n"
                          "asyncio.run(main()); pty.openpty(); getattr(os, 'O_BINARY', 0)"})
        for code in ('getattr(os, "system")', 'def getattr(mod, key): pass\ngetattr(os, "O_BINARY")'):
            with self.subTest(code=code), self.assertRaisesRegex(ValueError, "os reference"):
                graph({"app.py": code})

    def test_effective_python_executable(self):
        for method in ("run", "Popen", "check_call", "check_output", "call"):
            source = f'subprocess.{method}(["echo", "-c", "import tests.a"], executable="python")'
            self.assertIn("tests/a.py", graph({"app.py": source, "tests/a.py": ""}).seen)
        graph({"app.py": 'subprocess.run(["echo"], executable=None)'})
        for override in ("pick()", "exe", "123"):
            with self.assertRaisesRegex(ValueError, "dynamic subprocess executable"):
                graph({"app.py": f'subprocess.run(["echo"], executable={override})'})

    def test_chained_assignment_escapes_all_mutable_targets(self):
        for target in ('box["argv"]', "box.argv", "(exe, script)"):
            source = f'args = {target} = more = ["python", "tests/a.py"]\nsubprocess.run(more)'
            with self.subTest(target=target), self.assertRaisesRegex(ValueError, "dynamic subprocess"):
                graph({"app.py": source, "tests/a.py": ""})

    def test_container_stores_escape_mutable_arguments(self):
        for target in ("box.argv", "box[0]", "box.argv: list", "alias = box[0]"):
            source = f'args = ["python", "tests/a.py"]\n{target} = args\nsubprocess.run(args)'
            with self.subTest(target=target), self.assertRaisesRegex(ValueError, "dynamic subprocess"):
                graph({"app.py": source, "tests/a.py": ""})

    def test_nested_defaults_use_definition_scope(self):
        for params in ("q=p", "*, q=p"):
            inner = f'    def inner({params}): runpy.run_path(q)\n    inner()'
            prefix = 'p = "tests/a.py"\n'
            with self.subTest(params=params):
                source = prefix + 'def outer():\n    p = "tests/b.py"\n' + inner
                seen = graph({"app.py": source, "tests/a.py": "", "tests/b.py": ""}).seen
                self.assertEqual(seen, {"app.py", "tests/b.py"})
                with self.assertRaisesRegex(ValueError, "dynamic run_path"):
                    graph({"app.py": prefix + "def outer(p):\n" + inner, "tests/a.py": ""})

    def test_subprocess_shell_commands(self):
        for flag in ("True", "enabled", "0"):
            source = f'subprocess.run(args="echo ready; python tests/b.py; echo end", shell={flag})'
            with self.subTest(flag=flag):
                self.assertIn("tests/b.py", graph({"app.py": source, "tests/b.py": ""}).seen)
        for arg in ("cmd", '"$cmd"', '["python tests/b.py"]'):
            with self.subTest(arg=arg), self.assertRaisesRegex(ValueError, "dynamic"):
                graph({"app.py": f'subprocess.run({arg}, shell=True)'})
        source = 'subprocess.run("echo ready; python tests/b.py; echo end", shell=False)'
        self.assertNotIn("tests/b.py", graph({"app.py": source, "tests/b.py": ""}).seen)

    def test_unmatched_parameters_shadow_module_paths(self):
        for params in ("s", "s, /", "*, s", "*s", "**s"):
            for wrapper in (f"def go({params}): runpy.run_path(s)",
                            f"class C:\n    def go(self, {params}): runpy.run_path(s)",
                            f"go = lambda {params}: runpy.run_path(s)",
                            f"def go({params}):\n    def inner(): runpy.run_path(s)"):
                with self.subTest(wrapper=wrapper), self.assertRaisesRegex(ValueError, "dynamic run_path"):
                    graph({"app.py": 's = "tests/b.py"\n' + wrapper, "tests/b.py": ""})

    def test_matched_parameters_are_bound_after_shadowing(self):
        source = ('s = "tests/b.py"\ndef go(s, /, *, t="tests/c.py"):\n'
                  '    runpy.run_path(s)\n    runpy.run_path(t)\ngo("tests/a.py")')
        seen = graph({"app.py": source, "tests/a.py": "", "tests/b.py": "", "tests/c.py": ""}).seen
        self.assertEqual(seen, {"app.py", "tests/a.py", "tests/c.py"})

    def test_other_bindings_cannot_reuse_a_static_path(self):
        for binding in ('[runpy.run_path(p) for p in paths]', 'with ctx as p: runpy.run_path(p)',
                        'try: pass\nexcept Error as p: runpy.run_path(p)',
                        'match obj:\n    case {"path": p}: runpy.run_path(p)',
                        'match obj:\n    case [*p]: runpy.run_path(p)',
                        'match obj:\n    case {**p}: runpy.run_path(p)',
                        'def p(): pass', 'class p: pass', 'import os as p', 'from os import path as p',
                        'def change():\n    global p\n    p = "tests/b.py"\nchange()'):
            source = f'p = "tests/a.py"\n{binding}\nrunpy.run_path(p)'
            with self.subTest(binding=binding), self.assertRaisesRegex(ValueError, "dynamic run_path"):
                graph({"app.py": source, "tests/a.py": "", "tests/b.py": ""})

    def test_local_rebindings_stay_in_their_scope(self):
        source = 'p = "tests/a.py"\ndef other():\n    import os as p\nrunpy.run_path(p)'
        self.assertIn("tests/a.py", graph({"app.py": source, "tests/a.py": ""}).seen)
        source = 'def launch(p):\n    def p(): pass\n    runpy.run_path(p)\nlaunch("tests/a.py")'
        with self.assertRaisesRegex(ValueError, "dynamic run_path"):
            graph({"app.py": source, "tests/a.py": ""})
        with self.assertRaisesRegex(ValueError, "dynamic subprocess"):
            graph({"app.py": '[subprocess.run([exe, script]) for exe in programs]'})

    def test_ambiguous_executable_requires_mapping(self):
        source = 'exe = "python"; exe = "echo"; subprocess.run([exe, "tests/a.py"])'
        with self.assertRaisesRegex(ValueError, "dynamic subprocess"):
            graph({"app.py": source, "tests/a.py": ""})

    def test_single_branch_local_path_dominates_use(self):
        source = 'if flag:\n    root = "tests"\n    if enabled: sys.path.append(root)\nimport helper'
        self.assertIn("tests/helper.py", graph({"app.py": source, "tests/helper.py": ""}).seen)

    def test_later_assignment_does_not_mask_earlier_call(self):
        body = 'p = "tests/a.py"; runpy.run_path(p); p = "tests/b.py"'
        for prefix in ("", "def launch(): "):
            with self.subTest(prefix=prefix), self.assertRaisesRegex(ValueError, "dynamic run_path"):
                graph({"app.py": prefix + body, "tests/a.py": "", "tests/b.py": ""})

    def test_path_loaders_propagate_search_paths(self):
        for load in ('runpy.run_path("tests/entry.py")',
                     'importlib.util.spec_from_file_location("entry", "tests/entry.py")'):
            files = {"app.py": 'import sys; sys.path.append("tests/lib"); ' + load,
                     "tests/entry.py": "import helper", "tests/lib/helper.py": ""}
            with self.subTest(load=load):
                self.assertEqual(graph(files).seen, set(files))

    def test_static_paths_and_wrappers(self):
        for code in [
            'sys.path.insert(0, str(Path(__file__).resolve().parent / ".." / "tests"))\nimport helper',
            'HERE=os.path.dirname(__file__)\nsubprocess.run(["python","helper.py"],'
            'cwd=os.path.join(HERE,"..","tests"))',
            'def run(cmd): subprocess.run(cmd)\nexe=sys.executable\nrun([exe,"tests/helper.py"])',
            'def run(cmd): subprocess.Popen(cmd)\nrun([sys.executable,"tests/helper.py"])',
            'def run(*args): subprocess.run(["python", *args])\nrun("tests/helper.py")',
            'def load(x): runpy.run_path(x)\nload("tests/helper.py")',
            'def load(x): importlib.util.spec_from_file_location("a", x)\nload("tests/helper.py")',
            'subprocess.check_call(["runner", "--flag", "tests/helper.py"])',
            'from subprocess import run as start\nstart(["python", "tests/helper.py"])',
        ]:
            with self.subTest(code=code):
                self.assertIn("tests/helper.py", graph({"tools/a.py": code, "tests/helper.py": ""}).seen)

    def test_dynamic_and_noncode(self):
        for code in ["sys.path.append(dynamic)", "runpy.run_module(expr)", "runpy.run_path(expr)",
                     'subprocess.check_call([exe, "--flag", "tests/foo.py"])',
                     "subprocess.Popen([sys.executable, script])", 'subprocess.call(["py", "-m", x])',
                     'subprocess.run(["python","foo.py"],cwd=x)', 'runpy.run_path("x.txt")',
                     'subprocess.check_output(["python","x.txt"])', "import tests.missing"]:
            with self.subTest(code=code), self.assertRaises(ValueError):
                graph({"entry.py": code, "x.txt": "", "tests/foo.py": ""})
        graph({"tests/a.py": "runpy.run_module(expr)"})
        result = graph({"a.py": "runpy.run_module(expr)", "tests/lib.py": ""},
                       dynamic_loads={"a.py": {"targets": ["tests/lib.py"]}})
        self.assertIn("tests/lib.py", result.seen)
