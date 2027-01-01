#!/usr/bin/env python3
"""Zero-Gradle Android SDK 35 builder for the Fleet Watch Android APK.

Produces android/fw-app/build/fleet-watch-<version>.apk + fleet-watch.json manifest
(or -unsigned.apk with --unsigned). Signed release builds require explicit release
signing credentials via environment variables or --signing-properties and fail closed
if credentials are absent or point to a debug keystore. The dashboard in web/ is packed
as assets/web-shell/ (see web_shell.py).
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.parse
import zipfile
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
try:
    import web_shell
finally:
    sys.path.pop(0)
VERSION_NAME = (Path(HERE).parents[1] / "VERSION").read_text(encoding="utf-8").strip()
if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", VERSION_NAME):
    raise ValueError("Expected major.minor.patch in VERSION")
MIN_SDK = "26"
BUILD_TOOLS = "35.0.0"
PLATFORM = "android-35"
JAVA_RELEASE = "11"
APK_NAME = f"fleet-watch-{VERSION_NAME}.apk"
UNSIGNED_NAME = f"fleet-watch-{VERSION_NAME}-unsigned.apk"
MANIFEST_NAME = "fleet-watch.json"
IS_WIN = os.name == "nt"

SIGNING_ENV_KEYS = (
    ("storeFile", ("FW_RELEASE_KEYSTORE", "FW_KEYSTORE_PATH")),
    ("storePassword", ("FW_RELEASE_KEYSTORE_PASSWORD", "FW_KEYSTORE_PASSWORD")),
    ("keyAlias", ("FW_RELEASE_KEY_ALIAS", "FW_KEY_ALIAS")),
    ("keyPassword", ("FW_RELEASE_KEY_PASSWORD", "FW_KEY_PASSWORD")),
)


class Stop(Exception):
    pass


def find_tool(folder: str, name: str, exts: tuple[str, ...]) -> str:
    candidates = [name + ext for ext in exts] if IS_WIN else [name]
    for cand in candidates:
        path = os.path.join(folder, cand)
        if os.path.isfile(path):
            return path
    raise Stop(f"{name} not found in {folder}")


def run(cmd: list[str], env: dict[str, str]) -> str:
    p = subprocess.run(cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=300)
    if p.returncode != 0:
        raise Stop(f"{os.path.basename(cmd[0])} failed (exit {p.returncode}):\n{p.stdout.strip()}")
    return p.stdout


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def parse_signing_properties(path: str) -> dict[str, str]:
    if not os.path.isfile(path):
        raise Stop(f"Signing properties file not found: {path}")
    props: dict[str, str] = {}
    with open(path, encoding="utf-8") as f:
        for lineno, raw in enumerate(f, 1):
            line = raw.strip()
            if not line or line.startswith(("#", "!")):
                continue
            sep_idx = -1
            for ch in ("=", ":"):
                idx = line.find(ch)
                if idx != -1 and (sep_idx == -1 or idx < sep_idx):
                    sep_idx = idx
            if sep_idx <= 0:
                raise Stop(f"Malformed signing property at {path}:{lineno}")
            key = line[:sep_idx].strip()
            val = line[sep_idx + 1:].strip()
            if len(val) >= 2 and val[0] == val[-1] and val[0] in ('"', "'"):
                val = val[1:-1]
            props[key] = val
    return props


def resolve_release_signing(
    signing_properties: str | None,
    env: dict[str, str],
    base_dir: str,
) -> dict[str, str]:
    props_path = signing_properties or env.get("FW_SIGNING_PROPERTIES")
    props_dir = base_dir
    props: dict[str, str] = {}
    if props_path:
        props_abs = os.path.abspath(props_path)
        props = parse_signing_properties(props_abs)
        props_dir = os.path.dirname(props_abs)
    else:
        default_props = os.path.join(base_dir, "keystore.properties")
        if os.path.isfile(default_props):
            props = parse_signing_properties(default_props)
            props_dir = os.path.dirname(default_props)

    resolved: dict[str, str] = {}
    for prop_key, env_names in SIGNING_ENV_KEYS:
        val = ""
        for env_name in env_names:
            candidate = env.get(env_name, "").strip()
            if candidate:
                val = candidate
                break
        if not val:
            val = props.get(prop_key, "").strip()
        if val:
            resolved[prop_key] = val

    missing = [k for k, _ in SIGNING_ENV_KEYS if not resolved.get(k)]
    if missing:
        raise Stop(
            "Missing release signing credentials ("
            + ", ".join(missing)
            + "). Set FW_RELEASE_KEYSTORE, FW_RELEASE_KEYSTORE_PASSWORD, "
            + "FW_RELEASE_KEY_ALIAS, FW_RELEASE_KEY_PASSWORD or pass --signing-properties; "
            + "use --unsigned for an unsigned build."
        )

    store_file = resolved["storeFile"]
    if not os.path.isabs(store_file):
        store_file = os.path.abspath(os.path.join(props_dir, store_file))
    if not os.path.isfile(store_file):
        raise Stop(f"Release keystore file not found: {store_file}")
    if os.path.basename(store_file).lower() == "debug.keystore":
        raise Stop("Refusing debug.keystore for release APK build")
    if resolved["keyAlias"].lower() == "androiddebugkey":
        raise Stop("Refusing debug key alias 'androiddebugkey' for release APK build")

    resolved["storeFile"] = store_file
    return resolved


def validate_default_url(raw: str | None) -> str:
    if raw is None:
        return ""
    url = raw.strip()
    if not url:
        return ""
    if len(url) > 256 or any(ord(c) <= 0x20 or ord(c) == 0x7F for c in url):
        raise Stop("Invalid --default-url")
    parsed = urllib.parse.urlsplit(url)
    if parsed.scheme.lower() != "https" or not parsed.hostname or parsed.username or parsed.password:
        raise Stop("--default-url must be a valid https:// URL without credentials")
    if parsed.query or parsed.fragment:
        raise Stop("--default-url must not include query or fragment")
    return url


def write_build_config(gen_dir: str, default_url: str) -> str:
    pkg_dir = os.path.join(gen_dir, "com", "fleetwatch", "app")
    os.makedirs(pkg_dir, exist_ok=True)
    escaped = default_url.replace("\\", "\\\\").replace('"', '\\"')
    out_path = os.path.join(pkg_dir, "BuildConfig.java")
    with open(out_path, "w", encoding="utf-8", newline="\n") as f:
        f.write("package com.fleetwatch.app;\n\n")
        f.write("final class BuildConfig {\n")
        f.write(f'    static final String VERSION_NAME = "{VERSION_NAME}";\n')
        f.write(f'    static final String DEFAULT_URL = "{escaped}";\n')
        f.write("    private BuildConfig() {}\n")
        f.write("}\n")
    return out_path


def write_release_manifest(build_dir: str, apk_name: str, digest: str, size: int) -> str:
    manifest_path = os.path.join(build_dir, MANIFEST_NAME)
    payload = {
        "version": VERSION_NAME,
        "apk": apk_name,
        "sha256": digest,
        "bytes": size,
    }
    fd, tmp_path = tempfile.mkstemp(prefix=".manifest-", suffix=".tmp", dir=build_dir)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as f:
            json.dump(payload, f, indent=2)
            f.write("\n")
        os.replace(tmp_path, manifest_path)
    except Exception:
        if os.path.exists(tmp_path):
            os.remove(tmp_path)
        raise
    return manifest_path


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Build Fleet Watch Android APK")
    ap.add_argument("--unsigned", action="store_true", help="Stop after zipalign without signing")
    ap.add_argument("--signing-properties", default=None, help="Path to release keystore properties")
    ap.add_argument("--default-url", default=None, help="Optional https:// default server URL")
    ap.add_argument("--sdk", default=None)
    ap.add_argument("--java-home", default=None)
    ap.add_argument("--build-tools", default=BUILD_TOOLS)
    ap.add_argument("--platform", default=PLATFORM)
    args = ap.parse_args(argv)

    env = os.environ.copy()
    build_dir = os.path.join(HERE, "build")
    aligned = os.path.join(build_dir, UNSIGNED_NAME)
    if args.unsigned and os.path.isfile(aligned):
        os.remove(aligned)

    default_url = validate_default_url(
        args.default_url if args.default_url is not None else env.get("FW_DEFAULT_URL")
    )

    signing_cfg = None
    if not args.unsigned:
        signing_cfg = resolve_release_signing(args.signing_properties, env, HERE)

    sdk = args.sdk or env.get("ANDROID_SDK_ROOT") or env.get("ANDROID_HOME")
    if not sdk:
        raise Stop("ANDROID_SDK_ROOT or ANDROID_HOME not set")
    java_home = args.java_home or env.get("JAVA_HOME")
    if not java_home:
        raise Stop("JAVA_HOME not set")

    bt_dir = os.path.join(sdk, "build-tools", args.build_tools)
    android_jar = os.path.join(sdk, "platforms", args.platform, "android.jar")
    if not os.path.isfile(android_jar):
        raise Stop(f"Missing {android_jar}")

    aapt2 = find_tool(bt_dir, "aapt2", (".exe",))
    d8 = find_tool(bt_dir, "d8", (".bat", ".exe"))
    zipalign = find_tool(bt_dir, "zipalign", (".exe",))
    javac = find_tool(os.path.join(java_home, "bin"), "javac", (".exe",))
    apksigner = None
    if not args.unsigned:
        apksigner = find_tool(bt_dir, "apksigner", (".bat", ".exe"))

    env["JAVA_HOME"] = java_home
    env["PATH"] = os.path.join(java_home, "bin") + os.pathsep + env.get("PATH", "")

    obj_dir = os.path.join(build_dir, "obj")
    if os.path.isdir(obj_dir):
        shutil.rmtree(obj_dir)
    gen_dir = os.path.join(obj_dir, "gen")
    classes_dir = os.path.join(obj_dir, "classes")
    dex_dir = os.path.join(obj_dir, "dex")
    for d in (gen_dir, classes_dir, dex_dir):
        os.makedirs(d, exist_ok=True)

    res_zip = os.path.join(obj_dir, "res.zip")
    unaligned = os.path.join(obj_dir, "unaligned.apk")

    run([aapt2, "compile", "--dir", os.path.join(HERE, "res"), "-o", res_zip], env)
    run(
        [
            aapt2,
            "link",
            "-o",
            unaligned,
            "-I",
            android_jar,
            "--manifest",
            os.path.join(HERE, "AndroidManifest.xml"),
            "--java",
            gen_dir,
            res_zip,
        ],
        env,
    )

    write_build_config(gen_dir, default_url)

    java_files: list[str] = []
    for root_dir in (os.path.join(HERE, "src"), gen_dir):
        for dp, _, fns in os.walk(root_dir):
            for fn in sorted(fns):
                if fn.endswith(".java"):
                    java_files.append(os.path.join(dp, fn))

    run(
        [
            javac,
            "--release",
            JAVA_RELEASE,
            "-encoding",
            "UTF-8",
            "-Xlint:all,-options",
            "-Werror",
            "-classpath",
            android_jar,
            "-d",
            classes_dir,
            *java_files,
        ],
        env,
    )

    # One input keeps d8.bat below the Windows command-line limit in deep worktrees.
    classes_jar = os.path.join(obj_dir, "classes.jar")
    with zipfile.ZipFile(classes_jar, "w") as jar:
        for dp, dirs, fns in os.walk(classes_dir):
            dirs.sort()
            for fn in sorted(fns):
                if fn.endswith(".class"):
                    path = os.path.join(dp, fn)
                    jar.write(path, os.path.relpath(path, classes_dir))

    run([d8, "--min-api", MIN_SDK, "--lib", android_jar, "--output", dex_dir, classes_jar], env)

    dex_path = os.path.join(dex_dir, "classes.dex")
    with zipfile.ZipFile(unaligned, "a", compression=zipfile.ZIP_DEFLATED) as zf:
        dex_info = zipfile.ZipInfo("classes.dex", web_shell.ZIP_TIME)
        dex_info.external_attr = 0o644 << 16
        with open(dex_path, "rb") as dex_file:
            zf.writestr(dex_info, dex_file.read(), compress_type=zipfile.ZIP_DEFLATED)
        try:
            packed = web_shell.add_to_apk(zf, Path(HERE).parents[1] / "web")
        except (OSError, ValueError) as exc:
            raise Stop(f"Cannot pack the dashboard: {exc}") from exc
    print(f"PACKED web-shell files={packed}")

    aligned_tmp = os.path.join(obj_dir, "aligned.apk")
    run([zipalign, "-p", "-f", "4", unaligned, aligned_tmp], env)

    if args.unsigned:
        os.replace(aligned_tmp, aligned)
        print(f"BUILT {aligned} size={os.path.getsize(aligned)} sha256={sha256_file(aligned)}")
        return 0

    assert signing_cfg is not None and apksigner is not None
    sign_env = env.copy()
    sign_env["FW_APKSIGNER_KS_PASS"] = signing_cfg["storePassword"]
    sign_env["FW_APKSIGNER_KEY_PASS"] = signing_cfg["keyPassword"]

    signed_tmp = os.path.join(obj_dir, "signed.apk")
    signed_out = os.path.join(build_dir, APK_NAME)
    run(
        [
            apksigner,
            "sign",
            "--ks",
            signing_cfg["storeFile"],
            "--ks-key-alias",
            signing_cfg["keyAlias"],
            "--ks-pass",
            "env:FW_APKSIGNER_KS_PASS",
            "--key-pass",
            "env:FW_APKSIGNER_KEY_PASS",
            "--v4-signing-enabled",
            "false",
            "--out",
            signed_tmp,
            aligned_tmp,
        ],
        sign_env,
    )
    run([apksigner, "verify", "--verbose", signed_tmp], env)
    os.replace(signed_tmp, signed_out)
    digest = sha256_file(signed_out)
    size = os.path.getsize(signed_out)
    manifest_out = write_release_manifest(build_dir, APK_NAME, digest, size)
    print(f"BUILT {signed_out} size={size} sha256={digest} manifest={manifest_out}")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except Stop as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        raise SystemExit(1)
