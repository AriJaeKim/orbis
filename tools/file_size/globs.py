"""Repository-relative globs. Only a complete ** segment spans directories."""
import re
from functools import lru_cache
from posixpath import basename, join, normpath


def path(*parts):
    return normpath(join(*parts).replace("\\", "/"))


@lru_cache(maxsize=1024)
def compile_glob(pattern):
    parts = pattern.split("/")
    result = ""
    for segment in parts[:-1]:
        if segment == "**":
            result += "(?:[^/]+/)*"
        else:
            result += re.escape(segment).replace(r"\*", "[^/]*") + "/"
    result += ".*" if parts[-1] == "**" else re.escape(parts[-1]).replace(r"\*", "[^/]*")
    return re.compile(result, re.DOTALL)


def matches(name, pattern):
    return bool(compile_glob(pattern).fullmatch(name if "/" in pattern else basename(name)))


def any_match(name, patterns):
    return any(matches(name, glob) for glob in patterns)
