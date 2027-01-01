//! The bus cursor orders all domains. A snapshot replaces state through its
//! fence, then the subscription supplies strictly later events. Never replay
//! historical readings containing stop or owner state.
use super::*;
use crate::sse::{EventBus, EventSubscription, LiveEvent, RecvOutcome, SequencedEvent};
use obp::{Hello, ScalarTick};

pub(super) const SCALARS: u64 = 1;
pub(super) const THEME_PATCH: u64 = 2;

pub(super) struct Feed {
    pub hello: Hello,
    bus: EventBus,
    subscription: EventSubscription,
    initial: Value,
    scalars: bool,
    pub(super) theme_patch: bool,
}

fn epoch(bus: &EventBus) -> u64 {
    u64::from_str_radix(bus.epoch(), 16).expect("bus epoch is 16 hex digits")
}

// pace::project_status reports remaining weighted tokens in millions. Only
// encode lossless changes. Missing, malformed or out-of-range values require
// a full reading so the client can establish a new base (including nulls).
fn remaining(value: &Value) -> Option<i32> {
    let millions = value.as_f64()?;
    let tokens = (millions * 1e6).round();
    (tokens >= 0.0 && tokens <= f64::from(i32::MAX) && tokens / 1e6 == millions)
        .then_some(tokens as i32)
}

fn reset_seconds(status: &Value) -> Option<(DateTime<chrono::FixedOffset>, i32)> {
    let parse = |key: &str| DateTime::parse_from_rfc3339(status[key].as_str()?).ok();
    let reset = parse("reset")?;
    let observed = parse("updated_at")?;
    if reset < observed || reset.timestamp_subsec_nanos() != 0 {
        return None;
    }
    let seconds = i32::try_from(reset.timestamp() - observed.timestamp()).ok()?;
    Some((observed, seconds))
}

fn scalar_delta(before: &Value, after: &Value) -> Option<Vec<u8>> {
    let (old, new) = (before.as_object()?, after.as_object()?);
    if old.len() != new.len() || !after["error"].is_null() {
        return None;
    }
    // SCALARS clients derive display summaries from counters and time.
    // Full readings include them for reference, but ticks invalidate them.
    // Only known-to-known summary changes qualify, never availability changes.
    for (key, next) in new {
        let prev = old.get(key)?;
        if prev == next {
            continue;
        }
        match key.as_str() {
            "session_left_m" | "weekly_left_m" | "reset" | "updated_at" => {}
            "pace_line" if prev.is_string() && next.is_string() => {}
            "weekly_pct" | "session_pct" | "weekly_elapsed_pct"
                if prev.is_number() && next.is_number() => {}
            _ => return None,
        }
    }
    // Validate both complete bases, even when only one counter changed.
    let (prev, old_seconds) = reset_seconds(before)?;
    let (next, new_seconds) = reset_seconds(after)?;
    // Bit 2 tracks the countdown at each poll, even with a fixed deadline.
    // A changed deadline with no countdown change cannot be represented.
    let advanced = before["updated_at"] != after["updated_at"];
    let reset_changed = before["reset"] != after["reset"];
    if (advanced && next <= prev) || (reset_changed && new_seconds == old_seconds) {
        return None;
    }
    let changes = ScalarTick {
        tokens: remaining(&after["session_left_m"])? - remaining(&before["session_left_m"])?,
        quota_remaining: remaining(&after["weekly_left_m"])? - remaining(&before["weekly_left_m"])?,
        reset_seconds: new_seconds - old_seconds,
        ..Default::default()
    };
    // Polls within the same second can advance the base without wire bytes.
    Some(obp::encode_delta(ScalarTick::default(), changes).unwrap_or_default())
}

fn sensitive(event: &SequencedEvent) -> bool {
    matches!(&event.event, LiveEvent::LocalReadingUpdated { snapshot, .. }
        if ["estop", "approvals", "secrets"].iter().any(|k| snapshot.get(k).is_some()))
}

impl Feed {
    pub(super) fn subscribe(
        bus: &EventBus,
        snap: &Snapshot,
        bundle_hash: [u8; 32],
    ) -> Result<Self, Response> {
        let subscription = bus
            .subscribe(None)
            .map_err(|_| error(503, "subscription_unavailable"))?;
        let hello = Hello {
            version: obp::VERSION,
            epoch: epoch(bus),
            cursor: bus.latest_id(),
            schema_hash: Sha256::digest(
                b"obp.v1/status+theme;session_left+weekly_left+reset_s;sequenced_event+ui_theme_changed;client_request_id+patch;revision",
            )
            .into(),
            bundle_hash,
            capabilities_mask: SCALARS | THEME_PATCH,
        };
        Ok(Self {
            hello,
            bus: bus.clone(),
            subscription,
            initial: sanitized_status(snap),
            scalars: false,
            theme_patch: false,
        })
    }

    fn retained_status(&self) -> Value {
        // Recover the latest reading through the fence, including after lag
        // eviction. Ignore incremental/truncated markers as snapshot bases.
        self.bus
            .replay_since(0)
            .into_iter()
            .rev()
            .find_map(|e| match e.event {
                LiveEvent::LocalReadingUpdated { snapshot, .. }
                    if e.id <= self.hello.cursor && snapshot["truncated"] != true =>
                {
                    Some(snapshot)
                }
                _ => None,
            })
            .unwrap_or_else(|| self.initial.clone())
    }

    fn snapshot(&mut self, out: &mut impl Write, caller: &Caller) -> io::Result<()> {
        let mut theme = Value::Null;
        let mut status = caller
            .dir
            .as_deref()
            .and_then(crate::runtime::load_live_status)
            .map_or_else(|| self.retained_status(), |current| sanitize(&current));
        // Retained readings are never a source of authority or owner requests.
        // Only the current local stop state may enter a replacement snapshot.
        if let Some(fields) = status.as_object_mut() {
            for key in ["estop", "approvals", "secrets"] {
                fields.remove(key);
            }
        }
        if let Some(dir) = &caller.dir {
            if status.is_object() {
                status["estop"] = json!({"active": crate::estop::active(dir)});
            }
            let reply = crate::ui_theme::respond_ui_theme_get(dir);
            if reply.status == 200 {
                theme = serde_json::from_slice(&reply.body)?;
            }
        }
        self.initial = status.clone();
        packet(
            out,
            obp::SNAPSHOT,
            obp::ENTITIES,
            &json!({
                "epoch": self.hello.epoch, "cursor": self.hello.cursor, "status": status, "theme": theme
            }),
        )
    }

    pub(super) fn negotiate(
        &mut self,
        out: &mut impl Write,
        caller: &Caller,
        client: Hello,
    ) -> io::Result<bool> {
        if client.schema_hash != self.hello.schema_hash
            || client.bundle_hash != self.hello.bundle_hash
        {
            packet(
                out,
                obp::ERROR,
                obp::CONTROL,
                &json!({"error":"schema_or_bundle_mismatch"}),
            )?;
            return Ok(false);
        }
        let negotiated = self.hello.capabilities_mask & client.capabilities_mask;
        self.scalars = negotiated & SCALARS != 0;
        self.theme_patch = negotiated & THEME_PATCH != 0;
        // Scalar differences need a known common base. A new scalar connection
        // always starts with the full reading, even when its cursor is current.
        if !self.scalars
            && client.epoch != 0
            && client.epoch == self.hello.epoch
            && client.cursor <= self.hello.cursor
        {
            let fence = self.hello.cursor;
            let mut replay = self.bus.replay_since(client.cursor);
            replay.retain(|e| e.id <= fence);
            if replay.len() as u64 == fence - client.cursor
                && replay
                    .iter()
                    .enumerate()
                    .all(|(i, e)| e.id == client.cursor + i as u64 + 1 && !sensitive(e))
            {
                self.hello.cursor = client.cursor;
                for event in replay {
                    self.delta(out, &event)?;
                }
                return Ok(true);
            }
        }
        self.snapshot(out, caller)?;
        Ok(true)
    }

    fn delta(&mut self, out: &mut impl Write, event: &SequencedEvent) -> io::Result<()> {
        if let LiveEvent::LocalReadingUpdated { snapshot, .. } = &event.event
            && snapshot["truncated"] != true
        {
            if self.scalars {
                if *snapshot == self.initial {
                    self.hello.cursor = event.id;
                    return Ok(());
                }
                if let Some(wire) = scalar_delta(&self.initial, snapshot) {
                    if !wire.is_empty() {
                        websocket::send(out, 2, &wire)?;
                    }
                    self.initial = snapshot.clone();
                    self.hello.cursor = event.id;
                    return Ok(());
                }
            }
            // Mixed changes and unknown transitions replace the scalar base.
            self.initial = snapshot.clone();
        }
        let domain = match &event.event {
            LiveEvent::LocalReadingUpdated { snapshot, .. } if snapshot.get("estop").is_some() => {
                obp::ESTOP
            }
            LiveEvent::LocalReadingUpdated { snapshot, .. }
                if snapshot.get("approvals").is_some() =>
            {
                obp::APPROVALS
            }
            LiveEvent::LocalReadingUpdated { snapshot, .. }
                if snapshot.get("secrets").is_some() =>
            {
                obp::SECRETS
            }
            _ => obp::ENTITIES,
        };
        packet(out, obp::ENTITY_DELTA, domain, event)?;
        self.hello.cursor = event.id;
        Ok(())
    }

    pub(super) fn wait_readable(
        &self,
        stream: &HttpStream,
        ready: bool,
        shutdown: &AtomicBool,
        wait: Duration,
    ) -> io::Result<bool> {
        let wake = Arc::new(crate::socket_wake::SocketWake::new()?);
        let armed = self.subscription.arm_socket(&wake, ready, shutdown);
        // Check the socket even with a backlog so commands cannot starve.
        stream.wait_readable(&wake, if armed { wait } else { Duration::ZERO })
    }

    pub(super) fn poll(
        &mut self,
        out: &mut impl Write,
        caller: &Caller,
        wait: Duration,
    ) -> io::Result<bool> {
        match self.subscription.recv_timeout(wait) {
            RecvOutcome::Timeout => return Ok(true),
            RecvOutcome::Closed => return Ok(false),
            RecvOutcome::Event(event) if event.epoch == self.bus.epoch() => {
                if event.id <= self.hello.cursor {
                    return Ok(true);
                }
                if self.hello.cursor.checked_add(1) == Some(event.id) {
                    self.delta(out, &event)?;
                    return Ok(true);
                }
            }
            RecvOutcome::Event(_) => {}
            // Only a lag eviction releases the subscription slot. For other
            // gaps retain the queue and skip events through the new fence.
            RecvOutcome::Lagged => {
                self.subscription = self.bus.subscribe(None).map_err(io::Error::other)?;
            }
        }
        self.hello.epoch = epoch(&self.bus);
        self.hello.cursor = self.bus.latest_id();
        self.snapshot(out, caller)?;
        Ok(true)
    }
}
