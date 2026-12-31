fn validate_port(port_str: &str) -> bool {
    if port_str.is_empty()
        || port_str.starts_with('0')
        || !port_str.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    matches!(port_str.parse::<u16>(), Ok(p) if p >= MIN_PORT)
}

fn validate_dns_host(host: &str) -> bool {
    if host.is_empty() || host.len() > MAX_DNS_NAME_LEN {
        return false;
    }
    let valid_labels = host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= MAX_DNS_LABEL_LEN
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    });
    if !valid_labels {
        return false;
    }
    // Reject alternate numeric IPv4 spellings (e.g. `127.1`, `2130706433`, `0x7f000001`).
    let last_label = host.rsplit('.').next().unwrap_or_default();
    let numeric_tail = last_label.bytes().all(|b| b.is_ascii_digit())
        || last_label.to_ascii_lowercase().starts_with("0x");
    !numeric_tail
}
