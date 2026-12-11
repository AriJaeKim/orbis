#![cfg(feature = "signing")]

use curve25519_dalek::constants::EIGHT_TORSION;
use ed25519_dalek::{Signer, SigningKey};
use fw_core::json::{Limits, parse_strict};
use fw_core::license::*;
use fw_core::signing::signing_bytes_v1;
use serde_json::Value;

// Synthetic test keypair only: the seed is 32 bytes of 0x07 and never signs a real license.
const TEST_SEED: [u8; 32] = [7; 32];
const TEST_PUB_HEX: &str = "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c";

// Minted by `python -I tools/release.py license mint --key <seed 07..07> --customer "Acme Corp"
// --seats 5 --edition pro --expiry 2030-01-01T00:00:00Z`, byte for byte.
const GOLDEN_VALID: &str = r#"{
  "customer": "Acme Corp",
  "edition": "pro",
  "expiry": "2030-01-01T00:00:00Z",
  "schema": 1,
  "seats": 5,
  "signature": "c39b47f1aebf60ddbbceb4d233534cdad9b6955e4efeef64e8888ba0aab9e41e930d1dcd125f3e132145d88e430047c7af06e491fa2a7e7a15f0b44233377402"
}
"#;
const GOLDEN_VALID_EXPIRY: i64 = 1_893_456_000;

// Same key, `--seats 1 --edition "Pro ✓ édition" --expiry 2020-06-15T12:30:45Z --allow-expired`.
// The file escapes non-ASCII but the signature covers raw UTF-8 (ensure_ascii=False).
const GOLDEN_EXPIRED: &str = r#"{
  "customer": "Acme Corp",
  "edition": "Pro ✓ édition",
  "expiry": "2020-06-15T12:30:45Z",
  "schema": 1,
  "seats": 1,
  "signature": "32e4b45dbdfb9b4fb91d0b40abb0c86dd48778f9c186916f9f9365fd323b93885106d6ba7bf928263d010090a54c51626e948db55951e11cd27ba8bc54a26b0f"
}
"#;
const GOLDEN_EXPIRED_EXPIRY: i64 = 1_592_224_245;
const NOW: i64 = 1_796_428_800; // 2026-12-05T00:00:00Z

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}
fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
fn pubkey() -> Vec<u8> {
    hex(TEST_PUB_HEX)
}
fn verify(bytes: &[u8]) -> LicenseStatus {
    verify_license_bytes(bytes, &pubkey(), NOW)
}
fn invalid(bytes: &[u8]) -> LicenseError {
    match verify(bytes) {
        LicenseStatus::Invalid(e) => e,
        other => panic!(
            "expected Invalid, got {other:?} for {}",
            String::from_utf8_lossy(bytes)
        ),
    }
}
/// Sign an unsigned JSON object text with the test key, the way Python mint does.
fn mint(unsigned: &str) -> String {
    let mut doc = parse_strict(unsigned.as_bytes(), Limits::default()).unwrap();
    let sig = SigningKey::from_bytes(&TEST_SEED).sign(&signing_bytes_v1(&doc).unwrap());
    doc.as_object_mut()
        .unwrap()
        .insert("signature".into(), Value::String(to_hex(&sig.to_bytes())));
    serde_json::to_string_pretty(&doc).unwrap()
}
fn unsigned(customer: &str, edition: &str, seats: &str, expiry: &str) -> String {
    format!(
        r#"{{"schema":1,"customer":{},"edition":{},"seats":{seats},"expiry":{}}}"#,
        serde_json::to_string(customer).unwrap(),
        serde_json::to_string(edition).unwrap(),
        serde_json::to_string(expiry).unwrap()
    )
}

#[test]
fn python_golden_valid_license() {
    let LicenseStatus::Valid(lic) = verify(GOLDEN_VALID.as_bytes()) else {
        panic!("golden license must be valid")
    };
    assert_eq!(
        lic,
        License {
            schema: 1,
            customer: "Acme Corp".into(),
            edition: "pro".into(),
            seats: 5,
            expiry: "2030-01-01T00:00:00Z".into(),
            expiry_unix_secs: GOLDEN_VALID_EXPIRY,
        }
    );
    assert!(
        verify_license_bytes(GOLDEN_VALID.as_bytes(), &pubkey(), GOLDEN_VALID_EXPIRY - 1)
            .is_valid()
    );
    for now in [GOLDEN_VALID_EXPIRY, GOLDEN_VALID_EXPIRY + 1, i64::MAX] {
        assert!(matches!(
            verify_license_bytes(GOLDEN_VALID.as_bytes(), &pubkey(), now),
            LicenseStatus::Expired(ref l) if l.seats == 5
        ));
    }
    assert!(verify_license_bytes(GOLDEN_VALID.as_bytes(), &pubkey(), i64::MIN).is_valid());
}

#[test]
fn python_golden_expired_license_with_non_ascii() {
    let LicenseStatus::Expired(lic) = verify(GOLDEN_EXPIRED.as_bytes()) else {
        panic!("golden expired license must be Expired")
    };
    assert_eq!(lic.edition, "Pro \u{2713} \u{e9}dition");
    assert_eq!(lic.expiry_unix_secs, GOLDEN_EXPIRED_EXPIRY);
    assert!(
        verify_license_bytes(
            GOLDEN_EXPIRED.as_bytes(),
            &pubkey(),
            GOLDEN_EXPIRED_EXPIRY - 1
        )
        .is_valid()
    );
}

#[test]
fn canonical_bytes_and_signatures_match_python_mint() {
    let doc = parse_strict(GOLDEN_EXPIRED.as_bytes(), Limits::default()).unwrap();
    assert_eq!(
        String::from_utf8(signing_bytes_v1(&doc).unwrap()).unwrap(),
        "{\"customer\":\"Acme Corp\",\"edition\":\"Pro \u{2713} \u{e9}dition\",\
         \"expiry\":\"2020-06-15T12:30:45Z\",\"schema\":1,\"seats\":1}"
    );
    assert_eq!(
        to_hex(
            SigningKey::from_bytes(&TEST_SEED)
                .verifying_key()
                .as_bytes()
        ),
        TEST_PUB_HEX
    );
    for golden in [GOLDEN_VALID, GOLDEN_EXPIRED] {
        let doc = parse_strict(golden.as_bytes(), Limits::default()).unwrap();
        let mut stripped = doc.as_object().unwrap().clone();
        let want = stripped.remove("signature").unwrap();
        let remint = parse_strict(
            mint(&Value::Object(stripped).to_string()).as_bytes(),
            Limits::default(),
        )
        .unwrap();
        assert_eq!(
            remint["signature"], want,
            "Ed25519 is deterministic, so Rust re-mint must match Python"
        );
    }
}

#[test]
fn pubkey_file_parsing() {
    let key = pubkey();
    for text in [
        format!("{TEST_PUB_HEX}\n"),
        format!("# license key\r\n\r\n  {TEST_PUB_HEX}  \r\n# trailing\n"),
        TEST_PUB_HEX.to_uppercase(),
        format!("{} {}", &TEST_PUB_HEX[..32], &TEST_PUB_HEX[32..]),
    ] {
        assert_eq!(
            parse_license_pubkey(text.as_bytes()).unwrap().to_vec(),
            key,
            "{text:?}"
        );
    }
    let identity = format!("01{}", "00".repeat(31));
    let torsion = to_hex(EIGHT_TORSION[1].compress().as_bytes());
    for text in [
        String::new(),
        "# only a comment\n".into(),
        format!("{TEST_PUB_HEX}\n{TEST_PUB_HEX}\n"),
        TEST_PUB_HEX[..62].into(),
        format!("{TEST_PUB_HEX}00"),
        format!("{}zz", &TEST_PUB_HEX[..62]),
        identity,
        torsion,
    ] {
        assert_eq!(
            parse_license_pubkey(text.as_bytes()),
            Err(LicenseError::BadPublicKey),
            "{text:?}"
        );
    }
}

#[test]
fn bad_public_keys_fail_closed() {
    let torsion = EIGHT_TORSION[1].compress().to_bytes();
    for key in [&[][..], &pubkey()[..31], &[0u8; 32][..], &torsion[..]] {
        assert_eq!(
            verify_license_bytes(GOLDEN_VALID.as_bytes(), key, NOW),
            LicenseStatus::Invalid(LicenseError::BadPublicKey)
        );
    }
    let other = SigningKey::from_bytes(&[9; 32]).verifying_key().to_bytes();
    assert_eq!(
        verify_license_bytes(GOLDEN_VALID.as_bytes(), &other, NOW),
        LicenseStatus::Invalid(LicenseError::SignatureMismatch)
    );
}

#[test]
fn tampering_is_rejected() {
    let edits = [
        ("\"seats\": 5", "\"seats\": 6"),
        ("Acme Corp", "Acme Corq"),
        ("\"pro\"", "\"enterprise\""),
        ("2030-01-01T00:00:00Z", "2099-01-01T00:00:00Z"),
        ("\"schema\": 1,", "\"schema\": 1, \"extra\": true,"),
        ("c39b47", "c39b48"),
    ];
    for (from, to) in edits {
        let text = GOLDEN_VALID.replacen(from, to, 1);
        assert_ne!(text, GOLDEN_VALID);
        assert_eq!(
            invalid(text.as_bytes()),
            LicenseError::SignatureMismatch,
            "{from} -> {to}"
        );
    }
    let no_sig = GOLDEN_VALID.replace(",\n  \"signature\"", ",\n  \"x_signature\"");
    assert_eq!(
        invalid(no_sig.as_bytes()),
        LicenseError::BadField("signature")
    );
}

#[test]
fn malformed_bytes_are_invalid() {
    let mut too_big = GOLDEN_VALID.as_bytes().to_vec();
    too_big.resize(MAX_LICENSE_BYTES + 1, b' ');
    assert_eq!(invalid(&too_big), LicenseError::TooLarge);
    let mut bad_utf8 = GOLDEN_VALID.as_bytes().to_vec();
    bad_utf8.insert(20, 0xff);
    assert_eq!(invalid(&bad_utf8), LicenseError::MalformedJson);
    for text in [
        "",
        "{",
        &format!("{GOLDEN_VALID}x"),
        &GOLDEN_VALID.replacen("\"seats\": 5", "\"seats\": 5, \"seats\": 5", 1),
        &GOLDEN_VALID.replacen("\"seats\": 5", "\"seats\": NaN", 1),
        &GOLDEN_VALID.replacen("\"seats\": 5", "\"seats\": 1e999", 1),
        "{'a': 1}",
    ] {
        assert_eq!(
            invalid(text.as_bytes()),
            LicenseError::MalformedJson,
            "{text:?}"
        );
    }
    for text in ["[]", "\"license\"", "1", "null"] {
        assert_eq!(invalid(text.as_bytes()), LicenseError::NotAnObject);
    }
    // Python decode_json strips one leading UTF-8 BOM, and whitespace around the document.
    let bom = [b"\xEF\xBB\xBF".as_slice(), GOLDEN_VALID.as_bytes()].concat();
    assert!(verify(&bom).is_valid());
    assert!(verify(format!("\r\n{GOLDEN_VALID}\t").as_bytes()).is_valid());
}

#[test]
fn signed_but_invalid_fields_are_rejected() {
    let ok_expiry = "2030-01-01T00:00:00Z";
    assert!(verify(mint(&unsigned("Acme Corp", "pro", "3", ok_expiry)).as_bytes()).is_valid());
    for (customer, edition, field) in [
        ("", "pro", "customer"),
        (" \t\u{3000}\u{1f}", "pro", "customer"),
        ("Acme Corp", "", "edition"),
        ("Acme Corp", "\u{85}\u{a0}", "edition"),
    ] {
        let lic = mint(&unsigned(customer, edition, "1", ok_expiry));
        assert_eq!(
            invalid(lic.as_bytes()),
            LicenseError::BadField(field),
            "{lic}"
        );
    }
    for seats in [
        "0",
        "-1",
        "1.0",
        "1e0",
        "true",
        "\"5\"",
        "null",
        "18446744073709551616",
    ] {
        let lic = mint(&unsigned("Acme Corp", "pro", seats, ok_expiry));
        assert_eq!(
            invalid(lic.as_bytes()),
            LicenseError::BadSeats,
            "seats {seats}"
        );
    }
    for schema in ["0", "2", "1.0", "true", "\"1\""] {
        let lic = mint(
            &unsigned("Acme Corp", "pro", "1", ok_expiry)
                .replace("\"schema\":1", &format!("\"schema\":{schema}")),
        );
        assert_eq!(
            invalid(lic.as_bytes()),
            LicenseError::BadSchema,
            "schema {schema}"
        );
    }
    for field in ["schema", "seats", "customer", "edition", "expiry"] {
        let mut doc = parse_strict(
            mint(&unsigned("Acme Corp", "pro", "1", ok_expiry)).as_bytes(),
            Limits::default(),
        )
        .unwrap();
        doc.as_object_mut().unwrap().remove(field);
        assert!(
            matches!(
                verify(doc.to_string().as_bytes()),
                LicenseStatus::Invalid(_)
            ),
            "missing {field}"
        );
    }
    let bad_expiries = [
        " 2030-01-01T00:00:00Z",
        "2030-01-01T00:00:00Z ",
        "2030-01-01T00:00:00Z\n",
        "2030-01-01T00:00:00.5Z",
        "2030-01-01T00:00:00.000000Z",
        "2030-01-01T00:00:00+00:00",
        "2030-01-01T00:00:00",
        "2030-01-01T00:00:00z",
        "2030-01-01 00:00:00Z",
        "2030-01-01",
        "20300101T000000Z",
        "2030-02-30T00:00:00Z",
        "2030-13-01T00:00:00Z",
        "2030-01-01T24:00:00Z",
        "2030-01-01T23:60:00Z",
        "2030-01-01T23:59:60Z",
        "0000-01-01T00:00:00Z",
        "+030-01-01T00:00:00Z",
        "２030-01-01T00:00:00Z",
    ];
    for expiry in bad_expiries {
        let lic = mint(&unsigned("Acme Corp", "pro", "1", expiry));
        assert_eq!(
            invalid(lic.as_bytes()),
            LicenseError::BadExpiry,
            "expiry {expiry:?}"
        );
    }
    let leap = mint(&unsigned("Acme Corp", "pro", "1", "2028-02-29T23:59:59Z"));
    assert!(verify(leap.as_bytes()).is_valid());
    let ancient = mint(&unsigned("Acme Corp", "pro", "1", "0001-01-01T00:00:00Z"));
    assert!(matches!(
        verify(ancient.as_bytes()),
        LicenseStatus::Expired(_)
    ));
}

#[test]
fn signature_encoding_rules() {
    let sig = "c39b47f1aebf60ddbbceb4d233534cdad9b6955e4efeef64e8888ba0aab9e41e930d1dcd125f3e132145d88e430047c7af06e491fa2a7e7a15f0b44233377402";
    // Python from_hex drops whitespace anywhere and accepts either case.
    for alt in [
        sig.to_uppercase(),
        // JSON escapes decode to a real newline and tab inside the string.
        format!(" {} \\n\\t{} ", &sig[..64], &sig[64..]),
    ] {
        assert!(
            verify(GOLDEN_VALID.replace(sig, &alt).as_bytes()).is_valid(),
            "{alt:?}"
        );
    }
    for alt in [
        &sig[..126],
        &format!("{sig}00"),
        &format!("{}zz", &sig[..126]),
        &format!("0x{}", &sig[2..]),
    ] {
        assert_eq!(
            invalid(GOLDEN_VALID.replace(sig, alt).as_bytes()),
            LicenseError::BadSignatureEncoding,
            "{alt}"
        );
    }
    assert_eq!(
        invalid(GOLDEN_VALID.replace(&format!("\"{sig}\""), "5").as_bytes()),
        LicenseError::BadField("signature")
    );
    // A non-canonical S (S + L) must not verify.
    let mut raw = hex(sig);
    let l = hex("edd3f55c1a631258d69cf7a2def9de1400000000000000000000000000000010");
    let mut carry = 0u16;
    for (b, a) in raw[32..].iter_mut().zip(l) {
        let sum = u16::from(*b) + u16::from(a) + carry;
        *b = sum as u8;
        carry = sum >> 8;
    }
    assert_eq!(
        invalid(GOLDEN_VALID.replace(sig, &to_hex(&raw)).as_bytes()),
        LicenseError::SignatureMismatch
    );
}

#[test]
fn extra_signed_fields_are_accepted_and_errors_display() {
    let lic = mint(
        r#"{"schema":1,"customer":"Acme Corp","edition":"pro","seats":2,"expiry":"2030-01-01T00:00:00Z","notes":{"signature":"nested","n":[1.5,-0.0]}}"#,
    );
    assert!(verify(lic.as_bytes()).is_valid());
    assert_eq!(
        LicenseError::SignatureMismatch.to_string(),
        "signature check failed"
    );
    assert!(
        LicenseError::BadField("customer")
            .to_string()
            .contains("customer")
    );
}
