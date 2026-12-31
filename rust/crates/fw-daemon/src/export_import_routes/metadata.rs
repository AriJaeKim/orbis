fn looks_like_tailnet_addr(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    // MagicDNS hostname (`*.ts.net`, optionally with trailing slash/port stripped).
    let host_part = lower.split(':').next().unwrap_or(&lower);
    let host_part = host_part.trim_end_matches('/');
    if host_part.ends_with(".ts.net") && host_part.len() > ".ts.net".len() {
        return true;
    }
    // Tailscale IPv6 ULA (`fd7a:115c:a1e0:...`).
    if lower.starts_with("fd7a:115c:a1e0:") {
        return true;
    }
    // Tailscale IPv4 CGNAT (`100.64.0.0/10`, optional `/prefix`).
    let ip_part = lower.split('/').next().unwrap_or(&lower);
    let octets: Vec<&str> = ip_part.split('.').collect();
    if octets.len() == 4
        && let (Ok(a), Ok(b), Ok(_c), Ok(_d)) = (
            octets[0].parse::<u8>(),
            octets[1].parse::<u8>(),
            octets[2].parse::<u8>(),
            octets[3].parse::<u8>(),
        )
        && a == 100
        && (64..=127).contains(&b)
    {
        return true;
    }
    false
}

fn title_case_section(section: &str) -> String {
    section
        .split('_')
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn md_fence(text: &str, lang: &str) -> String {
    let mut fence = "```".to_owned();
    while text.contains(&fence) {
        fence.push('`');
    }
    format!("{fence}{lang}\n{}\n{fence}", text.trim_end())
}

fn md_cell(value: &str) -> String {
    value
        .replace('|', "\\|")
        .replace('\n', " ")
        .trim()
        .to_owned()
}

fn path_posix(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn system_time_to_rfc3339(ts: std::time::SystemTime) -> Option<String> {
    let dur = ts.duration_since(std::time::UNIX_EPOCH).ok()?;
    let dt = DateTime::<Utc>::from_timestamp(dur.as_secs() as i64, dur.subsec_nanos())?;
    Some(dt.to_rfc3339())
}
