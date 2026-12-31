//! Warm `agy` turns for interactive threads.
//!
//! The first turn of a thread starts a private `agy --input-format stream-json` process and
//! keeps it. Later turns send it only the new message. Once that process is gone, the thread
//! continues with a one-shot `--conversation <id>`. `agy server` is not used: it serves local
//! interactive sessions and rejects headless turns.
//!
//! Every process belongs to this daemon and never attaches to a desktop session's server. A
//! turn that fails before the provider starts work falls back to the cold launch with the
//! full history. A turn that started work is never repeated.
use super::*;
use crate::t3_provider::{Auth, PrivateHome};
use process::{Event, Proc, Spawner};
use std::collections::VecDeque;

mod process;
#[cfg(test)]
mod tests;

const MAX_IDLE_PROCESSES: usize = 2;
const MAX_CONVERSATIONS: usize = 64;
const IDLE_TTL: Duration = Duration::from_secs(10 * 60);
const REAP_INTERVAL: Duration = Duration::from_secs(30);
/// After a failed warm start, turns go straight to the cold launch for this long.
const COOLDOWN: Duration = Duration::from_secs(10 * 60);
/// A healthy process reports something soon after it receives a prompt.
const FIRST_EVENT_LIMIT: Duration = Duration::from_secs(45);
/// How long a process may take to save its conversation after its input closes.
const EXIT_GRACE: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(40);

/// Warm processes and known conversations of one daemon. Clones share the same state.
#[derive(Clone)]
pub(crate) struct AgySessions {
    state: Arc<Mutex<State>>,
    spawner: Arc<Spawner>,
}

impl std::fmt::Debug for AgySessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AgySessions")
    }
}

impl Default for AgySessions {
    fn default() -> Self {
        Self { state: Arc::default(), spawner: Arc::new(process::spawn) }
    }
}

#[derive(Default)]
struct State {
    /// Oldest first, at most one per thread.
    conversations: VecDeque<Conversation>,
    cooldown_until: Option<Instant>,
    reaping: bool,
    closed: bool,
}

struct Conversation {
    key: Key,
    id: String,
    /// What the provider already holds: this history, then `prompt`, then `reply`.
    history: Vec<ChatMessage>,
    /// The user's message as the thread recorded it, without the context added for the provider.
    prompt: String,
    reply: String,
    /// False when the conversation was stored in a private home that is deleted with its process.
    resumable: bool,
    warm: Option<(Proc, Instant)>,
}

/// Everything that must be unchanged for a turn to continue an earlier one.
#[derive(Clone, PartialEq, Eq)]
struct Key {
    thread: String,
    program: OsString,
    args: Vec<OsString>,
    permission_mode: Option<OsString>,
    tool_profile: Option<OsString>,
    /// Inherited variables the cold launch removes, such as other programs' credentials.
    withheld: Vec<OsString>,
    dir: Option<PathBuf>,
    project: Option<String>,
    auth: String,
}

impl Conversation {
    /// True when `history` is exactly what the provider saw plus its last exchange. An edited,
    /// removed or interrupted message makes this false.
    fn continues(&self, history: &[ChatMessage]) -> bool {
        let Some((seen, [user, assistant])) =
            history.split_at_checked(self.history.len()) else { return false };
        let sent = user.content.trim();
        seen.iter().zip(&self.history).all(|(a, b)| a.role == b.role && a.content == b.content)
            && user.role == ChatRole::User
            && !sent.is_empty()
            && self.prompt.trim() == sent
            && assistant.role == ChatRole::Assistant
            && assistant.content.trim() == self.reply.trim()
    }
}

impl AgySessions {
    #[cfg(test)]
    fn with_spawner(spawner: Arc<Spawner>) -> Self {
        Self { state: Arc::default(), spawner }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Sessions that stop whenever `events` reports an active ESTOP.
    pub(crate) fn stopped_by(events: Option<&crate::sse::EventBus>) -> Self {
        let sessions = Self::default();
        if let Some(events) = events {
            sessions.stop_on_estop(events);
        }
        sessions
    }

    fn stop_on_estop(&self, events: &crate::sse::EventBus) {
        let sessions = self.clone();
        crate::estop::on_active(events, move || {
            let gone = sessions.forget_all();
            if !gone.is_empty() {
                thread::spawn(move || process::retire(gone));
            }
        });
    }

    fn forget_all(&self) -> Vec<Proc> {
        let gone = std::mem::take(&mut self.lock().conversations);
        gone.into_iter().filter_map(|c| c.warm).map(|(proc, _)| proc).collect()
    }

    /// Stop every process and forget every conversation.
    fn clear(&self) {
        process::retire(self.forget_all());
    }

    /// Stop every process for good. A turn that is still running stops its own when it ends.
    pub(crate) fn shutdown(&self) {
        self.lock().closed = true;
        self.clear();
    }

    fn take(&self, thread: &str) -> Option<Conversation> {
        let mut state = self.lock();
        let at = state.conversations.iter().position(|c| c.key.thread == thread)?;
        state.conversations.remove(at)
    }

    /// Keep a conversation, or stop its process when `stopped` or after a shutdown.
    fn put(&self, conversation: Conversation, stopped: bool) {
        let mut state = self.lock();
        if state.closed || stopped {
            drop(state);
            process::retire(conversation.warm.into_iter().map(|(proc, _)| proc).collect());
            return;
        }
        state.conversations.retain(|c| c.key.thread != conversation.key.thread);
        state.conversations.push_back(conversation);
        let mut gone = Vec::new();
        while state.conversations.len() > MAX_CONVERSATIONS {
            gone.extend(state.conversations.pop_front().and_then(|c| c.warm));
        }
        let warm = state.conversations.iter().filter(|c| c.warm.is_some()).count();
        for old in state.conversations.iter_mut().filter(|c| c.warm.is_some())
            .take(warm.saturating_sub(MAX_IDLE_PROCESSES))
        {
            gone.extend(old.warm.take());
        }
        let start_reaper = warm > 0 && !std::mem::replace(&mut state.reaping, true);
        drop(state);
        if start_reaper {
            self.start_reaper();
        }
        if !gone.is_empty() {
            thread::spawn(move || process::retire(gone.into_iter().map(|(proc, _)| proc).collect()));
        }
    }

    /// Take processes idle since before `now - IDLE_TTL`. Their conversations stay resumable.
    /// Also tells whether a process remains. If none does, the reaper must end, because the
    /// next [`Self::put`] starts another one.
    fn expired(&self, now: Instant) -> (Vec<Proc>, bool) {
        let mut state = self.lock();
        let gone = state.conversations.iter_mut()
            .filter(|c| c.warm.as_ref()
                .is_some_and(|(_, used)| now.saturating_duration_since(*used) >= IDLE_TTL))
            .filter_map(|c| c.warm.take())
            .map(|(proc, _)| proc)
            .collect();
        let has_warm = state.conversations.iter().any(|c| c.warm.is_some());
        state.reaping = has_warm;
        (gone, has_warm)
    }

    fn start_reaper(&self) {
        let (state, spawner) = (Arc::downgrade(&self.state), Arc::clone(&self.spawner));
        thread::spawn(move || loop {
            thread::sleep(REAP_INTERVAL);
            let Some(state) = state.upgrade() else { return };
            let sessions = AgySessions { state, spawner: Arc::clone(&spawner) };
            let (gone, has_warm) = sessions.expired(Instant::now());
            process::retire(gone);
            if !has_warm {
                return;
            }
        });
    }
}

/// One turn, with the cold command it would otherwise run.
pub(super) struct Turn<'a> {
    pub(super) runner: &'a StdCliPromptRunner,
    pub(super) request: &'a ResolvedPromptRequest,
    pub(super) cmd: &'a Command,
    pub(super) auth: Option<&'a Auth>,
    pub(super) model: &'a str,
    pub(super) store: &'a PromptTraceStore,
    pub(super) prompt_id: &'a str,
    pub(super) started: Instant,
}

enum Outcome {
    /// No work was seen, so the cold launch may run this turn.
    NotStarted,
    Settled(Result<PromptExecutionOutput, PromptError>),
}

/// An eligible turn. Kept so a cold launch can record its conversation too.
pub(super) struct Plan {
    sessions: AgySessions,
    key: Key,
    resumable: bool,
    /// The user's message as the thread recorded it.
    recorded: String,
    state_dir: PathBuf,
}

impl Plan {
    pub(super) fn new(turn: &Turn<'_>) -> Option<Self> {
        let sessions = turn.runner.agy_sessions.clone()?;
        if turn.runner.scheduled {
            return None;
        }
        let state_dir = turn.runner.media_state.clone().filter(|dir| {
            crate::toggles::agy_warm_sessions_enabled(dir) && !crate::estop::active(dir)
        });
        let Some(state_dir) = state_dir else {
            sessions.clear();
            return None;
        };
        // Only these two variables and the credentials withheld from the cold launch can be
        // repeated on a later launch.
        let (mut permission_mode, mut tool_profile) = (None, None);
        let mut withheld = Vec::new();
        for (name, value) in turn.cmd.get_envs() {
            let Some(value) = value else {
                withheld.push(name.to_owned());
                continue;
            };
            let value = Some(value.to_owned());
            match name.to_str()? {
                "FW_PERMISSION_MODE" => permission_mode = value,
                "FW_MCP_TOOL_PROFILE" => tool_profile = value,
                _ => return None,
            }
        }
        let (thread, recorded) = live::thread_of(turn.request)?;
        let key = Key {
            thread,
            program: turn.cmd.get_program().to_owned(),
            args: turn.cmd.get_args().filter(|arg| !is_print(arg)).map(OsStr::to_owned).collect(),
            permission_mode,
            tool_profile,
            withheld,
            dir: turn.cmd.get_current_dir().map(Path::to_path_buf),
            project: turn.request.project.clone(),
            auth: turn.auth.map(Auth::fingerprint).unwrap_or_default(),
        };
        let resumable = !matches!(turn.auth, Some(Auth::T3 { .. }));
        Some(Self { sessions, key, resumable, recorded, state_dir })
    }

    /// Run the turn, or return `None` to use the cold launch.
    pub(super) fn run(
        &self,
        turn: &Turn<'_>,
        handoff: &mut dyn FnMut(),
    ) -> Option<Result<PromptExecutionOutput, PromptError>> {
        let earlier = self.sessions.take(&self.key.thread);
        let outcome = match earlier {
            Some(mut earlier) if earlier.key == self.key && earlier.continues(&turn.request.history) => {
                let mut next = turn.request.clone();
                next.history.clear();
                let prompt = cli_prompt_with_image_names(&next).ok()?;
                match earlier.warm.take().map(|(proc, _)| proc).filter(Proc::usable) {
                    Some(proc) => self.drive(turn, proc, Some(prompt), Some(&earlier.id), handoff),
                    None if earlier.resumable => self.resume(turn, &earlier.id, &prompt, handoff),
                    None => self.start(turn, handoff)?,
                }
            }
            other => {
                if let Some((proc, _)) = other.and_then(|c| c.warm) {
                    thread::spawn(move || process::retire(vec![proc]));
                }
                self.start(turn, handoff)?
            }
        };
        match outcome {
            Outcome::Settled(result) => Some(result),
            Outcome::NotStarted => {
                turn.trace(PromptTraceEvent::new(
                    "status", "Starting a fresh session", "agy_session_unavailable", "running",
                    elapsed_millis_u64(turn.started),
                ));
                None
            }
        }
    }

    /// Record the conversation a successful cold launch created.
    pub(super) fn remember_cold(&self, request: &ResolvedPromptRequest, output: &str, reply: &str) {
        let id = output.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find_map(|event| Event::conversation_id(&event).map(str::to_owned));
        if let Some(id) = id.filter(|id| self.resumable && valid_id(id)) {
            self.remember(request, id, reply, None);
        }
    }

    fn remember(&self, request: &ResolvedPromptRequest, id: String, reply: &str, proc: Option<Proc>) {
        self.sessions.put(Conversation {
            key: self.key.clone(),
            id,
            history: request.history.clone(),
            prompt: self.recorded.clone(),
            reply: reply.to_owned(),
            resumable: self.resumable,
            warm: proc.map(|proc| (proc, Instant::now())),
        }, crate::estop::active(&self.state_dir));
    }

    fn command(&self) -> Command {
        let mut cmd = fw_core::child_env::command(&self.key.program, fw_core::child_env::Child::Agy);
        cmd.args(&self.key.args);
        for name in &self.key.withheld {
            cmd.env_remove(name);
        }
        if let Some(mode) = &self.key.permission_mode {
            cmd.env("FW_PERMISSION_MODE", mode);
        }
        if let Some(profile) = &self.key.tool_profile {
            cmd.env("FW_MCP_TOOL_PROFILE", profile);
        }
        if let Some(dir) = &self.key.dir {
            cmd.current_dir(dir);
        }
        cmd
    }

    fn spawn(&self, turn: &Turn<'_>, mut cmd: Command) -> Option<Proc> {
        let home: Option<PrivateHome> = match turn.auth {
            Some(auth) => auth.configure(&mut cmd).ok()?,
            None => None,
        };
        let mut proc = (self.sessions.spawner)(&mut cmd).ok()?;
        proc.home = home;
        Some(proc)
    }

    /// Start a process that stays for later turns. `None` while warm starts are paused.
    fn start(&self, turn: &Turn<'_>, handoff: &mut dyn FnMut()) -> Option<Outcome> {
        let paused = {
            let state = self.sessions.lock();
            state.closed || state.cooldown_until.is_some_and(|until| Instant::now() < until)
        };
        if paused {
            return None;
        }
        let prompt = cli_prompt_with_image_names(turn.request).ok()?;
        // The prompt arrives on stdin. The CLI drops one passed as an argument.
        let mut cmd = self.command();
        cmd.args(["--input-format", "stream-json"]);
        let outcome = match self.spawn(turn, cmd) {
            Some(proc) => self.drive(turn, proc, Some(prompt), None, handoff),
            None => Outcome::NotStarted,
        };
        if matches!(outcome, Outcome::NotStarted) {
            self.sessions.lock().cooldown_until = Some(Instant::now() + COOLDOWN);
        }
        Some(outcome)
    }

    /// Continue a stored conversation in a process that ends with this turn.
    fn resume(&self, turn: &Turn<'_>, id: &str, prompt: &str, handoff: &mut dyn FnMut()) -> Outcome {
        let mut cmd = self.command();
        cmd.args(["--conversation", id]).arg(format!("--print={prompt}"));
        match self.spawn(turn, cmd) {
            Some(proc) => self.drive(turn, proc, None, Some(id), handoff),
            None => Outcome::NotStarted,
        }
    }

    /// Follow one turn to its result. `prompt` is `None` when the arguments carry it.
    fn drive(
        &self,
        turn: &Turn<'_>,
        mut proc: Proc,
        prompt: Option<String>,
        expected: Option<&str>,
        handoff: &mut dyn FnMut(),
    ) -> Outcome {
        let keep = prompt.is_some();
        let outputs = generated_media::Outputs::new(
            "agy", None, proc.home.as_ref().map(|home| home.path()),
        ).ignoring_existing();
        let reused = keep && expected.is_some();
        let label = match (keep, expected) {
            (true, None) => "warm session started",
            (true, Some(_)) => "warm session reused",
            (false, _) => "conversation resumed",
        };
        proc.clear_stderr();
        match prompt {
            Some(prompt) => if !proc.send(&prompt) { return Outcome::NotStarted },
            None => proc.close_input(),
        }
        let sent = Instant::now();
        let idle_limit = turn.runner.output_timeout("agy");
        let deadline = activity_deadline(turn.started, idle_limit);
        let saw_terminal = AtomicBool::new(false);
        let (mut id, mut last) = (None::<String>, None::<Instant>);
        // Held until work starts, so a turn that falls back leaves no trace of its own failure.
        let (mut held, mut working) = (Vec::<Vec<u8>>::new(), false);
        let mut kept = Vec::<u8>::new();
        loop {
            let interrupted = thread_prompt_interrupted();
            let expired = if deadline.is_some_and(|at| Instant::now() >= at) {
                Some("cli_timeout")
            } else if deadline.is_some() && last.unwrap_or(sent).elapsed() >= idle_limit {
                Some("cli_idle_timeout")
            } else {
                None
            };
            // The process holds the prompt, so a turn that ends here still counts as launched.
            if (interrupted || expired.is_some()) && !working {
                turn.accept(label, handoff);
            }
            if interrupted {
                return Outcome::Settled(Err(PromptError::InvalidInput("prompt_interrupted".into())));
            }
            if let Some(code) = expired {
                return turn.fail(PromptError::Timeout(code.into()), &saw_terminal);
            }
            if !working && (last.is_none() && sent.elapsed() >= FIRST_EVENT_LIMIT
                || stderr_indicates_auth_prompt(&proc.stderr()))
            {
                return Outcome::NotStarted;
            }
            let mut line = match proc.next(POLL) {
                process::Read::Line(line) => line,
                process::Read::Waiting => continue,
                process::Read::Closed if !working => return Outcome::NotStarted,
                process::Read::Closed => {
                    let error = cli_runner_io::cli_exit_failure("agy", None, &proc.stderr(), &kept);
                    return turn.refuse(&proc, &kept, error, &saw_terminal);
                }
            };
            last = Some(Instant::now());
            let mut event = match serde_json::from_slice::<Value>(&line) {
                Ok(event) => event,
                Err(_) if !working => return Outcome::NotStarted,
                Err(_) => Value::Null,
            };
            if let Some(found) = Event::conversation_id(&event) {
                let known = expected.or(id.as_deref());
                if !valid_id(found) || known.is_some_and(|known| known != found) {
                    if !working {
                        return Outcome::NotStarted;
                    }
                    let error = PromptError::Backend("agy_conversation_mismatch".into());
                    return turn.fail(error, &saw_terminal);
                }
                id = Some(found.to_owned());
            }
            let kind = Event::of(&event);
            let error = match (kind, event.as_object()) {
                (Event::Result, Some(object)) => cli_runner_io::agy_result_error(object),
                _ => None,
            };
            if !working {
                if matches!(kind, Event::Setup) {
                    held.push(line);
                    if held.len() > 64 { return Outcome::NotStarted; }
                    continue;
                }
                if matches!(kind, Event::Error) || error.as_ref().is_some_and(|e| !reused && !is_final(e)) {
                    return Outcome::NotStarted;
                }
                working = true;
                turn.accept(label, handoff);
                // Any later failure ends the turn. No other launch may repeat its work.
                // An account refused before work leaves nothing to repeat, so Auto may move on.
                if !error.as_ref().is_some_and(is_account_refusal) {
                    turn.store.block_replay(turn.prompt_id);
                }
                for line in held.drain(..) {
                    turn.emit(&line, &saw_terminal);
                }
            }
            if matches!(kind, Event::Result) && keep {
                proc.usage_for_turn(&mut event);
                line = event.to_string().into_bytes();
            }
            turn.emit(&line, &saw_terminal);
            if matches!(kind, Event::Reply | Event::Result) {
                kept.extend_from_slice(&line);
                kept.push(b'\n');
                if kept.len() > turn.runner.max_output_bytes {
                    return turn.fail(PromptError::Backend("cli_output_too_large".into()), &saw_terminal);
                }
            }
            if !matches!(kind, Event::Result) {
                continue;
            }
            if let Some(error) = error {
                return turn.refuse(&proc, &kept, error, &saw_terminal);
            }
            // A resumed process saves its conversation while it exits.
            if !keep {
                proc.wait_closed(Instant::now() + EXIT_GRACE);
            }
            let parsed = extract_cli_stream_reply_with_usage(&String::from_utf8_lossy(&kept), None);
            let reply = match outputs.merge(parsed, &[], turn.runner.media_state.as_deref()) {
                Ok(reply) => reply,
                Err(error) => return turn.fail(error, &saw_terminal),
            };
            let latency_ms = elapsed_millis_u64(turn.started);
            if !saw_terminal.load(Ordering::Acquire) {
                turn.trace(PromptTraceEvent::new("done", "Done", &reply, "ok", latency_ms));
            }
            cli_runner_io::report_account(
                turn.runner.media_state.as_deref(), "agy", false, (&[], &[]), None,
            );
            // Later turns of a session may leave the id out.
            if let Some(id) = id.or_else(|| expected.map(str::to_owned)) {
                self.remember(turn.request, id, &reply, keep.then_some(proc));
            }
            return Outcome::Settled(Ok(PromptExecutionOutput {
                reply,
                provider: turn.request.provider.clone(),
                model: turn.model.to_owned(),
                latency_ms: Some(latency_ms),
            }));
        }
    }
}

impl Turn<'_> {
    fn trace(&self, event: PromptTraceEvent) {
        self.store.push_event(self.prompt_id, event);
    }

    fn emit(&self, line: &[u8], saw_terminal: &AtomicBool) {
        emit_stream_line_to_trace(line, self.prompt_id, self.store, self.started, saw_terminal);
    }

    /// The process owns this turn from here on, so queued input is spent.
    fn accept(&self, detail: &str, handoff: &mut dyn FnMut()) {
        self.announce(detail);
        handoff();
    }

    fn announce(&self, detail: &str) {
        let mut route = json!({"provider": self.request.provider, "model": self.model});
        let mut args = self.cmd.get_args();
        if let Some(level) = args.find(|arg| *arg == "--effort")
            .and_then(|_| normalize_agy_effort(args.next()?.to_str()))
        {
            route["effort"] = json!(level);
        }
        self.trace(PromptTraceEvent::new(
            "status", &format!("Running {} CLI", self.request.provider), detail, "running", 0,
        ).with_execution(route));
        self.store.cli_started(self.prompt_id);
    }

    fn fail(&self, error: PromptError, saw_terminal: &AtomicBool) -> Outcome {
        if !saw_terminal.load(Ordering::Acquire) {
            self.trace(PromptTraceEvent::new(
                "error", "CLI failed", &error.to_string(), "error", elapsed_millis_u64(self.started),
            ));
        }
        Outcome::Settled(Err(error))
    }

    /// Fail with an error the provider reported, which may put the account on hold.
    fn refuse(&self, proc: &Proc, output: &[u8], error: PromptError, saw_terminal: &AtomicBool) -> Outcome {
        cli_runner_io::report_account(
            self.runner.media_state.as_deref(), "agy", false, (&proc.stderr(), output), Some(&error),
        );
        self.fail(error, saw_terminal)
    }
}

fn is_account_refusal(error: &PromptError) -> bool {
    matches!(error, PromptError::QuotaExhausted(_) | PromptError::ProviderOutage(_))
}

/// A result that a fresh launch would only repeat, or that may follow unreported work.
fn is_final(error: &PromptError) -> bool {
    match error {
        error if is_account_refusal(error) => true,
        PromptError::Backend(code) => [
            AGY_NEEDS_PERMISSION, "agy_status_print_timeout", "agy_status_cancelled",
        ].contains(&code.as_str()),
        _ => false,
    }
}

fn is_print(arg: &OsStr) -> bool {
    arg.to_string_lossy().starts_with("--print=")
}

/// The id becomes a command argument, so it must not look like a flag.
fn valid_id(id: &str) -> bool {
    id.len() <= 128
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
