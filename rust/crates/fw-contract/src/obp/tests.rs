use super::frame::{put_varint, varint};
use super::*;

// Shared verbatim with the pure JVM smoke harness in tests/test_obp_golden_codec.py.
const GOLDEN: &str = r#"
ping 2000
ping_nonce 20021234
hello 00450107ac02000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f05
tick 49072fac0253010602
max 491d3ffeffffff1ffeffffff1ffeffffff1ffeffffff1ffeffffff1ffeff07
delta 7232636748b047c2d63388ce2a5976cd786264a6f70759f47aab9af104dd3335f196ab46715d893992fb8c8d0cb138d1c4a81600
"#;

fn golden(name: &str) -> Vec<u8> {
    let hex = GOLDEN
        .lines()
        .filter_map(|row| row.split_once(' '))
        .find(|(key, _)| *key == name)
        .unwrap()
        .1;
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn ping_and_raw_kinds() {
    for (name, nonce) in [("ping", &[][..]), ("ping_nonce", &[0x12, 0x34][..])] {
        assert_eq!(
            Frame::encode(PING, CODEC_RAW, CONTROL, nonce).unwrap(),
            golden(name)
        );
        assert_eq!(Frame::decode(&golden(name)).unwrap().payload, nonce);
    }
    assert!(Frame::encode(PING, CODEC_RAW, CONTROL, &[0; 3]).is_err());
    assert!(Frame::decode(&[0x20, 3, 0, 0, 0]).is_err());
    for kind in [ENTITY_DELTA, SNAPSHOT, COMMAND, RECEIPT, ERROR] {
        let wire = Frame::encode(kind, CODEC_RAW, ENTITIES, b"ok").unwrap();
        assert_eq!(wire, [kind << 5 | 2, 2, b'o', b'k']);
        assert_eq!(Frame::decode(&wire).unwrap().kind, kind);
    }
}

#[test]
fn hello_golden_and_version() {
    let mut hello = Hello {
        version: VERSION,
        epoch: 7,
        cursor: 300,
        schema_hash: std::array::from_fn(|i| i as u8),
        bundle_hash: std::array::from_fn(|i| 32 + i as u8),
        capabilities_mask: 5,
    };
    assert_eq!(hello.encode().unwrap(), golden("hello"));
    assert_eq!(Hello::decode(&golden("hello")).unwrap(), hello);
    hello.cursor = u64::MAX;
    hello.capabilities_mask = 1 << 63;
    assert_eq!(Hello::decode(&hello.encode().unwrap()).unwrap(), hello);
    hello.version = 2;
    assert_eq!(hello.encode(), Err(ObpError::InvalidHello));
    let mut bad = golden("hello");
    bad[2] = 2;
    assert_eq!(Hello::decode(&bad), Err(ObpError::InvalidHello));
    assert!(Hello::decode(&[0, 3, 1, 0, 0]).is_err());
}

#[test]
fn canonical_varints_and_lengths() {
    for n in [0, 127, 128, 16383, 16384, u64::MAX] {
        let mut data = vec![];
        put_varint(&mut data, n);
        let mut input = data.as_slice();
        assert_eq!(varint(&mut input), Ok(n));
        assert!(input.is_empty());
    }
    for bytes in [
        &[0x80][..],
        &[0x80, 0],
        &[0xff; 10],
        &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 2],
    ] {
        assert_eq!(varint(&mut &bytes[..]), Err(ObpError::InvalidVarint));
    }
    for bytes in [
        &[][..],
        &[0x80],
        &[0x80, 1],
        &[0x80, 0, 1],
        &[0x80, 128, 0],
        &[0x98, 0],
    ] {
        assert!(Frame::decode(bytes).is_err());
    }
    assert_eq!(
        Frame::decode(&[0x80, 0x81, 0x80, 0x10]),
        Err(ObpError::FrameTooLarge)
    );
    let raw = vec![0; MAX_OBP_FRAME_BYTES];
    let wire = Frame::encode(SNAPSHOT, CODEC_RAW, ENTITIES, &raw).unwrap();
    assert_eq!(&wire[..4], &[0x82, 0x80, 0x80, 0x10]);
    assert_eq!(Frame::decode(&wire).unwrap().payload, raw);
}

#[test]
fn scalar_golden_and_suppression() {
    let prev = ScalarTick {
        quota_remaining: 100,
        reset_seconds: 60,
        ..Default::default()
    };
    let next = ScalarTick {
        tokens: 150,
        quota_remaining: 58,
        reset_seconds: 59,
        pace_per_minute: 3,
        queued: 0,
        active: 1,
    };
    assert_eq!(encode_delta(prev, prev), None);
    assert_eq!(encode_delta(prev, next).unwrap(), golden("tick"));
    assert_eq!(decode_delta(prev, &golden("tick")), Ok(next));
    for wire in [
        &[0x49, 1, 0][..],
        &[0x49, 1, 64],
        &[0x49, 1, 1],
        &[0x49, 2, 1, 0],
        &[0x49, 3, 1, 2, 3],
        &[0x49, 2, 32, 1],
        &[0x49, 2, 1, 128],
    ] {
        assert!(decode_delta(prev, wire).is_err());
    }
}

#[test]
fn scalar_frame_budget() {
    let edge = |n, active| ScalarTick {
        tokens: n,
        quota_remaining: n,
        reset_seconds: n,
        pace_per_minute: n,
        queued: n,
        active,
    };
    let lo = edge(i32::MIN, 0);
    let hi = edge(i32::MAX, u16::MAX);
    assert_eq!(encode_delta(lo, hi).unwrap(), golden("max"));
    for (a, b) in [(lo, hi), (hi, lo)] {
        let wire = encode_delta(a, b).unwrap();
        assert!(wire.len() <= 32);
        assert_eq!(decode_delta(a, &wire), Ok(b));
        assert!(decode_delta(b, &wire).is_err());
    }
    let mut sizes = vec![];
    let mut prev = ScalarTick::default();
    for i in 1..=100 {
        let next = ScalarTick {
            tokens: i * 150,
            quota_remaining: 100_000 - i * 150,
            reset_seconds: 3600 - i,
            pace_per_minute: i % 5,
            queued: i % 3,
            active: (i % 2) as u16,
        };
        let wire = encode_delta(prev, next).unwrap();
        assert!((8..=30).contains(&wire.len()));
        assert_eq!(decode_delta(prev, &wire), Ok(next));
        sizes.push(wire.len());
        prev = next;
    }
    sizes.sort_unstable();
    assert!(sizes[94] <= 32);
    println!(
        "100 synthetic scalar frames: min={} p95={} max={} B",
        sizes[0], sizes[94], sizes[99]
    );
}

#[test]
fn sensitive_domains_are_raw_before_any_payload_processing() {
    for domain in [APPROVALS, SECRETS, ESTOP] {
        let wire = Frame::encode(COMMAND, CODEC_RAW, domain, b"raw").unwrap();
        assert_eq!(Frame::decode(&wire).unwrap().payload, b"raw");
        let mut compressed = golden("delta");
        compressed[0] = (compressed[0] & !7) | domain;
        assert_eq!(
            Frame::decode(&compressed),
            Err(ObpError::CompressionForbiddenForSensitiveDomain)
        );
        for codec in 1..=3 {
            let error = ObpError::CompressionForbiddenForSensitiveDomain;
            assert_eq!(Frame::encode(COMMAND, codec, domain, b"raw"), Err(error));
            assert_eq!(
                Frame::decode(&[COMMAND << 5 | codec << 3 | domain]),
                Err(error)
            );
        }
    }
}

#[test]
fn dictionary_golden_and_invalid_streams() {
    let data = br#"{"thread_id":"t7","tokens":321,"quota_remaining":42}"#;
    let wire = Frame::encode(ENTITY_DELTA, CODEC_DEFLATE_DICT, ENTITIES, data).unwrap();
    assert_eq!(wire, golden("delta"));
    assert_eq!(Frame::decode(&golden("delta")).unwrap().payload, data);
    let mut bad = wire.clone();
    bad[2] ^= 1;
    assert_eq!(Frame::decode(&bad), Err(ObpError::DictionaryMismatch));
    bad = wire.clone();
    bad.push(0);
    bad[1] += 1;
    assert_eq!(Frame::decode(&bad), Err(ObpError::InvalidDeflate));
    bad.truncate(wire.len() - 1);
    bad[1] -= 2;
    assert_eq!(Frame::decode(&bad), Err(ObpError::InvalidDeflate));
}

#[test]
fn decoded_size_cap_including_deflate_expansion() {
    for n in [0, MAX_OBP_FRAME_BYTES] {
        let data = vec![42; n];
        let wire = Frame::encode(SNAPSHOT, CODEC_DEFLATE_DICT, ENTITIES, &data).unwrap();
        assert_eq!(Frame::decode(&wire).unwrap().payload, data);
    }
    let data = vec![42; MAX_OBP_FRAME_BYTES + 1];
    for codec in [CODEC_RAW, CODEC_DEFLATE_DICT] {
        assert_eq!(
            Frame::encode(SNAPSHOT, codec, ENTITIES, &data),
            Err(ObpError::FrameTooLarge)
        );
    }
    let compressed = dict::deflate(&data).unwrap();
    let mut wire = vec![0x92];
    put_varint(&mut wire, compressed.len() as u64);
    wire.extend(compressed);
    assert_eq!(Frame::decode(&wire), Err(ObpError::FrameTooLarge));
}

#[test]
fn incompressible_payload_cannot_exceed_wire_cap() {
    let mut state = 1u32;
    let mut data = vec![0; MAX_OBP_FRAME_BYTES];
    for b in &mut data {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        *b = (state >> 24) as u8;
    }
    assert_eq!(
        Frame::encode(SNAPSHOT, CODEC_DEFLATE_DICT, ENTITIES, &data),
        Err(ObpError::FrameTooLarge)
    );
}
