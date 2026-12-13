BOOTSTRAP_PRE_GATE_SHA = "b03dd4eda488a710f60fe393bf6519ab57baa569"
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
