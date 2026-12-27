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
VERSION = Path(__file__).resolve().parents[1] / "VERSION"
# RN core contains RCTWebView and ReactAccessibilityDelegate's dotted
# android.webkit.WebView accessibility label. Neither is a DEX type reference.
BLOCKED = (b"react-native-webview", b"@expo/dom-webview", b"com.reactnativecommunity.webview",
           b"com/reactnativecommunity/webview", b"expo.modules.webview", b"expo/modules/webview",
           b"landroid/webkit/webview;", b"rncwebview", b"webviewpackage", b"webviewmodule")


def encodings(terms):
    return tuple(term.decode().encode(codec) for term in terms
                 for codec in ("ascii", "utf-16le", "utf-16be"))


PATTERNS = encodings(BLOCKED)
WITH_LABELS = PATTERNS + encodings((b"android.webkit.webview", b"rctwebview"))
WEBVIEW = encodings((b"webview",))
OVERLAP = max(map(len, WITH_LABELS)) - 1


def entry_patterns(name):
    if name == "androidmanifest.xml" or "autolink" in name:
        return WEBVIEW
    # Allow only the core labels here. Still reject package and DEX references.
    if re.fullmatch(r"lib/[^/]+/libreactnative\.so|classes[0-9]*\.dex", name):
        return PATTERNS
    return WITH_LABELS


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


def check_metadata(badging, expected_version=None):
    if expected_version is None:
        expected_version = VERSION.read_text(encoding="utf-8").strip()
    lines = [line for line in badging.splitlines() if line.startswith("package:")]
    if len(lines) != 1:
        raise ValueError("Expected exactly one APK package")
    fields = dict(re.findall(r"(\w+)='([^']*)'", lines[0]))
    if fields.get("name") != "com.orbis.mobile" or fields.get("versionName") != expected_version:
        raise ValueError(f"Expected com.orbis.mobile version {expected_version}")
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
            name = info.filename.casefold()
            if "webview" in name:
                raise ValueError(f"WebView entry: {info.filename}")
            patterns = entry_patterns(name)
            with archive.open(info) as stream:
                tail = b""
                while chunk := stream.read(1024 * 1024):
                    data = tail + chunk.lower()
                    if any(pattern in data for pattern in patterns):
                        raise ValueError(f"WebView reference in {info.filename}")
                    tail = data[-OVERLAP:]


def verify(path, require_release_sig=False, expected_version=None):
    check_contents(path)
    result = subprocess.run(["aapt", "dump", "badging", str(path)], check=True,
                            stdout=subprocess.PIPE, encoding="utf-8", timeout=120)
    check_metadata(result.stdout, expected_version)
    if require_release_sig:
        check_signers(signer_report(path))


def package(source, output, require_release_sig=False, expected_version=None):
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as work:
        copy = Path(work) / NAME
        shutil.copyfile(source, copy)
        verify(copy, require_release_sig, expected_version)
        copy.replace(output / NAME)
    write_checksums(output, [NAME])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("apk", type=Path)
    parser.add_argument("--output-dir", type=Path, help="Dedicated APK release directory")
    parser.add_argument("--require-release-sig", action="store_true")
    parser.add_argument("--expected-version", help="Required versionName (defaults to repository VERSION)")
    args = parser.parse_args()
    try:
        if args.output_dir:
            package(args.apk, args.output_dir, args.require_release_sig, args.expected_version)
        else:
            verify(args.apk.resolve(), args.require_release_sig, args.expected_version)
    except (ValueError, OSError, RuntimeError, zipfile.BadZipFile, subprocess.SubprocessError) as exc:
        parser.exit(1, f"APK rejected: {exc}\n")
    print("APK verified")


if __name__ == "__main__":
    main()
