"""Cross-platform home directory redaction in installation doctor reports."""

import json
from pathlib import Path, PurePosixPath, PureWindowsPath
import re
import shlex
import string
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
try:
    from tools import doctor_common as doctor
finally:
    sys.path.pop(0)


class DoctorPathTests(unittest.TestCase):
    def test_home_paths_in_report_strings(self) -> None:
        person = "Example O'Person"
        for prefix, sep in (
            (rf"C:\Users\{person}", "\\"),
            ("d:/USERS/example-user", "/"),
            ("/home/example-user", "/"),
            (f"/Users/{person}", "/"),
        ):
            with self.subTest(prefix=prefix):
                path = prefix + sep + "hook.py"
                display = "~" + sep + "hook.py"
                command = f'python "{path}" --home "{prefix}" --verbose'
                report = {"path": path, "entries": [{"command": command, "reason": f"missing: {json.dumps(path)}"}]}
                cleaned = doctor.redact_obj(report)
                self.assertEqual(cleaned["path"], display)
                entry = cleaned["entries"][0]
                self.assertEqual(entry["command"], f'python "{display}" --home "~" --verbose')
                self.assertEqual(entry["reason"], f"missing: {json.dumps(display)}")

    def test_home_boundaries_preserve_urls_commands_and_delimiters(self) -> None:
        linux_home = "/home/example"
        mac_home = "/Users/example"
        for value in (
            "/opt/bin/fw-mcp", "https://example.org/home/index", "src/Users/example",
            "https://users/example/profile", "path:/users/example", r"dir:\users\example",
        ):
            with self.subTest(value=value):
                self.assertEqual(doctor.redact_obj(value), value)
        for value, expected in (
            ("file:///C:/Users/example/file", "file:///~/file"),
            ("file:///home/example/report.txt", "file://~/report.txt"),
            ("file:///Users/example/report.txt", "file://~/report.txt"),
            ("file:/users/example", "file:~"),
            (r"\\?\C:\Users\example\file", r"\\?\~\file"),
            ("/users/example/file", "~/file"),
            ("/UsErS/example/file", "~/file"),
            ("/mnt/c/Users/example/file", "~/file"),
            ("error on '/home/example': failed", "error on '~': failed"),
            ("{'path': '/home/example'}", "{'path': '~'}"),
            (r"PATH=C:\Users\example;C:\Windows\System32", r"PATH=~;C:\Windows\System32"),
            ("PATH=/home/example:/usr/bin", "PATH=~:/usr/bin"),
            ("PATH=bin:/home/example/bin", "PATH=bin:~/bin"),
            ("PATH=bin:/Users/example/bin", "PATH=bin:~/bin"),
            ("bin:/users/example/bin", "bin:~/bin"),
            ("PATH=/home/example:/Users/example/bin", "PATH=~:~/bin"),
            (f"python {linux_home} script.py", "python ~ script.py"),
            (f"python {linux_home} scripts/check.py --flag", "python ~ scripts/check.py --flag"),
            (f"error in {linux_home} reading .claude/settings.json", "error in ~ reading .claude/settings.json"),
            (f'python {linux_home} env="prod"', 'python ~ env="prod"'),
            (f"{linux_home}=home", "~=home"),
            (f"python {mac_home} scripts/check.py", "python ~ scripts/check.py"),
            ("(/home/example), [/Users/example]", "(~), [~]"),
        ):
            with self.subTest(value=value):
                self.assertEqual(doctor.redact_obj(value), expected)

    def test_configured_home_boundaries(self) -> None:
        mac_home = PurePosixPath("/Users") / "Example Person"
        wsl_home = PurePosixPath("/mnt/c/Users") / "Example Person"
        for home, value, expected in (
            (PureWindowsPath(r"\\server\Example$"), r"\\SERVER\example$\bin", r"~\bin"),
            (PureWindowsPath(r"\\server\Example$"), r"\\server\Example$", "~"),
            (PureWindowsPath(r"D:\Profiles\Example"), r"PATH=D:\Profiles\example;C:\Windows", r"PATH=~;C:\Windows"),
            (PureWindowsPath(r"D:\Profiles\Example"), r"error (D:\Profiles\example)", "error (~)"),
            (mac_home, str(mac_home).lower(), "~"),
            (wsl_home, str(wsl_home).upper(), "~"),
            (PurePosixPath("/srv/work/me"), "file:///srv/work/me/file", "file://~/file"),
            (PurePosixPath("profiles/example"), "python ./profiles/example/hook.py", "python ~/hook.py"),
            (PureWindowsPath("profiles/example"), r"python .\profiles\example\hook.py", r"python ~\hook.py"),
            (PurePosixPath("/Users/example"), "path:/users/example", "path:/users/example"),
            (PurePosixPath("/Users/example"), r"dir:\users\example", r"dir:\users\example"),
            (PurePosixPath("pass"), "pass", "pass"),
            (PurePosixPath("pass"), "pass/bin", "~/bin"),
            (PurePosixPath("/srv/work/me"), "/srv/work/me2/file", "/srv/work/me2/file"),
            (PurePosixPath("/srv/work/me"), "/srv/work/me=value", "~=value"),
            (PurePosixPath("/users/example"), "bin:/users/example", "bin:~"),
            (PurePosixPath("/srv/work/me"), "https://example.org//srv/work/me/index",
             "https://example.org//srv/work/me/index"),
        ):
            with self.subTest(value=value):
                self.assertEqual(doctor.redact_obj(value, homes=doctor.home_pattern(home)), expected)

    def test_localhost_file_urls_and_unc_share_aliases(self) -> None:
        for prefix in ("/home/example", "/Users/example"):
            value = f"file://localhost{prefix}/report.txt"
            self.assertEqual(doctor.redact_obj(value), "file://localhost/~/report.txt")
        custom = doctor.home_pattern(PurePosixPath("/srv/profile"))
        self.assertEqual(doctor.redact_obj("file://LOCALHOST/srv/profile/report", homes=custom),
                         "file://LOCALHOST/~/report")
        unc = doctor.home_pattern(PureWindowsPath(r"\\server\Example$"))
        for value, expected in (
            (r"\\?\UNC\server\Example$\bin", r"~\bin"),
            (r"\\\\?\\UNC\\SERVER\\example$\\bin", r"~\\bin"),
            ("file://server/Example$/bin", "file://~/bin"),
            ("file://server/Example%24/bin", "file://~/bin"),
            ("file://%3F/UNC/server/Example%24/bin", "file://~/bin"),
            ("https://server/Example$/bin", "https://server/Example$/bin"),
        ):
            with self.subTest(value=value):
                self.assertEqual(doctor.redact_obj(value, homes=unc), expected)
        nested = doctor.home_pattern(PureWindowsPath(r"\\server\staff\Example Person"))
        self.assertEqual(doctor.redact_obj("file://server/staff/Example%20Person/bin", homes=nested), "file://~/bin")

    def test_encoded_configured_homes_and_uri_boundaries(self) -> None:
        posix = PurePosixPath("/srv/Example Person")
        unc = PureWindowsPath(r"\\server\Example$")
        for home, value, expected in (
            (posix, "file://localhost/srv/Example%20Person/report.txt", "file://localhost/~/report.txt"),
            (posix, "file:///srv/Example%20Person?view=1", "file://~?view=1"),
            (PureWindowsPath(r"D:\Profiles\Example Person"), "file:///D:/Profiles/Example%20Person#log",
             "file:///~#log"),
            (unc, "file://server/Example$?view=1", "file://~?view=1"),
            (unc, "file://server/Example%24#log", "file://~#log"),
        ):
            with self.subTest(value=value):
                self.assertEqual(doctor.redact_obj(value, homes=doctor.home_pattern(home)), expected)

    def test_mixed_uri_encoding_preserves_posix_path_case(self) -> None:
        unc = doctor.home_pattern(PureWindowsPath(r"\\server\Example Person$"))
        for share in ("Example%20Person$", "Example Person%24", "%45xample%20Person$"):
            with self.subTest(share=share):
                uri = f"file://server/{share}/report.txt"
                self.assertEqual(doctor.redact_obj(uri, homes=unc), "file://~/report.txt")
        homes = doctor.home_pattern(PurePosixPath("/srv/Example Person+é"))
        for name in ("Example%20Person+%c3%A9", "Example Person%2bé", "%45xample%20Person%2B%C3%a9"):
            with self.subTest(name=name):
                uri = f"file://localhost/srv/{name}/log"
                self.assertEqual(doctor.redact_obj(uri, homes=homes), "file://localhost/~/log")
        for name in ("example%20Person+é", "%65xample%20Person+é"):
            uri = f"file:///srv/{name}/log"
            self.assertEqual(doctor.redact_obj(uri, homes=homes), uri)

    def test_shell_escaped_home_and_redirection(self) -> None:
        homes = doctor.home_pattern(PurePosixPath("/srv/Example Person"))
        for path in (r"/srv/Example\ Person", r"/srv/Example\\ Person", "/srv/Example%20Person"):
            with self.subTest(path=path):
                command = f"python {path}/hook.py {path}>report.txt"
                self.assertEqual(doctor.redact_obj(command, homes=homes), "python ~/hook.py ~>report.txt")

    def test_shell_escaped_profile_punctuation_in_commands_and_json(self) -> None:
        for punctuation in string.punctuation.replace("/", "") + " ":
            with self.subTest(punctuation=punctuation):
                homes = doctor.home_pattern(PurePosixPath(f"/srv/Example{punctuation}Other"))
                command = f"python /srv/Example\\{punctuation}Other/hook.py"
                expected = "python ~/hook.py"
                self.assertEqual(doctor.redact_obj(command, homes=homes), expected)
                self.assertEqual(doctor.redact_obj(json.dumps(command), homes=homes), json.dumps(expected))
                encoded = json.dumps(command).replace(r"\\", r"\u005c")
                self.assertEqual(doctor.redact_obj(encoded, homes=homes), json.dumps(expected))

    def test_unicode_escaped_punctuation_and_apostrophes_in_configured_homes(self) -> None:
        for name, escaped, quote in (("Maria (Work)", r"Maria\ \(Work\)", ""),
                                     ("O'Neil", r"O'\''Neil", "'"), ("O'Neil", shlex.quote("O'Neil")[1:-1], "'")):
            home = PurePosixPath("/srv/profiles") / name
            known = doctor.home_pattern(home)
            text = f"PATH={quote}{home.parent}/{escaped}/hook.py{quote} python --version"
            expected = f"PATH={quote}~/hook.py{quote} python --version"
            for slash in (r"\u005c", r"\u005C"):
                encoded = json.dumps(text).replace(r"\\", slash).replace(r'\"', r"\u0022").replace("'", r"\u0027")
                with self.subTest(encoded=encoded):
                    self.assertEqual(doctor.redact_obj(encoded, homes=known), json.dumps(expected).replace("'", r"\u0027"))

    def test_configured_home_in_shell_quoted_commands(self) -> None:
        home = PurePosixPath("/srv/O'Brien")
        homes = doctor.home_pattern(home)
        command = shlex.join(["python", str(home / "hook.py")])
        expected = "python '~/hook.py'"
        self.assertEqual(doctor.redact_obj(command, homes=homes), expected)
        self.assertEqual(doctor.redact_obj(json.dumps(command), homes=homes), json.dumps(expected))
        self.assertEqual(doctor.redact_obj(r"python /srv/O\'Brien/hook.py", homes=homes), "python ~/hook.py")

    def test_quoted_apostrophes_in_homes_and_commands(self) -> None:
        for root in (PurePosixPath("/home"), PurePosixPath("/Users"), PurePosixPath("/mnt/c/Users"),
                     PureWindowsPath("C:/Users"), PureWindowsPath("D:/Profiles")):
            home = root / "O'Brien"
            patterns = [{"homes": doctor.home_pattern(home)}]
            if root.name != "Profiles":
                patterns.extend(({}, {"homes": doctor.home_pattern(root / "O")}))
            for suffix in ("", r"\hook.py" if isinstance(root, PureWindowsPath) else "/hook.py"):
                path = str(home) + suffix
                joined = shlex.join(["python", path])
                escaped = path.replace("'", r"'\''")
                for command, quote in ((joined, "'"), (f"python '{escaped}'", "'"), (f'python "{path}"', '"')):
                    expected = f"python {quote}~{suffix}{quote}"
                    for options in patterns:
                        with self.subTest(root=root, command=command, options=options):
                            self.assertEqual(doctor.redact_obj(command, **options), expected)
                            self.assertEqual(doctor.redact_obj(json.dumps(command), **options), json.dumps(expected))

    def test_json_unicode_escapes_in_configured_home(self) -> None:
        for name, uppercase in (("José Alvarez", r"Jos\u00E9 Alvarez"),
                                ("Example \U0001f680", r"Example \uD83D\uDE80")):
            home = PurePosixPath("/srv") / name
            homes = doctor.home_pattern(home)
            encoded = json.dumps(str(home / "bin"))[1:-1]
            for value in (encoded, f"/srv/{uppercase}/bin", json.dumps(encoded)[1:-1]):
                with self.subTest(value=value):
                    self.assertEqual(doctor.redact_obj(value, homes=homes), "~/bin")

    def test_shell_apostrophes_in_options_and_lowercase_particles(self) -> None:
        for root in (PurePosixPath("/home"), PurePosixPath("/Users"), PureWindowsPath("C:/Users")):
            for name, short, option in (("O'Brien", "O", "--home="), ("Mary d'Angelo", "Mary", ""),
                                        ("Mary d'Angelo", "Mary", "--home="), ("Alice Smith", "Alice", "--home=")):
                home = root / name
                shorter = doctor.home_pattern(root / short)
                for suffix in ("", r"\hook.py" if isinstance(root, PureWindowsPath) else "/hook.py"):
                    argument = option + str(home) + suffix
                    escaped = argument.replace("'", r"'\''")
                    for command in (shlex.join(["python", argument]), f"python '{escaped}'"):
                        expected = f"python '{option}~{suffix}'"
                        with self.subTest(command=command):
                            self.assertEqual(doctor.redact_obj(command), expected)
                            self.assertEqual(doctor.redact_obj(command, homes=shorter), expected)
                            self.assertEqual(doctor.redact_obj(json.dumps(command)), json.dumps(expected))
                            encoded = json.dumps(command).replace("'", r"\u0027")
                            masked = json.dumps(expected).replace("'", r"\u0027")
                            self.assertEqual(doctor.redact_obj(encoded, homes=shorter), masked)

    def test_multiword_option_values_in_commands_and_json(self) -> None:
        for root in (PurePosixPath("/home"), PurePosixPath("/Users"), PureWindowsPath("C:/Users")):
            masked_path = type(root)("~") / "hook.py"
            expected = f'python "--home={masked_path}"'
            for name in ("Mary d'Angelo", "José Alvarez", "José Álvarez", "Maria d'Ávila", "Alice van Dyke",
                         "Anna Maria de Silva", "Ana de la Cruz"):
                path = root / name / "hook.py"
                command = f'python "--home={path}"'
                shorter = doctor.home_pattern(root / name.split()[0])
                encoded = json.dumps(command).replace("'", r"\u0027")
                for text, masked in ((command, expected), (json.dumps(command), json.dumps(expected)),
                                     (encoded, json.dumps(expected))):
                    with self.subTest(text=text):
                        self.assertEqual(doctor.redact_obj(text), masked)
                        self.assertEqual(doctor.redact_obj(text, homes=shorter), masked)

    def test_posix_backslash_escapes_in_standard_homes(self) -> None:
        for root in (PurePosixPath("/home"), PurePosixPath("/Users"), PurePosixPath("/mnt/c/Users")):
            for short, escaped in (("O", r"O\'Brien"), ("Alice", r"Alice\ Smith"), ("Mary", r"Mary\ d\'Angelo")):
                shorter = doctor.home_pattern(root / short)
                for prefix in ("", "python ", "python --home="):
                    command = f"{prefix}{root}/{escaped}/hook.py"
                    expected = f"{prefix}~/hook.py"
                    for text, masked in ((command, expected), (json.dumps(command), json.dumps(expected))):
                        with self.subTest(text=text):
                            self.assertEqual(doctor.redact_obj(text), masked)
                            self.assertEqual(doctor.redact_obj(text, homes=shorter), masked)

    def test_curly_apostrophes_extend_a_shorter_configured_name(self) -> None:
        for root in (PurePosixPath("/Users"), PurePosixPath("/home"), PureWindowsPath("C:/Users")):
            shorter = doctor.home_pattern(root / "Maria")
            profile = root / "Maria d’Ávila"
            for before, after in (('python "', '/hook.py"'), ('python "--home=', '/hook.py"'),
                                  ('PATH="bin;', ';tools"'), ('PATH="/opt:', ':/bin"')):
                command = f"{before}{profile}{after}"
                expected = f"{before}~{after}"
                for text, masked in ((command, expected), (json.dumps(command), json.dumps(expected)),
                                     (command.replace("’", r"\u2019"), expected)):
                    with self.subTest(text=text):
                        self.assertEqual(doctor.redact_obj(text, homes=shorter), masked)
                        self.assertEqual(doctor.redact_obj(text), masked)

    def test_lowercase_surnames_and_profile_labels_in_options_and_path_lists(self) -> None:
        for root in (PurePosixPath("/Users"), PurePosixPath("/home"), PureWindowsPath("C:/Users")):
            shorter = doctor.home_pattern(root / "Maria")
            for suffix in (" d’avila", " d'avila", " d’Ávila (Work)", " d’avila (Dev Team)", " (Work)"):
                profile = root / ("Maria" + suffix)
                for prefix, tail in (('python "--home=', '/hook.py"'), ('PATH="bin;', ';tools"'),
                                     ('PATH="/bin:', ':/usr/bin"')):
                    command = f"{prefix}{profile}{tail}"
                    expected = f"{prefix}~{tail}"
                    for text, masked in ((command, expected), (json.dumps(command), json.dumps(expected))):
                        with self.subTest(text=text):
                            self.assertEqual(doctor.redact_obj(text), masked)
                            self.assertEqual(doctor.redact_obj(text, homes=shorter), masked)

    def test_escaped_curly_apostrophe_after_windows_initial(self) -> None:
        root = PureWindowsPath("C:/Users")
        shorter = doctor.home_pattern(root / "Maria")
        for name in (r"Maria O\u2019Neil", r"Maria d\u2019avila"):
            for prefix, end in (("", ""), ('python "', '"'), ('python "--home=', '"')):
                text = f"{prefix}{root / name}\\hook.py{end}"
                expected = f"{prefix}~\\hook.py{end}"
                with self.subTest(text=text):
                    self.assertEqual(doctor.redact_obj(text), expected)
                    self.assertEqual(doctor.redact_obj(text, homes=shorter), expected)

    def test_complete_bounded_profiles_take_precedence_over_shorter_homes(self) -> None:
        for root in (PurePosixPath("/home"), PurePosixPath("/Users"), PureWindowsPath("C:/Users")):
            shorter = doctor.home_pattern(root / "Maria")
            for suffix in (" dell’olio", " dell'olio", " Smith, Jr.", " d’Ávila (Équipe)", " de la rivière",
                           " smith", " & Co. (東京)", " García-López, III", " [Équipe 2]", " reading room (HQ)"):
                home = root / ("Maria" + suffix)
                for before, after in (('python "--home=', '/hook.py"'), ("python '", "/hook.py'"),
                                      ('PATH="bin;', ';tools"'), ('PATH="/bin:', ':/usr/bin"'),
                                      ("cannot open ", "/hook.py"), ("", "")):
                    command = f"{before}{home}{after}"
                    expected = f"{before}~{after}"
                    for text, masked in ((command, expected), (json.dumps(command), json.dumps(expected))):
                        with self.subTest(text=text):
                            self.assertEqual(doctor.redact_obj(text), masked)
                            self.assertEqual(doctor.redact_obj(text, homes=shorter), masked)

    def test_complete_windows_profile_at_end_or_after_diagnostic(self) -> None:
        root = PureWindowsPath("C:/Users")
        profile = root / r"Maria O\u2019Neil"
        for prefix in ("", "cannot open ", "failed to open ", "error: "):
            for suffix in ("", r"\hook.py"):
                text = f"{prefix}{profile}{suffix}"
                with self.subTest(text=text):
                    self.assertEqual(doctor.redact_obj(text), f"{prefix}~{suffix}")
                    for first in ("Maria", "Maria O", "other"):
                        known = doctor.home_pattern(root / first)
                        self.assertEqual(doctor.redact_obj(text, homes=known), f"{prefix}~{suffix}")

    def test_profile_hyphens_do_not_start_command_flags(self) -> None:
        for root in (PurePosixPath("/Users"), PurePosixPath("/home"), PureWindowsPath("C:/Users")):
            shorter = doctor.home_pattern(root / "Maria")
            for name in ("Maria (Équipe - Lyon)", "Maria - Lyon", "Maria (Équipe -Lyon)", "Maria -Lyon",
                         "Maria (Équipe -Lyon Centre)", "Maria -Lyon Centre", "Maria (Team -A Lyon)",
                         "Maria (Office --east Équipe)"):
                for start, end in (('python "--home=', '/hook.py"'), ('PATH="bin;', '/bin;tools"'),
                                   ('PATH="/opt:', '/bin:/tools"')):
                    command = f"{start}{root / name}{end}"
                    expected = f"{start}~{end}"
                    for text, masked in ((command, expected), (json.dumps(command), json.dumps(expected))):
                        with self.subTest(text=text):
                            self.assertEqual(doctor.redact_obj(text), masked)
                            self.assertEqual(doctor.redact_obj(text, homes=shorter), masked)
            for flag in (" -m scripts/run.py", " --verbose", " --output=report.json", " -X utf8", " -vv"):
                home = root / "Maria"
                command = f'python "{home}{flag}"'
                with self.subTest(flag=flag):
                    self.assertEqual(doctor.redact_obj(command, homes=shorter), f'python "~{flag}"')

    def test_flag_like_names_in_quoted_options_and_path_entries(self) -> None:
        for root in (PurePosixPath("/Users"), PurePosixPath("/home"), PureWindowsPath("C:/Users")):
            shorter = doctor.home_pattern(root / "Maria")
            for name in ("Maria -Lyon", "Maria -A Lyon"):
                for start, end in (('python "--home=', '" --verbose'), ('python --home="', '"'),
                                   ("python --home '", "' -m script"), ('PATH="', ':/tools"'),
                                   ('PATH="bin;', '"'), ('PATH="/opt:', '"'), ("PATH=", ";tools")):
                    command = f"{start}{root / name}{end}"
                    expected = f"{start}~{end}"
                    for text, masked in ((command, expected), (json.dumps(command), json.dumps(expected))):
                        with self.subTest(text=text):
                            self.assertEqual(doctor.redact_obj(text), masked)
                            self.assertEqual(doctor.redact_obj(text, homes=shorter), masked)
            assignment = f"PATH={root / 'Maria'} python --verbose"
            self.assertEqual(doctor.redact_obj(assignment, homes=shorter), "PATH=~ python --verbose")

    def test_quoted_option_values_after_whitespace(self) -> None:
        for root in (PurePosixPath("/Users"), PurePosixPath("/home"), PureWindowsPath("C:/Users")):
            shorter = doctor.home_pattern(root / "Maria")
            for option in ("--config ", "--install-dir ", "--home   ", "--profile\t", "-C  "):
                for quote in ('"', "'"):
                    for name, tail in (("Maria -A Lyon", "/settings.json"), ("Maria -Lyon", "")):
                        prefix = f"python hook.py {option}{quote}"
                        suffix = f"{tail}{quote} --verbose"
                        command = f"{prefix}{root / name}{suffix}"
                        expected = f"{prefix}~{suffix}"
                        for text, masked in ((command, expected), (json.dumps(command), json.dumps(expected))):
                            with self.subTest(text=text):
                                self.assertEqual(doctor.redact_obj(text), masked)
                                self.assertEqual(doctor.redact_obj(text, homes=shorter), masked)

    def test_quoted_options_preserve_only_the_outer_quotes(self) -> None:
        for root in (PurePosixPath("/Users"), PurePosixPath("/home"), PureWindowsPath("C:/Users")):
            shorter = doctor.home_pattern(root / "Maria")
            for quote, nickname in (('"', "'MJ'"), ("'", '"MJ"')):
                home = root / f"Maria {nickname} Lyon"
                partial = doctor.home_pattern(root / f"Maria {nickname[:-1]}")
                for option in ("--config " + quote, "--home=" + quote, "--install-dir  " + quote, quote + "--home="):
                    prefix = f"python hook.py {option}"
                    suffix = f"/settings.json{quote} --verbose"
                    command = f"{prefix}{home}{suffix}"
                    expected = f"{prefix}~{suffix}"
                    encoded = json.dumps(command).replace(r'\"', r"\u0022").replace("'", r"\u0027")
                    masked_json = json.dumps(expected).replace(r'\"', r"\u0022").replace("'", r"\u0027")
                    for text, masked in ((command, expected), (json.dumps(command), json.dumps(expected)),
                                         (encoded, masked_json)):
                        with self.subTest(text=text):
                            self.assertEqual(doctor.redact_obj(text), masked)
                            self.assertEqual(doctor.redact_obj(text, homes=shorter), masked)
                            self.assertEqual(doctor.redact_obj(text, homes=partial), masked)

    def test_url_arguments_after_path_assignments_keep_the_command(self) -> None:
        for root, prefix in ((PurePosixPath("/Users"), "PATH=/usr/bin:"),
                             (PurePosixPath("/home"), "PATH="), (PureWindowsPath("C:/Users"), "PATH=bin;")):
            home = root / "Maria"
            known = doctor.home_pattern(home)
            for args in ("python -m pip install https://example.org/pkg.whl",
                         "tool --index http://example.org:8080/simple", "tool --label first:second"):
                command = f"{prefix}{home} {args}"
                expected = f"{prefix}~ {args}"
                for text, masked in ((command, expected), (json.dumps(command), json.dumps(expected))):
                    with self.subTest(text=text):
                        self.assertEqual(doctor.redact_obj(text), masked)
                        self.assertEqual(doctor.redact_obj(text, homes=known), masked)

    def test_unquoted_path_assignment_keeps_the_following_command(self) -> None:
        for root, path in ((PurePosixPath("/Users"), "/usr/bin:"), (PurePosixPath("/home"), "bin:"),
                           (PureWindowsPath("C:/Users"), "bin;")):
            home = root / "Maria"
            known = doctor.home_pattern(home)
            for before in ("PATH=", "PATH=" + path, "env PATH=" + path):
                for after in (" python -m pip --version", " tool --verbose", " python", " python --config=dev"):
                    command = f"{before}{home}{after}"
                    expected = f"{before}~{after}"
                    for text, masked in ((command, expected), (json.dumps(command), json.dumps(expected))):
                        with self.subTest(text=text):
                            self.assertEqual(doctor.redact_obj(text), masked)
                            self.assertEqual(doctor.redact_obj(text, homes=known), masked)

    def test_path_entries_and_following_quoted_option_are_masked_independently(self) -> None:
        for root, sep in ((PurePosixPath("/Users"), ":"), (PureWindowsPath("C:/Users"), ";")):
            home = root / "Maria Smith"
            known = doctor.home_pattern(home)
            path = f"PATH={root / 'first'}{sep}{home}"
            option = f'--config "{root / "Morgan -A Lyon"}/settings.json"'
            command = f"{path} python {option}"
            expected = f'PATH=~{sep}~ python --config "~/settings.json"'
            for space in (" ", "\t"):
                text = command.replace(" python", space + "python")
                masked = expected.replace(" python", space + "python")
                encoded = json.dumps(text).replace(r'\"', r"\u0022")
                with self.subTest(text=text):
                    self.assertEqual(doctor.redact_obj(text, homes=known), masked)
                    self.assertEqual(doctor.redact_obj(encoded, homes=known), json.dumps(masked).replace(r'\"', r"\u0022"))

    def test_later_path_entries_keep_the_enclosing_quote(self) -> None:
        for root, sep in ((PurePosixPath("/Users"), ":"), (PurePosixPath("/home"), ":"),
                          (PureWindowsPath("C:/Users"), ";")):
            shorter = doctor.home_pattern(root / "Maria")
            for quote, name in (('"', "Maria 'MJ' Lyon"), ("'", 'Maria "MJ" Lyon')):
                for before in (f"{quote}/usr/bin", f"{quote}{root / name}/tools", f"bin{sep}{quote}/opt"):
                    start = f"PATH={before}{sep}"
                    end = f"/bin{sep}/bin{quote} python --version"
                    text = f"{start}{root / name}{end}"
                    masked = text.replace(str(root / name), "~")
                    encoded = json.dumps(text).replace(r'\"', r"\u0022").replace("'", r"\u0027")
                    masked_json = json.dumps(masked).replace(r'\"', r"\u0022").replace("'", r"\u0027")
                    for value, expected in ((text, masked), (json.dumps(text), json.dumps(masked)),
                                            (encoded, masked_json)):
                        with self.subTest(value=value):
                            self.assertEqual(doctor.redact_obj(value), expected)
                            self.assertEqual(doctor.redact_obj(value, homes=shorter), expected)

    def test_apostrophes_inside_quoted_path_entries(self) -> None:
        root = PurePosixPath("/Users")
        known = doctor.home_pattern(root / "Maria")
        profile = root / "Maria O'Neil"
        value = f"/usr/bin:{profile}/bin:/opt"
        for quoted in (shlex.quote(value), f"'{value}'"):
            for tail in ("", f":{root / 'Maria'} python --version"):
                command = f"PATH={quoted}{tail}"
                expected = "PATH='/usr/bin:~/bin:/opt'" + tail.replace(str(root / "Maria"), "~")
                for encode in (str, json.dumps):
                    with self.subTest(text=encode(command)):
                        self.assertEqual(doctor.redact_obj(encode(command), homes=known), encode(expected))

    def test_quoted_and_escaped_path_entries_before_an_unquoted_home(self) -> None:
        for root, sep in ((PurePosixPath("/Users"), ":"), (PurePosixPath("/home"), ":"),
                          (PureWindowsPath("C:/Users"), ";")):
            home = root / "Maria"
            known = doctor.home_pattern(home)
            for before in ('"$PATH"', "'/opt/My Tools'", r"/opt/My\ Tools", f'"{home}/My Tools"{sep}bin',
                           f'"/usr/bin{sep}{home}/My Tools"{sep}"$PATH"'):
                args = " python -m pip install https://example.org/pkg.whl"
                text = f"PATH={before}{sep}{home}{args}"
                masked = text.replace(str(home), "~")
                for value, expected in ((text, masked), (json.dumps(text), json.dumps(masked))):
                    with self.subTest(value=value):
                        self.assertEqual(doctor.redact_obj(value), expected)
                        self.assertEqual(doctor.redact_obj(value, homes=known), expected)

    def test_shell_escaped_double_quotes_inside_path_values(self) -> None:
        for root in (PurePosixPath("/srv/profiles"), PurePosixPath("/Users")):
            home = root / 'Maria "MJ" Lyon'
            known = doctor.home_pattern(home)
            shorter = doctor.home_pattern(root / "Maria")
            escaped = str(home).replace('"', r'\"')
            for before in ("", "/usr/bin:"):
                text = f'PATH="{before}{escaped}/bin:/bin" python --version'
                masked = f'PATH="{before}~/bin:/bin" python --version'
                for value, expected in ((text, masked), (json.dumps(text), json.dumps(masked)),
                                        (json.dumps(text).replace(r'\"', r"\u0022"),
                                         json.dumps(masked).replace(r'\"', r"\u0022")),
                                        (json.dumps(text).replace(r"\\", r"\u005c"), json.dumps(masked))):
                    with self.subTest(value=value):
                        self.assertEqual(doctor.redact_obj(value, homes=known), expected)
                        if root == PurePosixPath("/Users"):
                            self.assertEqual(doctor.redact_obj(value), expected)
                            self.assertEqual(doctor.redact_obj(value, homes=shorter), expected)

    def test_escaped_apostrophes_before_the_last_path_entry(self) -> None:
        for root, sep in ((PurePosixPath("/Users"), ":"), (PurePosixPath("/home"), ":"),
                          (PureWindowsPath("C:/Users"), ";")):
            home = root / "Maria"
            known = doctor.home_pattern(home)
            for before in (r"/opt/O\'Neil/bin", r"/opt/O\'Neil\'s\ Tools/bin"):
                args = " python -m pip install https://example.org/pkg.whl"
                command = f"PATH={before}{sep}{home}{args}"
                masked = f"PATH={before}{sep}~{args}"
                for value, expected in ((command, masked), (json.dumps(command), json.dumps(masked)),
                                        (json.dumps(command).replace("'", r"\u0027"),
                                         json.dumps(masked).replace("'", r"\u0027")),
                                        (json.dumps(command).replace(r"\\", r"\u005C"),
                                         json.dumps(masked).replace(r"\\", r"\u005C"))):
                    with self.subTest(value=value):
                        self.assertEqual(doctor.redact_obj(value), expected)
                        self.assertEqual(doctor.redact_obj(value, homes=known), expected)

    def test_json_backslash_in_shell_escaped_configured_homes(self) -> None:
        for name in ("Maria Smith", "O'Neil", "Maria O'Neil"):
            home = PurePosixPath("/srv/profiles") / name
            escaped = str(home).replace(" ", r"\ ").replace("'", r"\'")
            text = f"PATH={escaped}/bin python --version"
            expected = "PATH=~/bin python --version"
            for slash in (r"\\", r"\u005c", r"\u005C"):
                for apostrophe in ("'", r"\u0027"):
                    encoded = json.dumps(text).replace(r"\\", slash).replace("'", apostrophe)
                    with self.subTest(encoded=encoded):
                        self.assertEqual(doctor.redact_obj(encoded, homes=doctor.home_pattern(home)),
                                         json.dumps(expected))

    def test_escaped_double_quotes_in_whole_arguments_and_positional_paths(self) -> None:
        for root in (PurePosixPath("/Users"), PurePosixPath("/home"), PureWindowsPath("C:/Users")):
            shorter = doctor.home_pattern(root / "Maria")
            for prefix in ('python "--home=', 'python "', 'python --config "'):
                tail = '/hook.py" --verbose'
                text = prefix + str(root / "Maria") + r' \"MJ\" Lyon' + tail
                expected = prefix + "~" + tail
                for value, masked in ((text, expected), (json.dumps(text), json.dumps(expected)),
                                      (json.dumps(text).replace(r'\"', r"\u0022"),
                                       json.dumps(expected).replace(r'\"', r"\u0022"))):
                    with self.subTest(value=value):
                        self.assertEqual(doctor.redact_obj(value), masked)
                        self.assertEqual(doctor.redact_obj(value, homes=shorter), masked)

    def test_escaped_double_quotes_in_unquoted_path_entries(self) -> None:
        for root, sep in ((PurePosixPath("/Users"), ":"), (PureWindowsPath("C:/Users"), ";")):
            home = root / "Maria"
            known = doctor.home_pattern(home)
            for before in (r'/opt/24\"/bin', r'/opt/\"My\ Tools\"/bin', r'\"tools/bin', '/opt/"My Tools"/bin'):
                args = " python -m pip install https://example.org/pkg.whl"
                text = f"PATH={before}{sep}{home}{args}"
                expected = f"PATH={before}{sep}~{args}"
                for value, masked in ((text, expected), (json.dumps(text), json.dumps(expected)),
                                      (json.dumps(text).replace(r'\"', r"\u0022"),
                                       json.dumps(expected).replace(r'\"', r"\u0022"))):
                    with self.subTest(value=value):
                        self.assertEqual(doctor.redact_obj(value), masked)
                        self.assertEqual(doctor.redact_obj(value, homes=known), masked)

    def test_literal_path_quote_cannot_capture_a_later_argument(self) -> None:
        known = doctor.home_pattern(PurePosixPath('/srv/profiles/Lee "MJ" Lyon'))
        for before in (r'\"tools/bin', r'/opt/24\"/bin'):
            prefix = f'PATH={before}:/usr/bin python '
            for argument, masked in ((r'"--home=/srv/profiles/Lee \"MJ\" Lyon/hook.py"', '"--home=~/hook.py"'),
                                     (r'--home=/srv/profiles/Lee\ \"MJ\"\ Lyon/hook.py', '--home=~/hook.py')):
                for encode in (str, json.dumps):
                    with self.subTest(value=encode(prefix + argument)):
                        self.assertEqual(doctor.redact_obj(encode(prefix + argument), homes=known),
                                         encode(prefix + masked))

    def test_truncated_quoted_argument_after_a_literal_path_quote(self) -> None:
        prefix = r"""PATH=\"tools/bin:/usr/bin python '"""
        profile = PurePosixPath("/Users") / "Maria"
        self.assertEqual(doctor.redact_obj(prefix + str(profile)), prefix + "~")

    def test_shell_escapes_in_unquoted_posix_home_components(self) -> None:
        for root in (PurePosixPath("/Users"), PurePosixPath("/home"), PurePosixPath("/mnt/c/Users")):
            shorter = doctor.home_pattern(root / "Maria")
            windows = doctor.home_pattern(PureWindowsPath(root / "Maria"))
            for prefix, suffix in (("PATH=/usr/bin:", " python --version"), ("python ", "/hook.py --verbose")):
                expected = prefix + "~" + suffix
                for label in (r'\ \"MJ\"\ Lyon', r'\ \(Work\)'):
                    text = prefix + str(root / "Maria") + label + suffix
                    for value, masked in ((text, expected), (json.dumps(text), json.dumps(expected)),
                                          (json.dumps(text).replace(r"\\", r"\u005c"), json.dumps(expected))):
                        with self.subTest(value=value):
                            self.assertEqual(doctor.redact_obj(value), masked)
                            self.assertEqual(doctor.redact_obj(value, homes=shorter), masked)
                            self.assertEqual(doctor.redact_obj(value, homes=windows), masked)

    def test_mixed_json_separators_in_windows_file_urls(self) -> None:
        for home, prefix, path in (
            (r"D:\Profiles\Alice Smith", r"file:\/\u002F\u002f", r"D:\/Profiles\u002fAlice%20Smith"),
            (r"\\server\staff\Alice Smith", r"file:\u002f\/", r"server/staff\u002FAlice%20Smith"),
            (r"\\server\staff\Alice Smith", r"file:\u002F/", r"%3F\/UNC\u002fserver\/staff/Alice%20Smith"),
        ):
            homes = doctor.home_pattern(PureWindowsPath(home))
            text = prefix + path + r"\/hook.py"
            with self.subTest(text=text):
                self.assertEqual(doctor.redact_obj(text, homes=homes), prefix + r"~\/hook.py")
                url = text.replace("file:", "https:")
                self.assertEqual(doctor.redact_obj(url, homes=homes), url)

    def test_json_forward_slashes_in_standard_and_configured_homes(self) -> None:
        for root in ("/Users", "/home", "/mnt/c/Users", "/srv/profiles"):
            home = PurePosixPath(root) / "Maria d’Ávila (Équipe)"
            exact = doctor.home_pattern(home)
            shorter = doctor.home_pattern(home.parent / "Maria")
            for slash in (r"\/", r"\u002f", r"\u002F"):
                for prefix in ("", 'python "--home=', "file://", "file://localhost"):
                    suffix = '/hook.py"' if prefix.startswith("python") else "/hook.py"
                    text = json.dumps(prefix + str(home) + suffix).replace("/", slash)
                    masked = "/~" if prefix.endswith("localhost") else "~"
                    expected = json.dumps(prefix + masked + suffix).replace("/", slash)
                    with self.subTest(text=text):
                        self.assertEqual(doctor.redact_obj(text, homes=exact), expected)
                        if root != "/srv/profiles":
                            self.assertEqual(doctor.redact_obj(text), expected)
                            self.assertEqual(doctor.redact_obj(text, homes=shorter), expected)
                url = json.dumps(f"https://example.org/?next={home}/public").replace("/", slash)
                self.assertEqual(doctor.redact_obj(url, homes=exact), url)
        mixed = r'"file:\/\u002flocalhost\u002Fhome\/example/bin"'
        self.assertEqual(doctor.redact_obj(mixed), r'"file:\/\u002flocalhost\u002F~/bin"')

    def test_json_encoded_shell_apostrophes(self) -> None:
        for root in (PurePosixPath("/home"), PurePosixPath("/Users"), PurePosixPath("/srv/profiles")):
            for name in ("O'Brien", "Mary d'Ávila"):
                home = root / name
                argument = str(home / "hook.py").replace(" ", r"\ ").replace("'", r"\'")
                encoded = json.dumps("python " + argument).replace("'", r"\u0027")
                expected = '"python ~/hook.py"'
                with self.subTest(encoded=encoded):
                    self.assertEqual(doctor.redact_obj(encoded, homes=doctor.home_pattern(home)), expected)
                    if root.name != "profiles":
                        self.assertEqual(doctor.redact_obj(encoded), expected)
                        shorter = doctor.home_pattern(root / name.split("'")[0])
                        self.assertEqual(doctor.redact_obj(encoded, homes=shorter), expected)

    def test_unquoted_commands_preserve_capitalized_relative_arguments(self) -> None:
        for root in (PurePosixPath("/home"), PurePosixPath("/Users"), PureWindowsPath("C:/Users")):
            home = root / "ali"
            for prefix in ("python runner.py ", "python runner.py --home="):
                for suffix in (" Scripts/run.py", " Scripts/run.py --debug", " Build/Report.json --label 'test'"):
                    command = f"{prefix}{home}{suffix}"
                    expected = f"{prefix}~{suffix}"
                    with self.subTest(command=command):
                        self.assertEqual(doctor.redact_obj(command), expected)
                        self.assertEqual(doctor.redact_obj(command, homes=doctor.home_pattern(home)), expected)
                        self.assertEqual(doctor.redact_obj(json.dumps(command)), json.dumps(expected))

    def test_later_multiword_entries_in_quoted_path_lists(self) -> None:
        for root, before, after in (
            (PureWindowsPath("C:/Users"), "C:\\Windows;", r";%SystemRoot%\System32"),
            (PurePosixPath("/home"), "/opt/bin:", ":/usr/bin"),
            (PurePosixPath("/Users"), "/opt/bin:", ":/usr/bin"),
        ):
            for name in ("Alice Smith", "Mary d'Angelo", "José Alvarez", "José Álvarez", "Alice van Dyke"):
                for tail in (after, ""):
                    text = f'PATH="{before}{root / name}{tail}"'
                    expected = f'PATH="{before}~{tail}"'
                    with self.subTest(text=text):
                        self.assertEqual(doctor.redact_obj(text), expected)
                        self.assertEqual(doctor.redact_obj(json.dumps(text)), json.dumps(expected))
                        known = doctor.home_pattern(root / name.split()[0])
                        self.assertEqual(doctor.redact_obj(text, homes=known), expected)

    def test_raw_windows_fallback_does_not_split_json_escapes(self) -> None:
        root = PureWindowsPath("C:/Users")
        shorter = doctor.home_pattern(root / "Jos")
        path = root / "José" / "bin"
        for prefix in ("cannot open ", "python --home=", ""):
            with self.subTest(prefix=prefix):
                text = json.dumps(prefix + str(path))[1:-1]
                self.assertEqual(doctor.redact_obj(text, homes=shorter), prefix + r"~\\bin")
        custom = PureWindowsPath("D:/Profiles")
        known = doctor.home_pattern(custom / "Jos")
        other = json.dumps(str(custom / "José" / "bin"))
        self.assertEqual(doctor.redact_obj(other, homes=known), other)
        self.assertEqual(doctor.redact_obj(r"D:\Profiles\Jos\ubeef\bin", homes=known), r"~\ubeef\bin")

    def test_configured_multiword_home_preserves_quoted_diagnostics(self) -> None:
        for root in (PureWindowsPath("C:/Users"), PurePosixPath("/Users"), PurePosixPath("/home")):
            home = root / "Alice Smith"
            known = doctor.home_pattern(home)
            for suffix in (" missing", " not found", " failed reading config/settings.json", " scripts/check.py",
                           " missing (ENOENT)", " missing, please retry", " unavailable!", " missing [Error 2]"):
                message = f'error: "{home}{suffix}"'
                expected = f'error: "~{suffix}"'
                with self.subTest(message=message):
                    self.assertEqual(doctor.redact_obj(message, homes=known), expected)
                    self.assertEqual(doctor.redact_obj(json.dumps(message), homes=known), json.dumps(expected))
            for suffix in (" van Dyke", " d'Angelo", " de la Cruz"):
                self.assertEqual(doctor.redact_obj(f'"{home}{suffix}/bin"', homes=known), '"~/bin"')

    def test_quoted_error_suffixes_survive_without_an_exact_home_match(self) -> None:
        for root in (PurePosixPath("/home"), PurePosixPath("/Users"), PureWindowsPath("C:/Users")):
            home = root / "Alice Smith"
            for suffix in (" missing (ENOENT)", " (ENOENT)", " (EACCES)", " (WinError 2)", " not found"):
                message = f'error: "{home}{suffix}"'
                expected = f'error: "~{suffix}"'
                for text, masked in ((message, expected), (json.dumps(message), json.dumps(expected))):
                    with self.subTest(message=text):
                        self.assertEqual(doctor.redact_obj(text), masked)
                        for configured in (home, root / "Alice", root / "other"):
                            self.assertEqual(doctor.redact_obj(text, homes=doctor.home_pattern(configured)), masked)
            for suffix in (" (Work)", " (Lab)", " (Dev Team)", " (EAST)"):
                self.assertEqual(doctor.redact_obj(f'"{home}{suffix}"'), '"~"')
                self.assertEqual(doctor.redact_obj(f'"{home}{suffix}/bin"'), '"~/bin"')

    def test_raw_windows_u_directories_survive(self) -> None:
        root = PureWindowsPath("C:/Users")
        for name in ("alice", "Alice Smith"):
            home = root / name
            for suffix in (r"\ubeef\hook.py", r"\u2024\file.py", r"\u2019\bin", r"\u2019Reports\bin"):
                for prefix, quote in (("python ", '"'), ("python ", "'"), ("cannot open ", ""), ("", "")):
                    command = f"{prefix}{quote}{home}{suffix}{quote}"
                    expected = f"{prefix}{quote}~{suffix}{quote}"
                    with self.subTest(command=command):
                        self.assertEqual(doctor.redact_obj(command), expected)
                        self.assertEqual(doctor.redact_obj(command, homes=doctor.home_pattern(home)), expected)

    def test_encoded_closing_quotes_preserve_diagnostic_suffixes(self) -> None:
        root = PurePosixPath("/Users")
        for quote in (r"\u0022", r"\u0027"):
            for suffix in (" (ENOENT)", " missing (EACCES)", " (WinError 2)", " not found"):
                message = f"error: {quote}{root / 'Alice Smith'}{suffix}{quote}"
                expected = f"error: {quote}~{suffix}{quote}"
                with self.subTest(message=message):
                    self.assertEqual(doctor.redact_obj(message), expected)
                    for name in ("Alice", "Alice Smith", "other"):
                        homes = doctor.home_pattern(root / name)
                        self.assertEqual(doctor.redact_obj(message, homes=homes), expected)

    def test_encoded_homes_preserve_unicode_separators_and_unrelated_names(self) -> None:
        win = doctor.home_pattern(PureWindowsPath("D:/Profiles/José Alvarez"))
        value = r"D:\u005cProfiles\u005CJos\u00e9 Alvarez\u005cbin"
        self.assertEqual(doctor.redact_obj(value, homes=win), r"~\u005cbin")
        posix = doctor.home_pattern(PurePosixPath("/srv/Jos"))
        other = r'"/srv/Jos\u00e9/bin"'
        self.assertEqual(doctor.redact_obj(other, homes=posix), other)
        for separator in (r"\u002f", r"\u002F", r"\u005c", r"\u005C"):
            with self.subTest(separator=separator):
                self.assertEqual(doctor.redact_obj(f"/srv/Jos{separator}bin", homes=posix), f"~{separator}bin")
                for root in ("/home", "/Users", r"C:\\Users"):
                    slash = r"\\" if root.startswith("C:") else "/"
                    path = rf'{root}{slash}Jos\u00e9{separator}bin'
                    self.assertEqual(doctor.redact_obj(f'"{path}"'), f'"~{separator}bin"')
                    self.assertEqual(doctor.redact_obj(f"missing {path}"), f"missing ~{separator}bin")

    def test_unicode_names_in_prose_and_quoted_diagnostics(self) -> None:
        root = "/home"
        for name in (r"\u674e\u660e", r"Jos\u00e9"):
            path = f"{root}/{name}"
            with self.subTest(name=name):
                self.assertEqual(doctor.redact_obj(f"cannot open {path}/bin"), "cannot open ~/bin")
                for text in ("missing", "scripts/check.py", "./hook.py"):
                    self.assertEqual(doctor.redact_obj(f'"{path} {text}"'), f'"~ {text}"')

    def test_json_unicode_escapes_in_ascii_and_standard_homes(self) -> None:
        homes = doctor.home_pattern(PurePosixPath("/srv/José Alvarez"))
        for value in (r"/srv/Jos\u00e9\u0020Alvarez/bin", r"/srv/\u004Aos\u00E9 \u0041lvarez/bin"):
            with self.subTest(value=value):
                self.assertEqual(doctor.redact_obj(value, homes=homes), "~/bin")
        linux, mac, win = PurePosixPath("/home"), PurePosixPath("/Users"), PureWindowsPath("C:/Users")
        win_json = json.dumps(str(win))[1:-1]
        for home, value, expected in (
            (linux / "Jos", rf'"{linux}/Jos\u00e9 Alvarez/bin"', '"~/bin"'),
            (mac / "José", rf'"{mac}/Jos\u00E9\u0020Alvarez/bin"', '"~/bin"'),
            (win / "Jos", rf'"{win_json}\\Jos\u00e9 Alvarez\\bin"', r'"~\\bin"'),
            (win / "alice", rf'"{win_json}\\alice\\ubeef\\file"', r'"~\\ubeef\\file"'),
        ):
            with self.subTest(value=value):
                self.assertEqual(doctor.redact_obj(value), expected)
                self.assertEqual(doctor.redact_obj(value, homes=doctor.home_pattern(home)), expected)
        custom = doctor.home_pattern(PureWindowsPath("D:/Profiles/example"))
        self.assertEqual(doctor.redact_obj(r'"D:\Profiles\example\ubeef\bin"', homes=custom), r'"~\ubeef\bin"')

    def test_empty_unc_root_leaves_normal_text_alone(self) -> None:
        for root in (PureWindowsPath(r"\\"), PureWindowsPath("//?/UNC/")):
            with self.subTest(root=root):
                homes = doctor.home_pattern(root)
                self.assertEqual(doctor.redact_obj(["", "pass", "/home/example/bin"], homes=homes),
                                 ["", "pass", "~/bin"])

    def test_quoted_homes_and_prose(self) -> None:
        mac = "/Users/example"
        linux = "/home/example"
        windows = r"C:\Users\example"
        for value, expected in (
            (f'"{linux} Smith/hook.py"', '"~/hook.py"'),
            (f"'{mac} Smith'", "'~'"),
            (f'"{windows} O\'Person"', '"~"'),
            (f"{mac} failed reading .claude/settings.json", "~ failed reading .claude/settings.json"),
            (f"{mac} can't read settings.json", "~ can't read settings.json"),
            (f"{windows} O'Person", "~"),
            (f"{mac} can't", "~ can't"),
            (f"{windows} O'Person\\bin", r"~\bin"),
            (f'"{mac} can\'t read settings.json', '"~ can\'t read settings.json'),
        ):
            with self.subTest(value=value):
                self.assertEqual(doctor.redact_obj(value), expected)
        for home in (PurePosixPath(linux), PurePosixPath(mac), PureWindowsPath(windows)):
            with self.subTest(home=home):
                value = f'python "{home} Smith/hook.py"'
                self.assertEqual(doctor.redact_obj(value, homes=doctor.home_pattern(home)), 'python "~/hook.py"')
        known = doctor.home_pattern(PureWindowsPath(windows + " O'Person"))
        self.assertEqual(doctor.redact_obj(windows + " O'Person", homes=known), "~")
        shorter = doctor.home_pattern(PureWindowsPath(windows))
        self.assertEqual(doctor.redact_obj(windows + " O'Person", homes=shorter), "~")
        self.assertEqual(doctor.redact_obj(windows + r" O'Person\bin", homes=shorter), r"~\bin")

    def test_quoted_profile_component_extends_configured_home(self) -> None:
        prefix = r"C:\Users\example"
        homes = doctor.home_pattern(PureWindowsPath(prefix))
        for quote in ("'", '"'):
            for suffix in ("&Other", " & Other", " & other", "&other&team", "&Other (Work)", ", Jr.",
                           " (Work), O'Person", " & Other (Work), Team"):
                with self.subTest(quote=quote, suffix=suffix):
                    command = f"python {quote}{prefix}{suffix}\\hook.py{quote}"
                    expected = f"python {quote}~\\hook.py{quote}"
                    self.assertEqual(doctor.redact_obj(command, homes=homes), expected)
                    self.assertEqual(doctor.redact_obj(command), expected)
        self.assertEqual(doctor.redact_obj(prefix + r"&C:\Windows\bin", homes=homes), r"~&C:\Windows\bin")
        command = f"""python "{prefix} & 'Co' (Work)\\hook.py" --verbose"""
        self.assertEqual(doctor.redact_obj(command, homes=homes), 'python "~\\hook.py" --verbose')

    def test_semicolon_in_configured_profile_name(self) -> None:
        home = PureWindowsPath(r"C:\Users\example;Team+Lab")
        homes = doctor.home_pattern(home)
        for quote in ("'", '"'):
            command = f"python {quote}{home}\\hook.py{quote}"
            self.assertEqual(doctor.redact_obj(command, homes=homes), f"python {quote}~\\hook.py{quote}")
            option = f"python {quote}--home={home}\\hook.py{quote}"
            self.assertEqual(doctor.redact_obj(option, homes=homes), f"python {quote}--home=~\\hook.py{quote}")

    def test_bare_executable_masks_complete_profile_component(self) -> None:
        prefix = r"C:\Users\example"
        homes = doctor.home_pattern(PureWindowsPath(prefix))
        for suffix in ("&Other", "&Other (Work)", ", Other", " (Lab), O'Person"):
            with self.subTest(suffix=suffix):
                path = prefix + suffix + r"\fw-mcp.exe"
                self.assertEqual(doctor.redact_obj(path, homes=homes), r"~\fw-mcp.exe")
                self.assertEqual(doctor.redact_obj({"path": path}), {"path": r"~\fw-mcp.exe"})
        nested = prefix + r"&Other (Work)\Work & Dev\fw-mcp.exe"
        self.assertEqual(doctor.redact_obj(nested, homes=homes), r"~\Work & Dev\fw-mcp.exe")
        self.assertEqual(doctor.redact_obj("/Users/example&other/bin/fw-mcp", homes=homes), "~/bin/fw-mcp")

    def test_profile_names_do_not_consume_diagnostic_prose(self) -> None:
        mac = "/Users/example"
        homes = doctor.home_pattern(PurePosixPath(mac))
        for message in ("failed reading config/settings.json", "can't read settings.json"):
            for quote in ("", '"', "'"):
                with self.subTest(message=message, quote=quote):
                    text = f"{quote}{mac} {message}{quote}"
                    expected = f"{quote}~ {message}{quote}"
                    self.assertEqual(doctor.redact_obj(text), expected)
                    self.assertEqual(doctor.redact_obj(text, homes=homes), expected)
        self.assertEqual(doctor.redact_obj(f"{mac} scripts/check.py", homes=homes), "~ scripts/check.py")
        other = doctor.home_pattern(PurePosixPath("/srv/other"))
        self.assertEqual(doctor.redact_obj(f"{mac} scripts/check.py", homes=other), "~ scripts/check.py")
        self.assertEqual(doctor.redact_obj(f'"{mac} Mary Smith/hook.py"'), '"~/hook.py"')

    def test_lowercase_surname_particles(self) -> None:
        win = r"C:\Users\example"
        for home, suffix, masked in (
            (PureWindowsPath(win), r" van Dyke\fw-mcp.exe", r"~\fw-mcp.exe"),
            (PureWindowsPath(win), r" Maria de Silva\hook.py", r"~\hook.py"),
            (PurePosixPath("/home/example"), " de la Cruz/hook.py", "~/hook.py"),
        ):
            for quote in ("", '"', "'"):
                with self.subTest(suffix=suffix, quote=quote):
                    text = f"{quote}{home}{suffix}{quote}"
                    expected = f"{quote}{masked}{quote}"
                    self.assertEqual(doctor.redact_obj(text), expected)
                    self.assertEqual(doctor.redact_obj(text, homes=doctor.home_pattern(home)), expected)

    def test_errors_and_path_lists_preserve_delimiters(self) -> None:
        win = r"C:\Users\example"
        posix = "/home/example"
        for home, prefix, suffix in (
            (PurePosixPath(posix), '{"error": "', ': permission denied"}'),
            (PurePosixPath(posix), '{"error": "', ' missing"}'),
            (PurePosixPath(posix), '"', ' scripts/check.py"'),
            (PurePosixPath(posix), '"', ' ./hook.py"'),
            (PurePosixPath(posix), 'sh -c "', ';./hook.py"'),
            (PurePosixPath(posix), 'PATH="', ':/usr/bin"'),
            (PureWindowsPath(win), 'PATH="', r';C:\Windows\System32"'),
            (PureWindowsPath(win), 'PATH="', r';%SystemRoot%\System32"'),
            (PureWindowsPath(win), 'PATH="', r';bin\fw.exe"'),
            (PureWindowsPath(win), "", r";bin\fw.exe"),
        ):
            with self.subTest(suffix=suffix):
                text = prefix + str(home) + suffix
                expected = prefix + "~" + suffix
                self.assertEqual(doctor.redact_obj(text), expected)
                self.assertEqual(doctor.redact_obj(text, homes=doctor.home_pattern(home)), expected)

    def test_quoted_multiword_names_before_command_and_path_delimiters(self) -> None:
        for root in (PurePosixPath("/home"), PurePosixPath("/Users"), PureWindowsPath("C:/Users")):
            for prefix, suffix in (
                ('PATH="', r';%SystemRoot%\System32"'),
                ('PATH="', ':/usr/bin"'),
                ('{"error": "', ': permission denied"}'),
                ('sh -c "', ' && ./hook.py"'),
                ('sh -c "', '&&./hook.py"'),
                ('sh -c "', '|./hook.py"'),
                ('sh -c "', '>log.txt"'),
                ('python "', ' -m scripts/check.py"'),
            ):
                for name, tail in (("Alice Smith", ""), ("Alice missing", " missing")):
                    command = f"{prefix}{root / name}{suffix}"
                    expected = f"{prefix}~{tail}{suffix}"
                    with self.subTest(command=command):
                        self.assertEqual(doctor.redact_obj(command), expected)
                        self.assertEqual(doctor.redact_obj(command, homes=doctor.home_pattern(root / "Alice")), expected)

    def test_command_operators_and_options_end_profiles(self) -> None:
        posix = "/home/example"
        homes = doctor.home_pattern(PurePosixPath(posix))
        for suffix in (" && ./hook.py", "; ./hook.py", " -m scripts/check.py", "=scripts/check.py",
                       "|scripts/check.py", ">reports/output.txt", "?file=/tmp/out", "*"):
            for quote in ("", '"'):
                with self.subTest(suffix=suffix, quote=quote):
                    text = f"{quote}{posix}{suffix}{quote}"
                    expected = f"{quote}~{suffix}{quote}"
                    self.assertEqual(doctor.redact_obj(text), expected)
                    self.assertEqual(doctor.redact_obj(text, homes=homes), expected)
        self.assertEqual(doctor.redact_obj(posix + " & ./hook.py"), "~ & ./hook.py")

    def test_web_urls_preserve_paths_but_still_mask_secrets(self) -> None:
        homes = doctor.home_pattern(PurePosixPath("/srv/profile"))
        for url in ("https://example.org/?next=/users/example/profile", "http://[::1]/home/example",
                    "https://example.org/?next=/srv/profile/bin", "https://example.org/C:/Users/example/bin"):
            with self.subTest(url=url):
                text = f'"{url}" /home/example/hook.py'
                self.assertEqual(doctor.redact_obj(text, homes=homes), f'"{url}" ~/hook.py')
        url = "https://example.org/?next=/Users/example/file&token="
        self.assertEqual(doctor.redact_obj(url + "fixture-secret"), url + doctor.REDACTED)

    def test_web_url_ends_before_pipeline_and_preserves_internal_apostrophes(self) -> None:
        for url in ("https://example.org/feed", "https://example.org/O'Neil?next=/users/example/profile"):
            for quote in ("", '"', "'"):
                with self.subTest(url=url, quote=quote):
                    command = f"python fetch.py {quote}{url}{quote}"
                    self.assertEqual(doctor.redact_obj(command + "|/home/example/bin/filter"),
                                     command + "|~/bin/filter")

    def test_web_url_operators_only_end_unquoted_urls(self) -> None:
        url = "https://example.org/feed?item=1&next=/users/example/profile"
        path = "/home/example/bin/filter"
        for op in ("&&", ";", ">", "<", "|"):
            with self.subTest(op=op):
                self.assertEqual(doctor.redact_obj(url + op + path), url + op + "~/bin/filter")
                for quote in ("'", '"'):
                    quoted = f"{quote}{url}{op}{path}{quote}"
                    self.assertEqual(doctor.redact_obj(quoted + op + path), quoted + op + "~/bin/filter")

    def test_single_ampersand_outside_query_ends_unquoted_url(self) -> None:
        homes = doctor.home_pattern(PurePosixPath("/srv/example"))
        feed = "https://example.org/feed"
        query = "https://example.org/?a=1&next=/users/example/profile"
        self.assertEqual(doctor.redact_obj(query, homes=homes), query)
        for url in (feed, query, query + "#section", f'"{feed}&/users/example/profile"'):
            with self.subTest(url=url):
                command = f"python fetch.py {url}&/srv/example/bin/filter"
                expected = f"python fetch.py {url}&~/bin/filter"
                self.assertEqual(doctor.redact_obj(command, homes=homes), expected)

    def test_custom_pattern_without_scheme_group(self) -> None:
        self.assertEqual(doctor.redact_obj("/custom/bin", homes=re.compile("/custom")), "~/bin")


if __name__ == "__main__":
    unittest.main()
