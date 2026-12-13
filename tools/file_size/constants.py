BOOTSTRAP_PRE_GATE_SHA = "2c7265f985017939fdb7bf5752358b50df11399b"
EXPECTED_SEED = 176
ADVISORY_UNTIL = "2027-03-31"
ADVISORY_MARGIN = 250
POLICY = "tools/file_size_policy.json"
BASELINE = "tools/file_size_baseline.json"
WAIVERS = "tools/file_size_waivers.json"
PACKAGE = "tools/file_size/"
WORKFLOWS = ".github/workflows/"
RELEASE_FILES = {
    POLICY, BASELINE, WAIVERS,
    WORKFLOWS + "file-size-gate.yml", WORKFLOWS + "file-size-audit.yml",
}
JS = (".mjs", ".js", ".mts", ".ts", ".jsx", ".tsx", ".cjs", ".cts")
REGULAR = {"100644", "100755"}


def require(condition, message):
    if not condition:
        raise ValueError(message)
