"""Pack the dashboard into the APK as assets/web-shell/ with a manifest of content hashes.

The files and hashes equal what a daemon built from the same source serves. The app uses a
packed file only when the daemon's GET /assets/manifest.json reports the same hash.
rust/crates/fw-daemon/src/web_host_routes/web_ui/ holds the daemon side: manifest.rs for the
manifest, asset_versions.rs for the ?v= rules. tests/fixtures/web_shell/ checks both.
"""
from __future__ import annotations

import hashlib
import json
import re
import struct
import zipfile
from pathlib import Path

SCHEMA_VERSION = 1
SHELL_PREFIX = "assets/web-shell/"
MANIFEST_NAME = "manifest.json"
VERSION_HEX_LEN = 16
# The daemon refuses to serve anything larger.
MAX_FILE_BYTES = 8 * 1024 * 1024
ASSET_SUFFIXES = (".js", ".css", ".svg", ".png", ".woff2", ".json", ".ico")
# A fixed time keeps two builds of the same source identical.
ZIP_TIME = (1980, 1, 1, 0, 0, 0)

_MASK = 0xFFFFFFFF
_IV = (
    0x6A09E667, 0xBB67AE85, 0x3C6EF372, 0xA54FF53A,
    0x510E527F, 0x9B05688C, 0x1F83D9AB, 0x5BE0CD19,
)
_PERMUTATION = (2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8)
_LANES = (
    (0, 4, 8, 12), (1, 5, 9, 13), (2, 6, 10, 14), (3, 7, 11, 15),
    (0, 5, 10, 15), (1, 6, 11, 12), (2, 7, 8, 13), (3, 4, 9, 14),
)
_CHUNK_START, _CHUNK_END, _PARENT, _ROOT = 1, 2, 4, 8
_BLOCK_BYTES, _CHUNK_BYTES, _ROUNDS = 64, 1024, 7


def _schedule() -> tuple[tuple[int, ...], ...]:
    order = tuple(range(16))
    rounds = []
    for _ in range(_ROUNDS):
        rounds.append(tuple(
            (*lane, order[2 * i], order[2 * i + 1]) for i, lane in enumerate(_LANES)))
        order = tuple(order[i] for i in _PERMUTATION)
    return tuple(rounds)


_SCHEDULE = _schedule()


def _compress(cv: tuple[int, ...], words: tuple[int, ...], counter: int, size: int, flags: int) -> tuple[int, ...]:
    v = [*cv, *_IV[:4], counter & _MASK, counter >> 32, size, flags]
    for steps in _SCHEDULE:
        for a, b, c, d, x, y in steps:
            va, vb, vc, vd = v[a], v[b], v[c], v[d]
            va = (va + vb + words[x]) & _MASK
            vd ^= va
            vd = (vd >> 16 | vd << 16) & _MASK
            vc = (vc + vd) & _MASK
            vb ^= vc
            vb = (vb >> 12 | vb << 20) & _MASK
            va = (va + vb + words[y]) & _MASK
            vd ^= va
            vd = (vd >> 8 | vd << 24) & _MASK
            vc = (vc + vd) & _MASK
            vb ^= vc
            v[a], v[b], v[c], v[d] = va, (vb >> 7 | vb << 25) & _MASK, vc, vd
    return tuple(v[i] ^ v[i + 8] for i in range(8))


def _subtree(data: bytes, counter: int, root: int) -> tuple[int, ...]:
    if len(data) > _CHUNK_BYTES:
        left = _CHUNK_BYTES
        while left * 2 < len(data):
            left *= 2
        pair = _subtree(data[:left], counter, 0) + _subtree(data[left:], counter + left // _CHUNK_BYTES, 0)
        return _compress(_IV, pair, 0, _BLOCK_BYTES, _PARENT | root)
    cv: tuple[int, ...] = _IV
    last = max(len(data) - 1, 0) // _BLOCK_BYTES
    for i in range(last + 1):
        block = data[i * _BLOCK_BYTES:(i + 1) * _BLOCK_BYTES]
        flags = (_CHUNK_START if i == 0 else 0) | (_CHUNK_END | root if i == last else 0)
        cv = _compress(cv, struct.unpack("<16I", block.ljust(_BLOCK_BYTES, b"\0")), counter, len(block), flags)
    return cv


def blake3_hex(data: bytes) -> str:
    """BLAKE3-256. The build has only the standard library, which lacks it."""
    return struct.pack("<8I", *_subtree(data, 0, _ROOT)).hex()


def asset_urls(html: str) -> list[tuple[int, str]]:
    """End offset and path below assets/ of each URL the daemon adds a version to."""
    found: dict[int, str] = {}
    for opening, attribute in (("<script", "src"), ("<link", "href")):
        for match in re.finditer(re.escape(opening), html):
            start, close = match.start(), html.find(">", match.start())
            if close < 0:
                continue
            tag = html[start:close]
            if not re.match(r"[ \t\n\f\r]", tag[len(opening):]) or "module" in tag:
                continue
            url = re.search(r'[ \t\n\f\r]' + attribute + r'="([^"]*)"', tag)
            if url is None:
                continue
            local = url.group(1)
            for prefix in ("./", "/"):
                if local.startswith(prefix):
                    local = local[len(prefix):]
                    break
            if local.startswith("assets/") and "?" not in local and "#" not in local:
                found[start + url.end(1)] = local[len("assets/"):]
    return sorted(found.items())


def add_versions(html: str, versions: dict[str, str]) -> str:
    out, copied = [], 0
    for end, rel_path in asset_urls(html):
        if rel_path in versions:
            out += [html[copied:end], "?v=", versions[rel_path]]
            copied = end
    return "".join([*out, html[copied:]])


def bundle_hash(index_sha256: str, assets: dict[str, str]) -> str:
    lines = [f"/ {index_sha256}\n", *(f"{path} {assets[path]}\n" for path in sorted(assets))]
    return hashlib.sha256("".join(lines).encode("ascii")).hexdigest()


def _read(path: Path) -> bytes:
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"Not a regular file: {path}")
    data = path.read_bytes()
    if len(data) > MAX_FILE_BYTES:
        raise ValueError(f"Larger than the daemon serves: {path}")
    return data


def build_shell(web_dir: Path) -> dict[str, bytes]:
    """Packed files by name, manifest included."""
    root = web_dir / "assets"
    files: dict[str, bytes] = {}
    versions: dict[str, str] = {}
    for path in sorted(p for p in root.rglob("*") if not p.is_dir()):
        rel_path = path.relative_to(root).as_posix()
        if path.suffix not in ASSET_SUFFIXES or rel_path == MANIFEST_NAME:
            continue
        if not re.fullmatch(r"[A-Za-z0-9._/-]+", rel_path):
            raise ValueError(f"The daemon cannot serve this asset name: {rel_path}")
        files["assets/" + rel_path] = _read(path)
        versions[rel_path] = blake3_hex(files["assets/" + rel_path])[:VERSION_HEX_LEN]
    if not files:
        raise ValueError(f"No dashboard assets in {root}")
    index = _read(web_dir / "index.html")
    versioned = add_versions(index.decode("utf-8"), versions).encode("utf-8")
    # The daemon serves the page without versions when they would pass its size limit.
    if len(versioned) <= MAX_FILE_BYTES:
        index = versioned
    index_sha256 = hashlib.sha256(index).hexdigest()
    assets = {"/assets/" + rel_path: version for rel_path, version in versions.items()}
    manifest = {
        "schema_version": SCHEMA_VERSION,
        "index_sha256": index_sha256,
        "assets": assets,
        "bundle_hash": bundle_hash(index_sha256, assets),
    }
    files["index.html"] = index
    files[MANIFEST_NAME] = (json.dumps(manifest, indent=1, sort_keys=True) + "\n").encode("ascii")
    return files


def add_to_apk(apk: zipfile.ZipFile, web_dir: Path) -> int:
    files = build_shell(web_dir)
    for name in sorted(files):
        info = zipfile.ZipInfo(SHELL_PREFIX + name, ZIP_TIME)
        info.external_attr = 0o644 << 16
        apk.writestr(info, files[name], compress_type=zipfile.ZIP_DEFLATED)
    return len(files)
