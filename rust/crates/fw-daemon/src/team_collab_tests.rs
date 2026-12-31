use super::*;
use crate::storage::tests::TempDir;
use serde_json::Value;

fn head<'a>(method: &'a str, body: &'a [u8]) -> Head<'a> {
    Head {
        tls_group: "unknown",
        secure_cookie: false,
        host: None,
        origin: None,
        method,
        path: "/v1/team",
        query: None,
        range: None, if_range: None, if_match: None,
        if_none_match: None,
        if_modified_since: None,
        authorization: None,
        cookie: None,
        accept: None,
        accept_encoding: None,
        last_event_id: None,
        fw_run_id: None,
        content_type: None,
        content_length: None,
        body_start: 0,
        body,
    }
}

fn body(resp: &Response) -> Value {
    serde_json::from_slice(&resp.body).expect("json body")
}

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-15T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn seeded(dir: &TempDir) -> (TeamCollabStore, TeamEntry) {
    let store = TeamCollabStore::load(dir.path()).unwrap();
    let inv = store
        .invite("Example Owner", "Owner@Team.Example", "owner", None, now())
        .unwrap();
    let owner = store.accept(&inv.id, now()).unwrap();
    (store, owner)
}

#[test]
fn roster_lists_members_then_pending_invites_in_panel_shape() {
    let dir = TempDir::new("fw-team-roster");
    let (store, owner) = seeded(&dir);
    store
        .invite("Alex Rivera", "ts:alex", "Reviewer", None, now())
        .unwrap();
    let resp = respond_team_roster(&head("GET", &[]), Some(&store), now());
    assert_eq!(resp.status, 200);
    let json = body(&resp);
    let roster = json["roster"].as_array().unwrap();
    assert_eq!(roster.len(), 2);
    assert_eq!(roster[0]["id"], owner.id.as_str());
    assert_eq!(roster[0]["handle"], "owner@team.example");
    assert_eq!(roster[0]["role"], "Owner");
    assert_eq!(roster[0]["presence"], PRESENCE_UNKNOWN);
    assert_eq!(roster[0]["syncStatus"], SYNC_HOST_EFFECTIVE);
    assert_eq!(roster[1]["lastSeenLabel"], LABEL_INVITE_PENDING);
    assert_eq!(json["invites"][0]["status"], "pending");
    let post = respond_team_roster(&head("POST", &[]), Some(&store), now());
    assert_eq!(post.status, 405);
    assert_eq!(
        respond_team_roster(&head("GET", &[]), None, now()).status,
        503
    );
}

#[test]
fn invite_creation_returns_host_invite_result_and_rejects_duplicates() {
    let dir = TempDir::new("fw-team-invite");
    let (store, _) = seeded(&dir);
    let req = br#"{"name":"Alex Rivera","handle":"alex@team.example","role":"Maintainer"}"#;
    let resp = respond_team_invite(&head("POST", req), None, Some(&store), now());
    assert_eq!(resp.status, 200);
    let json = body(&resp);
    assert_eq!(json["ok"], true);
    assert_eq!(json["receipt"]["authenticated"], true);
    assert_eq!(json["receipt"]["actorId"], HOST_ACTOR_ID);
    assert_eq!(
        json["receipt"]["confirmedAtIso"],
        "2026-12-15T10:00:00.000Z"
    );
    assert_eq!(json["teammate"]["role"], "Maintainer");
    let expected_expiry = (now() + Duration::hours(DEFAULT_INVITE_TTL_HOURS)).timestamp_millis();
    assert_eq!(json["invite"]["expires_at_ms"], expected_expiry);
    let dup = respond_team_invite(&head("POST", req), None, Some(&store), now());
    assert_eq!(dup.status, 409);
    let member_dup = store.invite("Someone", "owner@team.example", "Viewer", None, now());
    assert_eq!(member_dup.unwrap_err(), DUPLICATE_HANDLE);
    for (bad, code) in [
        (
            &br#"{"name":"A","handle":"a@b.c","role":"Viewer"}"#[..],
            "invalid_name",
        ),
        (
            br#"{"name":"Al","handle":"nobody","role":"Viewer"}"#,
            "invalid_handle",
        ),
        (
            br#"{"name":"Al","handle":"x@y.z","role":"Admin"}"#,
            "invalid_role",
        ),
        (
            br#"{"name":"Al","handle":"x@y.z","role":"Viewer","ttl_hours":0}"#,
            "invalid_ttl",
        ),
        (
            br#"{"name":"Al","handle":"x@y.z","role":"Viewer","extra":1}"#,
            "invalid_request",
        ),
    ] {
        let resp = respond_team_invite(&head("POST", bad), None, Some(&store), now());
        assert_eq!(resp.status, 400, "{code}");
        assert!(String::from_utf8_lossy(&resp.body).contains(code), "{code}");
    }
}

#[test]
fn invite_revocation_and_expiry_remove_pending_invites() {
    let dir = TempDir::new("fw-team-revoke");
    let (store, _) = seeded(&dir);
    let inv = store
        .invite("Alex Rivera", "ts:alex", "Viewer", None, now())
        .unwrap();
    let resp = respond_team_invite(&head("DELETE", &[]), Some(&inv.id), Some(&store), now());
    assert_eq!(resp.status, 200);
    assert_eq!(body(&resp)["invite"]["status"], "revoked");
    assert_eq!(store.roster(now()).len(), 1);
    let again = respond_team_invite(&head("DELETE", &[]), Some(&inv.id), Some(&store), now());
    assert_eq!(again.status, 409);
    let missing = respond_team_invite(&head("DELETE", &[]), Some("inv-nope"), Some(&store), now());
    assert_eq!(missing.status, 404);
    let no_id = respond_team_invite(&head("DELETE", &[]), None, Some(&store), now());
    assert_eq!(no_id.status, 405);

    let short = store
        .invite("Sam Lee", "sam@team.example", "Viewer", Some(1), now())
        .unwrap();
    let later = now() + Duration::hours(MIN_INVITE_TTL_HOURS);
    assert_eq!(store.roster(later).len(), 1);
    assert_eq!(
        store.accept(&short.id, later).unwrap_err(),
        INVITE_NOT_PENDING
    );
    let json = body(&respond_team_roster(&head("GET", &[]), Some(&store), later));
    assert_eq!(json["invites"][1]["status"], "expired");
    // An expired handle may be re-invited.
    assert!(
        store
            .invite("Sam Lee", "sam@team.example", "Viewer", None, later)
            .is_ok()
    );
}

#[test]
fn role_updates_apply_to_members_and_pending_invites() {
    let dir = TempDir::new("fw-team-role");
    let (store, owner) = seeded(&dir);
    let inv = store
        .invite("Alex Rivera", "ts:alex", "Viewer", None, now())
        .unwrap();
    let member = store.accept(&inv.id, now()).unwrap();
    let resp = respond_team_role_update(
        &head("PUT", br#"{"role":"operator"}"#),
        &member.id,
        Some(&store),
        now(),
    );
    assert_eq!(resp.status, 200);
    let json = body(&resp);
    assert_eq!(
        (json["ok"].clone(), json["role"].clone()),
        (Value::Bool(true), "Reviewer".into())
    );
    assert_eq!(json["receipt"]["actorId"], HOST_ACTOR_ID);
    let pending = store
        .invite("Sam Lee", "sam@team.example", "Viewer", None, now())
        .unwrap();
    assert_eq!(
        store.set_role(&pending.id, "Maintainer", now()),
        Ok(TeamRole::Maintainer)
    );
    let last_owner = store.set_role(&owner.id, "viewer", now());
    assert_eq!(last_owner.unwrap_err(), LAST_OWNER);
    assert_eq!(
        store.set_role(&member.id, "Owner", now()),
        Ok(TeamRole::Owner)
    );
    assert_eq!(
        store.set_role(&owner.id, "Viewer", now()),
        Ok(TeamRole::Viewer)
    );
}

#[test]
fn invalid_role_is_400_and_unknown_member_is_404() {
    let dir = TempDir::new("fw-team-errors");
    let (store, owner) = seeded(&dir);
    for bad in [
        &br#"{"role":"admin"}"#[..],
        br#"{"role":"OWNER"}"#,
        br#"{"role":""}"#,
    ] {
        let resp = respond_team_role_update(&head("PATCH", bad), &owner.id, Some(&store), now());
        assert_eq!(resp.status, 400);
        assert!(String::from_utf8_lossy(&resp.body).contains("invalid_role"));
    }
    let resp = respond_team_role_update(
        &head("PUT", br#"{"role":"Viewer"}"#),
        "tm-ghost",
        Some(&store),
        now(),
    );
    assert_eq!(resp.status, 404);
    assert!(String::from_utf8_lossy(&resp.body).contains("unknown_member"));
    assert_eq!(
        respond_team_role_update(&head("GET", &[]), &owner.id, Some(&store), now()).status,
        405
    );
    assert_eq!(TeamRole::parse("Reviewer"), Some(TeamRole::Reviewer));
    assert_eq!(TeamRole::parse(" viewer"), None);
}

#[test]
fn state_persists_across_reload_and_failed_writes_do_not_leak() {
    let dir = TempDir::new("fw-team-reload");
    let (store, owner) = seeded(&dir);
    let inv = store
        .invite("Alex Rivera", "ts:alex", "Viewer", None, now())
        .unwrap();
    let revoked = store
        .invite("Sam Lee", "sam@team.example", "Viewer", None, now())
        .unwrap();
    store.revoke(&revoked.id, now()).unwrap();
    store.set_role(&inv.id, "Reviewer", now()).unwrap();
    let before = store.snapshot();
    drop(store);

    let reloaded = TeamCollabStore::load(dir.path()).unwrap();
    assert_eq!(reloaded.snapshot(), before);
    let roster = reloaded.roster(now());
    assert_eq!(
        roster
            .iter()
            .map(|t| t["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [owner.id.as_str(), inv.id.as_str()]
    );
    assert_eq!(roster[1]["role"], "Reviewer");

    assert_eq!(
        reloaded.set_role("tm-ghost", "Viewer", now()),
        Err(UNKNOWN_MEMBER)
    );
    assert_eq!(reloaded.snapshot(), before);
    let raw = std::fs::read_to_string(dir.path().join(TEAM_COLLAB_FILE_NAME)).unwrap();
    assert!(raw.contains("\"version\": 1"));
}

#[test]
fn corrupt_or_unknown_version_store_fails_closed() {
    let dir = TempDir::new("fw-team-corrupt");
    let path = dir.path().join(TEAM_COLLAB_FILE_NAME);
    atomic_private(&path, b"{not json").unwrap();
    assert!(TeamCollabStore::load(dir.path()).is_err());
    atomic_private(&path, br#"{"version":99,"members":[],"invites":[]}"#).unwrap();
    assert!(TeamCollabStore::load(dir.path()).is_err());
}
