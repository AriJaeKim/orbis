//! Resume cursor of an event stream request: `Last-Event-ID` or `?since=`.
//!
//! A browser `EventSource` cannot set headers on its first request, so a page that
//! reopens the stream passes its cursor in the query instead.
use super::{LastEventId, request_cursor};

/// Resolve the resume cursor. The query is always checked, then the header wins, because
/// a browser that reconnects by itself repeats the original URL with a newer header.
///
/// A present but unreadable cursor yields a legacy cursor. That fails the epoch check, so
/// the client gets a reset it can recover from instead of an error it would retry forever.
pub(crate) fn stream_cursor(
    header: Option<&str>,
    query: Option<&str>,
) -> Result<Option<LastEventId>, &'static str> {
    let mut since = None;
    for pair in query.filter(|q| !q.is_empty()).into_iter().flat_map(|q| q.split('&')) {
        let Some(("since", value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if since.replace(value).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    Ok(request_cursor(header.or(since)))
}
