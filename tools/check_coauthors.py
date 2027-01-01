"""Reject unapproved GitHub noreply co-authors in commits introduced by a PR."""
import argparse
import re
import subprocess
import sys

FOUNDER = "213836805+arijaekim@users.noreply.github.com"
GITHUB_EMAIL = re.compile(r"<\s*([^<>\s]+@users\.noreply\.github\.com)\s*>", re.I)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-sha", required=True)
    parser.add_argument("--head-sha", required=True)
    args = parser.parse_args()
    # Git parses the trailer block, including folded and repeated keys.
    log = subprocess.check_output([
        "git", "log", "-z", "--no-show-signature",
        "--format=%H%x00%(trailers:key=Co-authored-by,valueonly,unfold)",
        "--end-of-options", f"{args.base_sha}..{args.head_sha}", "--",
    ], timeout=30).decode("utf-8", errors="replace")
    fields = iter(log.split("\0"))
    failed = False
    for sha, trailers in zip(fields, fields):
        if any(email.lower() != FOUNDER for email in GITHUB_EMAIL.findall(trailers)):
            print(f"{sha}: unapproved GitHub noreply Co-authored-by trailer. "
                  "Use a real co-author email or omit the trailer.", file=sys.stderr)
            failed = True
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
