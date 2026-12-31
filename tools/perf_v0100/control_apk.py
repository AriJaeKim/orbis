"""Generate an unsigned API 26+ control. Measure an already running control only."""
import hashlib
import os
from pathlib import Path
import re
import tempfile
import zipfile

from android import build_apk as sdk_tools

PACKAGE = "org.orbis.emptycontrol"
LIMIT_BYTES = 30_000_000
MANIFEST = f"""<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="{PACKAGE}">
    <uses-sdk android:minSdkVersion="26" android:targetSdkVersion="35"/>
    <application android:theme="@android:style/Theme.Material.Light.NoActionBar">
        <activity android:name=".EmptyActivity" android:exported="true">
            <intent-filter>
                <action android:name="android.intent.action.MAIN"/>
                <category android:name="android.intent.category.LAUNCHER"/>
            </intent-filter>
        </activity>
    </application>
</manifest>"""


def tool(directory, name):
    return sdk_tools.find_tool(directory, name, (".exe", ".bat"))


def build(output, sdk=None, java_home=None):
    root = Path(sdk_tools.sdk_root(sdk))
    java = Path(sdk_tools.java_home(java_home))
    bt = root / "build-tools" / sdk_tools.BUILD_TOOLS
    jar = root / "platforms" / sdk_tools.PLATFORM / "android.jar"
    javac = tool(java / "bin", "javac")
    output = Path(output)
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)

        def run(*args):
            sdk_tools.run(list(args), dict(os.environ, JAVA_HOME=str(java)))

        (work / "AndroidManifest.xml").write_text(MANIFEST, encoding="utf8")
        (work / "EmptyActivity.java").write_text(
            f"package {PACKAGE}; public final class EmptyActivity extends android.app.Activity {{}}",
            encoding="utf8")
        base = work / "base.apk"
        aligned = work / "aligned.apk"
        run(tool(bt, "aapt2"), "link", "-I", jar, "--manifest", work / "AndroidManifest.xml",
            "-o", base)
        run(javac, "--release", "11", "-classpath", jar, "-d", work, work / "EmptyActivity.java")
        run(tool(bt, "d8"), "--min-api", "26", "--lib", jar, "--output", work,
            work / PACKAGE.replace(".", "/") / "EmptyActivity.class")
        with zipfile.ZipFile(base, "a") as apk:
            apk.write(work / "classes.dex", "classes.dex")
        align = tool(bt, "zipalign")
        run(align, "4", base, aligned)
        run(align, "-c", "4", aligned)
        raw = (work / "aligned.apk").read_bytes()
        with output.open("xb") as dest:
            dest.write(raw)
    return {"apk": str(output), "apk_sha256": hashlib.sha256(raw).hexdigest(),
            "package": PACKAGE, "signed": False}


def parse_meminfo(text):
    # Android's detailed table starts with Pss Total, Private Dirty. Only
    # newer versions include Rss Total. Never substitute heap size for RSS.
    rows = re.findall(r"(?m)^[ \t]*TOTAL[ \t]+(\d+(?:[ \t]+\d+)+)[ \t]*\r?$", text)
    if len(rows) != 1:
        raise ValueError("expected one process TOTAL row")
    values = list(map(int, rows[0].split()))
    header = re.search(r"(?im)^[ \t]*Pss\s+Private\s+Private([^\n]*)", text)
    rss = re.findall(r"\bTOTAL RSS:\s*(\d+)", text)
    if len(rss) == 1:
        rss_kib = int(rss[0])
    elif not rss and header and "Rss" in header.group().split():
        rss_kib = values[header.group().split().index("Rss")]
    else:
        raise ValueError("missing or ambiguous total RSS")
    if not rss_kib or not values[0]:
        raise ValueError("invalid process totals")
    return {"rss_kib": rss_kib, "pss_kib": values[0], "private_dirty_kib": values[1]}


def d3_metric(rss_kib):
    if type(rss_kib) is not int or rss_kib <= 0:
        raise ValueError("positive control RSS required")
    return "PSS" if rss_kib * 1024 > LIMIT_BYTES else "RSS"


def measure(serial, sdk=None):
    adb = tool(Path(sdk_tools.sdk_root(sdk)) / "platform-tools", "adb")
    text = sdk_tools.run([adb, "-s", serial, "shell", "dumpsys", "meminfo", PACKAGE], os.environ.copy())
    totals = parse_meminfo(text)
    return {"serial": serial, "package": PACKAGE, **totals,
            "metric": d3_metric(totals["rss_kib"]), "limit_bytes_exclusive": LIMIT_BYTES,
            "meminfo_text_sha256": hashlib.sha256(text.encode()).hexdigest()}
