impl ConfigSync {
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            root: root.into(),
            run: Mutex::default(),
            polling: AtomicBool::new(false),
            live: Mutex::default(),
            viewed: Mutex::default(),
            #[cfg(test)]
            remote: Mutex::default(),
            #[cfg(test)]
            entered_cycle: Mutex::default(),
        }
    }

    fn live_if_current(&self, epoch: u64, update: impl FnOnce(&mut Live)) {
        let mut live = locked(&self.live);
        if live.epoch == epoch {
            update(&mut live);
        }
    }

    fn toggles(&self) -> ToggleStore {
        ToggleStore::new(&self.root)
    }

    /// `None` until a role is chosen. A damaged file is an error, never a default.
    fn read(&self) -> Result<Option<State>, Code> {
        let load = || -> Option<Option<State>> {
            storage::verify_dir_no_reparse(&self.root).ok()?;
            let path = self.root.join(FILE);
            if !storage::regular_exists_no_follow(&path).ok()? {
                return Some(None);
            }
            let bytes = storage::read(&path, MAX_BYTES + 16 * 1024).ok()?;
            decode_state(&bytes).map(Some)
        };
        load().ok_or(UNAVAILABLE)
    }

    /// [`Self::read`] for the polled status. A poll only stats the file. The copy is read
    /// and verified again after the file changes.
    fn read_for_view(&self) -> Result<Option<Arc<State>>, Code> {
        // Taken before the read, so a write in between is picked up by the next poll.
        let stamp = std::fs::symlink_metadata(self.root.join(FILE))
            .ok()
            .filter(|meta| meta.file_type().is_file())
            .and_then(|meta| Some((meta.len(), meta.modified().ok()?)));
        let mut viewed = locked(&self.viewed);
        if let Some((at, state)) = viewed.as_ref()
            && Some(*at) == stamp
        {
            return Ok(Some(state.clone()));
        }
        *viewed = None;
        let state = self.read()?.map(Arc::new);
        *viewed = stamp.zip(state.clone());
        Ok(state)
    }

    /// No network operation while holding the cross-process store lock.
    fn change(
        &self,
        create: bool,
        apply: impl FnOnce(&mut State) -> Result<(), Code>,
    ) -> Result<Option<State>, Code> {
        self.change_with_live(create, apply, |_| {})
    }

    /// Like [`Self::change`], updating `live` under the store lock after commit.
    fn change_with_live(
        &self,
        create: bool,
        apply: impl FnOnce(&mut State) -> Result<(), Code>,
        update_live: impl FnOnce(&mut Live),
    ) -> Result<Option<State>, Code> {
        self.change_then_live(create, |state| apply(state).map(|()| || Ok(())), update_live)
    }

    /// Like [`Self::change`], with a second step that `apply` returns. It runs under the
    /// same lock, only after the new state is saved. If it fails, the old state is restored.
    fn change_then_live<F: FnOnce() -> Result<(), Code>>(
        &self,
        create: bool,
        apply: impl FnOnce(&mut State) -> Result<F, Code>,
        update_live: impl FnOnce(&mut Live),
    ) -> Result<Option<State>, Code> {
        storage::verify_dir_no_reparse(&self.root).map_err(|_| UNAVAILABLE)?;
        let path = self.root.join(FILE);
        let _guard =
            storage::store_lock(&path.with_extension("json.lock")).map_err(|_| UNAVAILABLE)?;
        let old = self.read()?;
        let mut next = match &old {
            Some(state) => state.clone(),
            None if !create => return Ok(None),
            None => State {
                schema_version: SCHEMA_VERSION,
                node_id: storage::nonce().map_err(|_| UNAVAILABLE)?,
                role: PeerRole::Worker,
                peers: BTreeMap::new(),
                snapshot: None,
                last_sync_at_ms: None,
            },
        };
        let then = apply(&mut next)?;
        let changed = old.as_ref() != Some(&next);
        if changed {
            let bytes = serde_json::to_vec(&next).map_err(|_| UNAVAILABLE)?;
            if !next.valid() {
                return Err(UNAVAILABLE);
            }
            storage::atomic_private(&path, &bytes).map_err(|_| UNAVAILABLE)?;
        }
        let done = then();
        if changed && done.is_err() {
            let restored = match &old {
                Some(state) => serde_json::to_vec(state)
                    .ok()
                    .and_then(|bytes| storage::atomic_private(&path, &bytes).ok()),
                None => std::fs::remove_file(&path).ok(),
            };
            // A same-size write within one clock tick leaves the file stamp unchanged.
            *locked(&self.viewed) = None;
            restored.ok_or(UNAVAILABLE)?;
        }
        done?;
        if changed {
            if let Some(previous) = old.and_then(|state| state.snapshot)
                && next.role != PeerRole::Worker
                && next.snapshot.as_ref().is_some_and(|s| {
                    s.source_node_id == previous.source_node_id
                        && s.config_revision > previous.config_revision
                })
            {
                let mut live = locked(&self.live);
                if live.bases.len() == 4 {
                    live.bases.pop_front();
                }
                live.bases.push_back(previous);
            }
            // A same-size write within one clock tick leaves the file stamp unchanged.
            *locked(&self.viewed) = None;
        }
        update_live(&mut locked(&self.live));
        Ok(Some(next))
    }

    /// Give changed settings on Main a new revision, higher than `above`.
    fn publish(&self, above: Option<u64>) -> Result<Option<State>, Code> {
        self.change(false, |state| {
            if state.role != PeerRole::Main {
                return Ok(());
            }
            let toggles = self.toggles().load().map_err(|_| "toggles_unavailable")?;
            let config = json!(SyncableConfigSnapshot::project(&toggles));
            let old = state.snapshot.as_ref();
            if above.is_none()
                && old.is_some_and(|s| s.source_node_id == state.node_id && s.config == config)
            {
                return Ok(());
            }
            let base = old.map_or(0, |s| s.config_revision).max(above.unwrap_or(0));
            if base >= MAX_REVISION {
                return Err("config_revision_exhausted");
            }
            let now = Utc::now().timestamp_millis();
            let next =
                Envelope::seal(config, base + 1, now, &state.node_id).map_err(|e| e.code())?;
            if serde_json::to_vec(&next).map_or(true, |bytes| bytes.len() > MAX_BYTES) {
                return Err("config_snapshot_too_large");
            }
            state.snapshot = Some(next);
            state.last_sync_at_ms = Some(now);
            Ok(())
        })
    }

    /// Verify, record, then apply a snapshot. Nothing changes if a check or a write fails.
    /// A stop between the two writes is repaired by the next cycle, which applies it again.
    #[cfg(test)]
    fn accept(
        &self,
        next: Snapshot,
        trusted: impl FnOnce(&State) -> bool,
    ) -> Result<Option<State>, Code> {
        self.accept_with_live(next, trusted, |live, now| live.synced = Some(now))
    }

    fn accept_with_live(
        &self,
        next: Snapshot,
        trusted: impl FnOnce(&State) -> bool,
        update_live: impl FnOnce(&mut Live, i64),
    ) -> Result<Option<State>, Code> {
        let now = Utc::now().timestamp_millis();
        self.change_then_live(
            false,
            |state| {
                // Roles may have changed while the request was in flight.
                if !trusted(state) {
                    return Err("peer_not_main");
                }
                next.verify_after(state.snapshot.as_ref())
                    .map_err(|e| e.code())?;
                let config = SyncableConfigSnapshot::decode(&next.config)
                    .ok_or("unsupported_config_field")?;
                if state.snapshot.as_ref() != Some(&next) {
                    state.snapshot = Some(next);
                    state.last_sync_at_ms = Some(now);
                }
                // Applying an unchanged snapshot also undoes local edits to shared settings.
                Ok(move || self.toggles().apply_synced(&config, now))
            },
            |live| update_live(live, now),
        )
    }

    fn prepare_conditional_cache(
        &self,
        epoch: u64,
        peer_name: &str,
        has_payload: bool,
    ) -> Option<(String, Wire)> {
        // Require still needs the base for signed deltas. The transport forbids
        // conditional 304 reuse in that mode.
        let mut live = locked(&self.live);
        if live.epoch != epoch {
            return None;
        }
        if has_payload {
            live.peer_etags.remove(peer_name);
            return None;
        }
        live.peer_etags.get(peer_name).cloned()
    }

    fn send(
        &self,
        epoch: u64,
        peer: &PeerEndpoint,
        payload: Option<&Snapshot>,
        probe: bool,
    ) -> Reply {
        #[cfg(test)]
        if let Some(remotes) = locked(&self.remote).clone() {
            let Some((remote, caller)) = remotes.get(&peer.name) else {
                return Reply::Unreachable;
            };
            let reply = match payload {
                Some(next) => remote.receive_config(caller, next.clone()),
                None => remote.serve_config(),
            };
            return reply.map_or(Reply::Refused, |wire| Reply::Ready(Box::new(wire)));
        }
        // An explicit refusal or invalid reply isn't offline, so it never starts fallback.
        let cached = self.prepare_conditional_cache(epoch, &peer.name, payload.is_some());
        let result = transfer::fetch(cached.as_ref(), probe, |inm| {
            crate::tailnet_dispatch::config_sync_conditional(&self.toggles(), peer, payload, inm)
        });
        match result {
            Err(Failure::Unreachable | Failure::NotWritten { unreachable: true }) => {
                self.live_if_current(epoch, |live| {
                    live.peer_etags.remove(&peer.name);
                });
                Reply::Unreachable
            }
            Err(Failure::Refused | Failure::NotWritten { unreachable: false }) => {
                self.live_if_current(epoch, |live| {
                    live.peer_etags.remove(&peer.name);
                });
                Reply::Refused
            }
            Ok((wire, tag)) => {
                self.live_if_current(epoch, |live| {
                    if payload.is_none() && let Some(tag) = tag {
                        live.peer_etags.insert(peer.name.clone(), (tag, wire.clone()));
                    } else {
                        live.peer_etags.remove(&peer.name);
                    }
                });
                Reply::Ready(Box::new(wire))
            }
        }
    }

    fn see(&self, epoch: u64, name: &str, role: Option<PeerRole>, status: Code) {
        self.live_if_current(epoch, |live| {
            live.peers.insert(name.into(), Seen { role, status });
        });
    }

    fn push_if_needed(
        &self,
        epoch: u64,
        peer: &PeerEndpoint,
        ours: &Snapshot,
        wire: &Wire,
    ) -> Code {
        let name = &peer.name;
        if wire.snapshot.as_ref() == Some(ours) {
            self.live_if_current(epoch, |live| {
                live.rejected_pushes.remove(name);
            });
            return "in_sync";
        }
        let remote_tag = fw_http_proto::etag(&serde_json::to_vec(wire).expect("serializable peer config"));
        if locked(&self.live).rejected_pushes.get(name).is_some_and(|last| {
            last.endpoint == *peer && last.digest == ours.sha256
                && last.remote_tag == remote_tag && Instant::now() < last.retry_at
        }) {
            return "refused";
        }
        let reply = self.send(epoch, peer, Some(ours), false);
        let status = match reply {
            Reply::Ready(ack) if ack.snapshot.as_ref() == Some(ours) => "in_sync",
            Reply::Unreachable => "offline",
            Reply::Refused | Reply::Ready(_) => "refused",
        };
        self.live_if_current(epoch, |live| {
            live.rejected_pushes.remove(name);
            if status == "refused" {
                live.rejected_pushes.insert(name.clone(), RejectedPush {
                    endpoint: peer.clone(),
                    digest: ours.sha256.clone(),
                    remote_tag,
                    retry_at: Instant::now() + REJECTED_PUSH_RETRY,
                });
            }
        });
        status
    }

    /// Main: read every peer, move above their revisions, then update peers that differ.
    /// Main's own settings always win. One bad peer never blocks the others.
    fn lead(&self, epoch: u64, links: &BTreeMap<String, PeerEndpoint>) -> Result<(), Code> {
        let mut state = self.publish(None)?.ok_or(UNAVAILABLE)?;
        let mut ready = Vec::new();
        let mut rival = false;
        for (name, peer) in links {
            match self.send(epoch, peer, None, true) {
                Reply::Unreachable => self.see(epoch, name, None, "offline"),
                Reply::Refused => self.see(epoch, name, None, "refused"),
                Reply::Ready(wire) => {
                    rival |= wire.role == PeerRole::Main;
                    self.see(epoch, name, Some(wire.role), "stale");
                    ready.push((name, peer, wire));
                }
            }
        }
        if rival {
            // Two Mains must not outbid each other. Peers keep the one they chose.
            return Err("another_main");
        }
        let mut healthy = Vec::new();
        for (name, peer, wire) in ready {
            if locked(&self.live).epoch != epoch {
                return Ok(());
            }
            let ours = state.snapshot.as_ref().ok_or(UNAVAILABLE)?;
            let theirs = wire.snapshot.as_ref().filter(|s| s.verify().is_ok());
            if let Some(theirs) = theirs
                && theirs.config_revision >= ours.config_revision
                && theirs != ours
            {
                let revision = theirs.config_revision;
                if revision >= MAX_REVISION || revision - ours.config_revision > MAX_REVISION_JUMP {
                    self.see(epoch, name, Some(wire.role), "refused");
                    continue;
                }
                state = self.publish(Some(revision))?.ok_or(UNAVAILABLE)?;
            }
            healthy.push((name, peer, wire));
        }
        let ours = state.snapshot.as_ref().ok_or(UNAVAILABLE)?;
        for (name, peer, wire) in healthy {
            if locked(&self.live).epoch != epoch {
                return Ok(());
            }
            let status = self.push_if_needed(epoch, peer, ours, &wire);
            self.see(epoch, name, Some(wire.role), status);
        }
        self.live_if_current(epoch, |live| {
            live.synced = Some(Utc::now().timestamp_millis());
        });
        Ok(())
    }

    /// Backup and workers: mirror Main. Only an unreachable Main permits fallback.
    fn follow(
        &self,
        epoch: u64,
        state: &State,
        links: &BTreeMap<String, PeerEndpoint>,
    ) -> Result<bool, Code> {
        let Some(main) = state.peer_with(PeerRole::Main) else {
            return if state.role == PeerRole::Backup {
                Err("main_not_selected")
            } else {
                Ok(false)
            };
        };
        let endpoint = links.get(main).ok_or("main_not_linked")?;
        match self.send(epoch, endpoint, None, false) {
            Reply::Refused => {
                self.see(epoch, main, None, "refused");
                return Err("main_refused");
            }
            Reply::Ready(wire) => {
                self.see(epoch, main, Some(wire.role), "stale");
                let next = wire
                    .snapshot
                    .filter(|_| wire.authority_source == Some(AuthoritySource::Main))
                    .filter(|_| wire.role == PeerRole::Main)
                    .ok_or("main_not_ready")?;
                if wire.node_id.as_ref() != Some(&next.source_node_id) {
                    return Err("snapshot_not_from_main");
                }
                self.accept_with_live(
                    next,
                    |s| s.peer_with(PeerRole::Main) == Some(main),
                    |live, now| {
                        if live.epoch == epoch {
                            live.synced = Some(now);
                        }
                    },
                )?;
                self.see(epoch, main, Some(PeerRole::Main), "in_sync");
                return Ok(false);
            }
            Reply::Unreachable => self.see(epoch, main, None, "offline"),
        }
        if state.role == PeerRole::Backup {
            return state
                .snapshot
                .is_some()
                .then_some(true)
                .ok_or("main_offline");
        }
        let backup = state.peer_with(PeerRole::Backup).ok_or("main_offline")?;
        // `assign` clears the copy when Main changes, so this one identifies the current Main.
        let known = state.snapshot.as_ref().ok_or("main_not_verified")?;
        let endpoint = links.get(backup).ok_or("backup_not_linked")?;
        let wire = match self.send(epoch, endpoint, None, false) {
            Reply::Unreachable => {
                self.see(epoch, backup, None, "offline");
                return Err("main_and_backup_offline");
            }
            Reply::Refused => {
                self.see(epoch, backup, None, "refused");
                return Err("backup_refused");
            }
            Reply::Ready(wire) => wire,
        };
        self.see(epoch, backup, Some(wire.role), "stale");
        let next = wire
            .snapshot
            .filter(|_| wire.role == PeerRole::Backup && wire.authority_source.is_some())
            .ok_or("backup_not_ready")?;
        // The backup may only relay the Main this computer has already synced with.
        if known.source_node_id != next.source_node_id {
            return Err("snapshot_not_from_main");
        }
        // Main could not move above a larger jump when it returns.
        if next.config_revision.saturating_sub(known.config_revision) > MAX_REVISION_JUMP {
            return Err("config_revision_conflict");
        }
        self.accept_with_live(
            next,
            |s| {
                s.peer_with(PeerRole::Main) == Some(main)
                    && s.peer_with(PeerRole::Backup) == Some(backup)
                    && s.snapshot
                        .as_ref()
                        .is_some_and(|s| s.source_node_id == known.source_node_id)
            },
            |live, now| {
                if live.epoch == epoch {
                    live.synced = Some(now);
                }
            },
        )?;
        self.see(epoch, backup, Some(PeerRole::Backup), "in_sync");
        Ok(true)
    }
}
