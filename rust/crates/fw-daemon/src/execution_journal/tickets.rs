impl Ticket {
    pub fn bind_peer(
        &self,
        name: &str,
        port: u16,
        routing: Option<fw_contract::work::DelegateRouting>,
    ) -> io::Result<()> {
        mutate(&self.dir, |rows, _| {
            let row = self.owned(rows)?;
            if row.phase != Phase::Submitted || row.peer.is_some() || !row.delegate {
                return Err(storage::invalid("invalid peer claim"));
            }
            row.routing = routing;
            row.peer = Some((name.into(), port));
            Ok(((), true))
        })
    }

    /// Keep the same request reserved across a confirmed pre-launch rejection.
    pub(crate) fn unbind_rejected(&self, name: &str, port: u16) -> io::Result<()> {
        mutate(&self.dir, |rows, _| {
            let row = self.owned(rows)?;
            if row.phase != Phase::Submitted
                || row
                    .peer
                    .as_ref()
                    .is_none_or(|(n, p)| n != name || *p != port)
            {
                return Err(storage::invalid("peer claim changed"));
            }
            row.peer = None;
            row.routing = None;
            Ok(((), true))
        })
    }

    /// The phase of one exact attempt, without creating, extending or releasing a claim.
    /// `None` means this journal has no such attempt. It says nothing about the effect.
    pub(crate) fn inspect_root(
        dir: &Path,
        scope: &str,
        id: &str,
        expected_root: &str,
    ) -> io::Result<Option<Phase>> {
        if !storage::regular_exists_no_follow(&dir.join(JOURNAL))? {
            return Ok(None);
        }
        let key = digest(&(scope, id))?;
        mutate(dir, |rows, _| {
            let row = rows.iter().find(|row| row.key == key).cloned();
            let row = row.map_or_else(|| archived(dir, &key), |row| Ok(Some(row)))?;
            Ok((row.filter(|row| row.root == expected_root).map(|row| row.phase), false))
        })
    }

    /// The phase of every claimed `ids` entry, whichever attempt holds the claim.
    pub(crate) fn phases(
        dir: &Path,
        scope: &str,
        ids: &[String],
    ) -> io::Result<std::collections::HashMap<String, Phase>> {
        if ids.is_empty() || !storage::regular_exists_no_follow(&dir.join(JOURNAL))? {
            return Ok(Default::default());
        }
        mutate(dir, |rows, _| {
            let mut phases = std::collections::HashMap::new();
            for id in ids {
                let key = digest(&(scope, id))?;
                let phase = match rows.iter().find(|row| row.key == key) {
                    Some(row) => Some(row.phase),
                    None => archived(dir, &key)?.map(|row| row.phase),
                };
                phases.extend(phase.map(|phase| (id.clone(), phase)));
            }
            Ok((phases, false))
        })
    }

    /// Let normal expiry apply to confirmed claims whose request the owner of the request has
    /// closed. An uncertain claim stays, because nothing has settled its outcome.
    pub(crate) fn unpin(dir: &Path, scope: &str, ids: &[String]) -> io::Result<()> {
        if ids.is_empty() || !storage::regular_exists_no_follow(&dir.join(JOURNAL))? {
            return Ok(());
        }
        let keys = ids
            .iter()
            .map(|id| digest(&(scope, id)))
            .collect::<io::Result<std::collections::HashSet<_>>>()?;
        mutate(dir, |rows, _| {
            let mut changed = false;
            for row in rows.iter_mut() {
                if row.pinned && row.phase == Phase::Confirmed && keys.contains(&row.key) {
                    row.pinned = false;
                    changed = true;
                }
            }
            Ok(((), changed))
        })
    }

    fn owned<'a>(&self, rows: &'a mut [Receipt]) -> io::Result<&'a mut Receipt> {
        rows.iter_mut()
            .find(|row| row.key == self.key && row.owner.epoch == self.epoch)
            .ok_or_else(|| storage::invalid("execution claim lost"))
    }

    pub fn lookup(dir: &Path, receipt: &Receipt) -> Self {
        Self {
            dir: dir.into(),
            key: receipt.key.clone(),
            epoch: receipt.owner.epoch.clone(),
        }
    }

    pub fn resolve_peer(self, status: u16) -> io::Result<()> {
        mutate(&self.dir, |rows, now| {
            let row = self.owned(rows)?;
            if row.peer.is_none() {
                return Err(storage::invalid("missing peer claim"));
            }
            if row.phase == Phase::Confirmed {
                return Ok(((), false));
            }
            row.phase = Phase::Confirmed;
            row.status = Some(status);
            row.finished_ms = Some(now.max(row.owner.heartbeat_ms));
            Ok(((), true))
        })
    }

    fn update(
        &self,
        next: Option<Phase>,
        status: Option<u16>,
        routing: Option<fw_contract::work::DelegateRouting>,
    ) -> io::Result<()> {
        mutate(&self.dir, |rows, now| {
            let i = rows
                .iter()
                .position(|r| {
                    r.key == self.key && r.owner.epoch == self.epoch && r.finished_ms.is_none()
                })
                .ok_or_else(|| storage::invalid("execution claim lost"))?;
            let Some(next) = next else {
                rows.remove(i);
                return Ok(((), true));
            };
            let r = &mut rows[i];
            let time = now.max(r.owner.heartbeat_ms);
            if r.phase != Phase::Submitted
                || !matches!(next, Phase::Confirmed | Phase::OutcomeUnknown)
            {
                return Err(storage::invalid("invalid execution transition"));
            }
            r.finished_ms = Some(time);
            r.phase = next;
            r.status = status;
            if routing.is_some() {
                r.routing = routing;
            }
            r.owner.heartbeat_ms = time;
            if !r.valid() {
                return Err(storage::invalid("invalid execution receipt"));
            }
            Ok(((), true))
        })
    }
    pub fn confirm(self, status: u16) -> io::Result<()> {
        self.confirm_routed(status, None)
    }
    pub fn confirm_routed(
        self,
        status: u16,
        routing: Option<fw_contract::work::DelegateRouting>,
    ) -> io::Result<()> {
        self.update(Some(Phase::Confirmed), Some(status), routing)
    }
    pub fn unknown(self) -> io::Result<()> {
        self.update(Some(Phase::OutcomeUnknown), None, None)
    }
    // Only when admission proves no effect was submitted.
    pub fn release(self) -> io::Result<()> {
        self.update(None, None, None)
    }
}
