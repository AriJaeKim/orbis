use super::*;

#[derive(serde::Serialize)]
#[serde(untagged)]
pub(super) enum ThreadEntry<'a> {
    Native(crate::host_label::OnHost<&'a crate::threads::ThreadRecord>),
    Child(serde_json::Value),
}

#[derive(serde::Serialize)]
pub(super) struct ThreadPage<'a> {
    pub schema_version: u8,
    pub threads: Vec<ThreadEntry<'a>>,
}

pub(super) fn child_links(
    live: Option<&crate::live_routes::LiveServices>,
    svc: &SessionService,
) -> Vec<serde_json::Value> {
    let mut rows = crate::t3_chat::recent_children(live).unwrap_or_default();
    for run in svc.list_delegates(100).unwrap_or_default() {
        let title = run
            .task_packet
            .as_ref()
            .map_or(&run.id, |packet| &packet.objective);
        rows.push(
            json!({"id":format!("delegate:{}",run.id),"parent_thread_id":run.parent_thread_id,
            "title":crate::harness_api::redact_text(title).chars().take(160).collect::<String>(),
            "source":"delegate","delegate_id":run.id,"status":run.state,
            "provider":run.provider,"model":run.model,"updated_at":run.updated_at}),
        );
    }
    // Remote delegates are not in this list. Every child here runs on this computer.
    rows.iter_mut().for_each(crate::host_label::stamp);
    rows
}
