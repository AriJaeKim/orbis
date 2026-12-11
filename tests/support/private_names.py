"""Leak checks for private project names that the public source must never contain.

The names themselves would leak if a test spelled them out, so each one is kept only as the SHA-256 of its
lowercase spelling. A text mentions a name when any run of letters and digits in it contains that spelling,
in any case (so a longer word or a hyphenated slug built on the name is caught too).
"""
import hashlib
import re

# SHA-256 of each lowercase private name -> its length in characters.
PRIVATE_NAME_DIGESTS = {
    '576c3d82adb5469734c9c976b7b4b5a3005751cc536ad33d8a42091df11a0439': 9,
}
_WORD = re.compile(r'[a-z0-9]+')


def _digest(text):
    return hashlib.sha256(text.encode('utf-8')).hexdigest()


def mentions_private_name(text, digests=None):
    """True when text contains any private name from digests (PRIVATE_NAME_DIGESTS by default)."""
    digests = PRIVATE_NAME_DIGESTS if digests is None else digests
    lengths = set(digests.values())
    seen = set()
    for word in _WORD.findall(text.lower()):
        if word in seen:
            continue
        seen.add(word)
        for size in lengths:
            for start in range(len(word) - size + 1):
                if _digest(word[start:start + size]) in digests:
                    return True
    return False
