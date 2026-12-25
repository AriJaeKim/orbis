use super::*;
use crate::http::{BearerToken, LoopbackServer};
use chrono::TimeZone;
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    sync::Mutex,
    thread,
    time::Duration,
};

mod attachments_tests;
mod auto_fallback_tests;
mod auto_policy_tests;
mod cli_commands_tests;
mod cli_runner_tests;
mod cli_streams_tests;
mod hooks_and_auth_tests;
mod loopback_harness_tests;
mod prompt_api_tests;
mod prompt_recovery_tests;
mod schedules_tests;
mod server_routes_tests;
mod slot_admission_tests;
mod steering_tests;
mod support;
mod trace_and_delegates_tests;
mod web_assets_tests;
mod web_ui_index_tests;

pub(crate) use support::{
    MockHarnessTransport, StubPromptExecutor, captured_text_executor, delegate_executor,
    spawn_mock_openai_loopback_server, text_executor,
};
pub(super) use support::send_loopback_request;
use support::{
    FailingPromptExecutor, LocalThenCloudExecutor, MockCliPromptRunner, ModelRecordingExecutor,
    SequencedFallbackExecutor, StubColabChecker, StubHealthProbe, StubRagRetrieverForTrace,
    StubServiceProber, StubThreadReader, cloud_snapshot_for_test, encode_base64, fixed_now,
    http_get, http_post, parse_json_body, quota_status_with_meters, route_with_web_host,
    schedule_run_for_fallback_test, temp_dir, unique_temp_policy_path, write_ceiling_policy,
};

// Shared-scope suites that live outside this directory.
include!("../ml_isolation_tests.rs");
include!("../../schedule_compute_tests.rs");
include!("../../schedule_admission_tests.rs");
include!("../auto_mode_tests.rs");
include!("../headless_permission_tests.rs");
