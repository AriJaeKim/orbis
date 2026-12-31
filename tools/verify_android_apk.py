"""Verify an Expo Android APK (contents, manifest, permissions, signer) and optionally stage it."""

import argparse
import json
import re
import shutil
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path

if __package__:
    from .release_checksums import write_checksums
else:
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    from release_checksums import write_checksums

NAME = "Orbis-android.apk"
REPO_ROOT = Path(__file__).resolve().parents[1]
VERSION = REPO_ROOT / "VERSION"
EXPO_APP_JSON = REPO_ROOT / "mobile" / "app.json"
EXPO_PACKAGE = "com.orbis.mobile"
MIN_VERSION_CODE = 15
MAX_VERSION_CODE = 2100000000
PINNED_EXPO_TARGET_SDK = 36  # React Native 0.85.3 (mobile/package.json)
ANDROID_NS = "{http://schemas.android.com/apk/res/android}"
DEFAULT_PROFILE = "private-http"
MANIFEST_PROFILES = {
    "private-http": {"allowBackup": False, "usesCleartextTraffic": True},
    "https-only": {"allowBackup": False, "usesCleartextTraffic": False},
}
REQUIRED_PERMISSIONS = frozenset({"android.permission.INTERNET"})
ALLOWED_PERMISSIONS = frozenset({
    "android.permission.INTERNET",
    "android.permission.ACCESS_NETWORK_STATE",
    "android.permission.READ_EXTERNAL_STORAGE",
    "android.permission.WRITE_EXTERNAL_STORAGE",
    "android.permission.SYSTEM_ALERT_WINDOW",
    "android.permission.VIBRATE",
    "android.permission.USE_BIOMETRIC",
    "android.permission.USE_FINGERPRINT",
    f"{EXPO_PACKAGE}.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION",
})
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


def resolve_expo_release_inputs(root=REPO_ROOT):
    """Read default expected (versionName, versionCode) from VERSION and mobile/app.json."""
    version = (Path(root) / "VERSION").read_text(encoding="utf-8").strip()
    app_json = json.loads((Path(root) / "mobile" / "app.json").read_text(encoding="utf-8"))
    code = app_json["expo"]["android"]["versionCode"]
    if type(code) is not int or not (MIN_VERSION_CODE < code <= MAX_VERSION_CODE):
        raise ValueError(f"Invalid mobile/app.json android.versionCode: {code!r}")
    return version, code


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


def manifest_report(path):
    """Decode the final merged AndroidManifest.xml inside path using apkanalyzer."""
    launcher = shutil.which("apkanalyzer")
    if not launcher:
        raise ValueError("Put Android SDK cmdline-tools (apkanalyzer) on PATH")
    if launcher.lower().endswith(".bat"):
        jar = Path(launcher).parent.parent / "lib" / "apkanalyzer-classpath.jar"
        return subprocess.run(["java", f"-Dcom.android.sdklib.toolsdir={Path(launcher).parent.parent}", "-classpath", str(jar), "com.android.tools.apk.analyzer.ApkAnalyzerCli",
                               "manifest", "print", str(path)], check=True,
                              stdout=subprocess.PIPE, encoding="utf-8", timeout=120).stdout
    return subprocess.run(["apkanalyzer", "manifest", "print", str(path)], check=True,
                          stdout=subprocess.PIPE, encoding="utf-8", timeout=120).stdout


def _parse_bool_attr(raw, label):
    if raw == "true":
        return True
    if raw == "false":
        return False
    raise ValueError(f"Invalid or missing boolean attribute {label}: {raw!r}")


def check_manifest_xml(
    xml_text,
    *,
    expected_version=None,
    expected_code=None,
    expected_target_sdk=PINNED_EXPO_TARGET_SDK,
    profile=DEFAULT_PROFILE,
    allowed_permissions=ALLOWED_PERMISSIONS,
    required_permissions=REQUIRED_PERMISSIONS,
):
    """Validate final merged Expo APK manifest attributes, SDK pin, flags, and permissions."""
    if profile not in MANIFEST_PROFILES:
        raise ValueError(f"Unknown manifest profile {profile!r}")
    if expected_version is None:
        expected_version = VERSION.read_text(encoding="utf-8").strip()
    if not isinstance(xml_text, str) or not xml_text.strip():
        raise ValueError("Empty AndroidManifest.xml output")
    try:
        root = ET.fromstring(xml_text)
    except ET.ParseError as exc:
        raise ValueError(f"Unreadable AndroidManifest.xml: {exc}") from exc
    if root.tag != "manifest":
        raise ValueError(f"Expected <manifest> root element, got <{root.tag}>")

    pkg = root.get("package")
    if pkg != EXPO_PACKAGE:
        raise ValueError(f"Expected package {EXPO_PACKAGE!r}, got {pkg!r}")
    version_name = root.get(ANDROID_NS + "versionName")
    if version_name != expected_version:
        raise ValueError(f"Expected versionName {expected_version!r}, got {version_name!r}")
    code_raw = root.get(ANDROID_NS + "versionCode", "")
    if not re.fullmatch(r"[0-9]+", code_raw):
        raise ValueError(f"Invalid android:versionCode {code_raw!r}")
    code = int(code_raw)
    if expected_code is not None:
        if code != expected_code:
            raise ValueError(f"Expected versionCode {expected_code}, got {code}")
    elif not (MIN_VERSION_CODE < code <= MAX_VERSION_CODE):
        raise ValueError(f"Invalid versionCode {code} (must exceed {MIN_VERSION_CODE})")

    uses_sdk = root.findall("uses-sdk")
    if len(uses_sdk) != 1:
        raise ValueError(f"Expected exactly one <uses-sdk> element, found {len(uses_sdk)}")
    target_raw = uses_sdk[0].get(ANDROID_NS + "targetSdkVersion", "")
    if not re.fullmatch(r"[0-9]+", target_raw) or int(target_raw) != expected_target_sdk:
        raise ValueError(f"Expected targetSdkVersion {expected_target_sdk}, got {target_raw!r}")

    apps = root.findall("application")
    if len(apps) != 1:
        raise ValueError(f"Expected exactly one <application> element, found {len(apps)}")
    app = apps[0]
    expected_flags = MANIFEST_PROFILES[profile]
    for attr_name, want in expected_flags.items():
        actual = _parse_bool_attr(app.get(ANDROID_NS + attr_name), f"application.android:{attr_name}")
        if actual is not want:
            raise ValueError(
                f"Profile {profile!r} requires android:{attr_name}={str(want).lower()}, got {str(actual).lower()}"
            )

    declared = set()
    uncapped = set()
    for tag in ("uses-permission", "uses-permission-sdk-23"):
        for elem in root.findall(tag):
            perm = elem.get(ANDROID_NS + "name", "").strip()
            if not perm:
                raise ValueError(f"<{tag}> missing android:name")
            if perm not in allowed_permissions:
                raise ValueError(f"Disallowed permission in <{tag}>: {perm}")
            declared.add(perm)
            if elem.get(ANDROID_NS + "maxSdkVersion") is None:
                uncapped.add(perm)
    missing_req = sorted(required_permissions - uncapped)
    if missing_req:
        raise ValueError(f"Missing required uncapped permission(s): {', '.join(missing_req)}")
    return {"package": pkg, "versionName": version_name, "versionCode": code,
            "targetSdkVersion": int(target_raw), "permissions": sorted(declared)}


def check_metadata(badging, expected_version=None, expected_code=None):
    if expected_version is None:
        expected_version = VERSION.read_text(encoding="utf-8").strip()
    lines = [line for line in badging.splitlines() if line.startswith("package:")]
    if len(lines) != 1:
        raise ValueError("Expected exactly one APK package")
    fields = dict(re.findall(r"(\w+)='([^']*)'", lines[0]))
    if fields.get("name") != EXPO_PACKAGE or fields.get("versionName") != expected_version:
        raise ValueError(f"Expected {EXPO_PACKAGE} version {expected_version}")
    code = fields.get("versionCode", "")
    if not re.fullmatch("[0-9]+", code) or not MIN_VERSION_CODE < int(code) <= MAX_VERSION_CODE:
        raise ValueError(f"Invalid versionCode (must exceed {MIN_VERSION_CODE})")
    if expected_code is not None and int(code) != expected_code:
        raise ValueError(f"Expected versionCode {expected_code}, got {int(code)}")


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


def verify(
    path,
    require_release_sig=False,
    expected_version=None,
    *,
    expected_code=None,
    expected_target_sdk=PINNED_EXPO_TARGET_SDK,
    profile=DEFAULT_PROFILE,
):
    check_contents(path)
    result = subprocess.run(["aapt", "dump", "badging", str(path)], check=True,
                            stdout=subprocess.PIPE, encoding="utf-8", timeout=120)
    check_metadata(result.stdout, expected_version, expected_code=expected_code)
    manifest_xml = manifest_report(path)
    check_manifest_xml(
        manifest_xml,
        expected_version=expected_version,
        expected_code=expected_code,
        expected_target_sdk=expected_target_sdk,
        profile=profile,
    )
    if require_release_sig:
        check_signers(signer_report(path))


def package(
    source,
    output,
    require_release_sig=False,
    expected_version=None,
    *,
    expected_code=None,
    expected_target_sdk=PINNED_EXPO_TARGET_SDK,
    profile=DEFAULT_PROFILE,
):
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as work:
        copy = Path(work) / NAME
        shutil.copyfile(source, copy)
        verify(
            copy,
            require_release_sig,
            expected_version,
            expected_code=expected_code,
            expected_target_sdk=expected_target_sdk,
            profile=profile,
        )
        copy.replace(output / NAME)
    write_checksums(output, [NAME])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("apk", type=Path)
    parser.add_argument("--output-dir", type=Path, help="Dedicated APK release directory")
    parser.add_argument("--require-release-sig", action="store_true")
    parser.add_argument("--expected-version", help="Required versionName (defaults to repository VERSION)")
    parser.add_argument("--expected-code", type=int, help="Exact required versionCode (defaults to mobile/app.json)")
    parser.add_argument("--expected-target-sdk", type=int, default=PINNED_EXPO_TARGET_SDK,
                        help=f"Pinned Expo targetSdkVersion (default: {PINNED_EXPO_TARGET_SDK})")
    parser.add_argument("--profile", choices=tuple(MANIFEST_PROFILES), default=DEFAULT_PROFILE,
                        help="Expected allowBackup/usesCleartextTraffic manifest profile")
    args = parser.parse_args()
    try:
        if args.expected_code is None:
            version, args.expected_code = resolve_expo_release_inputs()
            if args.expected_version is None:
                args.expected_version = version
        if args.output_dir:
            package(
                args.apk,
                args.output_dir,
                args.require_release_sig,
                args.expected_version,
                expected_code=args.expected_code,
                expected_target_sdk=args.expected_target_sdk,
                profile=args.profile,
            )
        else:
            verify(
                args.apk.resolve(),
                args.require_release_sig,
                args.expected_version,
                expected_code=args.expected_code,
                expected_target_sdk=args.expected_target_sdk,
                profile=args.profile,
            )
    except (KeyError, TypeError, ValueError, OSError, RuntimeError, zipfile.BadZipFile, subprocess.SubprocessError) as exc:
        parser.exit(1, f"APK rejected: {exc}\n")
    print("APK verified")


if __name__ == "__main__":
    main()
