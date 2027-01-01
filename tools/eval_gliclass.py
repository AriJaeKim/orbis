"""Evaluate production Auto routing on the checked-in synthetic corpus.

--self-test runs offline. --onnx requires trusted FW_DECISION_MODEL_DIR and
ORT_DYLIB_PATH and fails on no predictions, precision below 90%, or any leak.
Set FW_GLICLASS_MIN_MARGIN in [0, 1] to evaluate a different probability gap.
"""
import argparse
import os
from pathlib import Path
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--self-test", action="store_true")
    mode.add_argument("--onnx", action="store_true")
    args = parser.parse_args()
    env = os.environ.copy()
    env.pop("FW_EVAL_GLICLASS_ONNX", None)
    if args.onnx:
        if not env.get("FW_DECISION_MODEL_DIR") or not env.get("ORT_DYLIB_PATH"):
            parser.error("--onnx requires FW_DECISION_MODEL_DIR and ORT_DYLIB_PATH")
        env["FW_EVAL_GLICLASS_ONNX"] = "1"
    result = subprocess.run(
        ["cargo", "test", "--locked", "-p", "fw-daemon", "--lib",
         "auto_policy::tests::calibration::", "--", "--nocapture"],
        cwd=Path(__file__).resolve().parents[1] / "rust", env=env,
        stdout=subprocess.PIPE, text=True, check=False, timeout=300,
    )
    print(result.stdout, end="")
    return result.returncode or int("ONNX precision=" not in result.stdout)


if __name__ == "__main__":
    raise SystemExit(main())
