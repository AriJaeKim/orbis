impl WorkloadBalancer {
    #[cfg(test)]
    pub(crate) fn set_sync_role(&self, peer: Option<&str>, role: PeerRole) -> Result<(), Code> {
        self.set_sync_role_staged(peer, role).map_err(|(_, code)| code)
    }

    /// Like [`Self::set_sync_role`], returning `(committed, code)` so callers can
    /// distinguish pre-commit failures from post-commit `publish()` failures.
    pub(crate) fn set_sync_role_staged(
        &self,
        peer: Option<&str>,
        role: PeerRole,
    ) -> Result<(), (bool, Code)> {
        if let Some(name) = peer {
            let links = self.sync_links().ok_or((false, "peer_store_unavailable"))?;
            if !links.contains_key(name) {
                return Err((false, "unknown_peer"));
            }
        }
        let sync = &self.config_sync;
        sync.change_with_live(
            true,
            |state| {
                state.assign(peer, role);
                Ok(())
            },
            |live| {
                let epoch = live.epoch.wrapping_add(1);
                *live = Live {
                    epoch,
                    ..Live::default()
                };
            },
        )
        .map_err(|code| (false, code))?;
        sync.publish(None).map(drop).map_err(|code| (true, code))
    }

    #[cfg(test)]
    pub(crate) fn forget_sync_peer(&self, name: &str) -> Result<(), Code> {
        self.forget_sync_peer_outcome(name).map(drop)
    }

    /// Remove `name`'s persisted role, returning `Ok(true)` only when an entry
    /// was actually deleted and written to disk.
    pub(crate) fn forget_sync_peer_outcome(&self, name: &str) -> Result<bool, Code> {
        let sync = &self.config_sync;
        if sync.read()?.is_none() {
            return Ok(false);
        }
        let removed = std::cell::Cell::new(None);
        sync.change_with_live(
            false,
            |state| {
                removed.set(state.peers.remove(name));
                Ok(())
            },
            |live| {
                live.peers.remove(name);
                live.peer_etags.remove(name);
                live.rejected_pushes.remove(name);
                if removed.get().is_some() {
                    live.fallback = false;
                    live.error = None;
                }
                live.epoch = live.epoch.wrapping_add(1);
            },
        )?;
        Ok(removed.get().is_some())
    }

    /// Run one cycle now. The outcome is reported by [`Self::config_sync_view`].
    pub(crate) fn sync_config(&self) {
        let sync = &self.config_sync;
        let _serial = locked(&sync.run);
        let before_epoch = locked(&sync.live).epoch;
        #[cfg(test)]
        sync.notify_cycle_entered();
        let outcome = (|| {
            let Some(state) = sync.read()?.filter(|s| !s.unconfigured()) else {
                return Ok(false);
            };
            let links = self.sync_links().ok_or("peer_store_unavailable")?;
            if state.role == PeerRole::Main {
                sync.lead(before_epoch, &links).map(|()| false)
            } else {
                sync.follow(before_epoch, &state, &links)
            }
        })();
        sync.live_if_current(before_epoch, |live| {
            live.fallback = outcome == Ok(true);
            live.error = outcome.err();
        });
    }

    pub(crate) fn poll_config_sync(self: &Arc<Self>) {
        let sync = &self.config_sync;
        if matches!(sync.read(), Ok(None)) || sync.polling.swap(true, Ordering::AcqRel) {
            return;
        }
        let b = self.clone();
        let spawned = std::thread::Builder::new()
            .name("config-sync".into())
            .spawn(move || {
                b.sync_config();
                b.config_sync.polling.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            sync.polling.store(false, Ordering::Release);
        }
    }

    /// The current copy, for an authenticated peer.
    pub(crate) fn serve_config(&self) -> Result<Wire, Code> {
        let sync = &self.config_sync;
        let mut state = sync.read()?;
        if state.as_ref().is_some_and(|s| s.role == PeerRole::Main) {
            state = sync.publish(None)?;
        }
        let role = state.as_ref().map_or(PeerRole::Worker, |s| s.role);
        let fallback = locked(&sync.live).fallback;
        Ok(Wire {
            schema_version: SCHEMA_VERSION,
            node_id: state.as_ref().map(|s| s.node_id.clone()),
            role,
            authority_source: match role {
                PeerRole::Backup if fallback => Some(AuthoritySource::BackupFallback),
                PeerRole::Main | PeerRole::Backup => Some(AuthoritySource::Main),
                PeerRole::Worker => None,
            },
            snapshot: state.and_then(|s| s.snapshot),
            delta: None,
        })
    }

    /// HTTP response for `GET /v1/peers?scope=config_sync` with `ETag` and `304 Not Modified`.
    pub(crate) fn serve_config_http(&self, head: &Head<'_>) -> Result<Response, Code> {
        self.config_sync.response(head, self.serve_config()?)
    }

    /// Accept a push only from the linked peer selected as Main on this computer.
    pub(crate) fn receive_config(&self, sender: &str, next: Snapshot) -> Result<Wire, Code> {
        let sync = &self.config_sync;
        sync.accept_with_live(
            next,
            |s| s.peer_with(PeerRole::Main) == Some(sender),
            |live, now| {
                live.synced = Some(now);
                live.fallback = false;
                live.error = None;
                live.epoch = live.epoch.wrapping_add(1);
                live.peers.insert(
                    sender.into(),
                    Seen {
                        role: Some(PeerRole::Main),
                        status: "in_sync",
                    },
                );
            },
        )?
        .ok_or("peer_not_main")?;
        self.serve_config()
    }

    /// Status for the owner. Adds the chosen role and sync status to each peer row.
    pub(crate) fn config_sync_view(&self, peers: &mut [Value]) -> Value {
        let sync = &self.config_sync;
        let (state, store_error) = match sync.read_for_view() {
            Ok(state) => (state, None),
            Err(code) => (None, Some(code)),
        };
        let state = state.as_deref();
        let live = locked(&sync.live);
        for row in peers {
            let name = row["node_id"].as_str().unwrap_or_default().to_owned();
            let seen = live.peers.get(&name);
            let role = state.and_then(|s| s.peers.get(&name));
            row["role"] = json!(role.copied().unwrap_or_default());
            row["announced_role"] = json!(seen.and_then(|s| s.role));
            row["sync_status"] = json!(seen.map_or("unknown", |s| s.status));
        }
        let error = store_error.or(live.error);
        let snapshot = state.and_then(|s| s.snapshot.as_ref());
        let role = state.map_or(PeerRole::Worker, |s| s.role);
        let unconfigured = state.is_none_or(State::unconfigured);
        let status = if error.is_some() {
            "stale"
        } else if unconfigured {
            "unconfigured"
        } else if live.fallback {
            "fallback_active"
        } else if snapshot.is_some() && live.synced.is_some() {
            "in_sync"
        } else {
            "stale"
        };
        let peer = |role| state.and_then(|s| s.peer_with(role));
        let authority = match role {
            _ if unconfigured => None,
            PeerRole::Main => Some("local"),
            PeerRole::Backup if live.fallback => Some("local"),
            _ if live.fallback => peer(PeerRole::Backup),
            _ => peer(PeerRole::Main),
        };
        let source = authority.map(|_| {
            if live.fallback {
                AuthoritySource::BackupFallback
            } else {
                AuthoritySource::Main
            }
        });
        json!({
            "schema_version": SCHEMA_VERSION,
            "local_node_id": state.map(|s| &s.node_id),
            "local_role": role,
            "active_authority": authority,
            "authority_source": source,
            "config_revision": snapshot.map_or(0, |s| s.config_revision),
            "config_sha256": snapshot.map(|s| &s.sha256),
            "updated_at_ms": snapshot.map(|s| s.updated_at_ms),
            "last_sync_at_ms": live.synced.or(state.and_then(|s| s.last_sync_at_ms)),
            "fallback_active": live.fallback,
            "status": status,
            "error": error,
        })
    }
}

#[cfg(test)]
mod etag_tests {
    use super::*;

    fn req_head(inm: Option<&str>) -> Vec<u8> {
        let mut raw =
            String::from("GET /v1/peers?scope=config_sync HTTP/1.1\r\nHost: 127.0.0.1\r\n");
        if let Some(tag) = inm {
            raw.push_str(&format!("If-None-Match: {tag}\r\n"));
        }
        raw.push_str("\r\n");
        raw.into_bytes()
    }

    #[test]
    fn config_sync_http_returns_etag_and_compact_304_until_changed() {
        let root = crate::storage::tests::temp_root("config-sync-etag");
        let b = WorkloadBalancer::new(root.clone());
        b.set_sync_role(None, PeerRole::Main).unwrap();

        let raw_first = req_head(None);
        let head_first = fw_http_proto::parse_head(&raw_first).unwrap();
        let r200 = b.serve_config_http(&head_first).unwrap();
        assert_eq!(r200.status, 200);
        let tag = r200.header("ETag").expect("ETag header").to_owned();
        assert!(!r200.body.is_empty());

        // Matching If-None-Match returns 304 Not Modified with empty body and wire size <= 512 B.
        let raw_304 = req_head(Some(&tag));
        let head_304 = fw_http_proto::parse_head(&raw_304).unwrap();
        let r304 = b.serve_config_http(&head_304).unwrap();
        assert_eq!(r304.status, 304);
        assert!(r304.body.is_empty());
        assert_eq!(r304.header("ETag"), Some(tag.as_str()));
        let wire_bytes = r304.to_bytes();
        assert!(
            wire_bytes.len() <= 512,
            "304 response exceeded 512 B: {} B",
            wire_bytes.len()
        );

        // Comma-separated list and wildcard If-None-Match also trigger 304.
        let list = format!("\"deadbeef\", {tag}");
        let raw_list = req_head(Some(&list));
        assert_eq!(
            b.serve_config_http(&fw_http_proto::parse_head(&raw_list).unwrap())
                .unwrap()
                .status,
            304
        );
        let raw_star = req_head(Some("*"));
        assert_eq!(
            b.serve_config_http(&fw_http_proto::parse_head(&raw_star).unwrap())
                .unwrap()
                .status,
            304
        );

        // Mutating synced config changes the ETag and returns 200 with updated snapshot.
        let patch = serde_json::from_value(json!({"burn_mode_models": {"org-new": true}})).unwrap();
        b.config_sync.toggles().apply_patch(&patch, 2).unwrap();
        let r_changed = b.serve_config_http(&head_304).unwrap();
        assert_eq!(r_changed.status, 200);
        let new_tag = r_changed.header("ETag").expect("new ETag");
        assert_ne!(new_tag, tag);

        // Require preserves the reconstruction base but suppresses If-None-Match.
        let wire = b.serve_config().unwrap();
        let epoch = {
            let mut live = locked(&b.config_sync.live);
            live.peer_etags
                .insert("main.example.org".into(), (tag.clone(), wire));
            live.epoch
        };
        assert!(
            b.config_sync
                .prepare_conditional_cache(epoch, "main.example.org", false)
                .is_some()
        );
        let require_patch = serde_json::from_value(json!({"peer_verify_mode": "require"})).unwrap();
        b.config_sync
            .toggles()
            .apply_patch(&require_patch, 3)
            .unwrap();
        assert!(
            b.config_sync
                .prepare_conditional_cache(epoch, "main.example.org", false)
                .is_some()
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
