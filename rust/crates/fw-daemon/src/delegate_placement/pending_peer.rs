// Dropping an unstarted dispatch (including a failed thread spawn) must
// release the reservation. Disarm just before the first possible wire write.
#[derive(Default)]
struct PendingPeer {
    refill: bool,
    alternatives: Vec<crate::workload_balancer::PeerEndpoint>,
    allow_local: bool,
    local: Option<Box<CreateDelegateBody>>,
    claim: Option<crate::execution_journal::Ticket>,
    lookup: Option<crate::execution_journal::Ticket>,
}

impl Drop for PendingPeer {
    fn drop(&mut self) {
        if let Some(ticket) = self.claim.take()
            && let Err(err) = ticket.release()
        {
            eprintln!("peer receipt release failed: {err}");
        }
    }
}

impl PendingPeer {
    fn new(
        claim: Option<crate::execution_journal::Ticket>,
        lookup: Option<crate::execution_journal::Ticket>,
    ) -> Self {
        Self {
            claim,
            lookup,
            local: None,
            allow_local: false,
            alternatives: Vec::new(),
            refill: false,
        }
    }

    fn start(&mut self) -> Option<crate::execution_journal::Ticket> {
        self.claim.take()
    }
}
