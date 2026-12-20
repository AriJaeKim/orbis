"""Recognize the first published inventories when a release crosses their introduction."""

# The original, larger inventories were reduced within PR #378. Its squash
# omitted the intermediate commits but published these four strict subsets.
# Consult this pin only for historical blobs, never the working copy or a
# missing base ref. Once the base has its own inventory that file takes priority.
ADOPTION_COMMIT = "07ae8c8657ccc4d87e4c33520884cfe4a20b0aa2"
ADOPTION_DIGESTS = {
    "docs/feature_wiring_debt.json":
        "ffa9f53ff7ec5b2b0470da9fdbaf8ba552f89813c7bf72dac9a2c7960ccefece",
    "docs/raw_route_literal_baseline.json":
        "3d6e5196c1913712eb232fe1c627fdde45f90c6edac761c2c3a163196636c896",
    "rust/store-policy/legacy.json":
        "e4445ac7ff9f7cfce7eb215cd2543467b1c8d43ec214ef01b449fe0136192109",
    "tests/fixtures/store_compat/policy.json":
        "7e09f45801114d523e70775db94a9a4e5ff0a2e2620c82df482f24fa814b4213",
}


def matches_pin(commit, path, digest, initial):
    """Accept the original digest or the exact inventory published by the squash."""
    return digest == initial or (
        commit == ADOPTION_COMMIT and path in ADOPTION_DIGESTS and digest == ADOPTION_DIGESTS[path]
    )
