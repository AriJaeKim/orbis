"""Expected daemon operations used in contract compatibility tests."""

# Pin the daemon surface independently of the generated OpenAPI and clients.
LOGOUT = "/v1/auth/logout"
APPROVALS = "/v1/approvals/{id}"
# A bearer must never be documented for these.
OWNER_ONLY = {"/v1/peers/pairing-code", APPROVALS + "/respond", APPROVALS + "/check",
              "/v1/secrets/pending", "/v1/secrets/{id}/submit", "/v1/secrets/{id}/cancel"}
SESSION_SCHEMES = {"sessionCookie": "fw_session", "stagingSessionCookie": "fw_session_staging"}

T3 = "/v1/integrations/t3"
MEDIA = {"/v1/media/local", T3 + "/attachments/{id}"}
THREAD_READ = {
    "/v1/thread-output": {"get": ("Ui", None, "ThreadOutputResponse")},
    "/v1/threads": {
        "get": ("Ui", None, "ThreadListResponse"),
        "post": ("Ui", "ThreadCreateRequest", "ThreadClearResponse"),
    },
    "/v1/threads/{id}/profile": {
        "get": ("Ui", None, "ThreadProfileResponse"),
        "patch": ("Ui", "ThreadProfilePatch", "ThreadProfileResponse"),
    },
    "/v1/threads/{id}/health": {"get": ("Ui", None, "ThreadHealthResponse")},
    "/v1/threads/{id}/bookmark": {
        "get": ("Ui", None, "ThreadBookmarkResponse"),
        "post": ("Ui", "ThreadBookmarkSaveRequest", "ThreadBookmarkSaveResponse"),
    },
    "/v1/threads/{id}/lifecycle/evaluate": {
        "post": ("Ui", "ThreadLifecycleObservation", "ThreadLifecycleEvaluation"),
    },
    "/v1/threads/{id}/restore": {
        "post": ("Ui", "ThreadBookmarkRestoreRequest", "BookmarkRestoreBundle"),
    },
    "/v1/threads/{id}/context": {"post": ("Ui", "ThreadContextRequest", "ThreadContextResponse")},
    "/v1/threads/{id}/clear": {"post": ("Ui", "ClearThreadBody", "ThreadClearResponse")},
    "/v1/threads/{id}/interrupt": {"post": ("Ui", "ThreadInterruptRequest", "ThreadInterruptResponse")},
    "/v1/threads/{id}/messages": {"post": ("Ui", "ThreadAppendRequest", "ThreadAppendResponse")},
    T3 + "/threads": {
        "get": ("Ui", None, "T3ThreadsResponse"),
        "post": ("Ui", "T3CreateRequest", "T3Accepted"),
    },
    T3 + "/threads/{id}": {"get": ("Ui", None, "T3ThreadResponse")},
    T3 + "/threads/{id}/send": {"post": ("Ui", "T3SendRequest", "T3Accepted")},
    T3 + "/threads/{id}/messages/{message_id}": {"get": ("Ui", None, "T3Message")},
    T3 + "/outputs": {"get": ("Ui", None, "T3OutputsResponse")},
}
SESSION_OR_BEARER = {
    "/v1/workspace/file": {"get": ("Ui", None, "WorkspaceFileResponse")},
    "/v1/media/probe": {"get": ("Ui", None, "MediaProbeResponse")},
    "/v1/preview/html/prepare": {"post": ("Ui", "HtmlPreviewPrepareRequest", "HtmlPreviewPrepareResponse")},
    "/v1/backlog/propose": {"post": ("Operator", "BacklogProposal", "BacklogProposalResponse")},
    "/v1/backlog/{id}/promote": {"post": ("Operator", "BacklogPromotion", "BacklogReviewResponse")},
    "/v1/backlog/{id}/dismiss": {"post": ("Operator", "BacklogDismissal", "BacklogReviewResponse")},
    "/v1/backlog/split-slice": {"post": ("Operator", "SplitSliceRequest", "SplitSliceResponse")},
    "/v1/backlog/claim-next": {"post": ("Operator", "ClaimNextBacklogRequest", "BacklogLeaseResponse")},
    "/v1/backlog/{id}/claim": {"post": ("Operator", "ClaimBacklogRequest", "BacklogLeaseResponse")},
    "/v1/backlog/{id}/heartbeat": {"post": ("Operator", "HeartbeatBacklogRequest", "BacklogHeartbeatResponse")},
    "/v1/backlog/{id}/release": {"post": ("Operator", "ReleaseBacklogRequest", "BacklogLeaseEnded")},
    "/v1/backlog/{id}/complete": {"post": ("Operator", "CompleteBacklogRequest", "BacklogLeaseEnded")},
    "/v1/threads/{id}/profile": {
        "get": ("Ui", None, "ThreadProfileResponse"),
        "patch": ("Ui", "ThreadProfilePatch", "ThreadProfileResponse"),
    },
    "/v1/threads/{id}/health": {"get": ("Ui", None, "ThreadHealthResponse")},
    "/v1/rag/threads/search": {
        "get": ("Ui", None, "ThreadRagSearchResult"),
        "post": ("Ui", "ThreadRagQuery", "ThreadRagSearchResult"),
    },
    "/v1/rag/engine": {
        "get": ("Ui", None, "RagEngineResponse"),
        "post": ("Operator", "RagEngineUpdate", "RagEngineUpdated"),
    },
    "/v1/prompt": {"post": ("Ui", "PromptRequest", "PromptResponse")},
    "/v1/threads/{id}": {
        "get": ("Ui", None, "ThreadResponse"),
        "patch": ("Ui", "ThreadPatch", "ThreadPatched"),
        "delete": ("Ui", None, "ThreadDeleted"),
    },
    "/v1/backlog/{id}/close": {"post": ("Operator", "CloseBacklogRequest", "BacklogClosed")},
    "/v1/schedules/{id}/run": {"post": ("Operator", "RunScheduleRequest", "ScheduleQueued")},
    "/v1/schedules/{id}/notepad": {
        "get": ("Ui", None, "ScheduleNotepadResponse"),
        "put": ("Ui", "SetScheduleNote", "ScheduleNotepadResponse"),
        "delete": ("Ui", None, "ScheduleNotepadResponse"),
    },
    "/v1/schedules/incidents": {"get": ("Ui", None, "ScheduleIncidentsResponse")},
    "/v1/schedules/incidents/{id}": {
        "patch": ("Ui", "UpdateScheduleIncident", "ScheduleIncidentResponse"),
    },
}
