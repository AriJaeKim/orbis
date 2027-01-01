"""Paired differences are candidate minus baseline, in original pair order."""
import hashlib
import json
import math
import random
from pathlib import Path
from statistics import fmean

from tools import rust_live_cutover_smoke as runner
from tools.bench_xmemory_decisions import percentile

BOOTSTRAP_DRAWS = 10000


def digest(value):
    raw = json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False)
    return hashlib.sha256(raw.encode()).hexdigest()


def schedule(count):
    if type(count) is not int or count < 1:
        raise ValueError("positive pair count required")
    return ["BC" if i % 2 == 0 else "CB" for i in range(count)]


def percentiles(values):
    if not values or any(type(x) not in (float, int) or not math.isfinite(x) for x in values):
        raise ValueError("expected finite numeric samples")
    return {f"p{p}": percentile(values, p / 100) for p in (50, 95, 99)}


def paired_ci95(baseline, candidate):
    """Percentile bootstrap of the paired mean delta, with fixed seed."""
    if len(baseline) != len(candidate) or len(baseline) < 2:
        raise ValueError("need at least two complete pairs")
    delta = [c - b for b, c in zip(baseline, candidate)]
    rng = random.Random(0)
    means = [fmean(rng.choices(delta, k=len(delta))) for _ in range(BOOTSTRAP_DRAWS)]
    return [percentile(means, p) for p in (0.025, 0.975)]


# Metric -> statistic, inclusive ceiling (unless in STRICT), minimum pairs.
# A matrix covers only its explicitly declared metrics. It is not a release sign-off.
GATES = {
    "api_ms": ("p95", 5, 50),
    "estop_ms": ("p95", 100, 100),
    "admission_ms": ("p99", 15, 100),
    "shutdown_s": ("max", 2, 50),
    "cpu_percent_one_core": ("max", .2, 5),
    "rss_bytes": ("max", 100_000_000, 5),
    "rss_mib_per_hour_after_2h": ("max", 1, 2),
    "rss_growth_percent_after_2h": ("max", 5, 2),
    "apk_memory_bytes": ("max", 30_000_000, 50),
    "apk_cold_ms": ("p95", 100, 50),
    "webview_processes": ("max", 0, 50),
    "wakeups_per_min": ("max", 0, 2),
    "static_requests": ("max", 6, 50),
    "raw_bytes": ("max", 420 * 1024, 50),
    "web_cold_ms": ("p95_ratio_ci95_upper", .60, 50),
    "warm_deferred_ms": ("p95", 200, 50),
    "web_idle_energy": ("p95_ratio_ci95_upper", .65, 50),
    "paint_wifi_ms": ("p95", 150, 50),
    "paint_constrained_ms": ("p95", 350, 50),
    "recovery_s": ("max", 2, 100),
    "scalar_tick_bytes": ("p95", 32, 50),
}
STRICT = {"api_ms", "apk_memory_bytes", "apk_cold_ms"}


def ratio_ci95(b, c):
    if len(b) != len(c) or len(b) < 2:
        raise ValueError("need complete pairs")
    rng = random.Random(0)
    ratios = []
    for _ in range(BOOTSTRAP_DRAWS):
        indices = rng.choices(range(len(b)), k=len(b))
        denominator = percentile([b[i] for i in indices], .95)
        if denominator <= 0:
            return None  # Ratio undefined, e.g. zero baseline wakeups.
        ratios.append(percentile([c[i] for i in indices], .95) / denominator)
    return [percentile(ratios, p) for p in (.025, .975)]


def summarize(data):
    b, c = data["baseline"], data["candidate"]
    if (not isinstance(b, list) or not isinstance(c, list) or len(b) != len(c)
            or len(b) < 2 or data.get("order") != schedule(len(b))):
        raise ValueError("expected complete alternating BC/CB pairs and recorded order")
    baseline, candidate = percentiles(b), percentiles(c)
    ratio = candidate["p95"] / baseline["p95"] if baseline["p95"] > 0 else None
    return {"baseline": baseline, "candidate": candidate, "order": data["order"],
            "mean_delta_ci95": paired_ci95(b, c), "p95_ratio": ratio,
            "p95_ratio_ci95": ratio_ci95(b, c), "samples_sha256": digest([b, c, data["order"]])}


def evaluate(samples, metric):
    result = summarize(samples)
    stat, ceiling, minimum = GATES[metric]
    if stat == "p95_ratio_ci95_upper":
        bounds = result["p95_ratio_ci95"]
        value = bounds[1] if bounds is not None else None
    elif stat == "max":
        value = max(samples["candidate"])
    else:
        value = result["candidate"][stat]
    passed = (samples.get("throttled") is False and len(samples["order"]) >= minimum
              and value is not None and (value < ceiling if metric in STRICT else value <= ceiling))
    if metric not in ("rss_mib_per_hour_after_2h", "rss_growth_percent_after_2h"):
        passed &= min(samples["baseline"] + samples["candidate"]) >= 0
    if metric in ("rss_bytes", "apk_memory_bytes", "raw_bytes", "static_requests"):
        passed &= min(samples["baseline"] + samples["candidate"]) > 0
    if metric == "scalar_tick_bytes":
        passed &= min(samples["candidate"]) >= 8 and max(samples["candidate"]) <= 32
    return {**result, "metric": metric, "statistic": stat, "value": value,
            "status": "PASS" if passed else "FAIL", "minimum_pairs": minimum}


def read_samples(root, cell):
    path = (root / cell["file"]).resolve(strict=True)
    if not path.is_relative_to(root.resolve()) or not path.is_file():
        raise ValueError("expected local sample file")
    raw = path.read_bytes()
    if hashlib.sha256(raw).hexdigest() != cell["sha256"]:
        raise ValueError("sample hash mismatch")
    data = json.loads(raw)
    if "result" in data:
        if digest(data["result"]) != data["sha256"]:
            raise ValueError("invalid receipt")
        data = data["result"]["samples"]
    if not isinstance(data, dict):
        raise ValueError("expected sample object")
    return data


def evaluate_matrix(required, cells, root=Path(".")):
    if (not isinstance(required, list) or not required
            or any(not isinstance(k, str) or not k.strip() for k in required)
            or len(set(required)) != len(required) or not isinstance(cells, dict)):
        return {"status": "FAIL", "cells": {}}
    details = {}
    for key in required:
        try:
            cell = cells[key]
            if not isinstance(cell, dict) or cell.get("throttled") is not False:
                raise ValueError("missing or throttled cell")
            samples = read_samples(root, cell)
            if samples["cell"] != key or samples["metric"] != cell["metric"]:
                raise ValueError("sample cell or metric mismatch")
            details[key] = evaluate(samples, cell["metric"])
        except (OSError, ValueError, TypeError, LookupError, ArithmeticError) as exc:
            details[key] = {"status": "FAIL", "error": str(exc)}
    verdicts = {k: v["status"] for k, v in details.items()}
    return {"status": "PASS" if all(v == "PASS" for v in verdicts.values()) else "FAIL",
            "cells": verdicts, "details": details, "ignored": sorted(set(cells) - set(required))}


def run_pairs(baseline, candidate, count, cell, metric, timeout):
    if count < 2 or not cell.strip() or not 0 < timeout <= 172800:
        raise ValueError("invalid pair settings")
    commands = {"B": json.loads(baseline), "C": json.loads(candidate)}
    for argv in commands.values():
        if not isinstance(argv, list) or not argv or not all(isinstance(s, str) and s for s in argv):
            raise ValueError("expected JSON argv arrays")
    samples = {"cell": cell, "metric": metric, "order": [], "baseline": [], "candidate": [],
               "throttled": False, "receipts_sha256": []}
    for pair in schedule(count):
        actual = ""
        for side in pair:
            code, stdout = runner._run(commands[side], b"", None, Path.cwd(), timeout_s=timeout)
            if code:
                raise ValueError(f"measurement {side} exited {code}")
            observation = json.loads(stdout)
            if not isinstance(observation, dict) or type(observation.get("throttled")) is not bool:
                raise ValueError("measurement must declare throttling")
            value = observation["value"]
            percentiles([value])
            samples["throttled"] |= observation["throttled"]
            samples["baseline" if side == "B" else "candidate"].append(value)
            samples["receipts_sha256"].append(hashlib.sha256(stdout).hexdigest())
            actual += side
        samples["order"].append(actual)
    return {"samples": samples, **evaluate(samples, metric)}
