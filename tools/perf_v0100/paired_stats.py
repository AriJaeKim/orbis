"""Paired differences are candidate minus baseline, in original pair order."""
import hashlib
import json
import math
import random
from statistics import fmean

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


def evaluate_matrix(required, cells):
    """An explicit UNTESTED is retained for diagnosis but never clears a gate."""
    if (not isinstance(required, list) or not required
            or any(not isinstance(k, str) or not k.strip() for k in required)
            or len(set(required)) != len(required) or not isinstance(cells, dict)):
        return {"status": "FAIL", "cells": {}}
    verdicts = {}
    for key in set(required).union(cells):
        cell = cells.get(key)
        status = "FAIL"
        if isinstance(cell, dict) and key in required and cell.get("throttled") is False:
            if cell.get("status") in ("PASS", "UNTESTED"):
                status = cell["status"]
        verdicts[key] = status
    return {"status": "PASS" if all(v == "PASS" for v in verdicts.values()) else "FAIL",
            "cells": verdicts}


def summarize(data):
    b, c = data["baseline"], data["candidate"]
    return {"baseline": percentiles(b), "candidate": percentiles(c),
            "schedule": schedule(len(b)), "mean_delta_ci95": paired_ci95(b, c),
            "samples_sha256": digest([b, c]),
            "matrix": evaluate_matrix(data.get("required"), data.get("cells"))}
