"""Compile-time and runtime examples for the generated web and TypeScript clients."""

WEB_DISPATCH = """
import {readFileSync} from 'node:fs';
const mod = await import('data:text/javascript;base64,' + readFileSync(0).toString('base64'));
const routes = mod.V1_ROUTES;
const route = mod.v1Route;
const t3 = "/v1/integrations/t3/threads/";
for (const op of ["getThreadsIdProfile", "patchThreadsIdProfile", "getThreadsIdHealth",
                  "getThreadsIdBookmark", "postThreadsIdBookmark", "postThreadsIdRestore",
                  "postThreadsIdLifecycleEvaluate"]) {
    const raw = "t3:mcp:launch:" + "a".repeat(64);
    if (route(op, raw) !== routes[op].replace("{id}", encodeURIComponent(raw)))
        throw new Error("thread key encoding");
}
if (route("postThreadsIdLifecycleEvaluate", "t3:abc") !== "/v1/threads/t3%3Aabc/lifecycle/evaluate")
    throw new Error("lifecycle evaluate t3 key encoding");
    if (route("postThreadsIdContext", "t3:abc") !== "/v1/threads/t3%3Aabc/context")
        throw new Error("context thread encoding");
if (routes.postThreadsIdClear !== "/v1/threads/{id}/clear")
    throw new Error("missing postThreadsIdClear route");
if (route("postThreadsIdClear", "thr-1") !== "/v1/threads/thr-1/clear")
    throw new Error("clear native thread encoding");
const expand = "getIntegrationsT3ThreadsIdMessagesMessageId";
if (route(expand, "mcp:launch:1", "turn%3A2") !== t3 + "mcp%3Alaunch%3A1/messages/turn%253A2")
    throw new Error("T3 IDs must be encoded exactly once");
if (route("getMediaLocal", "a/b &?.png") !== "/v1/media/local?path=a%2Fb%20%26%3F.png")
    throw new Error("media query");
if (route("getWorkspaceFile", "a/b ?", undefined, {root:"A&B"}) !== "/v1/workspace/file?path=a%2Fb%20%3F&root=A%26B")
    throw new Error("workspace query");
if (route("getMediaProbe", "a/b &?.png") !== "/v1/media/probe?path=a%2Fb%20%26%3F.png")
    throw new Error("probe query");
if (route("getMediaLocal", "a.pdf", undefined, {download:1}) !== "/v1/media/local?path=a.pdf&download=1")
    throw new Error("media download");
if (route("getThreadOutput", "a:b") !== "/v1/thread-output?id=a%3Ab")
    throw new Error("thread output query");
if (route("getThreads", undefined, undefined, {view:"summary", archived:false}) !==
    "/v1/threads?view=summary&archived=false") throw new Error("summary query");
for (const args of [["getThreadOutput"], ["getThreadOutput", ""], ["getThreadOutput", "a%3Ab"],
                    ["getMediaLocal"], [expand, "t"], [expand, "t", "../x"],
                    [expand, "t", "a%zz"], [expand, "t%2F", "m"], ["getThreadsId", "mcp:x"],
                    ["postThreadsIdClear", "t3:abc"]]) {
    let rejected = false;
    try { route(...args); } catch { rejected = true; }
    if (!rejected) throw new Error("invalid route " + args);
}
console.log(JSON.stringify([Object.keys(mod).sort(), Object.isFrozen(routes), routes,
    Object.fromEntries(Object.keys(routes).map(k => [k, mod.v1Route(k, "apr-test", "mem-test")]))]));
"""

REQUEST_EXAMPLES = """
const request = async (_: string, path: string) => path;
V1_CLIENT.getAnalyticsFleetScorecard(request, {repo: "a/b", window: "7d", group_by: "repo"});
V1_CLIENT.getAnalyticsExport(request, {format: "csv", gzip: true});
V1_CLIENT.getAnalyticsDigestWeekly(request, {end_day: 20261226});
// @ts-expect-error exports support JSON and CSV only
V1_CLIENT.getAnalyticsExport(request, {format: "html"});
const preview: API.V1Requests["postTokenEfficiencyApply"] = {
    providers: ["claude", "codex"], dry_run: true, codex: {model_reasoning_effort: "high"}
};
// @ts-expect-error the installer only supports the bounded effort set
preview.codex = {model_reasoning_effort: "max"};
V1_CLIENT.getTokenEfficiencyStatus(request);
V1_CLIENT.getThreads(async (_: "GET", path: "/v1/threads") => path);
V1_CLIENT.getThreads(request, {view: "summary", archived: false});
V1_CLIENT.getThreadsId(request, "t", {preview: 1});
V1_CLIENT.getThreadsId(request, "t", {cursor: "ab", include_delegates: 0});
// @ts-expect-error include_delegates only accepts an opt-out
V1_CLIENT.getThreadsId(request, "t", {cursor: "ab", include_delegates: 1});
V1_CLIENT.postThreadsIdInterrupt(request, "t");
const stop: API.V1Requests["postThreadsIdInterrupt"] = {expected_prompt_id: "p:1"};
// @ts-expect-error null must not turn a targeted stop into a thread-wide stop
stop.expected_prompt_id = null;
const cancellation: API.V1Responses["postThreadsIdInterrupt"] = {
    thread_id: "t", interrupt_requested: true
};
const detached: API.T3ThreadsResponse = {detached: true, next_offset: null,
    threads: [{source: "t3", id: "t", title: "Saved", status: "detached", detached: true}]};
const toolOutput: API.V1Requests["postThreadsIdMessages"] = {
    role: "assistant", content: "ok", response_view: "receipt",
    tool_result: {project_id: "proj", tool: "check", exit_status: 0}
};
V1_CLIENT.getThreadOutput(request, "a:b");
// @ts-expect-error the output query always requires a thread ID
V1_CLIENT.getThreadOutput(request);
const output: API.V1Responses["getThreadOutput"] = {
    ok: true, thread_id: "a:b", messages: [{role: "assistant", content: "ok"}]
};
V1_CLIENT.getMediaLocal(request, "images/image.jpg");
// @ts-expect-error the daemon requires a local path
V1_CLIENT.getMediaLocal(request);
// @ts-expect-error unsupported list projection
V1_CLIENT.getThreads(request, {view: "compact"});
const send: API.V1Requests["postIntegrationsT3ThreadsIdSend"] = {
    message: "ok", mode: "steer", client_request_id: "ui-1", upload_ids: ["upload"]
};
send.retry_only = true;
// @ts-expect-error the receipt check flag must be boolean
send.retry_only = "true";
// @ts-expect-error unknown delivery mode
send.mode = "restart";
const append: API.V1Requests["postThreadsIdMessages"] = {
    role: "assistant", content: "ok", response_view: "receipt",
    metadata: {rag_trace: {}, rag_context_preview: "summary"}
};
const child: API.ThreadListChild = {
    id: "t3:child", parent_thread_id: "t3:root", source: "t3",
    title: "Child", updated_at: 1, provider: null, model: null
};
const mixed: API.ThreadListResponse = {schema_version: 1, threads: [child]};
const refs: API.T3Message["image_refs"] = ["/v1/integrations/t3/attachments/id"];
const count: API.ThreadSummary["message_count"] = null;
// @ts-expect-error null means unknown, the field is required
const absent: API.ThreadSummary["message_count"] = undefined;
const binary: API.V1Responses["getMediaLocal"] = new Uint8Array();
const photo: API.V1Responses["getIntegrationsT3AttachmentsId"] = binary;
const packet: API.TaskPacket = {version: 1, task_id: "test", objective: "check"};
const prompt: API.V1Requests["postPrompt"] = {prompt: "check", task_packet: packet};
const search: API.V1Requests["postRagThreadsSearch"] = {query: "check", limit: 5};
const engine: API.V1Requests["postRagEngine"] = {engine: "tree_index"};
const edit: API.V1Requests["patchThreadsId"] = {pinned: true};
const queue: API.V1Requests["postSchedulesIdRun"] = {};
V1_CLIENT.deleteSchedulesIdNotepad(request, "sched-1", {key: "last seen"});
V1_CLIENT.deleteSchedulesIdNotepad(request, "sched-1", {all: true});
// @ts-expect-error all must be a boolean
V1_CLIENT.deleteSchedulesIdNotepad(request, "sched-1", {all: "true"});
const close: API.V1Requests["postBacklogIdClose"] = {status: "done", receipt: {
    kind: "merged_pr", reference: "pr", at: "2026-01-01T00:00:00Z", note: "merged"}};
// @ts-expect-error only GET accepts the q alias
const invalidSearch: API.ThreadRagQuery = {q: "check"};
// @ts-expect-error manual runs take no options
const invalidRun: API.RunScheduleRequest = {force: true};
// @ts-expect-error the daemon rejects null request IDs
prompt.client_request_id = null;
const worker: API.DelegateRequest = {parent_thread_id: "t", prompt: "check",
    provider: "auto", task_packet: packet, execution_role: "worker",
    task_kind: "blind_review", risk_level: "low", scope_size: "small",
    text_only: true, author_provider: "codex", touched_paths: ["lib.rs"]};
// @ts-expect-error dispatch classifications differ from packet kinds
const task: API.DelegateRequest["task_kind"] = "implement";
// @ts-expect-error receipts must use a defined result status
const status: API.ResultReceipt["status"] = "unknown";
const memory: API.CreateProjectMemory = {key: "test", category: "build", content: "test"};
const pin: API.PatchProjectMemory = {pinned: true};
const removeEvidence: API.PatchProjectMemory = {commit_sha: null};
// @ts-expect-error project memory edits must change at least one field
const emptyEdit: API.PatchProjectMemory = {};
const patch: API.TogglePatch = {providers: {codex: {daily_cu_cap: null}}};
const loop: API.LoopEdit = {id: "test", provider: null, compute: null, cadence: null};
const run: API.LoopRequest = {id: "test", run_now: true};
const reset: API.LoopRequest = {id: "test", reset: true};
const disable: API.LoopRequest = {id: "test", enabled: false};
const clear: API.LoopEdit = {id: "test", provider: null};
// @ts-expect-error an edit must include a change
const empty: API.LoopRequest = {id: "test"};
// @ts-expect-error only true triggers a run
const noRun: API.LoopRequest = {id: "test", run_now: false};
// @ts-expect-error only true triggers a reset
const noReset: API.LoopRequest = {id: "test", reset: false};
const schedule: API.CreateScheduleRequest = {
    name: "test", prompt: "go", cadence: {kind: "interval", interval_secs: 60}
};
const delegate: API.DelegateRequest = {parent_thread_id: "t", provider: "codex", prompt: "go"};
// @ts-expect-error completed is a result, never an initial status
schedule.status = "completed";
// @ts-expect-error unknown permission mode
delegate.permission_mode = "invalid";
// @ts-expect-error engine settings require the complete core fields
patch.engine_settings = {};
"""

CLIENT_DISPATCH = """
import {readFileSync} from 'node:fs';
const mod = await import('data:text/javascript;base64,' + readFileSync(0).toString('base64'));
const exportPath = await mod.V1_CLIENT.getAnalyticsExport(async (_, path) => path, {repo: "a/b", format: "csv"});
if (exportPath !== "/v1/analytics/export?repo=a%2Fb&format=csv") throw new Error("analytics query");
const calls = {};
for (const [key, method] of Object.entries(mod.V1_CLIENT)) {
    const route = mod.V1_ROUTES[key];
    const args = route.includes("{") || ["getMediaLocal", "getMediaProbe", "getWorkspaceFile", "getThreadOutput"].includes(key) ? ["apr-test"] : [];
    if (route.includes("{message_id}") || route.includes("{run}")
            || (route.includes("{project_id}") && route.includes("{id}")))
        args.push("mem-test");
    calls[key] = await method(async (verb, path) => [verb, path], ...args);
    if (mod.V1_ROUTES[key].includes("{project_id}") && mod.V1_ROUTES[key].includes("{id}")) {
        let rejected = false;
        try { await method(async () => null, "app", "../other"); } catch { rejected = true; }
        if (!rejected) throw new Error("invalid memory id accepted");
    }
    if (mod.V1_ROUTES[key].includes("{")) {
        let rejected = false;
        try { await method(async () => null, "../other"); } catch { rejected = true; }
        if (!rejected) throw new Error("invalid path accepted");
    }
}
const client = mod.V1_CLIENT;
const pathOnly = async (_, path) => path;
if (await client.getWorkspaceFile(pathOnly, "a/b ?", "A&B") !== "/v1/workspace/file?path=a%2Fb%20%3F&root=A%26B")
    throw new Error("workspace path encoding");
if (await client.getMediaProbe(pathOnly, "a/b &?.wav") !== "/v1/media/probe?path=a%2Fb%20%26%3F.wav")
    throw new Error("probe path encoding");
if (await client.getMediaLocal(pathOnly, "a.pdf", 1) !== "/v1/media/local?path=a.pdf&download=1")
    throw new Error("media download");
const profile = await client.patchThreadsIdProfile(pathOnly, "t3:thread:one");
if (profile !== "/v1/threads/t3%3Athread%3Aone/profile")
    throw new Error("profile key encoding");
const bookmark = await client.postThreadsIdBookmark(pathOnly, "t3:thread:one");
if (bookmark !== "/v1/threads/t3%3Athread%3Aone/bookmark")
    throw new Error("bookmark key encoding");
const evaluation = await client.postThreadsIdLifecycleEvaluate(pathOnly, "t3:thread:one");
if (evaluation !== "/v1/threads/t3%3Athread%3Aone/lifecycle/evaluate")
    throw new Error("lifecycle key encoding");
const restore = await client.postThreadsIdRestore(pathOnly, "t3:thread:one");
if (restore !== "/v1/threads/t3%3Athread%3Aone/restore")
    throw new Error("restore key encoding");
const output = await client.getThreadOutput(pathOnly, "mcp:launch:abc_123-v1.0");
if (output !== "/v1/thread-output?id=mcp%3Alaunch%3Aabc_123-v1.0")
    throw new Error("thread output encoding");
for (const id of [undefined, "", ".", "x..y", "a%3Ab", "x&id=y", "x".repeat(129)]) {
    let called = false, rejected = false;
    try { await client.getThreadOutput(async () => { called = true; }, id); }
    catch { rejected = true; }
    if (called || !rejected) throw new Error("invalid output ID dispatched");
}
const detail = await client.getIntegrationsT3ThreadsId(pathOnly, "mcp:1",
    {before_id:"m%3A1", before_seq:0, before_trace_id:"trace:1"});
if (detail !== "/v1/integrations/t3/threads/mcp%3A1?before_id=m%253A1&before_seq=0&before_trace_id=trace%3A1")
    throw new Error("pagination encoding");
const page = await client.getThreads(pathOnly, {view:"summary", cursor:"af", archived:false});
if (page !== "/v1/threads?view=summary&cursor=af&archived=false") throw new Error("summary encoding");
const delKey = await client.deleteSchedulesIdNotepad(pathOnly, "sched-1", {key: "last seen"});
if (delKey !== "/v1/schedules/sched-1/notepad?key=last%20seen")
    throw new Error("delete notepad key encoding");
const delAll = await client.deleteSchedulesIdNotepad(pathOnly, "sched-1", {all: true});
if (delAll !== "/v1/schedules/sched-1/notepad?all=true")
    throw new Error("delete notepad all encoding");
let rejected = false;
try { await client.getMediaLocal(pathOnly); } catch { rejected = true; }
if (!rejected) throw new Error("missing local path accepted");
console.log(JSON.stringify([Object.keys(mod).sort(), calls]));
"""
