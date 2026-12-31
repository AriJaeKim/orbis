pub(crate) fn percent_decode(raw: &str) -> Result<String, &'static str> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err("invalid_query_encoding");
                }
                let hi = hex_val(bytes[i + 1]).ok_or("invalid_query_encoding")?;
                let lo = hex_val(bytes[i + 2]).ok_or("invalid_query_encoding")?;
                let b = (hi << 4) | lo;
                if b == 0 {
                    return Err("invalid_path");
                }
                out.push(b);
                i += 3;
            }
            0 => return Err("invalid_path"),
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| "invalid_query_encoding")
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
