use super::error::NativeHarnessError;
use fw_core::secrets::{has_url_credentials, looks_like_raw_secret};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Maximum allowed URL length.
const MAX_URL_LEN: usize = 512;

/// Validated URL scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointScheme {
    Http,
    Https,
}

impl EndpointScheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }
}

/// Canonicalized, security-validated `/v1/chat/completions` endpoint.
///
/// All fields are private and exposed only through read-only getters so callers cannot
/// mutate a validated endpoint to bypass scheme, host, origin, or path checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedEndpoint {
    scheme: EndpointScheme,
    host: String,
    port: u16,
    explicit_port: Option<u16>,
    bracketed_ipv6: bool,
    path: String,
    is_loopback: bool,
}

impl ValidatedEndpoint {
    /// Validated URL scheme.
    pub fn scheme(&self) -> EndpointScheme {
        self.scheme
    }

    /// Validated lowercase host (without IPv6 brackets).
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Effective TCP port (explicit port or scheme default).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Explicitly specified port from `base_url`, if any.
    pub fn explicit_port(&self) -> Option<u16> {
        self.explicit_port
    }

    /// Whether the host is an IPv6 address literal requiring brackets in URLs/`Host`.
    pub fn is_bracketed_ipv6(&self) -> bool {
        self.bracketed_ipv6
    }

    /// Canonicalized `/chat/completions` request path.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Whether this endpoint targets canonical loopback (`127.0.0.1`, `localhost`, `::1`).
    pub fn is_loopback(&self) -> bool {
        self.is_loopback
    }

    /// Canonical origin string (`scheme://host[:port]`, omitting default scheme port).
    pub fn origin(&self) -> String {
        let host_part = if self.bracketed_ipv6 {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.port == self.scheme.default_port() {
            format!("{}://{host_part}", self.scheme.as_str())
        } else {
            format!("{}://{host_part}:{}", self.scheme.as_str(), self.port)
        }
    }

    /// Value for the HTTP/1.1 `Host` header.
    pub fn host_header(&self) -> String {
        let host_part = if self.bracketed_ipv6 {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        match self.explicit_port {
            Some(p) => format!("{host_part}:{p}"),
            None => host_part,
        }
    }

    /// Full canonical URL for the `/chat/completions` request target.
    pub fn full_url(&self) -> String {
        format!(
            "{}://{}{}",
            self.scheme.as_str(),
            self.host_header(),
            self.path
        )
    }
}

#[derive(Clone, Copy)]
pub(super) enum CloudByokProvider {
    OpenAi,
    GeminiVertex,
}

#[derive(Clone, Copy)]
pub(super) enum EndpointPolicy<'a> {
    /// Local loopback only (`127.0.0.1`, `localhost`, `[::1]`), `http://` or `https://`.
    LoopbackOnly,
    /// Cloud BYOK endpoints: strictly `https://`, non-private/non-loopback, and origin-allowlisted.
    CloudByok {
        provider: CloudByokProvider,
        allowed_origins: &'a [(String, u16)],
    },
}

fn is_canonical_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

fn is_valid_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn is_non_public_ipv4(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_documentation()
        || octets[0] == 0
        || (octets[0] == 100 && (octets[1] & 0b1100_0000) == 64)
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
        || (octets[0] == 198 && (octets[1] & 0b1111_1110) == 18)
        || octets[0] >= 240
}

/// Mask selecting the IANA global-unicast block `2000::/3` from the first IPv6 segment.
const IPV6_GLOBAL_UNICAST_MASK: u16 = 0xe000;
/// First segment of the IANA global-unicast block `2000::/3`.
const IPV6_GLOBAL_UNICAST_PREFIX: u16 = 0x2000;
/// First segment shared by `2001::/23` (IETF protocol assignments, incl. Teredo/ORCHID/benchmarking)
/// and `2001:db8::/32` (documentation).
const IPV6_IETF_PROTOCOL_SEG0: u16 = 0x2001;
/// Mask over the second segment selecting the `2001::/23` IETF protocol-assignment block.
const IPV6_IETF_PROTOCOL_SEG1_MASK: u16 = 0xfe00;
/// Second segment of the `2001:db8::/32` documentation block.
const IPV6_DOCUMENTATION_SEG1: u16 = 0x0db8;
/// First segment of the `2002::/16` 6to4 block (embeds an arbitrary, possibly private, IPv4).
const IPV6_6TO4_SEG0: u16 = 0x2002;
/// Mask/prefix for the `3fff::/20` documentation block (RFC 9637).
const IPV6_DOCUMENTATION_3FFF_MASK: u16 = 0xfff0;
const IPV6_DOCUMENTATION_3FFF_PREFIX: u16 = 0x3ff0;

/// Strict global-reachability policy for IPv6, shared by literal hosts and resolved peers.
///
/// Fail-closed allowlist: only the IANA global-unicast block `2000::/3` is considered, minus
/// its special-purpose non-global sub-ranges (`2001::/23`, `2001:db8::/32`, `2002::/16`,
/// `3fff::/20`). Everything outside `2000::/3` is rejected, which covers loopback,
/// unspecified, IPv4-mapped/compatible, NAT64 (`64:ff9b::/96`, `64:ff9b:1::/48`), discard-only
/// (`100::/64`), ULA (`fc00::/7`), link-local, site-local, and multicast addresses.
fn is_globally_reachable_ipv6(v6: Ipv6Addr) -> bool {
    let segs = v6.segments();
    if segs[0] & IPV6_GLOBAL_UNICAST_MASK != IPV6_GLOBAL_UNICAST_PREFIX {
        return false;
    }
    let ietf_protocol_block =
        segs[0] == IPV6_IETF_PROTOCOL_SEG0 && (segs[1] & IPV6_IETF_PROTOCOL_SEG1_MASK) == 0;
    let documentation = (segs[0] == IPV6_IETF_PROTOCOL_SEG0 && segs[1] == IPV6_DOCUMENTATION_SEG1)
        || (segs[0] & IPV6_DOCUMENTATION_3FFF_MASK) == IPV6_DOCUMENTATION_3FFF_PREFIX;
    !(ietf_protocol_block || documentation || segs[0] == IPV6_6TO4_SEG0)
}

/// Strict global-reachability policy for any IP address.
///
/// [`NativeProviderTarget`] validation applies this to literal cloud BYOK hosts, and
/// [`ChatTransport`] implementations that certify
/// [`ChatTransport::validates_resolved_peer_addresses`] MUST apply this same function to every
/// resolved peer address before connecting.
pub fn is_globally_reachable_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => !is_non_public_ipv4(v4),
        IpAddr::V6(v6) => is_globally_reachable_ipv6(v6),
    }
}

fn is_non_public_cloud_host(host: &str) -> bool {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return !is_globally_reachable_ip(ip);
    }

    if !host.contains('.') {
        return true;
    }
    let Some(tld) = host.rsplit('.').next() else {
        return true;
    };
    let valid_public_tld = (tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic()))
        || (tld.len() > 4
            && tld.starts_with("xn--")
            && tld[4..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    if !valid_public_tld {
        return true;
    }

    host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".localdomain")
        || host.ends_with(".internal")
        || host.ends_with(".home.arpa")
}

fn is_default_official_byok_origin(provider: CloudByokProvider, host: &str, port: u16) -> bool {
    if port != EndpointScheme::Https.default_port() {
        return false;
    }
    match provider {
        CloudByokProvider::OpenAi => host == "api.openai.com",
        CloudByokProvider::GeminiVertex => {
            host == "generativelanguage.googleapis.com"
                || host
                    .strip_suffix("-aiplatform.googleapis.com")
                    .is_some_and(is_valid_dns_label)
        }
    }
}

struct ParsedAuthority {
    host: String,
    port: u16,
    explicit_port: Option<u16>,
    bracketed_ipv6: bool,
}

fn parse_authority(
    authority: &str,
    scheme: EndpointScheme,
    field_name: &str,
) -> Result<ParsedAuthority, NativeHarnessError> {
    if authority.is_empty() {
        return Err(NativeHarnessError::InvalidConfig(format!(
            "{field_name} must include a valid host"
        )));
    }
    if authority.contains('@') {
        return Err(NativeHarnessError::InvalidConfig(format!(
            "credentials are forbidden in {field_name}"
        )));
    }

    let (raw_host, raw_port, bracketed_ipv6) = if let Some(after_open) = authority.strip_prefix('[')
    {
        let (ipv6_host, after_close) = after_open.split_once(']').ok_or_else(|| {
            NativeHarnessError::InvalidConfig(format!("{field_name} has unclosed IPv6 bracket"))
        })?;
        let parsed_v6 = ipv6_host.parse::<Ipv6Addr>().map_err(|_| {
            NativeHarnessError::InvalidConfig(format!("{field_name} contains an invalid IPv6 host"))
        })?;
        let port = if after_close.is_empty() {
            None
        } else {
            let p = after_close.strip_prefix(':').ok_or_else(|| {
                NativeHarnessError::InvalidConfig(format!("{field_name} has invalid port suffix"))
            })?;
            Some(p)
        };
        (parsed_v6.to_string(), port, true)
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h.to_ascii_lowercase(), Some(p), false),
            None => (authority.to_ascii_lowercase(), None, false),
        }
    };

    let host = raw_host;
    if host.is_empty() {
        return Err(NativeHarnessError::InvalidConfig(format!(
            "{field_name} must include a non-empty host"
        )));
    }

    if let Ok(ip) = host.parse::<IpAddr>() {
        if ip.is_unspecified() {
            return Err(NativeHarnessError::InvalidConfig(format!(
                "{field_name} must not use an unspecified bind address"
            )));
        }
    } else if host.len() > 253 || !host.split('.').all(is_valid_dns_label) {
        return Err(NativeHarnessError::InvalidConfig(format!(
            "{field_name} contains an invalid host"
        )));
    }

    let explicit_port = match raw_port {
        None => None,
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            let parsed = p.parse::<u16>().map_err(|_| {
                NativeHarnessError::InvalidConfig(format!("{field_name} contains an invalid port"))
            })?;
            if parsed == 0 {
                return Err(NativeHarnessError::InvalidConfig(format!(
                    "{field_name} port must be between 1 and 65535"
                )));
            }
            Some(parsed)
        }
        Some(_) => {
            return Err(NativeHarnessError::InvalidConfig(format!(
                "{field_name} contains an invalid port"
            )));
        }
    };
    let port = explicit_port.unwrap_or_else(|| scheme.default_port());

    Ok(ParsedAuthority {
        host,
        port,
        explicit_port,
        bracketed_ipv6,
    })
}

pub(super) fn parse_allowed_origins(origins: &[String]) -> Result<Vec<(String, u16)>, NativeHarnessError> {
    let mut parsed = Vec::with_capacity(origins.len());
    for raw in origins {
        if raw.is_empty()
            || raw.chars().count() > MAX_URL_LEN
            || raw.contains('\\')
            || raw
                .chars()
                .any(|c| c.is_ascii_control() || c.is_whitespace())
            || raw.contains(['?', '#'])
            || has_url_credentials(raw)
            || looks_like_raw_secret(raw, false)
        {
            return Err(NativeHarnessError::InvalidConfig(
                "allowed_origins entries must be clean https:// origins without paths, queries, or credentials".into(),
            ));
        }

        let (raw_scheme, rest) = raw.split_once("://").ok_or_else(|| {
            NativeHarnessError::InvalidConfig(
                "allowed_origins entries must use https://host[:port]".into(),
            )
        })?;
        if !raw_scheme.eq_ignore_ascii_case("https") {
            return Err(NativeHarnessError::InvalidConfig(
                "allowed_origins entries must use https://".into(),
            ));
        }

        let (authority, raw_path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
        if !raw_path.is_empty() && raw_path != "/" {
            return Err(NativeHarnessError::InvalidConfig(
                "allowed_origins entries must not include a URL path".into(),
            ));
        }

        let auth = parse_authority(authority, EndpointScheme::Https, "allowed_origins")?;
        if is_non_public_cloud_host(&auth.host) {
            return Err(NativeHarnessError::InvalidConfig(
                "allowed_origins must not contain loopback, private, link-local, or non-public hosts".into(),
            ));
        }
        parsed.push((auth.host, auth.port));
    }
    Ok(parsed)
}

fn validate_url_path(raw_path: &str) -> Result<(), NativeHarnessError> {
    if raw_path.contains('\\') {
        return Err(NativeHarnessError::InvalidConfig(
            "base_url path must not contain backslashes".into(),
        ));
    }

    let bytes = raw_path.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(NativeHarnessError::InvalidConfig(
                    "base_url path contains malformed percent-encoding".into(),
                ));
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).map_err(|_| {
                NativeHarnessError::InvalidConfig(
                    "base_url path contains malformed percent-encoding".into(),
                )
            })?;
            let decoded = u8::from_str_radix(hex, 16).map_err(|_| {
                NativeHarnessError::InvalidConfig(
                    "base_url path contains malformed percent-encoding".into(),
                )
            })?;
            if matches!(decoded, b'.' | b'/' | b'\\' | b'%') || decoded < 0x20 || decoded == 0x7f {
                return Err(NativeHarnessError::InvalidConfig(
                    "base_url path must not contain encoded traversal, separators, or control chars"
                        .into(),
                ));
            }
            i += 3;
            continue;
        }
        i += 1;
    }

    let trimmed = raw_path.trim_end_matches('/');
    if trimmed.split('/').any(|seg| seg == ".." || seg == ".") {
        return Err(NativeHarnessError::InvalidConfig(
            "base_url path must not contain '.' or '..' traversal segments".into(),
        ));
    }
    Ok(())
}

pub(super) fn parse_and_validate_endpoint(
    raw: &str,
    policy: EndpointPolicy<'_>,
) -> Result<ValidatedEndpoint, NativeHarnessError> {
    if raw.is_empty()
        || raw.chars().count() > MAX_URL_LEN
        || raw.contains('\\')
        || raw
            .chars()
            .any(|c| c.is_ascii_control() || c.is_whitespace())
    {
        return Err(NativeHarnessError::InvalidConfig(
            "base_url must be a non-empty URL without whitespace, backslashes, or control chars"
                .into(),
        ));
    }
    if raw.contains(['?', '#']) {
        return Err(NativeHarnessError::InvalidConfig(
            "base_url must not contain query strings or fragments".into(),
        ));
    }
    if has_url_credentials(raw) || looks_like_raw_secret(raw, false) {
        return Err(NativeHarnessError::InvalidConfig(
            "base_url must not contain embedded credentials or secrets".into(),
        ));
    }

    let (raw_scheme, rest) = raw.split_once("://").ok_or_else(|| {
        NativeHarnessError::InvalidConfig("base_url must include scheme://host".into())
    })?;
    let scheme = match raw_scheme.to_ascii_lowercase().as_str() {
        "http" => EndpointScheme::Http,
        "https" => EndpointScheme::Https,
        _ => {
            return Err(NativeHarnessError::InvalidConfig(
                "base_url scheme must be http:// or https://".into(),
            ));
        }
    };

    let (authority, raw_path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
    let ParsedAuthority {
        host,
        port,
        explicit_port,
        bracketed_ipv6,
    } = parse_authority(authority, scheme, "base_url")?;

    let is_loopback = is_canonical_loopback_host(&host);

    // Global cleartext safety invariant: http:// is ONLY permitted on loopback.
    if scheme == EndpointScheme::Http && !is_loopback {
        return Err(NativeHarnessError::InvalidConfig(
            "cleartext http:// is forbidden for non-loopback endpoints; use https://".into(),
        ));
    }

    match policy {
        EndpointPolicy::LoopbackOnly => {
            if !is_loopback {
                return Err(NativeHarnessError::InvalidConfig(
                    "local provider base_url must target 127.0.0.1, localhost, or [::1]".into(),
                ));
            }
        }
        EndpointPolicy::CloudByok {
            provider,
            allowed_origins,
        } => {
            if scheme != EndpointScheme::Https {
                return Err(NativeHarnessError::InvalidConfig(
                    "BYOK remote provider base_url must use https://".into(),
                ));
            }
            if is_non_public_cloud_host(&host) {
                return Err(NativeHarnessError::InvalidConfig(
                    "BYOK remote provider base_url must not target loopback, private, link-local, or non-public hosts".into(),
                ));
            }
            let origin_approved = if allowed_origins.is_empty() {
                is_default_official_byok_origin(provider, &host, port)
            } else {
                allowed_origins.iter().any(|(allowed_host, allowed_port)| {
                    allowed_host == &host && *allowed_port == port
                })
            };
            if !origin_approved {
                return Err(NativeHarnessError::InvalidConfig(
                    "BYOK remote provider origin is not in the approved HTTPS origin allowlist"
                        .into(),
                ));
            }
        }
    }

    // Validate and canonicalize path to end with `/chat/completions`.
    validate_url_path(raw_path)?;
    let trimmed_path = raw_path.trim_end_matches('/');
    let path = if trimmed_path.is_empty() {
        "/v1/chat/completions".to_owned()
    } else if trimmed_path.ends_with("/chat/completions") {
        trimmed_path.to_owned()
    } else {
        format!("{trimmed_path}/chat/completions")
    };

    Ok(ValidatedEndpoint {
        scheme,
        host,
        port,
        explicit_port,
        bracketed_ipv6,
        path,
        is_loopback,
    })
}
