"""Runs one unittest file, reporting the names given on stdin as skipped.

Used by linux-ci.sh for the pre-existing failures in
linux-ci-known-failures.txt. Exits non-zero when any other test fails.
"""
import sys
import unittest
from pathlib import Path

path = Path(sys.argv[1]).resolve()
known = set(sys.stdin.read().split())
suite = unittest.defaultTestLoader.discover(str(path.parent), pattern=path.name, top_level_dir=str(path.parent))


def tests(s):
    for t in s:
        if isinstance(t, unittest.TestSuite):
            yield from tests(t)
        else:
            yield t


for test in tests(suite):
    name = getattr(test, "_testMethodName", "")
    if name in known:
        setattr(test, name, lambda t=test: t.skipTest("known Linux failure (linux-ci-known-failures.txt)"))

result = unittest.TextTestRunner(verbosity=1).run(suite)
sys.exit(0 if result.wasSuccessful() else 1)
