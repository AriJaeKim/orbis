"""GNU sha256sum format, stable across Windows and Unix hosts."""

import hashlib


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def checksums(entries):
    return "".join(f"{entries[name]}  {name}\n" for name in sorted(entries)).encode("utf-8")


def write_checksums(output, names):
    data = checksums({name: sha256_file(output / name) for name in names})
    (output / "SHA256SUMS.txt").write_bytes(data)
