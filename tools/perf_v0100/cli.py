"""Run from repo root with python -B -m tools.perf_v0100.cli or -I -B tools/perf_v0100/cli.py."""
import argparse
import hashlib
from http.client import HTTPException
import json
import os
from pathlib import Path
import subprocess
import sys

if not __package__:
    sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

from tools.perf_v0100 import control_apk, daemon_probe, paired_stats


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    stats = commands.add_parser("stats", description=(
        'JSON example with samples in pair order: {"baseline":[3,4],"candidate":[2,3],'
        '"required":["phone/cold"],"cells":{"phone/cold":{"status":"PASS","throttled":false}}}'))
    stats.add_argument("input", type=Path)
    probe = commands.add_parser("probe-daemon")
    probe.add_argument("--port", type=int, default=39280)
    probe.add_argument("--role", required=True, choices=("dev", "isolated-primary", "prod"))
    probe.add_argument("--count", type=int, default=50)
    probe.add_argument("--use-token-env", action="store_true", help="read ORBIS_PROBE_TOKEN")
    build = commands.add_parser("build-control-apk")
    build.add_argument("output", type=Path)
    build.add_argument("--java-home")
    measure = commands.add_parser("measure-control-apk", help="measure running control by serial")
    measure.add_argument("--serial", required=True)
    for cmd in (build, measure):
        cmd.add_argument("--sdk")
    args = parser.parse_args(argv)
    try:
        if args.command == "stats":
            raw = args.input.read_bytes()
            result = paired_stats.summarize(json.loads(raw))
            result["input_sha256"] = hashlib.sha256(raw).hexdigest()
        elif args.command == "probe-daemon":
            token = os.environ["ORBIS_PROBE_TOKEN"] if args.use_token_env else None
            result = daemon_probe.probe(args.port, args.role, args.count, token)
        elif args.command == "build-control-apk":
            result = control_apk.build(args.output, args.sdk, args.java_home)
        else:
            result = control_apk.measure(args.serial, args.sdk)
        failed = result.get("matrix", {}).get("status") == "FAIL"
    except (control_apk.sdk_tools.Stop, OSError, ValueError, LookupError, TypeError, ArithmeticError,
            HTTPException, subprocess.SubprocessError) as exc:
        failed = True
        result = {"status": "FAIL", "error": str(exc)}
    print(json.dumps({"result": result, "sha256": paired_stats.digest(result)}, sort_keys=True))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
