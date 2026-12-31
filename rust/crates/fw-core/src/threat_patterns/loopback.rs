//! Strict per-program loopback-only URL exemption for outbound HTTP commands.
//!
//! Fails closed: any unknown flag, proxy/config/input-file flag, short-flag
//! cluster containing an unallowlisted option, pre-command environment
//! assignment, lexer syntax/escape issue, or non-loopback target voids the
//! exemption.

#![forbid(unsafe_code)]

use super::{
    URL_RE, shell,
    words::{redirect_span, split_descriptor, strip_redirects},
};

/// Bash reads `10>out` as a descriptor. Other shells pass `10` as an argument,
/// so a longer number may be a host, such as `134744072>out`.
const MAX_DESCRIPTOR_LEN: usize = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
enum HttpClient {
    Curl,
    Wget,
    PowerShell,
}

fn classify_client(word: &str) -> Option<HttpClient> {
    let lower = word.to_ascii_lowercase();
    let base = lower.rsplit(['/', '\\']).next().unwrap_or("");
    match base.strip_suffix(".exe").unwrap_or(base) {
        "curl" => Some(HttpClient::Curl),
        "wget" => Some(HttpClient::Wget),
        "iwr" | "irm" | "invoke-webrequest" | "invoke-restmethod" => Some(HttpClient::PowerShell),
        _ => None,
    }
}

/// The segment runs a web client, rather than naming one inside quoted text.
pub(super) fn has_web_client(segment: &str) -> bool {
    has_web_client_at_depth(segment, 0)
}

fn has_web_client_at_depth(segment: &str, depth: usize) -> bool {
    if depth > 4 {
        return false;
    }
    let mut budget = shell::Budget::default();
    shell::lex(segment, &mut budget, &mut None, true, false).is_ok_and(|commands| {
        commands.iter().any(|command| {
            command
                .words
                .iter()
                .any(|word| classify_client(word).is_some())
                || command
                    .double_quoted_subs
                    .iter()
                    .any(|sub| has_web_client_at_depth(sub, depth + 1))
        })
    })
}

pub(super) fn is_loopback_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("http://") {
        r
    } else if let Some(r) = lower.strip_prefix("https://") {
        r
    } else {
        return false;
    };
    let authority = rest
        .split(['/', '?', '#', ' ', '\t', '\'', '"', '`', ';', '|', ')', '}'])
        .next()
        .unwrap_or("");
    if authority.is_empty() || authority.contains(['@', '\\']) {
        return false;
    }
    if let Some(after_v6) = authority.strip_prefix("[::1]") {
        if after_v6.is_empty() {
            return true;
        }
        return after_v6
            .strip_prefix(':')
            .is_some_and(|p| !p.is_empty() && p.parse::<u16>().is_ok());
    }
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if let Some(p) = port
        && (p.is_empty() || p.parse::<u16>().is_err())
    {
        return false;
    }
    matches!(host, "localhost" | "127.0.0.1")
}

fn is_loopback_target(raw: &str) -> bool {
    is_loopback_url(raw) || is_loopback_url(&format!("http://{raw}"))
}

fn lex_single_command(raw_segment: &str, powershell: bool) -> Option<Vec<String>> {
    let mut issue = None;
    let mut budget = shell::Budget::default();
    let commands = shell::lex(raw_segment, &mut budget, &mut issue, true, powershell).ok()?;
    if issue.is_some() || commands.len() != 1 {
        return None;
    }
    let seg = commands.into_iter().next()?;
    // An unquoted brace may expand to other hosts.
    if seg.separator_after == Some(shell::OPEN_BRACE) {
        return None;
    }
    if powershell {
        // PowerShell `@{...}` entries are queued in `double_quoted_subs` for command
        // inspection; reject any entry that contains a subexpression or command call.
        if seg
            .double_quoted_subs
            .iter()
            .any(|s| s.contains(['(', '`', ';', '|', '&']) || s.contains("$("))
        {
            return None;
        }
    } else if !seg.double_quoted_subs.is_empty() {
        return None;
    }
    if !redirects_are_local(&seg.words, &seg.quoted) {
        return None;
    }
    Some(strip_redirects(&seg.words, &seg.quoted).0)
}

/// The redirects can be ignored: none hides a host or opens a network device.
fn redirects_are_local(words: &[String], quoted: &[bool]) -> bool {
    (0..words.len()).all(|i| {
        let Some(span) = redirect_span(words, quoted, i) else {
            return true;
        };
        let descriptor_ok = split_descriptor(&words[i]).0.len() <= MAX_DESCRIPTOR_LEN;
        let target = words[i + span - 1].to_ascii_lowercase();
        descriptor_ok && !target.starts_with("/dev/tcp") && !target.starts_with("/dev/udp")
    })
}

fn find_client_in_words(words: &[String]) -> Option<(usize, HttpClient)> {
    for (idx, word) in words.iter().enumerate() {
        // Any pre-command environment assignment (e.g. `http_proxy=...`, `CURL_HOME=...`,
        // `WGETRC=...`) or wrapper voids the loopback exemption fail-closed.
        if word.contains('=') {
            return None;
        }
        if let Some(found) = classify_client(word) {
            return Some((idx, found));
        }
        let lower = word.to_ascii_lowercase();
        let base = lower.rsplit(['/', '\\']).next().unwrap_or("");
        if !matches!(
            base.strip_suffix(".exe").unwrap_or(base),
            "if" | "then" | "else" | "elif" | "do" | "!" | "command" | "time" | "nohup"
        ) {
            return None;
        }
    }
    None
}

fn check_curl_args(args: &[String]) -> bool {
    const BOOL_LONG: &[&str] = &[
        "--silent",
        "--show-error",
        "--fail",
        "--fail-with-body",
        "--location",
        "--insecure",
        "--head",
        "--include",
        "--verbose",
        "--compressed",
        "--http1.1",
        "--http2",
        "--ipv4",
        "--ipv6",
        "--no-buffer",
        "--globoff",
        "--no-progress-meter",
        "--remote-name",
        "--remote-header-name",
        "--get",
    ];
    const VALUE_LONG: &[&str] = &[
        "--header",
        "--data",
        "--data-raw",
        "--data-binary",
        "--data-urlencode",
        "--data-ascii",
        "--json",
        "--request",
        "--output",
        "--max-time",
        "--connect-timeout",
        "--retry",
        "--retry-delay",
        "--retry-max-time",
        "--user-agent",
        "--user",
        "--referer",
        "--cookie",
        "--cookie-jar",
        "--write-out",
        "--form",
        "--form-string",
        "--upload-file",
        "--dump-header",
        "--cacert",
        "--capath",
        "--cert",
        "--key",
        "--interface",
        "--unix-socket",
        "--max-redirs",
    ];

    let mut saw_url = false;
    let mut skip_value = false;
    let mut expect_url = false;
    let mut after_dd = false;

    for arg in args {
        if expect_url {
            if !is_loopback_target(arg) {
                return false;
            }
            saw_url = true;
            expect_url = false;
            continue;
        }
        if skip_value {
            skip_value = false;
            continue;
        }
        if !after_dd && arg == "--" {
            after_dd = true;
            continue;
        }
        if !after_dd && arg.starts_with("--") {
            let lower = arg.to_ascii_lowercase();
            if lower == "--url" {
                expect_url = true;
                continue;
            }
            if let Some(url) = lower.strip_prefix("--url=") {
                if !is_loopback_target(url) {
                    return false;
                }
                saw_url = true;
                continue;
            }
            if BOOL_LONG.contains(&lower.as_str()) {
                continue;
            }
            if let Some((flag, _)) = lower.split_once('=') {
                if VALUE_LONG.contains(&flag) {
                    continue;
                }
                return false;
            }
            if VALUE_LONG.contains(&lower.as_str()) {
                skip_value = true;
                continue;
            }
            return false;
        }
        if !after_dd
            && let Some(flags) = arg.strip_prefix('-')
            && !flags.is_empty()
        {
            for (idx, ch) in flags.char_indices() {
                if matches!(
                    ch,
                    's' | 'S'
                        | 'f'
                        | 'L'
                        | 'k'
                        | 'I'
                        | 'i'
                        | 'v'
                        | 'g'
                        | 'N'
                        | 'O'
                        | '4'
                        | '6'
                        | 'G'
                ) {
                    continue;
                }
                if matches!(
                    ch,
                    'H' | 'd'
                        | 'X'
                        | 'o'
                        | 'm'
                        | 'A'
                        | 'u'
                        | 'e'
                        | 'b'
                        | 'c'
                        | 'w'
                        | 'F'
                        | 'T'
                        | 'D'
                ) {
                    if idx + ch.len_utf8() == flags.len() {
                        skip_value = true;
                    }
                    break;
                }
                return false;
            }
            continue;
        }
        if !is_loopback_target(arg) {
            return false;
        }
        saw_url = true;
    }
    saw_url && !skip_value && !expect_url
}

fn check_wget_args(args: &[String]) -> bool {
    const BOOL_LONG: &[&str] = &[
        "--quiet",
        "--verbose",
        "--no-verbose",
        "--continue",
        "--spider",
        "--server-response",
        "--no-check-certificate",
        "--content-on-error",
        "--inet4-only",
        "--inet6-only",
        "--no-proxy",
    ];
    const VALUE_LONG: &[&str] = &[
        "--header",
        "--output-document",
        "--timeout",
        "--read-timeout",
        "--dns-timeout",
        "--connect-timeout",
        "--tries",
        "--user-agent",
        "--post-data",
        "--post-file",
        "--body-data",
        "--body-file",
        "--method",
        "--user",
        "--password",
        "--http-user",
        "--http-password",
        "--ca-certificate",
        "--ca-directory",
        "--certificate",
        "--private-key",
        "--referer",
        "--load-cookies",
        "--save-cookies",
        "--max-redirect",
    ];

    let mut saw_url = false;
    let mut skip_value = false;
    let mut after_dd = false;

    for arg in args {
        if skip_value {
            skip_value = false;
            continue;
        }
        if !after_dd && arg == "--" {
            after_dd = true;
            continue;
        }
        if !after_dd && arg.starts_with("--") {
            let lower = arg.to_ascii_lowercase();
            if BOOL_LONG.contains(&lower.as_str()) {
                continue;
            }
            if let Some((flag, _)) = lower.split_once('=') {
                if VALUE_LONG.contains(&flag) {
                    continue;
                }
                return false;
            }
            if VALUE_LONG.contains(&lower.as_str()) {
                skip_value = true;
                continue;
            }
            return false;
        }
        if !after_dd
            && let Some(flags) = arg.strip_prefix('-')
            && !flags.is_empty()
        {
            for (idx, ch) in flags.char_indices() {
                if matches!(ch, 'q' | 'v' | 'c' | 'S' | '4' | '6' | 'N') {
                    continue;
                }
                if matches!(ch, 'O' | 'T' | 't' | 'U' | 'P') {
                    if idx + ch.len_utf8() == flags.len() {
                        skip_value = true;
                    }
                    break;
                }
                return false;
            }
            continue;
        }
        if !is_loopback_target(arg) {
            return false;
        }
        saw_url = true;
    }
    saw_url && !skip_value
}

fn check_powershell_args(args: &[String]) -> bool {
    const SWITCH_PARAMS: &[&str] = &[
        "usebasicparsing",
        "skipcertificatecheck",
        "skipheadervalidation",
        "skiphttperrorcheck",
        "allowunencryptedauthentication",
        "disablekeepalive",
        "preserveauthorizationonredirect",
        "usedefaultcredentials",
        "verbose",
        "debug",
    ];
    const VALUE_PARAMS: &[&str] = &[
        "headers",
        "method",
        "body",
        "contenttype",
        "infile",
        "outfile",
        "useragent",
        "timeoutsec",
        "maximumredirection",
        "erroraction",
        "ea",
        "warningaction",
        "wa",
        "sessionvariable",
        "websession",
        "credential",
        "certificate",
        "certificatethumbprint",
        "authentication",
        "token",
        "responseheadersvariable",
        "statuscodevariable",
        "retryintervalsec",
        "maximumretrycount",
    ];

    let mut saw_url = false;
    let mut skip_value = false;
    let mut expect_url = false;

    for arg in args {
        if expect_url {
            if !is_loopback_target(arg) {
                return false;
            }
            saw_url = true;
            expect_url = false;
            continue;
        }
        if skip_value {
            skip_value = false;
            continue;
        }
        let trimmed = arg.trim_start_matches(shell::PARAM_PREFIX);
        if trimmed.len() < arg.len() && !trimmed.is_empty() {
            let lower = trimmed.to_ascii_lowercase();
            let (name, inline) = match lower.split_once([':', '=']) {
                Some((n, v)) => (n, Some(v)),
                None => (lower.as_str(), None),
            };
            if name == "uri" {
                if let Some(url) = inline {
                    if !is_loopback_target(url) {
                        return false;
                    }
                    saw_url = true;
                } else {
                    expect_url = true;
                }
                continue;
            }
            if SWITCH_PARAMS.contains(&name) {
                continue;
            }
            if VALUE_PARAMS.contains(&name) {
                if inline.is_none() {
                    skip_value = true;
                }
                continue;
            }
            return false;
        }
        if !is_loopback_target(arg) {
            return false;
        }
        saw_url = true;
    }
    saw_url && !skip_value && !expect_url
}

pub(super) fn all_urls_are_loopback(raw_segment: &str) -> bool {
    if URL_RE
        .find_iter(raw_segment)
        .any(|m| !is_loopback_url(m.as_str()))
    {
        return false;
    }
    // Peek at the first command segment to identify PowerShell web cmdlets before
    // enforcing single-command lexing (PowerShell hashtables contain `{` and `;`).
    let mut peek_issue = None;
    let Ok(peek_cmds) = shell::lex(
        raw_segment,
        &mut shell::Budget::default(),
        &mut peek_issue,
        true,
        false,
    ) else {
        return false;
    };
    let Some(first_words) = peek_cmds.first().map(|c| c.words.as_slice()) else {
        return false;
    };
    let Some((prog_idx, client)) = find_client_in_words(first_words) else {
        return false;
    };
    let words = if client == HttpClient::PowerShell {
        let Some(ps_words) = lex_single_command(raw_segment, true) else {
            return false;
        };
        ps_words
    } else {
        let Some(posix_words) = lex_single_command(raw_segment, false) else {
            return false;
        };
        posix_words
    };
    let Some(args) = words.get(prog_idx + 1..) else {
        return false;
    };
    match client {
        HttpClient::Curl => check_curl_args(args),
        HttpClient::Wget => check_wget_args(args),
        HttpClient::PowerShell => check_powershell_args(args),
    }
}
