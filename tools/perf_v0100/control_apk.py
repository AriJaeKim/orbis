"""Generate an unsigned API 26+ control. Measure an already running control only."""
import hashlib
import os
from pathlib import Path
import re
import tempfile
import time
import zipfile

from android import build_apk as sdk_tools

PACKAGE = "org.orbis.emptycontrol"
IDLE_POLL_S = 5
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


def parse_meminfo(text, status=None):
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
    elif not rss and status is not None:
        matches = re.findall(r"(?m)^VmRSS:[ \t]+(\d+)[ \t]+kB[ \t]*\r?$", status)
        if len(matches) != 1:
            raise ValueError("expected one VmRSS")
        rss_kib = int(matches[0])
    else:
        raise ValueError("missing or ambiguous total RSS")
    if not rss_kib or not values[0]:
        raise ValueError("invalid process totals")
    return {"rss_kib": rss_kib, "pss_kib": values[0], "private_dirty_kib": values[1]}


def d3_metric(rss_kib):
    if type(rss_kib) is not int or rss_kib <= 0:
        raise ValueError("positive control RSS required")
    return "PSS" if rss_kib * 1024 > LIMIT_BYTES else "RSS"


def device(serial, sdk):
    adb = tool(Path(sdk_tools.sdk_root(sdk)) / "platform-tools", "adb")

    def shell(*args):
        return sdk_tools.run([adb, "-s", serial, "shell", *args], os.environ.copy())

    return shell


def pid_of(shell, package):
    pid = shell("pidof", package).strip()
    if not re.fullmatch(r"[1-9][0-9]*", pid):
        raise ValueError("expected a single running process")
    return pid


def memory(shell, package):
    text = shell("dumpsys", "meminfo", package)
    source = "dumpsys meminfo"
    try:
        totals = parse_meminfo(text)
    except ValueError:
        if "TOTAL RSS:" in text:
            raise
        pid = pid_of(shell, package)
        source = f"/proc/{pid}/status:VmRSS"
        totals = parse_meminfo(text, shell("cat", f"/proc/{pid}/status"))
        if pid_of(shell, package) != pid:
            raise ValueError("process changed during VmRSS read")
    return {**totals, "rss_source": source,
            "meminfo_text_sha256": hashlib.sha256(text.encode()).hexdigest()}


def measure(serial, sdk=None):
    totals = memory(device(serial, sdk), PACKAGE)
    return {"serial": serial, "package": PACKAGE, **totals,
            "metric": d3_metric(totals["rss_kib"]), "limit_bytes_exclusive": LIMIT_BYTES}


def webviews(text, package):
    # Dedicated test device. Count even unowned renderers conservatively.
    names = [row.split()[-1] for row in text.splitlines() if row.strip()]
    if package not in names:
        raise ValueError("missing candidate in process list")
    return sum("webview" in name.lower() or ":sandboxed_process" in name.lower()
               for name in names)


def section(text, header):
    lines = text.expandtabs().splitlines()
    starts = [i for i, line in enumerate(lines) if line.strip() == header]
    if len(starts) != 1:
        return None
    start = starts[0]
    indent = len(lines[start]) - len(lines[start].lstrip())
    rows = []
    for line in lines[start + 1:]:
        if not line.strip():
            continue
        if len(line) - len(line.lstrip()) <= indent:
            break
        rows.append(line.strip())
    return rows


def alarm_count(text, package):
    lines = text.splitlines()
    starts = [i for i, line in enumerate(lines) if line.strip() == "Alarm Stats:"]
    if len(starts) != 1:
        return None
    # AOSP prints package totals at the same indentation as the section title.
    duration = r"(?:0|[+-](?:\d+(?:d|h|ms|m|s))+)"
    aggregate = re.compile(
        rf"^\s*(?:\*ACTIVE\* )?\S+[:/](?P<pkg>[^\s:]+)\s+{duration} running,\s*(\d+)\s+wakeups:"
    )
    package_header = re.compile(r"^(\s*)(?:\*ACTIVE\* )?\S+[:/](?P<pkg>[^\s:]+):$")
    title = lines[starts[0]]
    title_indent = len(title) - len(title.lstrip())
    seen = False
    count = None
    for index in range(starts[0] + 1, len(lines)):
        line = lines[index].rstrip()
        header = package_header.fullmatch(line)
        if header:
            total = lines[index + 1] if index + 1 < len(lines) else ""
            if len(total) - len(total.lstrip()) > len(header[1]) and re.match(
                rf"\s*{duration} running,\s*\d+\s+wakeups:", total
            ):
                line = line[:-1] + " " + total.lstrip()
            elif header["pkg"] == package:
                return None
        match = aggregate.match(line)
        if match:
            seen = True
            if match["pkg"] == package:
                if count is not None:
                    return None
                count = int(match[2])
        elif re.match(rf"\s*(?:\*ACTIVE\* )?[^\s:/]+[:/]{re.escape(package)}(?=[\s:]|$)", line):
            return None
        elif len(line) - len(line.lstrip()) <= title_indent and re.fullmatch(r"[^:]+:", line.strip()):
            break
    return (count or 0) if seen else None


def battery_count(text, package):
    rows = section(text, f"Apk {package}:")
    if rows is None:
        return None
    total = 0
    for row in rows:
        if row.startswith("Wakeup alarm"):
            match = re.match(r"Wakeup alarm .+: (\d+) times\b", row)
            if not match:
                return None
            total += int(match[1])
    return total


def wakeups(shell, package):
    alarm = shell("dumpsys", "alarm")
    battery = shell("dumpsys", "batterystats", package)
    return {"alarm": alarm_count(alarm, package), "batterystats": battery_count(battery, package)}


def candidate(serial, package, sdk=None, idle_s=0, control=None):
    if not re.fullmatch(r"[A-Za-z]\w*(?:\.[A-Za-z]\w*)+", package, re.ASCII) or idle_s < 0:
        raise ValueError("invalid package or idle interval")
    shell = device(serial, sdk)
    pid = pid_of(shell, package)
    totals = memory(shell, package)
    count = webviews(shell("ps", "-A", "-o", "NAME"), package)
    if pid_of(shell, package) != pid:
        raise ValueError("candidate restarted")
    metric = "RSS"
    if control is not None:
        if control["package"] != PACKAGE or control["serial"] != serial:
            raise ValueError("control device or package mismatch")
        metric = d3_metric(control["rss_kib"])
    start = wakeups(shell, package)
    end, rate = None, None
    if idle_s:
        started = time.monotonic()
        for offset in range(0, idle_s, IDLE_POLL_S):
            target = min(offset + IDLE_POLL_S, idle_s)
            time.sleep(max(0, started + target - time.monotonic()))
            if target == idle_s:
                end = wakeups(shell, package)
            count = max(count, webviews(shell("ps", "-A", "-o", "NAME"), package))
            if pid_of(shell, package) != pid:
                raise ValueError("candidate restarted during idle measurement")
        changes = [end[k] - v for k, v in start.items() if v is not None and end[k] is not None]
        if changes and min(changes) >= 0:
            rate = max(changes) * 60 / idle_s
    failed = (count != 0 or totals[metric.lower() + "_kib"] * 1024 >= LIMIT_BYTES
              or (rate is not None and rate > 0) or all(v is None for v in start.values())
              or (idle_s > 0 and rate is None))
    return {"serial": serial, "package": package, "metric": metric, **totals,
            "webview_processes": count, "webview_ram_bytes": None if count else 0,
            "wakeups": start, "wakeups_end": end, "idle_s": idle_s,
            "wakeups_per_min": rate, "status": "FAIL" if failed else (
                "PASS" if idle_s >= 3600 else "MEASURED")}
