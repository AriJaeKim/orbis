//! Interactive Codex uses the app-server stdio protocol. A steer remains reserved
//! until the server confirms the exact turn. Drop restores unaccepted input.
use super::*;
use std::io::{BufRead, BufReader};

// A completion notification can race the response to the last turn/steer.
const FINAL_ACK_GRACE: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub(in crate::web_host_routes) struct Session {
    queue: Arc<PromptSteerQueue>,
    thread: Option<String>,
    prompt: String,
    /// The user's message as the thread recorded it.
    recorded: String,
    accepted_steer: Arc<AtomicBool>,
}

thread_local! {
    static ACTIVE: RefCell<Option<Session>> = const { RefCell::new(None) };
}

pub(in crate::web_host_routes) struct Scope(Option<Session>);
impl Scope {
    pub(in crate::web_host_routes) fn enter(
        config: Option<&WebHostConfig>,
        thread: Option<String>,
        prompt: Option<String>,
        recorded: &str,
    ) -> Self {
        Self(
            ACTIVE.replace(config.zip(prompt).map(|(cfg, prompt)| Session {
                queue: Arc::clone(&cfg.prompt_steer_queue),
                accepted_steer: Arc::default(),
                thread,
                prompt,
                recorded: recorded.to_owned(),
            })),
        )
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        ACTIVE.set(self.0.take());
    }
}

pub(super) fn current(
    request: &ResolvedPromptRequest,
    trace: Option<&PromptTraceStore>,
) -> Option<Session> {
    trace?;
    ACTIVE.with_borrow(|scope| {
        scope
            .as_ref()
            .filter(|s| {
                request.provider == "codex" && request.prompt_id.as_ref() == Some(&s.prompt)
            })
            .cloned()
    })
}

/// The interactive thread that owns `request` and the message it recorded, or `None` for a
/// scheduled or detached prompt.
pub(super) fn thread_of(request: &ResolvedPromptRequest) -> Option<(String, String)> {
    ACTIVE.with_borrow(|scope| {
        let scope = scope.as_ref().filter(|s| request.prompt_id.as_ref() == Some(&s.prompt))?;
        Some((scope.thread.clone()?, scope.recorded.clone()))
    })
}

// A correction can change scope, routing eligibility or ask the provider to stop.
// Replaying the original request on a new provider would ignore that correction.
pub(in crate::web_host_routes) fn was_steered(prompt: Option<&str>) -> bool {
    ACTIVE.with_borrow(|scope| {
        scope.as_ref().is_some_and(|session| {
            Some(session.prompt.as_str()) == prompt
                && session.accepted_steer.load(Ordering::Relaxed)
        })
    })
}

fn failed() -> PromptError {
    PromptError::Backend("codex_app_server_failed".into())
}

fn text_input(text: &str) -> Value {
    json!({"type":"text","text":text,"text_elements":[]})
}

struct Delivery {
    thread_id: String,
    turn_id: String,
    sequence: u64,
    pending: Option<SteerReservation>,
    // Keep these in flight for this turn only. They remain durable and bounded
    // by queue capacity, without blocking the next item or being sent twice.
    rejected: Vec<SteerReservation>,
}

impl Drop for Delivery {
    fn drop(&mut self) {
        // Each reservation restores to the front. Unwind newest first per queue.
        drop(self.pending.take());
        while let Some(item) = self.rejected.pop() {
            drop(item);
        }
    }
}

impl Delivery {
    fn next(&mut self, session: &Session) -> Option<Value> {
        if self.pending.is_some() {
            return None;
        }
        let item = session
            .queue
            .reserve_live(&session.prompt, session.thread.as_deref())?;
        self.sequence += 1;
        let request = json!({"id":self.sequence,"method":"turn/steer","params":{
            "threadId":self.thread_id,"expectedTurnId":self.turn_id,
            "input":[text_input(&item.items[0].message)]
        }});
        self.pending = Some(item);
        Some(request)
    }

    fn acknowledge(&mut self, frame: &Value) -> Option<String> {
        if frame["id"].as_u64() != Some(self.sequence) || frame.get("method").is_some() {
            return None;
        }
        let reservation = self.pending.take()?;
        let result = &frame["result"];
        if frame.get("error").is_some()
            || result["turnId"] != self.turn_id
            || result
                .get("threadId")
                .is_some_and(|id| id.as_str() != Some(self.thread_id.as_str()))
        {
            self.rejected.push(reservation);
            return None;
        }
        reservation.commit().pop().map(|item| item.id)
    }
}

// None signals either pipe closing. A failed write must wake the exchange
// even if stdout remains open and the server never sends another frame.
fn write_frames(
    mut stdin: impl io::Write,
    outgoing: mpsc::Receiver<Value>,
    events: mpsc::SyncSender<Option<Value>>,
) {
    for frame in outgoing {
        if serde_json::to_writer(&mut stdin, &frame).is_err()
            || stdin.write_all(b"\n").and_then(|_| stdin.flush()).is_err()
        {
            let _ = events.send(None);
            break;
        }
    }
}

impl Session {
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is a separate process or turn setting"
    )]
    pub(super) fn run(
        self,
        runner: &StdCliPromptRunner,
        child: &mut ChildGuard,
        request: &ResolvedPromptRequest,
        prompt: String,
        store: &PromptTraceStore,
        started: Instant,
        handoff: &mut dyn FnMut(),
        outputs: generated_media::Outputs,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let process = child.child_mut();
        let stdin = process.stdin.take().ok_or_else(failed)?;
        let stdout = process.stdout.take().ok_or_else(failed)?;
        let mut stderr = process.stderr.take().ok_or_else(failed)?;
        thread::spawn(move || {
            let _ = io::copy(&mut stderr, &mut io::sink());
        });
        let (writes, outgoing) = mpsc::sync_channel::<Value>(4);
        let (events, incoming) = mpsc::sync_channel(8);
        let writer_events = events.clone();
        thread::spawn(move || write_frames(stdin, outgoing, writer_events));
        let limit = runner.max_output_bytes;
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                if reader
                    .by_ref()
                    .take(limit as u64 + 1)
                    .read_until(b'\n', &mut line)
                    .is_err()
                    || line.is_empty()
                    || line.len() > limit
                {
                    break;
                }
                let Ok(event) = serde_json::from_slice::<Value>(&line) else {
                    break;
                };
                if events.send(Some(event)).is_err() {
                    return;
                }
            }
            let _ = events.send(None);
        });
        self.exchange(
            runner, request, prompt, store, started, handoff, outputs, writes, incoming,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the live process tests pass each stream and limit separately"
    )]
    fn exchange(
        self,
        runner: &StdCliPromptRunner,
        request: &ResolvedPromptRequest,
        prompt: String,
        store: &PromptTraceStore,
        started: Instant,
        handoff: &mut dyn FnMut(),
        outputs: generated_media::Outputs,
        writes: mpsc::SyncSender<Value>,
        incoming: mpsc::Receiver<Option<Value>>,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let send = |frame| writes.try_send(frame).map_err(|_| failed());
        let limit = runner.max_output_bytes;
        let mut input = vec![text_input(&prompt)];
        for path in cli_image_paths(request)? {
            input.push(json!({"type":"localImage","path":path}));
        }
        let mut model = validate_cli_prompt_and_model(request)?;
        send(json!({"id":1,"method":"initialize","params":{
            "clientInfo":{"name":"orbis","version":env!("CARGO_PKG_VERSION")}
        }}))?;
        let deadline = started + cli_activity_hard_ceiling(runner.timeout);
        let mut last = started;
        let mut tid = String::new();
        let mut delivery: Option<Delivery> = None;
        let mut final_ack_deadline = None;
        let mut images = Vec::new();
        let mut reply = String::new();
        let mut phase = 1;
        let mut usage = json!({});
        let mut repetition = fw_core::repetition_guard::RepetitionGuard::default();
        let mut warned = false;
        loop {
            if thread_prompt_interrupted() {
                return Err(PromptError::InvalidInput("prompt_interrupted".into()));
            }
            if let Some(until) = final_ack_deadline
                && (Instant::now() >= until || last.elapsed() >= runner.timeout)
            {
                break;
            }
            if Instant::now() >= deadline || last.elapsed() >= runner.timeout {
                return Err(PromptError::Timeout("cli_timeout".into()));
            }
            if final_ack_deadline.is_none()
                && let Some(live) = delivery.as_mut()
                && let Some(frame) = live.next(&self)
            {
                send(frame)?;
            }
            let frame = match incoming.recv_timeout(Duration::from_millis(40)) {
                Ok(Some(value)) => value,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                _ if final_ack_deadline.is_some() => break,
                _ => return Err(failed()),
            };
            last = Instant::now();
            let elapsed = elapsed_millis_u64(started);
            let params = &frame["params"];
            let result = &frame["result"];
            if final_ack_deadline.is_some()
                && (frame.get("id").is_none() || frame.get("method").is_some())
            {
                continue;
            }
            if let Some(id) = frame.get("id") {
                if frame.get("method").is_some() {
                    // Never auto-approve an interactive server request.
                    send(json!({"id":id,"error":{"code":-32601,"message":"Unsupported request"}}))?;
                    continue;
                }
                if let Some(live) = delivery.as_mut() {
                    if let Some(id) = live.acknowledge(&frame) {
                        self.accepted_steer.store(true, Ordering::Relaxed);
                        store.push_event(
                            &self.prompt,
                            PromptTraceEvent::new("status", crate::web_host_routes::prompt_delivery::ACCEPTED_EVENT, &id, "ok", elapsed),
                        );
                    }
                    if final_ack_deadline.is_some() && live.pending.is_none() {
                        break;
                    }
                    continue;
                }
                if id.as_u64() != Some(phase) || frame.get("error").is_some() {
                    return Err(failed());
                }
                match phase {
                    1 => {
                        send(json!({"method":"initialized"}))?;
                        send(json!({"id":2,"method":"thread/start","params":{
                            "ephemeral":true,"model":model,"approvalPolicy":"never",
                            "sandbox":codex_app_server_sandbox(request.agy_mode.access)
                        }}))?;
                    }
                    2 => {
                        tid = result["thread"]["id"]
                            .as_str()
                            .filter(|id| !id.trim().is_empty())
                            .ok_or_else(failed)?
                            .to_owned();
                        if let Some(actual) = result["model"].as_str() {
                            model = Some(actual.into());
                        }
                        runner.guard_prompt_effort(request, model.as_deref())?;
                        let effort = request.effort.as_deref().filter(|s| {
                            *s != "auto" && request_validation::model_effort(model.as_deref(), s)
                        });
                        send(json!({"id":3,"method":"turn/start","params":{
                            "threadId":tid,"input":input,"effort":effort
                        }}))?;
                    }
                    _ => {
                        let turn = &result["turn"];
                        let turn_id = turn["id"]
                            .as_str()
                            .filter(|id| !id.trim().is_empty())
                            .ok_or_else(failed)?
                            .to_owned();
                        if result
                            .get("threadId")
                            .is_some_and(|id| id.as_str() != Some(tid.as_str()))
                            || turn.get("error").is_some_and(|error| !error.is_null())
                            || turn.get("status").is_some_and(|status| {
                                !matches!(status.as_str(), Some("inProgress" | "completed"))
                            })
                        {
                            return Err(failed());
                        }
                        // Sending to the writer is not proof that Codex took ownership.
                        handoff();
                        delivery = Some(Delivery {
                            thread_id: tid.clone(),
                            turn_id,
                            sequence: 3,
                            pending: None,
                            rejected: Vec::new(),
                        });
                    }
                }
                phase += 1;
                continue;
            }
            if tid.is_empty() || params["threadId"] != tid {
                continue;
            }
            let Some(live) = delivery.as_ref() else {
                continue;
            };
            if params["turnId"].as_str().is_some_and(|v| v != live.turn_id) {
                continue;
            }
            match frame["method"].as_str() {
                Some("turn/completed") if params["turn"]["id"] == live.turn_id => {
                    if params["turn"]["status"] != "completed" {
                        return Err(failed());
                    }
                    if live.pending.is_some() {
                        final_ack_deadline = Some(deadline.min(Instant::now() + FINAL_ACK_GRACE));
                        continue;
                    }
                    break;
                }
                Some("thread/tokenUsage/updated") => {
                    // Each exchange starts a fresh ephemeral thread. Its totals cover
                    // all model steps, including those before tool calls.
                    let tokens = &params["tokenUsage"];
                    for (field, source) in [
                        ("input_tokens", "inputTokens"),
                        ("cached_input_tokens", "cachedInputTokens"),
                        ("output_tokens", "outputTokens"),
                        ("total_tokens", "totalTokens"),
                    ] {
                        if let Some(count) = tokens["total"][source].as_u64() {
                            usage[field] = json!(count);
                        } else if let Some(delta) = tokens["last"][source].as_u64() {
                            let count = usage[field].as_u64().unwrap_or_default();
                            usage[field] = json!(count.saturating_add(delta));
                        }
                    }
                }
                Some(method @ ("item/started" | "item/completed")) => {
                    let done = method == "item/completed";
                    let item = &params["item"];
                    if matches!(item["type"].as_str(), Some("fileChange" | "dynamicToolCall"
                        | "webSearch" | "imageGeneration" | "collabAgentToolCall"))
                    {
                        store.block_replay(&self.prompt);
                    }
                    if done {
                        generated_media::collect(
                            &mut images,
                            frame.as_object().ok_or_else(failed)?,
                        );
                    }
                    let normalized = match item["type"].as_str() {
                        Some("agentMessage") if done => {
                            let text = item["text"].as_str().ok_or_else(failed)?;
                            if !reply.is_empty() {
                                reply.push('\n');
                            }
                            if !warned && repetition.push_text(text).is_some() {
                                warned = true;
                                store.push_event(
                                    &self.prompt,
                                    PromptTraceEvent::new(
                                        "status",
                                        "Possible repetition in CLI output",
                                        "cli_output_repetition",
                                        "running",
                                        elapsed,
                                    ),
                                );
                            }
                            reply.push_str(text);
                            if reply.len() > limit {
                                return Err(PromptError::Backend("cli_output_too_large".into()));
                            }
                            json!({"type":"agent_message","text":text})
                        }
                        Some("commandExecution") => {
                            json!({"type":"command_execution","command":item["command"],
                            "aggregated_output":item["aggregatedOutput"],"exit_code":item["exitCode"],"status":item["status"]})
                        }
                        Some("mcpToolCall") => {
                            json!({"type":"mcp_tool_call","tool":item["tool"],"server":item["server"],
                            "arguments":item["arguments"],"result":item["result"],"error":item["error"]})
                        }
                        Some("reasoning") => json!({"type":"reasoning","text":item["summary"]}),
                        _ => continue,
                    };
                    let ev = json!({"type":if done {"item.completed"} else {"item.started"},"item":normalized});
                    emit_stream_line_to_trace(
                        ev.to_string().as_bytes(),
                        &self.prompt,
                        store,
                        started,
                        &AtomicBool::new(false),
                    );
                }
                _ => {}
            }
        }
        let parsed = if reply.trim().is_empty() {
            Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()))
        } else {
            Ok(secrets::redact_string(reply.trim()))
        };
        let reply = outputs.merge(parsed, &images, runner.media_state.as_deref())?;
        let ms = elapsed_millis_u64(started);
        store.push_event(
            &self.prompt,
            PromptTraceEvent::new("done", "Done", "", "ok", ms)
                .with_execution(json!({"model": model, "usage": usage})),
        );
        Ok(PromptExecutionOutput {
            reply,
            provider: request.provider.clone(),
            model: model.unwrap_or_else(|| "codex-cli".into()),
            latency_ms: Some(ms),
        })
    }
}

#[cfg(test)]
mod tests;
