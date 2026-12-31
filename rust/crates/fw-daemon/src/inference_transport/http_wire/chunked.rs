fn decode_chunked_body<R: Read + SocketTimeoutControl>(
    reader: &mut DeadlineReader<'_, R>,
    mut buf: Vec<u8>,
    max_response_bytes: usize,
) -> Result<Vec<u8>, NativeHarnessError> {
    let mut out = Vec::new();
    let mut scratch = [0u8; READ_BUF_SIZE];
    let mut pos = 0usize;
    let max_wire_bytes = max_response_bytes.saturating_add(MAX_CHUNKED_WIRE_OVERHEAD_BYTES);
    let mut wire_bytes_consumed = buf.len();
    if wire_bytes_consumed > max_wire_bytes {
        return Err(NativeHarnessError::ProtocolError(
            "chunked HTTP framing exceeded maximum wire byte budget".into(),
        ));
    }

    let read_more = |reader: &mut DeadlineReader<'_, R>,
                     buf: &mut Vec<u8>,
                     pos: &mut usize,
                     wire_bytes_consumed: &mut usize,
                     scratch: &mut [u8; READ_BUF_SIZE]|
     -> Result<usize, NativeHarnessError> {
        if *pos > 0 {
            buf.drain(..*pos);
            *pos = 0;
        }
        let n = reader.read_chunk(scratch)?;
        if n > 0 {
            *wire_bytes_consumed = wire_bytes_consumed.saturating_add(n);
            if *wire_bytes_consumed > max_wire_bytes {
                return Err(NativeHarnessError::ProtocolError(
                    "chunked HTTP framing exceeded maximum wire byte budget".into(),
                ));
            }
            buf.extend_from_slice(&scratch[..n]);
        }
        Ok(n)
    };

    loop {
        // Read chunk-size line terminated by `\r\n`, enforcing MAX_CHUNK_SIZE_LINE_BYTES
        // and cumulative wire-byte budget as bytes are consumed.
        let line_end_rel = loop {
            if let Some(rel) = find_subslice(&buf[pos..], b"\r\n") {
                if rel > MAX_CHUNK_SIZE_LINE_BYTES {
                    return Err(NativeHarnessError::ProtocolError(
                        "chunked HTTP size line too long".into(),
                    ));
                }
                break rel;
            }
            let buffered = &buf[pos..];
            let max_unterminated = if buffered.last() == Some(&b'\r') {
                MAX_CHUNK_SIZE_LINE_BYTES + 1
            } else {
                MAX_CHUNK_SIZE_LINE_BYTES
            };
            if buffered.len() > max_unterminated {
                return Err(NativeHarnessError::ProtocolError(
                    "chunked HTTP size line too long".into(),
                ));
            }
            let n = read_more(
                reader,
                &mut buf,
                &mut pos,
                &mut wire_bytes_consumed,
                &mut scratch,
            )?;
            if n == 0 {
                return Err(NativeHarnessError::ProtocolError(
                    "unexpected EOF reading chunk size line".into(),
                ));
            }
        };

        let size_line = std::str::from_utf8(&buf[pos..pos + line_end_rel]).map_err(|_| {
            NativeHarnessError::ProtocolError("chunk size line is not valid UTF-8".into())
        })?;
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        if hex_part.is_empty()
            || hex_part.len() > 16
            || !hex_part.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(NativeHarnessError::ProtocolError(
                "invalid hex chunk size in chunked HTTP response".into(),
            ));
        }
        let chunk_size = usize::from_str_radix(hex_part, 16).map_err(|_| {
            NativeHarnessError::ResponseTooLarge {
                limit: max_response_bytes,
            }
        })?;
        pos += line_end_rel + 2;

        if chunk_size == 0 {
            // Discard consumed chunk framing bytes before scanning trailers.
            buf.drain(..pos);
            pos = 0;

            // Consume optional trailers until the final terminating blank line `\r\n`,
            // enforcing MAX_CHUNK_TRAILER_BYTES, MAX_CHUNK_TRAILER_HEADERS, and cumulative
            // wire-byte cap as bytes are consumed, discarding each processed trailer line.
            let mut trailer_bytes = 0usize;
            let mut trailer_count = 0usize;
            loop {
                let rel = loop {
                    if let Some(rel) = find_subslice(&buf, b"\r\n") {
                        let line_wire_len = rel.saturating_add(2);
                        if trailer_bytes.saturating_add(line_wire_len) > MAX_CHUNK_TRAILER_BYTES {
                            return Err(NativeHarnessError::ProtocolError(
                                "chunked HTTP trailers exceeded maximum size".into(),
                            ));
                        }
                        break rel;
                    }
                    if trailer_bytes.saturating_add(buf.len()) > MAX_CHUNK_TRAILER_BYTES {
                        return Err(NativeHarnessError::ProtocolError(
                            "chunked HTTP trailers exceeded maximum size".into(),
                        ));
                    }
                    let n = read_more(
                        reader,
                        &mut buf,
                        &mut pos,
                        &mut wire_bytes_consumed,
                        &mut scratch,
                    )?;
                    if n == 0 {
                        return Err(NativeHarnessError::ProtocolError(
                            "unexpected EOF before terminating CRLF in chunked HTTP response"
                                .into(),
                        ));
                    }
                };

                trailer_bytes = trailer_bytes.saturating_add(rel + 2);
                if rel == 0 {
                    buf.drain(..2);
                    return Ok(out);
                }

                trailer_count += 1;
                if trailer_count > MAX_CHUNK_TRAILER_HEADERS {
                    return Err(NativeHarnessError::ProtocolError(
                        "chunked HTTP trailers exceeded maximum header count".into(),
                    ));
                }
                if !buf[..rel].contains(&b':') {
                    return Err(NativeHarnessError::ProtocolError(
                        "malformed chunked HTTP trailer header".into(),
                    ));
                }
                // Discard processed trailer bytes immediately instead of accumulating them.
                buf.drain(..rel + 2);
            }
        }

        if out.len().saturating_add(chunk_size) > max_response_bytes {
            return Err(NativeHarnessError::ResponseTooLarge {
                limit: max_response_bytes,
            });
        }

        // Read `chunk_size` payload bytes + 2 bytes of `\r\n`.
        let needed = chunk_size
            .checked_add(2)
            .ok_or(NativeHarnessError::ResponseTooLarge {
                limit: max_response_bytes,
            })?;
        while buf.len() - pos < needed {
            let n = read_more(
                reader,
                &mut buf,
                &mut pos,
                &mut wire_bytes_consumed,
                &mut scratch,
            )?;
            if n == 0 {
                return Err(NativeHarnessError::ProtocolError(
                    "truncated chunked HTTP response body".into(),
                ));
            }
        }
        out.extend_from_slice(&buf[pos..pos + chunk_size]);
        pos += chunk_size;
        if &buf[pos..pos + 2] != b"\r\n" {
            return Err(NativeHarnessError::ProtocolError(
                "missing CRLF after chunk payload".into(),
            ));
        }
        pos += 2;
        if pos >= 4096 {
            buf.drain(..pos);
            pos = 0;
        }
    }
}
