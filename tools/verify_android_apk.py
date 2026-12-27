"""Verify an Android SDK build and optionally stage it under its release name."""

import argparse
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

if __package__:
    from .release_checksums import write_checksums
else:
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    from release_checksums import write_checksums

NAME = "Orbis-android.apk"
BLOCKED = (b"webview", b"react-native-webview", b"@expo/dom-webview")
PATTERNS = tuple(encoded for term in BLOCKED for encoded in
                 (term, term.decode().encode("utf-16le"), term.decode().encode("utf-16be")))
OVERLAP = max(map(len, PATTERNS)) - 1


def signer_report(path):
    # On Windows the SDK launcher is a batch file. Invoke its JAR directly
    # so arbitrary APK paths never go through cmd.exe.
    launcher = shutil.which("apksigner")
    if not launcher:
        raise ValueError("Put Android SDK build-tools (apksigner) on PATH")
    if launcher.lower().endswith(".bat"):
        jar = Path(launcher).parent / "lib" / "apksigner.jar"
        return subprocess.run(["java", "-jar", str(jar), "verify", "--print-certs", str(path)],
                              check=True, stdout=subprocess.PIPE, encoding="utf-8", timeout=120).stdout
    return subprocess.run(["apksigner", "verify", "--print-certs", str(path)], check=True,
                          stdout=subprocess.PIPE, encoding="utf-8", timeout=120).stdout


def check_metadata(badging):
    lines = [line for line in badging.splitlines() if line.startswith("package:")]
    if len(lines) != 1:
        raise ValueError("Expected exactly one APK package")
    fields = dict(re.findall(r"(\w+)='([^']*)'", lines[0]))
    if fields.get("name") != "com.orbis.mobile" or fields.get("versionName") != "0.8.0":
        raise ValueError("Expected com.orbis.mobile version 0.8.0")
    code = fields.get("versionCode", "")
    if not re.fullmatch("[0-9]+", code) or not 15 < int(code) <= 2100000000:
        raise ValueError("Invalid versionCode (must exceed 15)")


def check_signers(report):
    signers = re.findall(r"^Signer #\d+ certificate DN:[ \t]*(.*)$", report, re.M)
    if not signers or any(not dn.strip() or "debug" in dn.casefold() for dn in signers):
        raise ValueError("Missing certificate DN or debug signing certificate")


def check_contents(path):
    with zipfile.ZipFile(path) as archive:
        names = archive.namelist()
        if len(names) != len(set(names)) or not {"AndroidManifest.xml", "classes.dex"} <= set(names):
            raise ValueError("Duplicate APK entries or missing manifest/classes.dex")
        for info in archive.infolist():
            if "webview" in info.filename.casefold():
                raise ValueError(f"WebView entry: {info.filename}")
            with archive.open(info) as stream:
                tail = b""
                while chunk := stream.read(1024 * 1024):
                    data = tail + chunk.lower()
                    if any(pattern in data for pattern in PATTERNS):
                        raise ValueError(f"WebView reference in {info.filename}")
                    tail = data[-OVERLAP:]


def verify(path, require_release_sig=False):
    check_contents(path)
    result = subprocess.run(["aapt", "dump", "badging", str(path)], check=True,
                            stdout=subprocess.PIPE, encoding="utf-8", timeout=120)
    check_metadata(result.stdout)
    if require_release_sig:
        check_signers(signer_report(path))


def package(source, output, require_release_sig=False):
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as work:
        copy = Path(work) / NAME
        shutil.copyfile(source, copy)
        verify(copy, require_release_sig)
        copy.replace(output / NAME)
    write_checksums(output, [NAME])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("apk", type=Path)
    parser.add_argument("--output-dir", type=Path, help="Dedicated APK release directory")
    parser.add_argument("--require-release-sig", action="store_true")
    args = parser.parse_args()
    try:
        if args.output_dir:
            package(args.apk, args.output_dir, args.require_release_sig)
        else:
            verify(args.apk.resolve(), args.require_release_sig)
    except (ValueError, OSError, RuntimeError, zipfile.BadZipFile, subprocess.SubprocessError) as exc:
        parser.exit(1, f"APK rejected: {exc}\n")
    print("APK verified")


if __name__ == "__main__":
    main()
