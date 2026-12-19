"""Run Windows smoke in isolated interpreters, keeping unittest fixtures together."""
import hashlib
import os
import subprocess
import sys
import unittest


def split(suite):
    # Store registry runs workspace Clippy. Balance the rest by case count,
    # keeping each discovery group (module or package) intact.
    lanes = [unittest.TestSuite() for _ in range(3)]
    for group in sorted(suite, key=lambda item: item.countTestCases(), reverse=True):
        first = next(leaves(group), None)
        if first is not None and type(first).__module__ == "test_store_registry":
            lane = lanes[0]
        else:
            lane = min(lanes[1:], key=lambda item: item.countTestCases())
        lane.addTest(group)
    return lanes


def leaves(group):
    if isinstance(group, unittest.TestSuite):
        for child in group:
            yield from leaves(child)
    else:
        yield group


def main():
    suite = unittest.defaultTestLoader.discover("tests", pattern="test_*.py")
    lanes = split(suite)
    # Refuse a partial run if any interpreter discovers different tests.
    ids = [[test.id() for test in leaves(lane)] for lane in lanes]
    digest = hashlib.sha256(repr(ids).encode()).hexdigest()
    if sys.argv[1:] == ["--worker"]:
        if digest != os.environ["SMOKE_DIGEST"]:
            sys.exit("Windows smoke discovery changed between workers")
        result = unittest.TextTestRunner(verbosity=2).run(lanes[int(os.environ["SMOKE_LANE"])])
        return int(not result.wasSuccessful())
    if not suite.countTestCases():
        sys.exit("No Windows smoke tests found")
    print("Windows smoke cases per worker:", list(map(len, ids)), flush=True)
    children = [subprocess.Popen([sys.executable, "-I", "-B", "-X", "utf8",
                                  "tools/windows_smoke.py", "--worker"],
                                 env=dict(os.environ, SMOKE_LANE=str(i), SMOKE_DIGEST=digest))
                for i in range(len(lanes))]
    codes = [child.wait() for child in children]
    return int(any(codes))


if __name__ == "__main__":
    sys.exit(main())
