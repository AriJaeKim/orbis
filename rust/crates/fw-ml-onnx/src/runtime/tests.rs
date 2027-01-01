use super::*;
use crate::gliclass::best;
use fw_core::daemon_fs::tests::RedirectFixture;
use sha2::{Digest, Sha256};
use std::fs;
#[cfg(windows)]
const DRIVE_REMOTE: u32 = 4;

#[cfg(windows)]
#[test]
fn only_fixed_and_ram_drives_are_local() {
    for kind in [0, 1, 2, DRIVE_REMOTE, 5, 7, u32::MAX] {
        assert!(!local_drive_type(kind), "{kind}");
    }
    assert!(local_drive_type(DRIVE_FIXED));
    assert!(local_drive_type(DRIVE_RAMDISK));
}

#[cfg(windows)]
#[test]
fn mapped_drives_fail_before_file_inspection() {
    for name in ["model.onnx", "tokenizer.json", "onnxruntime.dll"] {
        let path = Path::new(r"Z:\models").join(name);
        let seen = std::cell::Cell::new(None);
        let remote = |letter| {
            seen.set(Some(letter));
            DRIVE_REMOTE
        };
        assert!(windows_local_file(&path, remote, |_| panic!("probed {path:?}")).is_none());
        assert_eq!(seen.get(), Some(b'Z'));
    }
}

#[cfg(windows)]
#[test]
fn canonical_drive_must_also_be_local() {
    let path = Path::new(r"C:\models\model.onnx");
    let resolve = |letter| {
        if letter == b'C' {
            DRIVE_FIXED
        } else {
            DRIVE_REMOTE
        }
    };
    for target in [
        r"Z:\model.onnx",
        r"\\?\Z:\model.onnx",
        r"\\?\UNC\host\share\model.onnx",
    ] {
        assert!(windows_local_file(path, resolve, |_| Some(target.into())).is_none());
    }
    assert_eq!(
        windows_local_file(path, resolve, |_| Some(r"\\?\C:\models\model.onnx".into())),
        Some(PathBuf::from(r"\\?\C:\models\model.onnx"))
    );
}

#[test]
fn stable_scores() {
    assert_eq!(best(&[0.]), Some((0, 0.5)));
    assert_eq!(best(&[1000., 1000.]), Some((1, 0.5)));
    assert!((best(&[1000., 1003.]).unwrap().1 - 0.9525741268).abs() < 1e-9);
    assert!(best(&[]).is_none());
    for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(best(&[10., invalid]).is_none());
    }
}

#[test]
fn rejects_network_and_device_paths_before_io() {
    // Only call the lexical predicate, even if a regression accepts a share.
    for name in ["model.onnx", "tokenizer.json", "onnxruntime.dll"] {
        for prefix in [
            r"\\server\share\",
            "//server/share/",
            r"\\?\UNC\server\share\",
            r"\\.\C:\",
            r"\\?\C:\",
            r"/\server\share\",
            r"\/server/share/",
        ] {
            let path = format!("{prefix}{name}");
            assert!(!local_path(Path::new(&path)), "{path}");
        }
    }
}

#[test]
fn runtime_library_rejects_redirects() {
    let f = RedirectFixture::new("gli-runtime");
    let file = f.target.join("onnxruntime.dll");
    fs::write(&file, b"fixture").unwrap();
    let canonical = file.canonicalize().unwrap();
    assert_eq!(verified_file(&file), Some(canonical.clone()));
    assert!(verified_file(&f.link.join("onnxruntime.dll")).is_none());

    let pin: [u8; 32] = Sha256::digest(b"fixture").into();
    assert_eq!(prepare_ort_runtime(&file, None), Some(canonical.clone()));
    assert_eq!(prepare_ort_runtime(&file, Some(pin)), Some(canonical));
    assert!(prepare_ort_runtime(&file, Some([0; 32])).is_none());
    assert!(prepare_ort_runtime(&f.link.join("onnxruntime.dll"), Some(pin)).is_none());
}

#[test]
fn sha256_pin_parsing_accepts_valid_hex_and_fails_closed_on_invalid() {
    let digest: [u8; 32] = Sha256::digest(b"orbis-pin").into();
    let lower = hex::encode(digest);
    let upper = lower.to_ascii_uppercase();
    assert_eq!(parse_sha256_hex(&lower), Some(digest));
    assert_eq!(parse_sha256_hex(&upper), Some(digest));
    assert_eq!(parse_sha256_hex(&format!("  {lower}\n")), Some(digest));
    for invalid in [
        "",
        "   ",
        &lower[..63],
        &format!("{lower}0"),
        &format!("0x{lower}"),
        &"g".repeat(64),
    ] {
        assert_eq!(parse_sha256_hex(invalid), None, "{invalid}");
    }
    assert_eq!(
        parse_optional_sha256_var(Err(std::env::VarError::NotPresent)),
        Ok(None)
    );
    assert_eq!(parse_optional_sha256_var(Ok(lower)), Ok(Some(digest)));
    assert_eq!(parse_optional_sha256_var(Ok(String::new())), Err(()));
    assert_eq!(parse_optional_sha256_var(Ok("not-a-sha".into())), Err(()));
}

#[test]
fn confined_verified_artifacts() {
    let f = RedirectFixture::new("gli-path");
    for name in ["tokenizer.json", "model.onnx"] {
        let file = f.target.join(name);
        fs::write(&file, b"data").unwrap();
        let pin = Some(Sha256::digest(b"data").into());
        assert_eq!(artifact(&file, 4, pin).unwrap(), b"data");
        assert!(artifact(&file, 3, pin).is_none());
        assert!(artifact(&file, 4, Some([0; 32])).is_none());
        assert!(artifact(&f.link.join(name), 4, pin).is_none());
        assert!(artifact(&f.target.join("../target").join(name), 4, pin).is_none());
    }
}
