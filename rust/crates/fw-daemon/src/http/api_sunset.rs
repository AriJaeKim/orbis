//! RFC 8594 `Sunset` and RFC 9745 `Deprecation` response headers for the frozen legacy
//! `/api/*` routes.
//!
//! `docs/api_sunset.json` is the single registry of legacy routes. It is compiled in, so the
//! headers a daemon sends always match the registry its release was gated against
//! (`tools/release.py`, `tests/test_api_sunset.py`).

use std::sync::OnceLock;

use chrono::NaiveDate;
use serde::Deserialize;

use super::Response;

/// Every path under this prefix is a deprecated legacy route.
pub(super) const LEGACY_API_PREFIX: &str = "/api/";
pub(super) const HEADER_DEPRECATION: &str = "Deprecation";
pub(super) const HEADER_SUNSET: &str = "Sunset";
pub(super) const HEADER_LINK: &str = "Link";
/// When the legacy namespace was deprecated: 2026-12-15T00:00:00Z as Unix seconds.
const DEPRECATED_AT_UNIX_SECONDS: i64 = 1_797_292_800;
const CANONICAL_PREFIX: &str = "/v1/";
const SUCCESSOR_REL: &str = "successor-version";
const REGISTRY_JSON: &str = include_str!("../../../../../docs/api_sunset.json");
const REGISTRY_DATE_FORMAT: &str = "%Y-%m-%d";
/// IMF-fixdate (RFC 7231) at the start of the sunset day.
const HTTP_DATE_FORMAT: &str = "%a, %d %b %Y 00:00:00 GMT";

#[derive(Deserialize)]
struct RegistryFile {
    routes: Vec<RouteEntry>,
}

#[derive(Deserialize)]
struct RouteEntry {
    path: String,
    alias_of: String,
    sunset_date: String,
    #[serde(default = "successor_live_default")]
    successor_live: bool,
}

fn successor_live_default() -> bool {
    true
}

struct Route {
    path: String,
    alias_of: String,
    sunset: NaiveDate,
    successor_live: bool,
}

struct Registry {
    routes: Vec<Route>,
    /// The day the whole legacy namespace is gone; used for paths with no entry.
    last_sunset: Option<NaiveDate>,
}

fn parse_registry(text: &str) -> Result<Registry, String> {
    let file: RegistryFile = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let mut routes = Vec::with_capacity(file.routes.len());
    for entry in file.routes {
        if !entry.path.starts_with(LEGACY_API_PREFIX) {
            return Err(format!("{}: path is outside {LEGACY_API_PREFIX}", entry.path));
        }
        if !entry.alias_of.starts_with(CANONICAL_PREFIX) {
            return Err(format!("{}: alias_of is outside {CANONICAL_PREFIX}", entry.path));
        }
        let sunset = NaiveDate::parse_from_str(&entry.sunset_date, REGISTRY_DATE_FORMAT)
            .map_err(|e| format!("{}: sunset_date {}: {e}", entry.path, entry.sunset_date))?;
        routes.push(Route {
            path: entry.path,
            alias_of: entry.alias_of,
            sunset,
            successor_live: entry.successor_live,
        });
    }
    let last_sunset = routes.iter().map(|route| route.sunset).max();
    Ok(Registry { routes, last_sunset })
}

/// The compiled-in registry. An invalid one panics: serving `/api/*` without its
/// deprecation headers would hide the sunset from clients.
fn embedded_registry(text: &str) -> Registry {
    parse_registry(text)
        .unwrap_or_else(|e| panic!("embedded docs/api_sunset.json is invalid: {e}"))
}

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| embedded_registry(REGISTRY_JSON))
}

/// RFC 9745 section 2: a structured-field Date, `@` then Unix seconds.
fn deprecation_value() -> String {
    format!("@{DEPRECATED_AT_UNIX_SECONDS}")
}

/// The entry for `path` and the part of `path` after the entry's own path. An exact entry
/// wins. Otherwise the longest entry that ends at a `/` boundary of `path` wins.
fn lookup<'a>(registry: &'a Registry, path: &'a str) -> Option<(&'a Route, &'a str)> {
    registry
        .routes
        .iter()
        .filter_map(|route| {
            let rest = path.strip_prefix(route.path.as_str())?;
            (rest.is_empty() || route.path.ends_with('/') || rest.starts_with('/'))
                .then_some((route, rest))
        })
        .max_by_key(|(route, _)| route.path.len())
}

/// Request bytes reach the `Link` header only when they cannot end the URI reference.
fn safe_link_suffix(rest: &str) -> bool {
    rest.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/-._~%".contains(&b))
}

/// The deprecation headers for a request path against `registry`. Empty outside `/api/`.
fn headers_for_registry(registry: &Registry, path: &str) -> Vec<(&'static str, String)> {
    let path = path.split('?').next().unwrap_or(path);
    if !path.starts_with(LEGACY_API_PREFIX) {
        return Vec::new();
    }
    let found = lookup(registry, path);
    let mut headers = vec![(HEADER_DEPRECATION, deprecation_value())];
    if let Some(day) = found.map(|(route, _)| route.sunset).or(registry.last_sunset) {
        headers.push((HEADER_SUNSET, day.format(HTTP_DATE_FORMAT).to_string()));
    }
    if let Some((route, rest)) = found
        && route.successor_live
    {
        let rest = if safe_link_suffix(rest) { rest } else { "" };
        headers.push((
            HEADER_LINK,
            format!("<{}{rest}>; rel=\"{SUCCESSOR_REL}\"", route.alias_of),
        ));
    }
    headers
}

/// Path-specific headers, including on requests rejected before dispatch.
pub(super) fn headers_for(path: &str) -> Vec<(&'static str, String)> {
    if path == fw_contract::ROUTE_MEDIA_LOCAL {
        return vec![("Referrer-Policy", "no-referrer".into())];
    }
    headers_for_registry(registry(), path)
}

fn extend(response: &mut Response, extra: &[(&'static str, String)]) {
    if response.header(HEADER_DEPRECATION).is_none() {
        response.headers.extend_from_slice(extra);
    }
}

/// Add the deprecation headers for `path` to a routed response, once.
pub(super) fn annotate(response: &mut Response, path: &str) {
    extend(response, &headers_for(path));
}

/// Serialize `response` with the connection's deprecation headers, if it has any.
pub(super) fn wire_bytes(response: &Response, extra: &[(&'static str, String)]) -> Vec<u8> {
    if extra.is_empty() {
        return response.to_bytes();
    }
    let mut response = response.clone();
    extend(&mut response, extra);
    // Only the connection's verified paired origin may relax raster isolation.
    if extra.iter().any(|(name, _)| *name == "Access-Control-Allow-Origin")
        && let Some((_, policy)) = response.headers.iter_mut()
            .find(|(name, _)| *name == "Cross-Origin-Resource-Policy")
    {
        *policy = "cross-origin".into();
    }
    response.to_bytes()
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::{Duration, Instant};

    use serde_json::json;

    use super::super::{LoopbackServer, Snapshot, route};
    use super::*;

    const REGISTRY_SUNSET: &str = "Wed, 30 Jun 2027 00:00:00 GMT";
    const DEPRECATION: &str = "@1797292800";

    fn routed(path: &str) -> Response {
        let empty = json!({});
        let snap = Snapshot {
            status: &empty.clone().into(),
            providers: &empty,
        };
        route(
            format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes(),
            &snap,
        )
    }

    fn header<'a>(headers: &'a [(&'static str, String)], name: &str) -> Option<&'a str> {
        headers
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.as_str())
    }

    fn sample_registry() -> Registry {
        parse_registry(
            r#"{
                "routes": [
                    {"path": "/api/hooks/", "alias_of": "/v1/hooks/", "sunset_date": "2027-06-30"},
                    {"path": "/api/hooks/toggle", "alias_of": "/v1/hook-modules/toggle", "sunset_date": "2027-06-30"},
                    {"path": "/api/local-llm/status", "alias_of": "/v1/local-llm/status", "sunset_date": "2027-06-30"},
                    {"path": "/api/thread", "alias_of": "/v1/threads", "sunset_date": "2027-06-30"},
                    {"path": "/api/thread-output", "alias_of": "/v1/thread-output", "sunset_date": "2027-06-30"}
                ]
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn registry_parses() {
        let registry = parse_registry(REGISTRY_JSON).unwrap();
        assert!(registry.routes.is_empty());
        assert!(registry.last_sunset.is_none());
    }

    #[test]
    fn sunset_registry_rejects_malformed_entries() {
        let entry = |path: &str, alias: &str, day: &str| {
            format!(r#"{{"routes":[{{"path":"{path}","alias_of":"{alias}","sunset_date":"{day}"}}]}}"#)
        };
        assert!(parse_registry(&entry("/api/status", "/v1/status", "2027-06-30")).is_ok());
        for bad in [
            "not json".to_owned(),
            r#"{"schema":1}"#.to_owned(),
            r#"{"routes":[{"path":"/api/status"}]}"#.to_owned(),
            entry("/api/status", "/v1/status", "2027-02-31"),
            entry("/api/status", "/v1/status", "30 Jun 2027"),
            entry("/v1/status", "/v1/status", "2027-06-30"),
            entry("/api/status", "/api/status", "2027-06-30"),
        ] {
            assert!(parse_registry(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    #[should_panic(expected = "embedded docs/api_sunset.json is invalid")]
    fn sunset_registry_that_does_not_parse_panics_instead_of_dropping_headers() {
        embedded_registry(r#"{"routes":[{"path":"/api/status","alias_of":"/v1/status","sunset_date":"2027-02-31"}]}"#);
    }

    #[test]
    fn sunset_deprecation_header_is_an_rfc9745_date_before_every_sunset() {
        let value = deprecation_value();
        assert_eq!(value, DEPRECATION);
        let seconds: i64 = value.strip_prefix('@').unwrap().parse().unwrap();
        let deprecated = chrono::DateTime::from_timestamp(seconds, 0).unwrap();
        assert_eq!(deprecated.to_rfc3339(), "2026-12-15T00:00:00+00:00");
        for route in &embedded_registry(REGISTRY_JSON).routes {
            assert!(deprecated.date_naive() < route.sunset, "{}", route.path);
        }
    }

    #[test]
    fn api_responses_carry_deprecation_header_once_after_retirement() {
        let legacy = routed("/api/thread");
        assert_eq!(legacy.status, 404);
        assert_eq!(legacy.header(HEADER_DEPRECATION), Some(DEPRECATION));
        assert_eq!(legacy.header(HEADER_SUNSET), None);
        assert_eq!(legacy.header(HEADER_LINK), None);
        // The pure router and the socket writer may both annotate. Headers appear once.
        let wire = wire_bytes(&legacy, &headers_for("/api/thread"));
        let text = String::from_utf8_lossy(&wire);
        assert_eq!(text.matches("\r\nDeprecation: ").count(), 1);
    }

    #[test]
    fn v1_responses_carry_no_sunset_or_deprecation_headers() {
        let canonical = routed("/v1/threads");
        // The collection lacks a session service here. Retired legacy routes return 404.
        assert_eq!(canonical.status, 503);
        assert_eq!(routed("/api/thread?id=abc").status, 404);
        for name in [HEADER_DEPRECATION, HEADER_SUNSET, HEADER_LINK] {
            assert_eq!(canonical.header(name), None, "{name}");
        }
        assert!(headers_for("/v1/threads").is_empty());
        assert!(headers_for("/healthz").is_empty());
        assert!(headers_for("/apiary").is_empty());
        assert_eq!(wire_bytes(&canonical, &[]), canonical.to_bytes());
    }

    #[test]
    fn sunset_link_names_the_canonical_successor() {
        let sample = sample_registry();
        let link = |path: &str| header(&headers_for_registry(&sample, path), HEADER_LINK).map(str::to_owned);
        let successor = |v1: &str| Some(format!("<{v1}>; rel=\"{SUCCESSOR_REL}\""));
        assert_eq!(link("/api/prompt"), None);
        assert_eq!(link("/api/thread?id=abc"), successor("/v1/threads"));
        assert_eq!(link("/api/hooks/task"), successor("/v1/hooks/task"));
        assert_eq!(link("/api/hooks/toggle"), successor("/v1/hook-modules/toggle"));
        assert_eq!(link("/api/thread-output"), successor("/v1/thread-output"));
        assert_eq!(link("/api/local-llm/status"), successor("/v1/local-llm/status"));
        // Bytes that could end the URI reference never reach the header.
        assert_eq!(link("/api/hooks/a>;b"), successor("/v1/hooks/"));
        assert_eq!(link("/api/threads"), None);
    }

    #[test]
    fn sunset_headers_without_a_served_successor_omit_the_link() {
        let sample = sample_registry();
        let headers = headers_for_registry(&sample, "/api/not-a-route");
        assert_eq!(header(&headers, HEADER_DEPRECATION), Some(DEPRECATION));
        assert_eq!(header(&headers, HEADER_SUNSET), Some(REGISTRY_SUNSET));
        assert_eq!(header(&headers, HEADER_LINK), None);

        let retired = headers_for("/api/not-a-route");
        assert_eq!(header(&retired, HEADER_DEPRECATION), Some(DEPRECATION));
        assert_eq!(header(&retired, HEADER_SUNSET), None);
        assert_eq!(header(&retired, HEADER_LINK), None);
    }

    #[test]
    fn served_socket_responses_carry_sunset_headers_only_for_api_paths() {
        let empty = json!({});
        let snap = Snapshot {
            status: &empty.clone().into(),
            providers: &empty,
        };
        let fetch = |path: &str| {
            let server = LoopbackServer::bind(0, None).unwrap();
            let addr = server.local_addr().unwrap();
            let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
            let client = std::thread::spawn(move || {
                let mut stream = TcpStream::connect(addr).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                stream.write_all(request.as_bytes()).unwrap();
                let mut bytes = Vec::new();
                let _ = stream.read_to_end(&mut bytes);
                String::from_utf8_lossy(&bytes).into_owned()
            });
            let until = Instant::now() + Duration::from_secs(5);
            while !client.is_finished() && Instant::now() < until {
                server.serve_one(&snap).unwrap();
                std::thread::sleep(Duration::from_millis(2));
            }
            client.join().unwrap()
        };
        let legacy = fetch("/api/thread");
        let (head, _) = legacy.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 404 "), "{head}");
        assert_eq!(
            head.split("\r\n").filter(|l| *l == format!("Deprecation: {DEPRECATION}")).count(),
            1,
            "{head}"
        );
        assert!(!head.contains("\r\nSunset: "), "{head}");
        assert!(!head.contains("\r\nLink: "), "{head}");
        // A rejected legacy request is still a legacy request.
        let missing = fetch("/api/not-a-route");
        let (missing_head, _) = missing.split_once("\r\n\r\n").unwrap();
        assert_eq!(
            missing_head.split("\r\n").filter(|l| *l == format!("Deprecation: {DEPRECATION}")).count(),
            1,
            "{missing_head}"
        );
        let canonical = fetch("/v1/threads");
        let (head, _) = canonical.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 "), "{head}");
        for name in [HEADER_DEPRECATION, HEADER_SUNSET, HEADER_LINK] {
            assert!(!head.contains(&format!("\r\n{name}: ")), "{head}");
        }
    }
}
