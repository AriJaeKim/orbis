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
    tick: ScalarTick,
    scalars: bool,
    pub(super) theme_patch: bool,
}

fn epoch(bus: &EventBus) -> u64 {
    u64::from_str_radix(bus.epoch(), 16).expect("bus epoch is 16 hex digits")
}

fn tick(status: &Value) -> ScalarTick {
    let value = |key: &str| {
        status[key]
            .as_i64()
            .and_then(|n| n.try_into().ok())
            .unwrap_or_default()
    };
    ScalarTick {
        tokens: value("tokens"),
        quota_remaining: value("quota_remaining"),
        reset_seconds: value("reset_seconds"),
        pace_per_minute: value("pace_per_minute"),
        queued: value("queued"),
        active: status["active"]
            .as_u64()
            .and_then(|n| n.try_into().ok())
            .unwrap_or_default(),
    }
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
                b"obp.v1/status+theme;sequenced_event;client_request_id+patch;revision",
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
            tick: ScalarTick::default(),
            scalars: false,
            theme_patch: false,
        })
    }

    fn snapshot(&mut self, out: &mut impl Write, caller: &Caller) -> io::Result<()> {
        // Recover the latest reading through the fence, including after lag
        // eviction. Ignore incremental/truncated markers as snapshot bases.
        let mut status = self
            .bus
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
            .unwrap_or_else(|| self.initial.clone());
        let mut theme = Value::Null;
        if let Some(current) = caller
            .dir
            .as_deref()
            .and_then(crate::runtime::load_live_status)
        {
            status = sanitize(&current);
        }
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
        self.tick = tick(&status);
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
            let owner_change = ["estop", "approvals", "secrets"]
                .iter()
                .any(|k| snapshot.get(k).is_some() && snapshot[*k] != self.initial[*k]);
            self.initial = snapshot.clone();
            // Scalar clients opt out of full reading replacements. Their
            // implicit base is discarded at every disconnect or cursor gap.
            if self.scalars {
                let next = tick(snapshot);
                if let Some(wire) = obp::encode_delta(self.tick, next) {
                    websocket::send(out, 2, &wire)?;
                }
                self.tick = next;
                if !owner_change {
                    self.hello.cursor = event.id;
                    return Ok(());
                }
            }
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
