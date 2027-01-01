"""Run with python -I -B tools/perf_v0100/cli.py. See README.md for evidence formats."""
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

from tools.perf_v0100 import control_apk, daemon_gates, daemon_probe, fixture, paired_stats, web_boot


def arguments(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    stats = commands.add_parser("stats")
    stats.add_argument("input", type=Path)
    pairs = commands.add_parser("paired-run")
    for side in ("baseline", "candidate"):
        pairs.add_argument("--" + side, required=True, help="JSON argv for one measurement")
    pairs.add_argument("--cell", required=True)
    pairs.add_argument("--metric", required=True, choices=sorted(paired_stats.GATES))
    pairs.add_argument("--count", type=int, default=50)
    pairs.add_argument("--timeout-s", type=float, default=120)
    seed = commands.add_parser("load-fixture")
    seed.add_argument("--target", type=Path, help="new orbis-perf-* root under system temp")
    probe = commands.add_parser("probe-daemon")
    probe.add_argument("--count", type=int, default=50)
    probe.add_argument("--warmup", type=int, default=0)
    probe.add_argument("--keep-alive", action="store_true")
    probe.add_argument("--use-token-env", action="store_true", help="read ORBIS_PROBE_TOKEN")
    sample = commands.add_parser("sample-daemon")
    sample.add_argument("--pid", type=int)
    sample.add_argument("--interval-s", type=float, default=10)
    sample.add_argument("--duration-s", type=float, default=daemon_gates.SOAK_S)
    estop = commands.add_parser("estop-saturate")
    estop.add_argument("--count", type=int, default=100)
    stop = commands.add_parser("shutdown-latency")
    stop.add_argument("--exe", type=Path, required=True)
    for cmd in (probe, sample):
        cmd.add_argument("--role", required=cmd is probe, choices=("dev", "iso", "isolated-primary", "prod"))
    for cmd in (probe, sample, estop, stop):
        cmd.add_argument("--port", type=int, required=cmd in (estop, stop))
        cmd.add_argument("--state-dir", type=Path, help="iso fixture, or set ORBIS_PERF_STATE_DIR")
    build = commands.add_parser("build-control-apk")
    build.add_argument("output", type=Path)
    build.add_argument("--java-home")
    control = commands.add_parser("measure-control-apk")
    apk = commands.add_parser("measure-apk")
    apk.add_argument("--package", required=True)
    apk.add_argument("--control", type=Path, help="same-device measure-control-apk receipt")
    apk.add_argument("--idle-s", type=int, default=0)
    for cmd in (control, apk):
        cmd.add_argument("--serial", required=True)
    for cmd in (build, control, apk):
        cmd.add_argument("--sdk")
    web = commands.add_parser("web-boot-measure")
    web.add_argument("--url", required=True)
    web.add_argument("--driver-port", type=int, default=9515)
    web.add_argument("--settle-s", type=float, default=1)
    for cmd in commands.choices.values():
        cmd.add_argument("--out", type=Path, help="new UTF-8 JSON receipt file")
    return parser.parse_args(argv)


def run(args):
    match args.command:
        case "stats":
            raw = args.input.read_bytes()
            data = json.loads(raw)
            result = {"input_sha256": hashlib.sha256(raw).hexdigest()}
            if not isinstance(data, dict):
                raise ValueError("expected matrix object")
            if "baseline" in data or "candidate" in data:
                try:
                    result.update(paired_stats.summarize(data))
                except (ValueError, KeyError) as exc:
                    return {**result, "status": "FAIL", "error": str(exc)}
            matrix = paired_stats.evaluate_matrix(data.get("required"), data.get("cells"), args.input.parent)
            return {**result, "matrix": matrix, "status": matrix["status"]}
        case "paired-run":
            return paired_stats.run_pairs(args.baseline, args.candidate, args.count, args.cell,
                                          args.metric, args.timeout_s)
        case "load-fixture":
            return fixture.install(args.target)
        case "probe-daemon":
            token = os.environ["ORBIS_PROBE_TOKEN"] if args.use_token_env else None
            return daemon_probe.probe(args.port, args.role, args.count, token, args.state_dir,
                                      args.warmup, args.keep_alive)
        case "sample-daemon":
            return daemon_gates.sample(args.pid, args.port, args.interval_s, args.duration_s,
                                       args.role, args.state_dir)
        case "estop-saturate":
            return daemon_gates.estop(args.port, args.count, args.state_dir)
        case "shutdown-latency":
            return daemon_gates.shutdown(args.exe, args.port, args.state_dir)
        case "build-control-apk":
            return control_apk.build(args.output, args.sdk, args.java_home)
        case "measure-control-apk":
            return control_apk.measure(args.serial, args.sdk)
        case "measure-apk":
            control = None
            if args.control:
                receipt = json.loads(args.control.read_bytes())
                control = receipt["result"]
                if paired_stats.digest(control) != receipt["sha256"]:
                    raise ValueError("control hash mismatch")
            return control_apk.candidate(args.serial, args.package, args.sdk, args.idle_s, control)
        case "web-boot-measure":
            return web_boot.measure(args.url, args.driver_port, args.settle_s)


def main(argv=None):
    args = arguments(argv)
    try:
        output = args.out.open("xb") if args.out else None
    except OSError as exc:
        print(exc, file=sys.stderr)
        return 1
    try:
        try:
            result = run(args)
            checksum = paired_stats.digest(result)
        except (control_apk.sdk_tools.Stop, OSError, ValueError, LookupError, TypeError,
                ArithmeticError, HTTPException, subprocess.SubprocessError) as exc:
            result = {"status": "FAIL", "error": str(exc)}
            checksum = paired_stats.digest(result)
        raw = json.dumps({"result": result, "sha256": checksum}, sort_keys=True)
        if output:
            output.write((raw + "\n").encode("utf-8"))
        print(raw)
        return int(result.get("status") == "FAIL")
    finally:
        if output:
            output.close()


if __name__ == "__main__":
    sys.exit(main())
