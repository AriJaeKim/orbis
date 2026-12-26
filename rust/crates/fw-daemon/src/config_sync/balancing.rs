impl WorkloadBalancer {
    pub(crate) fn set_sync_role(&self, peer: Option<&str>, role: PeerRole) -> Result<(), Code> {
        if let Some(name) = peer {
            let links = self.sync_links().ok_or("peer_store_unavailable")?;
            if !links.contains_key(name) {
                return Err("unknown_peer");
            }
        }
        let sync = &self.config_sync;
        sync.change(true, |state| {
            state.assign(peer, role);
            Ok(())
        })?;
        *locked(&sync.live) = Live::default();
        sync.publish(None).map(drop)
    }

    pub(crate) fn forget_sync_peer(&self, name: &str) -> Result<(), Code> {
        let sync = &self.config_sync;
        if sync.read()?.is_none() {
            return Ok(());
        }
        sync.change(false, |state| {
            state.peers.remove(name);
            Ok(())
        })?;
        let mut live = locked(&sync.live);
        live.peers.remove(name);
        live.peer_etags.remove(name);
        Ok(())
    }

    /// Run one cycle now. The outcome is reported by [`Self::config_sync_view`].
    pub(crate) fn sync_config(&self) {
        let sync = &self.config_sync;
        let _serial = locked(&sync.run);
        let cycle = || {
            let Some(state) = sync.read()?.filter(|s| !s.unconfigured()) else {
                return Ok(false);
            };
            let links = self.sync_links().ok_or("peer_store_unavailable")?;
            if state.role == PeerRole::Main {
                sync.lead(&links).map(|()| false)
            } else {
                sync.follow(&state, &links)
            }
        };
        let outcome = cycle();
        let mut live = locked(&sync.live);
        live.fallback = outcome == Ok(true);
        live.error = outcome.err();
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
        })
    }

    /// HTTP response for `GET /v1/peers?scope=config_sync` with `ETag` and `304 Not Modified`.
    pub(crate) fn serve_config_http(&self, head: &Head<'_>) -> Result<Response, Code> {
        let wire = self.serve_config()?;
        let body = serde_json::to_vec(&wire).map_err(|_| UNAVAILABLE)?;
        let tag = etag(&body);
        if head
            .if_none_match
            .is_some_and(|inm| if_none_match_matches(inm, &tag))
        {
            return Ok(Response {
                status: 304,
                headers: vec![
                    ("Cache-Control", "no-store".into()),
                    ("X-Content-Type-Options", "nosniff".into()),
                    ("Connection", "close".into()),
                    ("ETag", tag),
                ],
                body: Vec::new(),
            });
        }
        let mut response = json_bytes_response(200, body);
        response.headers.push(("ETag", tag));
        Ok(response)
    }

    /// Accept a push only from the linked peer selected as Main on this computer.
    pub(crate) fn receive_config(&self, sender: &str, next: Snapshot) -> Result<Wire, Code> {
        let sync = &self.config_sync;
        sync.accept(next, |s| s.peer_with(PeerRole::Main) == Some(sender))?
            .ok_or("peer_not_main")?;
        {
            let mut live = locked(&sync.live);
            live.fallback = false;
            live.error = None;
        }
        sync.see(sender, Some(PeerRole::Main), "in_sync");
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

        // Switching to peer_verify_mode = Require clears cached peer_etags and suppresses If-None-Match.
        let wire = b.serve_config().unwrap();
        locked(&b.config_sync.live)
            .peer_etags
            .insert("main.example.org".into(), (tag.clone(), wire));
        assert!(
            b.config_sync
                .prepare_conditional_cache("main.example.org", false)
                .is_some()
        );
        let require_patch = serde_json::from_value(json!({"peer_verify_mode": "require"})).unwrap();
        b.config_sync
            .toggles()
            .apply_patch(&require_patch, 3)
            .unwrap();
        assert!(
            b.config_sync
                .prepare_conditional_cache("main.example.org", false)
                .is_none()
        );
        assert!(
            !locked(&b.config_sync.live)
                .peer_etags
                .contains_key("main.example.org")
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
