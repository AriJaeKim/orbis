use super::PushError;
use crate::browser_url_policy::{EgressPolicy, is_localhost_name};
use url::{Host, Url};

const BAD: PushError = PushError::InvalidRegistration;
const MAX_ENDPOINT_BYTES: usize = 4096;

/// Supplied by the daemon owner, never by device registrations. Entries
/// match canonical HTTPS hosts and effective ports. No wildcard matching.
#[derive(Default)]
pub struct RelayAllowlist(Vec<(Host<String>, u16)>);

impl RelayAllowlist {
    /// Use DNS names, canonical IPv4 or bracketed IPv6, without a scheme or path.
    pub fn new(entries: &[(&str, u16)]) -> Result<Self, PushError> {
        let mut hosts = Vec::new();
        for &(name, port) in entries {
            if port == 0 || name.len() > MAX_ENDPOINT_BYTES || is_localhost_name(name) {
                return Err(BAD);
            }
            let host = Host::parse(name).map_err(|_| BAD)?;
            if !name.eq_ignore_ascii_case(&host.to_string()) {
                return Err(BAD);
            }
            EgressPolicy::TailnetRelay
                .check_host(&host)
                .map_err(|_| BAD)?;
            hosts.push((host, port));
        }
        Ok(Self(hosts))
    }

    pub(super) fn policy(&self, url: &Url) -> EgressPolicy {
        if url.scheme() == "https"
            && self.0.iter().any(|(host, port)| {
                url.host().is_some_and(|candidate| &candidate == host)
                    && Some(*port) == url.port_or_known_default()
            })
        {
            EgressPolicy::TailnetRelay
        } else {
            EgressPolicy::Public
        }
    }

    pub(super) fn endpoint(&self, raw: &str, test_loopback: bool) -> Result<Url, PushError> {
        if raw.len() > MAX_ENDPOINT_BYTES
            || raw.bytes().any(|b| {
                !b.is_ascii_graphic() || matches!(b, b'\\' | b'#' | b'"' | b'<' | b'>' | b'`')
            })
        {
            return Err(BAD);
        }
        let (_, rest) = raw.split_once("://").ok_or(BAD)?;
        let authority = rest.split(['/', '?']).next().ok_or(BAD)?;
        if authority.is_empty() || authority.contains('@') || authority.ends_with(':') {
            return Err(BAD);
        }
        let url = Url::parse(raw).map_err(|_| BAD)?;
        if !url.username().is_empty()
            || url.password().is_some()
            || url.port() == Some(0)
            || url.as_str().len() > MAX_ENDPOINT_BYTES
        {
            return Err(BAD);
        }
        if raw.starts_with("https://") {
            self.policy(&url)
                .check_host(&url.host().ok_or(BAD)?)
                .map_err(|_| BAD)?;
        } else if !(cfg!(test)
            && test_loopback
            && raw.starts_with("http://")
            && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
            && authority == &url[url::Position::BeforeHost..url::Position::AfterPort])
        {
            return Err(BAD);
        }
        Ok(url)
    }
}
