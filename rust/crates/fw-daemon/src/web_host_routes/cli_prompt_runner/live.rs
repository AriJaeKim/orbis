//! Interactive Codex uses the app-server stdio protocol. A steer remains reserved
//! until the server confirms the exact turn. Drop restores unaccepted input.
use super::*;
use std::io::{BufRead, BufReader};

#[derive(Clone)]
pub(in crate::web_host_routes) struct Session {
    queue: Arc<PromptSteerQueue>,
    thread: Option<String>,
    prompt: String,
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
    ) -> Self {
        Self(
            ACTIVE.replace(config.zip(prompt).map(|(cfg, prompt)| Session {
                queue: Arc::clone(&cfg.prompt_steer_queue),
                thread,
                prompt,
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
    rejected: bool,
}

impl Delivery {
    fn next(&mut self, session: &Session) -> Option<Value> {
        if self.pending.is_some() || self.rejected {
            return None;
        }
        let item = session
            .queue
            .reserve_live(&session.prompt)
            .or_else(|| session.queue.reserve_live(session.thread.as_deref()?))?;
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
        if frame["result"]["turnId"] != self.turn_id || frame.get("error").is_some() {
            self.rejected = true;
            return None;
        }
        reservation.commit().pop().map(|item| item.id)
    }
}

impl Session {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run(
        self,
        runner: &StdCliPromptRunner,
        child: &mut ChildGuard,
        request: &ResolvedPromptRequest,
        prompt: String,
        store: &PromptTraceStore,
        started: Instant,
        handoff: &mut dyn FnMut(),
        image_base: Option<PathBuf>,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let process = child.child_mut();
        let mut stdin = process.stdin.take().ok_or_else(failed)?;
        let stdout = process.stdout.take().ok_or_else(failed)?;
        let mut stderr = process.stderr.take().ok_or_else(failed)?;
        thread::spawn(move || {
            let _ = io::copy(&mut stderr, &mut io::sink());
        });
        let (writes, outgoing) = mpsc::sync_channel::<Value>(4);
        thread::spawn(move || {
            for frame in outgoing {
                if serde_json::to_writer(&mut stdin, &frame).is_err()
                    || stdin.write_all(b"\n").and_then(|_| stdin.flush()).is_err()
                {
                    break;
                }
            }
        });
        let (events, incoming) = mpsc::sync_channel(8);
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
                if events.send(event).is_err() {
                    break;
                }
            }
        });
        self.exchange(
            runner, request, prompt, store, started, handoff, image_base, writes, incoming,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn exchange(
        self,
        runner: &StdCliPromptRunner,
        request: &ResolvedPromptRequest,
        prompt: String,
        store: &PromptTraceStore,
        started: Instant,
        handoff: &mut dyn FnMut(),
        image_base: Option<PathBuf>,
        writes: mpsc::SyncSender<Value>,
        incoming: mpsc::Receiver<Value>,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let send = |frame| writes.try_send(frame).map_err(|_| failed());
        let limit = runner.max_output_bytes;
        let mut input = vec![text_input(&prompt)];
        for path in cli_image_paths(request)? {
            input.push(json!({"type":"localImage","path":path}));
        }
        let mut model = validate_cli_prompt_and_model(request)?;
        let effort = request
            .effort
            .as_deref()
            .filter(|s| valid_effort(s) && *s != "auto");
        send(json!({"id":1,"method":"initialize","params":{
            "clientInfo":{"name":"orbis","version":env!("CARGO_PKG_VERSION")}
        }}))?;
        let deadline = started + cli_activity_hard_ceiling(runner.timeout);
        let mut last = started;
        let mut tid = String::new();
        let mut delivery: Option<Delivery> = None;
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
            if Instant::now() >= deadline || last.elapsed() >= runner.timeout {
                return Err(PromptError::Timeout("cli_timeout".into()));
            }
            if let Some(live) = delivery.as_mut()
                && let Some(frame) = live.next(&self)
            {
                send(frame)?;
            }
            let frame = match incoming.recv_timeout(Duration::from_millis(40)) {
                Ok(value) => value,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => return Err(failed()),
            };
            last = Instant::now();
            let elapsed = elapsed_millis_u64(started);
            let params = &frame["params"];
            let result = &frame["result"];
            if let Some(id) = frame.get("id") {
                if frame.get("method").is_some() {
                    // Never auto-approve an interactive server request.
                    send(json!({"id":id,"error":{"code":-32601,"message":"Unsupported request"}}))?;
                    continue;
                }
                if let Some(live) = delivery.as_mut() {
                    if let Some(id) = live.acknowledge(&frame) {
                        store.push_event(
                            &self.prompt,
                            PromptTraceEvent::new("status", "Steer accepted", &id, "ok", elapsed),
                        );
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
                            "ephemeral":true,"model":model,"approvalPolicy":"never"
                        }}))?;
                    }
                    2 => {
                        tid = result["thread"]["id"]
                            .as_str()
                            .ok_or_else(failed)?
                            .to_owned();
                        if let Some(actual) = result["model"].as_str() {
                            model = Some(actual.into());
                        }
                        handoff();
                        send(json!({"id":3,"method":"turn/start","params":{
                            "threadId":tid,"input":input,"effort":effort
                        }}))?;
                    }
                    _ => {
                        let turn_id = result["turn"]["id"].as_str().ok_or_else(failed)?.to_owned();
                        delivery = Some(Delivery {
                            thread_id: tid.clone(),
                            turn_id,
                            sequence: 3,
                            pending: None,
                            rejected: false,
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
                    break;
                }
                Some("thread/tokenUsage/updated") => {
                    let tokens = &params["tokenUsage"]["last"];
                    for (field, source) in [
                        ("input_tokens", "inputTokens"),
                        ("cached_input_tokens", "cachedInputTokens"),
                        ("output_tokens", "outputTokens"),
                        ("total_tokens", "totalTokens"),
                    ] {
                        if let Some(count) = tokens[source].as_u64() {
                            usage[field] = json!(count);
                        }
                    }
                }
                Some(method @ ("item/started" | "item/completed")) => {
                    let done = method == "item/completed";
                    let item = &params["item"];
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
        let reply = match (image_base, runner.media_state.as_deref()) {
            (Some(base), Some(state)) => generated_media::merge(parsed, &images, &base, state)?,
            _ => parsed?,
        };
        if let Some(actual) = model.as_deref() {
            usage["model"] = json!(actual);
        }
        let ms = elapsed_millis_u64(started);
        store.push_event(
            &self.prompt,
            PromptTraceEvent::new("done", "Done", "", "ok", ms).with_execution(usage),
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
mod tests {
    use super::*;

    #[test]
    fn app_server_steers_a_started_turn_without_replaying_it_in_the_reply() {
        let queue = Arc::new(PromptSteerQueue::new());
        let session = Session {
            prompt: "prompt_1".into(),
            thread: None,
            queue: Arc::clone(&queue),
        };
        let request = ResolvedPromptRequest {
            provider: "codex".into(),
            prompt: "begin".into(),
            prompt_id: Some(session.prompt.clone()),
            effort: Some("medium".into()),
            model: Some("gpt-6.3-astra".into()),
            history: vec![],
            attachments: vec![],
            project: None,
            permission_mode: None,
        };
        let (tx, rx) = mpsc::sync_channel::<Value>(4);
        let (from_server, incoming) = mpsc::channel();
        let server = thread::spawn(move || {
            let receive = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let reply = |msg| from_server.send(msg).unwrap();
            assert_eq!(receive()["method"], "initialize");
            reply(json!({"id":1,"result":{}}));
            assert_eq!(receive()["method"], "initialized");
            let start = receive();
            assert_eq!(start["method"], "thread/start");
            assert_eq!(start["params"]["model"], "gpt-6.3-astra");
            reply(json!({"id":2,"result":{"thread":{"id":"t"}}}));
            let turn = receive();
            assert_eq!(turn["method"], "turn/start");
            assert_eq!(turn["params"]["input"][0]["text"], "begin");
            reply(json!({"id":3,"result":{"turn":{"id":"a"}}}));
            queue.enqueue("prompt_1", "now stop", Utc::now()).unwrap();
            let steer = receive();
            assert_eq!(steer["method"], "turn/steer");
            assert_eq!(steer["params"]["expectedTurnId"], "a");
            reply(json!({"id":steer["id"],"result":{"turnId":"a"}}));
            reply(
                json!({"method":"item/completed","params":{"threadId":"t","turnId":"a",
                "item":{"type":"agentMessage","text":"stopped"}}}),
            );
            reply(json!({"method":"turn/completed","params":{"threadId":"t",
                "turn":{"id":"a","status":"completed"}}}));
            queue
        });
        let store = PromptTraceStore::new();
        let mut handed = 0;
        let result = session
            .exchange(
                &StdCliPromptRunner::new(),
                &request,
                request.prompt.clone(),
                &store,
                Instant::now(),
                &mut || handed += 1,
                None,
                tx,
                incoming,
            )
            .unwrap();
        assert_eq!(handed, 1);
        assert_eq!(result.reply, "stopped");
        assert!(server.join().unwrap().list("prompt_1").is_empty());
        let trace = store.snapshot("prompt_1", None);
        assert!(trace.done);
        assert!(
            trace
                .events
                .iter()
                .any(|event| event.title == "Steer accepted")
        );
        assert_eq!(
            trace
                .events
                .iter()
                .filter(|event| event.detail == "stopped")
                .count(),
            1
        );
    }

    #[test]
    fn steer_is_committed_only_on_matching_turn_and_rejected_input_is_restored() {
        let session = Session {
            prompt: "prompt_1".into(),
            thread: Some("thread_1".into()),
            queue: Arc::new(PromptSteerQueue::new()),
        };
        let mut live = Delivery {
            thread_id: "server_thread".into(),
            turn_id: "server_turn".into(),
            sequence: 3,
            pending: None,
            rejected: false,
        };
        let (first, _) = session
            .queue
            .enqueue("prompt_1", "change direction", Utc::now())
            .unwrap();
        let (second, _) = session
            .queue
            .enqueue("thread_1", "also test", Utc::now())
            .unwrap();
        let call = live.next(&session).unwrap();
        assert_eq!(call["method"], "turn/steer");
        assert_eq!(call["params"]["threadId"], "server_thread");
        assert_eq!(call["params"]["expectedTurnId"], "server_turn");
        assert_eq!(call["params"]["input"][0]["text"], first.message);
        assert!(
            live.acknowledge(&json!({"id":99,"result":{"turnId":"server_turn"}}))
                .is_none()
        );
        assert!(live.next(&session).is_none());
        assert_eq!(
            live.acknowledge(&json!({"id":4,"result":{"turnId":"server_turn"}})),
            Some(first.id)
        );
        assert!(session.queue.list("prompt_1").is_empty());
        assert_eq!(
            live.next(&session).unwrap()["params"]["input"][0]["text"],
            second.message
        );
        assert!(
            live.acknowledge(&json!({"id":5,"result":{"turnId":"other"}}))
                .is_none()
        );
        assert!(live.next(&session).is_none());
        assert_eq!(session.queue.list("thread_1"), vec![second]);
    }
}
