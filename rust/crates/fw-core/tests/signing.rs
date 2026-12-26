#![cfg(feature = "signing")]

use crate::common;
use curve25519_dalek::{constants::EIGHT_TORSION, edwards::CompressedEdwardsY};
use fw_core::{
    json::{Limits, parse_strict},
    signing::*,
};
fn hex(s: &str) -> Vec<u8> {
    s.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap())
        .collect()
}
// RFC 8032 section 7.1, tests 1 and 2.
const KEY: &str = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
const SIG: &str = concat!(
    "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155",
    "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
);
const KEY2: &str = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";
#[test]
fn rfc_vectors_and_lengths() {
    assert!(verify_ed25519(&hex(KEY), b"", &hex(SIG)));
    let sig = hex(concat!(
        "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da",
        "085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00"
    ));
    assert!(verify_ed25519(&hex(KEY2), &[0x72], &sig));
    for (key, msg, sig) in [
        (&hex(KEY)[..31], &b""[..], &hex(SIG)[..]),
        (&hex(KEY), b"x", &hex(SIG)),
        (&hex(KEY), b"", &hex(SIG)[..63]),
    ] {
        assert!(!verify_ed25519(key, msg, sig))
    }
}
#[test]
fn strict_points_scalars_and_key_separation() {
    let key = hex(KEY);
    let sig = hex(SIG);
    assert!(keys_are_separate(&key, &hex(KEY2)));
    assert!(!keys_are_separate(&key, &key));
    let point = CompressedEdwardsY(key.as_slice().try_into().unwrap())
        .decompress()
        .unwrap();
    let mixed = (point + EIGHT_TORSION[1]).compress().to_bytes();
    let mut noncanonical = [0xffu8; 32];
    noncanonical[0] = 0xed;
    noncanonical[31] = 0x7f;
    for bad in [
        EIGHT_TORSION[0].compress().to_bytes(),
        EIGHT_TORSION[4].compress().to_bytes(),
        mixed,
        noncanonical,
    ] {
        assert!(!keys_are_separate(&bad, &key));
        assert!(!verify_ed25519(&bad, b"", &sig));
        let mut changed = sig.clone();
        changed[..32].copy_from_slice(&bad);
        assert!(!verify_ed25519(&key, b"", &changed));
    }
    let mut large = sig;
    large[32..].copy_from_slice(&hex(
        "edd3f55c1a631258d69cf7a2def9de1400000000000000000000000000000010",
    ));
    assert!(!verify_ed25519(&key, b"", &large));
}
#[test]
fn signing_bytes_match_python_recursively() {
    let input = r#"{"β":{"signature":"nested","😀":"\b\n\u0001\u0000","":-0.0},"signature":"omit","a":[1,1.0,-0,1e-5,1e-4,1e16,1e15,5e-324,2.2250738585072014e-308,1.7976931348623157e308,123456789012345678901234567890,{"b":1,"a":true}]}"#;
    let actual =
        signing_bytes_v1(&parse_strict(input.as_bytes(), Limits::default()).unwrap()).unwrap();
    assert_eq!(
        actual,
        common::oracle(
            "import json\ndoc=json.load(sys.stdin); doc.pop('signature', None)\nsys.stdout.buffer.write(json.dumps(doc, sort_keys=True, separators=(',',':'), ensure_ascii=False, allow_nan=False).encode())",
            input.as_bytes()
        )
    );
    assert!(signing_bytes_v1(&serde_json::Value::Null).is_err());
}
#[test]
fn python_significands_and_exponents() {
    let bytes = common::oracle(
        r#"import random,struct,math,json
r=random.Random(735)
nums=[struct.unpack('>d',r.getrandbits(64).to_bytes(8,'big'))[0] for _ in range(3000)]
sys.stdout.buffer.write(json.dumps({"n":[x for x in nums if math.isfinite(x)]},separators=(',',':')).encode())"#,
        b"",
    );
    assert_eq!(
        signing_bytes_v1(&parse_strict(&bytes, Limits::default()).unwrap()).unwrap(),
        bytes
    );
}
