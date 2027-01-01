//! Read-only diagnostics for the four co-installed executables.
use super::{Response, json_response};
use crate::binary_frame::{
    MAX_BINARY_BYTES, MAX_PAYLOAD, Stamp, frame_markers, parse, running_stamp,
};
use crate::storage;
use fw_contract::binary_diagnostics::{BinaryDiagnostic, BinaryDiagnostics};
use memchr::memmem;
use sha2::{Digest, Sha256};
use std::{env, fs::OpenOptions, io::Read, path::Path};

const NAMES: [&str; 4] = ["fw-daemon", "fw-mcp", "fleet-watch", "fw-hook-shim"];
const CHUNK: usize = 64 * 1024;
// Hash and inspect one open file in a single bounded pass. Defer starts in
// the trailing window until the entire frame could have arrived.
fn inspect(mut input: impl Read, size: usize) -> Option<(String, Option<Stamp>)> {
    let (start, end) = frame_markers();
    let overlap = start.len() + MAX_PAYLOAD + end.len();
    let mut buffer = vec![0; CHUNK + overlap];
    let mut hash = Sha256::new();
    let (mut total, mut carry) = (0, 0);
    let (mut starts, mut ends) = (0, 0);
    let mut stamp = None;
    loop {
        let n = input.read(&mut buffer[carry..]).ok()?;
        total += n;
        if total > size {
            return None;
        }
        hash.update(&buffer[carry..carry + n]);
        let window = &buffer[..carry + n];
        let scan = if n == 0 {
            window.len()
        } else {
            window.len().saturating_sub(overlap)
        };
        if scan > 0 && starts <= 1 && ends <= 1 {
            ends += memmem::find_iter(window, end)
                .take_while(|&i| i < scan)
                .count();
            for i in memmem::find_iter(window, start).take_while(|&i| i < scan) {
                starts += 1;
                if starts > 1 {
                    break;
                }
                let rest = &window[i + start.len()..];
                stamp = memmem::find(rest, end)
                    .filter(|&len| len <= MAX_PAYLOAD)
                    .and_then(|len| parse(&rest[..len]));
            }
        }
        if n == 0 {
            break;
        }
        buffer.copy_within(scan..carry + n, 0);
        carry = carry + n - scan;
    }
    if starts != 1 || ends != 1 {
        stamp = None;
    }
    (total == size).then(|| (hex::encode(hash.finalize()), stamp))
}

fn observe(name: &str, current: Option<&Path>, running: Option<&Stamp>) -> BinaryDiagnostic {
    let mut row = BinaryDiagnostic {
        name: name.to_owned(),
        path: None,
        exists: None,
        sha256: None,
        commit_sha: None,
        clean: None,
        running_commit_sha: running.and_then(|stamp| stamp.commit_sha.clone()),
        running_from_path: None,
    };
    let Some(current) = current else { return row };
    let path = current.with_file_name(format!("{name}{}", env::consts::EXE_SUFFIX));
    row.path = path.to_str().map(str::to_owned);
    row.exists = storage::regular_exists_no_follow(&path).ok();
    if row.exists != Some(true) {
        return row;
    }
    let Ok((file, meta)) = storage::regular(&path, OpenOptions::new().read(true)) else {
        return row;
    };
    if meta.len() <= MAX_BINARY_BYTES as u64
        && let Some((digest, stamp)) = inspect(file, meta.len() as usize)
    {
        row.sha256 = Some(digest);
        if let Some(stamp) = stamp {
            if let Some(live) = running.filter(|live| live.clean && stamp.clean) {
                row.running_from_path = Some(current == path && live == &stamp);
            }
            row.commit_sha = stamp.commit_sha;
            row.clean = Some(stamp.clean);
        }
    }
    row
}

fn report(current: Option<&Path>, running: Option<&Stamp>) -> BinaryDiagnostics {
    let binaries = NAMES.map(|name| observe(name, current, running.filter(|_| name == NAMES[0])));
    let all_match = binaries[0].commit_sha.is_some()
        && binaries
            .iter()
            .all(|b| b.clean == Some(true) && b.commit_sha == binaries[0].commit_sha);
    BinaryDiagnostics {
        schema_version: super::SCHEMA_VERSION,
        binaries,
        all_match,
    }
}

pub(super) fn respond() -> Response {
    let report = report(env::current_exe().ok().as_deref(), running_stamp().as_ref());
    json_response(200, &serde_json::json!(report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn stamp(sha: Option<&str>) -> Stamp {
        Stamp {
            clean: sha.is_some(),
            commit_sha: sha.map(str::to_owned),
            protocol: 1,
            target: "x86_64-unknown-linux-gnu".into(),
        }
    }

    fn frame(sha: Option<&str>) -> Vec<u8> {
        let (start, end) = frame_markers();
        let payload = serde_json::to_vec(&stamp(sha)).unwrap();
        [start, &payload, end].concat()
    }

    #[test]
    fn replaced_daemon_keeps_running_identity() {
        let temp = storage::tests::TempDir::new("binary-replaced");
        let path = temp
            .path()
            .join(format!("fw-daemon{}", env::consts::EXE_SUFFIX));
        let compiled = running_stamp().unwrap();
        let commit = env!("ORBIS_BUILD_COMMIT");
        assert_eq!(
            compiled.commit_sha.as_deref(),
            (!commit.is_empty()).then_some(commit)
        );
        // Local test builds are normally unstamped. Supply a clean fixture in that case.
        let live = if compiled.clean {
            compiled
        } else {
            stamp(Some(&"a".repeat(40)))
        };
        let replacement = if live.commit_sha.as_deref() == Some(&"b".repeat(40)) {
            "c"
        } else {
            "b"
        }
        .repeat(40);
        let read = |stamp: &Stamp| observe(NAMES[0], Some(&path), Some(stamp));
        let (start, end) = frame_markers();
        let original = serde_json::to_vec(&live).unwrap();
        fs::write(&path, [start, &original, end].concat()).unwrap();
        assert_eq!(read(&live).running_from_path, Some(true));
        fs::rename(&path, path.with_extension("old")).unwrap();
        fs::write(&path, frame(Some(&replacement))).unwrap();
        let row = read(&live);
        assert_eq!(row.running_from_path, Some(false));
        assert_eq!(row.running_commit_sha, live.commit_sha);
        assert_eq!(row.commit_sha.as_ref(), Some(&replacement));
        assert_eq!(read(&stamp(None)).running_from_path, None);
        let mut other_target = stamp(Some(&replacement));
        other_target.target = "other-target".into();
        assert_eq!(read(&other_target).running_from_path, Some(false));
        fs::write(&path, frame(None)).unwrap();
        assert_eq!(read(&live).running_from_path, None);
    }

    #[test]
    fn binaries_require_four_clean_matching_images() {
        let temp = storage::tests::TempDir::new("binary-diagnostics");
        let paths = NAMES.map(|name| {
            temp.path()
                .join(format!("{name}{}", env::consts::EXE_SUFFIX))
        });
        let live = stamp(Some(&"a".repeat(40)));
        let read = || report(Some(&paths[0]), Some(&live));
        let missing = read();
        assert!(!missing.all_match);
        assert!(missing.binaries.iter().all(|row| row.exists == Some(false)
            && row.sha256.is_none()
            && row.clean.is_none()
            && row.commit_sha.is_none()));
        assert!(
            report(None, Some(&live))
                .binaries
                .iter()
                .all(|b| b.path.is_none() && b.exists.is_none() && b.running_from_path.is_none())
        );

        let sha = "a".repeat(40);
        for (i, path) in paths.iter().enumerate() {
            let mut image = vec![i as u8; CHUNK - 3];
            image.extend(frame(Some(&sha)));
            image.resize(2 * CHUNK, 42);
            fs::write(path, image).unwrap();
        }
        let matched = read();
        assert!(matched.all_match);
        for (i, row) in matched.binaries.iter().enumerate() {
            assert_eq!(row.running_from_path, (i == 0).then_some(true));
            assert_eq!(row.path.as_deref(), paths[i].to_str());
            assert_eq!(row.commit_sha.as_ref(), Some(&sha));
            assert_eq!(
                row.sha256,
                Some(hex::encode(Sha256::digest(fs::read(&paths[i]).unwrap())))
            );
        }
        fs::write(&paths[3], frame(Some(&"b".repeat(40)))).unwrap();
        assert!(!read().all_match);
        fs::write(&paths[3], frame(None)).unwrap();
        let dirty = read();
        assert!(!dirty.all_match);
        assert_eq!(dirty.binaries[3].clean, Some(false));
        assert_eq!(dirty.binaries[3].commit_sha, None);
    }

    #[test]
    fn binaries_reject_incomplete_or_ambiguous_identity_but_keep_hash() {
        let valid = frame(Some(&"f".repeat(40)));
        let (start, end) = frame_markers();
        for image in [
            b"legacy".to_vec(),
            frame(Some("bad")),
            frame(Some(&"A".repeat(40))),
            [&valid[..], &valid].concat(),
            [&valid, start].concat(),
            [end, &valid].concat(),
            valid[..valid.len() - 1].to_vec(),
        ] {
            let (digest, stamp) = inspect(image.as_slice(), image.len()).unwrap();
            assert!(stamp.is_none());
            assert_eq!(digest, hex::encode(Sha256::digest(&image)));
        }
        assert!(inspect(valid.as_slice(), valid.len() - 1).is_none());
        assert!(inspect(valid.as_slice(), valid.len() + 1).is_none());
    }
}
