//! RFC 6455 server framing. No WebSocket extensions, even for compressed OBP data.
use super::*;
use std::io::{Read, Write};

pub(super) fn upgrade(head: &Head<'_>, raw: &[u8]) -> Result<String, Response> {
    if head.origin.is_some() || head.authorization.is_none() {
        auth::check_origin(head)?;
    }
    let invalid = || error(400, "invalid_websocket_upgrade");
    let text = std::str::from_utf8(raw).map_err(|_| invalid())?;
    let mut lines = text.split("\r\n");
    if head.query.is_some()
        || !lines.next().is_some_and(|s| s.ends_with(" HTTP/1.1"))
        || head.host.is_none_or(str::is_empty)
    {
        return Err(invalid());
    }
    let mut key = None;
    let mut version = None;
    let (mut connection, mut websocket, mut protocol) = (false, false, false);
    for line in lines.take_while(|s| !s.is_empty()) {
        let (name, value) = line.split_once(':').ok_or_else(invalid)?;
        let value = value.trim_matches([' ', '\t']);
        let mut tokens = value.split(',').map(str::trim);
        match name.to_ascii_lowercase().as_str() {
            "connection" => connection |= tokens.any(|v| v.eq_ignore_ascii_case("upgrade")),
            "upgrade" => websocket |= tokens.any(|v| v.eq_ignore_ascii_case("websocket")),
            "sec-websocket-protocol" => protocol |= tokens.any(|v| v == "obp.v1"),
            "sec-websocket-key" if key.replace(value).is_some() => return Err(invalid()),
            "sec-websocket-version" if version.replace(value).is_some() => return Err(invalid()),
            _ => {}
        }
    }
    let key = key.ok_or_else(invalid)?;
    if !(connection && websocket && protocol)
        || version != Some("13")
        || !crate::uploads::decode_base64_bounded(key, 16).is_ok_and(|v| v.len() == 16)
    {
        return Err(invalid());
    }
    Ok(crate::preview_routes::snapshot_ws::ws_accept_key(key))
}

pub(super) fn send(out: &mut impl Write, opcode: u8, data: &[u8]) -> io::Result<()> {
    let mut wire = Vec::with_capacity(10 + data.len());
    wire.push(0x80 | opcode);
    match data.len() {
        n @ 0..=125 => wire.push(n as u8),
        n @ 126..=65535 => {
            wire.push(126);
            wire.extend((n as u16).to_be_bytes());
        }
        n => {
            wire.push(127);
            wire.extend((n as u64).to_be_bytes());
        }
    }
    wire.extend_from_slice(data);
    out.write_all(&wire)?;
    out.flush()
}

pub(super) enum Message {
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Close(Vec<u8>),
    Pending,
}

#[derive(Default)]
pub(super) struct Reader {
    fragments: Option<Vec<u8>>,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn take<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

impl Reader {
    pub(super) fn read(&mut self, input: &mut impl Read) -> io::Result<Message> {
        let [first, second] = take(input)?;
        let fin = first & 128 != 0;
        let opcode = first & 15;
        if first & 0x70 != 0
            || second & 128 == 0
            || !matches!(opcode, 0 | 2 | 8..=10)
            || (opcode >= 8 && (!fin || second & 127 > 125))
            || (opcode < 8 && (opcode == 0) != self.fragments.is_some())
        {
            return Err(invalid());
        }
        let len = match second & 127 {
            126 => {
                let n = u16::from_be_bytes(take(input)?);
                if n < 126 {
                    return Err(invalid());
                }
                u64::from(n)
            }
            127 => {
                let n = u64::from_be_bytes(take(input)?);
                if n <= 65535 {
                    return Err(invalid());
                }
                n
            }
            n => u64::from(n),
        };
        let mut data = if opcode == 0 {
            self.fragments.take().unwrap()
        } else {
            Vec::new()
        };
        let start = data.len();
        if len > (obp::MAX_OBP_FRAME_BYTES + 4 - start) as u64 {
            return Err(invalid());
        }
        let mask = take::<4>(input)?;
        data.resize(start + len as usize, 0);
        input.read_exact(&mut data[start..])?;
        for (i, byte) in data[start..].iter_mut().enumerate() {
            *byte ^= mask[i % 4];
        }
        match opcode {
            8 => {
                if !data.is_empty() {
                    let (code, reason) = data.split_first_chunk().ok_or_else(invalid)?;
                    if !matches!(u16::from_be_bytes(*code), 1000..=1003 | 1007..=1014 | 3000..=4999)
                        || std::str::from_utf8(reason).is_err()
                    {
                        return Err(invalid());
                    }
                }
                Ok(Message::Close(data))
            }
            9 => Ok(Message::Ping(data)),
            10 => Ok(Message::Pending),
            _ if fin => Ok(Message::Binary(data)),
            _ => {
                self.fragments = Some(data);
                Ok(Message::Pending)
            }
        }
    }
}
