"""Line-level budgets, enforced independently for each capped file."""
import base64
import binascii
from collections import defaultdict
from difflib import SequenceMatcher
import re

from .constants import require
from .git_io import decode, git

MAX_HUNK_PAIR_LINES = 200
MAX_HUNK_CHAR_WORK = 2_000_000
SIMILARITY = 0.5
PREFIX = 80
LEGACY = 160
MAX_LINE = 200
MIN_SAMPLE = 10
MAX_MEAN = 90
IMAGE = re.compile(r"data:image/[a-zA-Z0-9.+-]+;base64,([A-Za-z0-9+/=]+)")
URL = re.compile(r"""(?<![\w/])https://[^\s"'\x60<>)]+""")
SVG = re.compile(r"""(<path\b[^>]*?\sd=)(["'])([Mm][MmLlHhVvCcSsQqTtAaZz0-9.,+\sEe-]+)\2""")
HUNK = re.compile(rb"@@ -\d+(?:,(\d+))? \+\d+(?:,(\d+))? @@")


def image(match):
    try:
        base64.b64decode(match[1], validate=True)
    except binascii.Error:
        return match[0]
    return ""


def measured(line):
    line = SVG.sub(r"\1\2\2", line.rstrip("\r"))
    return URL.sub("", IMAGE.sub(image, line))


def unpaired(old, new):
    hunk_size = len(old) + len(new)
    old = [s for s in old if len(s) > LEGACY]
    if not old:
        yield from new
        return
    work = sum(map(len, old)) * sum(map(len, new))
    if hunk_size > MAX_HUNK_PAIR_LINES or work > MAX_HUNK_CHAR_WORK:
        prefixes = defaultdict(list)
        for s in old:
            prefixes[s.strip()[:PREFIX]].append(len(s))
        for s in new:
            lengths = prefixes[s.strip()[:PREFIX]]
            if lengths and len(s) <= lengths[-1]:
                lengths.pop()
            else:
                yield s
        return
    for s in new:
        candidates = ((SequenceMatcher(None, prev, s, autojunk=False).ratio(), i)
                      for i, prev in enumerate(old) if len(prev) >= len(s))
        score, index = max(candidates, default=(0, None))
        if score >= SIMILARITY:
            old.pop(index)
        else:
            yield s


def hunks(base, tree, old, new):
    diff = git("--literal-pathspecs", "diff", "-M", "--text", "--no-ext-diff", "--no-textconv",
               "--no-color", "-U0", base.oid, tree.oid, "--", *sorted({old, new}), env=tree.env)
    removed, added = [], []
    expected = None
    for line in diff.split(b"\n"):
        if match := HUNK.match(line):
            if expected:
                require((len(removed), len(added)) == expected, f"{new}: malformed diff")
                yield removed, added
            expected = tuple(int(n or 1) for n in match.groups())
            removed, added = [], []
        elif expected and line.startswith((b"+", b"-")):
            target = added if line.startswith(b"+") else removed
            target.append(measured(decode(line[1:].removesuffix(b"\r"))))
    require(expected == (len(removed), len(added)), f"{new}: missing or malformed diff")
    yield removed, added


def enforce(name, lines, allowlist=()):
    total = sample = 0
    for line in lines:
        require(len(line) <= MAX_LINE or name in allowlist, f"{name}: {len(line)} chars")
        if line.strip():
            total += len(line)
            sample += 1
    require(sample < MIN_SAMPLE or total <= MAX_MEAN * sample,
            f"{name}: average over {MAX_MEAN} characters on {sample} nonblank lines")


def compare(base, candidate, renames, other=None):
    """For releases, other is the main parent and its candidate-to-main rename map."""
    for name in candidate.tree.entries:
        old = renames.get(name, name)
        capped = name in candidate.caps
        require(capped or old not in base.caps, f"{name}: moved capped source to excluded")
        if not capped:
            continue
        blob = candidate.tree.blobs[name]
        changed = base.tree.blobs.get(old) != blob
        whole = old not in base.caps
        if other:
            main, origins = other
            origin = origins.get(name, name)
            whole |= origin not in main.caps and (origin in main.tree.entries or changed)
        if whole:
            lines = map(measured, decode(blob).split("\n"))
        elif changed:
            pairs = hunks(base.tree, candidate.tree, old, name)
            lines = (line for before, after in pairs for line in unpaired(before, after))
        else:
            continue
        enforce(name, lines, candidate.policy["long_line_allowlist"])
