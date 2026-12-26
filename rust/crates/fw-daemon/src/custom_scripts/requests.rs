/// Request payload for `POST /v1/custom-scripts`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateCustomScriptRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub path: String,
    #[serde(default)]
    pub invocation: InvocationMethod,
    #[serde(default)]
    pub default_args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub permissions: ScriptPermissions,
}

/// Request payload for `PUT`/`PATCH /v1/custom-scripts/{id}`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateCustomScriptRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub invocation: Option<InvocationMethod>,
    #[serde(default)]
    pub default_args: Option<Vec<String>>,
    #[serde(default)]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub permissions: Option<ScriptPermissions>,
}

/// Request payload for `PUT /v1/custom-scripts/config`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateScriptsConfigRequest {
    pub allowed_dirs: Vec<String>,
}

/// Request payload for `POST /v1/custom-scripts/{id}/run`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunCustomScriptRequest {
    /// Revision explicitly approved for this invocation only.
    #[serde(default)]
    pub confirmed_revision: Option<i64>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub stdin: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub max_output_bytes: Option<usize>,
}

/// Bounded, secret-redacted outcome of running a registered custom script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomScriptRunResult {
    pub script_id: String,
    pub invocation: InvocationMethod,
    pub exit_code: Option<i32>,
    pub success: bool,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub duration_ms: u64,
    pub started_at_ms: i64,
    pub finished_at_ms: i64,
    /// What was left of the script's process tree after cleanup.
    #[serde(default)]
    pub survivors: Survivors,
    /// Containment in force, e.g. `windows_job_low_integrity+node_permissions`.
    #[serde(default)]
    pub enforcement_mode: String,
    /// Denied permissions (`network`, `filesystem`) that nothing blocked in this run.
    #[serde(default)]
    pub unenforced: Vec<String>,
}
