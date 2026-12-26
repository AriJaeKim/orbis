//! Durable anti-duplicate claims for outbound delegates.
use super::*;

impl WorkloadBalancer {
    pub(crate) fn check_remote_claim(
        &self,
        id: &str,
        claim_for: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<(), Response> {
        self.check_dispatch_estop()?;
        self.update_claim(id, claim_for, None, now)
    }

    pub(crate) fn check_dispatch_estop(&self) -> Result<(), Response> {
        if crate::estop::active(&self.state_dir) {
            return Err(error(503, crate::estop::BLOCKED));
        }
        Ok(())
    }

    pub(crate) fn release_rejected(&self, id: &str, node: &str) -> Result<(), Response> {
        self.update_claim(id, None, Some(node), Utc::now())
    }

    fn update_claim(
        &self,
        id: &str,
        claim_for: Option<&str>,
        rejected: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<(), Response> {
        let unavailable = || error(503, "balance_claims_unavailable");
        let _guard = self.claim_write.lock().map_err(|_| unavailable())?;
        verify_dir_no_reparse(&self.state_dir).map_err(|_| unavailable())?;
        let path = self.state_dir.join(CLAIMS_FILE);
        let mut claims: BTreeMap<String, PlacementClaim> =
            if regular_exists_no_follow(&path).map_err(|_| unavailable())? {
                let bytes = read(&path, MAX_CLAIMS_BYTES).map_err(|_| unavailable())?;
                parse_json_body_with_limit(&bytes, MAX_CLAIMS_BYTES).map_err(|_| unavailable())?
            } else {
                BTreeMap::new()
            };
        if claims.len() > MAX_PLACEMENT_CLAIMS
            || claims.iter().any(|(id, claim)| {
                crate::threads::validate_id(id).is_err()
                    || !linked::valid_host(&claim.target_node)
                    || claim.claimed_at_secs < 0
            })
        {
            return Err(unavailable());
        }
        let now = now.timestamp();
        claims.retain(|_, claim| {
            now.saturating_sub(claim.claimed_at_secs) < REQUEST_RETENTION_SECS as i64
        });
        if let Some(node) = rejected {
            if claims
                .remove(id)
                .is_none_or(|claim| claim.target_node != node)
            {
                return Err(unavailable());
            }
            let bytes = serde_json::to_vec(&claims).map_err(|_| unavailable())?;
            return atomic(&path, &bytes, None).map_err(|_| unavailable());
        }
        if let Some(claim) = claims.get(id) {
            return Err(json_response(
                409,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "error": {"code": "delegate_already_dispatched"},
                    "delegate_id": id,
                    "target_node": claim.target_node,
                }),
            ));
        }
        if let Some(target_node) = claim_for {
            if claims.len() >= MAX_PLACEMENT_CLAIMS {
                return Err(error(503, "balance_claims_at_capacity"));
            }
            claims.insert(
                id.to_owned(),
                PlacementClaim {
                    target_node: target_node.into(),
                    claimed_at_secs: now,
                },
            );
            let bytes = serde_json::to_vec(&claims).map_err(|_| unavailable())?;
            atomic(&path, &bytes, None).map_err(|_| unavailable())?;
        }
        Ok(())
    }
}
