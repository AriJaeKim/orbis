//! Minimal deterministic ZIP archive writer using DEFLATE (`flate2`) + CRC-32 (`crc32fast`).
//!
//! Uses fixed DOS timestamp `2020-01-01 00:00:00`, Unix external attributes `0644`,
//! and sorted member names for reproducible archives across platforms.

use std::collections::BTreeMap;
use std::io::{self, Write};

use flate2::write::DeflateEncoder;
use flate2::Compression;

const LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
const CENTRAL_DIR_HEADER_SIG: u32 = 0x0201_4b50;
const END_OF_CENTRAL_DIR_SIG: u32 = 0x0605_4b50;

const VERSION_NEEDED: u16 = 20;
const VERSION_MADE_BY_UNIX: u16 = (3 << 8) | 20;
const METHOD_DEFLATE: u16 = 8;
const FLAG_UTF8: u16 = 0x0800;

// Unix regular file mode 0o100644 << 16 (or 0o644 << 16 matching Python ZipInfo).
const UNIX_EXTERNAL_ATTR: u32 = 0o644 << 16;

struct EntryRecord {
    name: Vec<u8>,
    crc32: u32,
    compressed_size: u32,
    uncompressed_size: u32,
    local_header_offset: u32,
}

fn deflate_raw(data: &[u8]) -> io::Result<Vec<u8>> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data)?;
    encoder.finish()
}

/// Build a deterministic ZIP byte buffer from sorted `(archive_path -> bytes)` members.
pub fn build_deterministic_zip(members: &BTreeMap<String, Vec<u8>>) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let (time, date) = fw_core::diagnostics::dos_date_time();
    let mut records = Vec::with_capacity(members.len());

    for (name, data) in members {
        let name_bytes = name.as_bytes().to_vec();
        if name_bytes.len() > u16::MAX as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "zip member name too long",
            ));
        }
        let uncompressed_size = u32::try_from(data.len()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "zip member exceeds 4 GiB")
        })?;
        let crc = crc32fast::hash(data);
        let compressed = deflate_raw(data)?;
        let compressed_size = u32::try_from(compressed.len()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "compressed member exceeds 4 GiB")
        })?;
        let local_header_offset = u32::try_from(out.len()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "zip archive exceeds 4 GiB")
        })?;

        // Local file header
        out.extend_from_slice(&LOCAL_FILE_HEADER_SIG.to_le_bytes());
        out.extend_from_slice(&VERSION_NEEDED.to_le_bytes());
        out.extend_from_slice(&FLAG_UTF8.to_le_bytes());
        out.extend_from_slice(&METHOD_DEFLATE.to_le_bytes());
        out.extend_from_slice(&time.to_le_bytes());
        out.extend_from_slice(&date.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&compressed_size.to_le_bytes());
        out.extend_from_slice(&uncompressed_size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(&name_bytes);
        out.extend_from_slice(&compressed);

        records.push(EntryRecord {
            name: name_bytes,
            crc32: crc,
            compressed_size,
            uncompressed_size,
            local_header_offset,
        });
    }

    let cd_offset = u32::try_from(out.len()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "zip central directory offset overflow")
    })?;

    for rec in &records {
        out.extend_from_slice(&CENTRAL_DIR_HEADER_SIG.to_le_bytes());
        out.extend_from_slice(&VERSION_MADE_BY_UNIX.to_le_bytes());
        out.extend_from_slice(&VERSION_NEEDED.to_le_bytes());
        out.extend_from_slice(&FLAG_UTF8.to_le_bytes());
        out.extend_from_slice(&METHOD_DEFLATE.to_le_bytes());
        out.extend_from_slice(&time.to_le_bytes());
        out.extend_from_slice(&date.to_le_bytes());
        out.extend_from_slice(&rec.crc32.to_le_bytes());
        out.extend_from_slice(&rec.compressed_size.to_le_bytes());
        out.extend_from_slice(&rec.uncompressed_size.to_le_bytes());
        out.extend_from_slice(&(rec.name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out.extend_from_slice(&0u16.to_le_bytes()); // disk number start
        out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        out.extend_from_slice(&UNIX_EXTERNAL_ATTR.to_le_bytes());
        out.extend_from_slice(&rec.local_header_offset.to_le_bytes());
        out.extend_from_slice(&rec.name);
    }

    let cd_size = u32::try_from(out.len() - cd_offset as usize).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "zip central directory size overflow")
    })?;
    let entry_count = u16::try_from(records.len()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "too many zip entries")
    })?;

    // End of central directory record
    out.extend_from_slice(&END_OF_CENTRAL_DIR_SIG.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // disk with cd
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::DeflateDecoder;
    use std::io::Read;

    #[test]
    fn diagnostics_timestamp_matches_in_both_headers() {
        let zip = build_deterministic_zip(&BTreeMap::from([("log".into(), vec![])])).unwrap();
        let end = zip.len() - 22;
        let central = u32::from_le_bytes(zip[end + 16..end + 20].try_into().unwrap()) as usize;
        // Midnight on 2020-01-01, in little-endian DOS format.
        assert_eq!(&zip[10..14], &[0, 0, 0x21, 0x50]);
        assert_eq!(&zip[central + 12..central + 16], &zip[10..14]);
    }

    #[test]
    fn builds_reproducible_valid_zip() {
        let mut members = BTreeMap::new();
        members.insert("b.txt".to_owned(), b"hello world".to_vec());
        members.insert("a.json".to_owned(), br#"{"ok":true}"#.to_vec());

        let z1 = build_deterministic_zip(&members).unwrap();
        let z2 = build_deterministic_zip(&members).unwrap();
        assert_eq!(z1, z2);
        assert_eq!(&z1[0..4], &LOCAL_FILE_HEADER_SIG.to_le_bytes());

        // Verify first entry ("a.json") decompresses back cleanly.
        let name_len = u16::from_le_bytes([z1[26], z1[27]]) as usize;
        let comp_len = u32::from_le_bytes([z1[18], z1[19], z1[20], z1[21]]) as usize;
        let name = std::str::from_utf8(&z1[30..30 + name_len]).unwrap();
        assert_eq!(name, "a.json");
        let comp_slice = &z1[30 + name_len..30 + name_len + comp_len];
        let mut dec = DeflateDecoder::new(comp_slice);
        let mut raw = Vec::new();
        dec.read_to_end(&mut raw).unwrap();
        assert_eq!(raw, br#"{"ok":true}"#);
    }
}
