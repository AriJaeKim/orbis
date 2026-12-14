use super::*;
use crate::storage;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::PathBuf,
};
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const HASH_PREFIX_HEX_LEN: usize = 16;
const NAME: &str = "decision_receipts.jsonl";
#[cfg(windows)]
const DRIVE_FIXED: u32 = 3;
#[cfg(windows)]
const DRIVE_RAMDISK: u32 = 6;

fn verify_local_receipt_dir(dir: &std::path::Path, allow_verbatim: bool) -> io::Result<()> {
    if !dir.is_absolute()
        || dir
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(storage::invalid(
            "receipt directory must be an absolute path without parent traversal",
        ));
    }
    #[cfg(windows)]
    {
        let raw = dir.to_string_lossy();
        if !allow_verbatim
            && (raw.starts_with("\\\\")
                || raw.starts_with("//")
                || raw.starts_with("\\/")
                || raw.starts_with("/\\"))
        {
            return Err(storage::invalid("receipt directory must be a local path"));
        }
        let letter = match dir.components().next() {
            Some(std::path::Component::Prefix(p)) => match p.kind() {
                std::path::Prefix::Disk(d) => d,
                std::path::Prefix::VerbatimDisk(d) if allow_verbatim => d,
                _ => return Err(storage::invalid("receipt directory must use a local disk")),
            },
            _ => return Err(storage::invalid("receipt directory must use a local disk")),
        };
        let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
        // SAFETY: root is a NUL-terminated UTF-16 drive root valid for this call.
        let kind =
            unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr()) };
        if !matches!(kind, DRIVE_FIXED | DRIVE_RAMDISK) {
            return Err(storage::invalid(
                "receipt directory must reside on a local fixed or RAM drive",
            ));
        }
    }
    #[cfg(not(windows))]
    let _ = allow_verbatim;
    Ok(())
}

fn reject_hard_links(file: &fs::File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if file.metadata()?.nlink() > 1 {
            return Err(storage::invalid("hard-linked receipt file rejected"));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        let mut info: windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION =
            unsafe { std::mem::zeroed() };
        // SAFETY: file handle is valid for the duration of this call and info is writable.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle(
                file.as_raw_handle(),
                &mut info,
            )
        };
        if ok == 0 || info.nNumberOfLinks > 1 {
            return Err(storage::invalid("hard-linked receipt file rejected"));
        }
    }
    Ok(())
}

pub struct ReceiptStore(pub PathBuf);
impl ReceiptStore {
    /// Append a new observation, optionally paired with a verified outcome.
    /// The stable sidecar lock also serializes rotation across processes.
    pub fn append(&self, d: &Decision, outcome: Option<&str>) -> io::Result<()> {
        self.write(d, outcome, MAX_BYTES)
    }
    pub(super) fn write(&self, d: &Decision, outcome: Option<&str>, limit: u64) -> io::Result<()> {
        let clean = |s: &str| match s {
            "routine" | "complex" | "restricted" | "review" | "coding" | "research" | "fast"
            | "escalate" | "accept" | "revise" | "pass" | "fail" | "unknown" | "light" => {
                s.to_owned()
            }
            _ => {
                let digest = format!("{:x}", Sha256::digest(s.as_bytes()));
                format!("hash:{}", &digest[..HASH_PREFIX_HEX_LEN])
            }
        };
        let mut row = serde_json::to_vec(&serde_json::json!({
        "timestamp":chrono::Utc::now(),"question_id":clean(&d.question_id),
        "predicted_label":d.predicted_label.as_deref().map(clean),"confidence":d.confidence,
        "escalated":d.escalated,"backend":d.provenance,"actual_outcome":outcome.map(clean)
        }))?;
        row.push(b'\n');
        if row.len() as u64 > limit {
            return Err(io::Error::other("oversize receipt"));
        }
        verify_local_receipt_dir(&self.0, false)?;
        storage::ensure_dir_no_reparse(&self.0)?;
        let canon = self.0.canonicalize()?;
        verify_local_receipt_dir(&canon, true)?;
        let lock_path = self.0.join("decision_receipts.lock");
        storage::regular_exists_no_follow(&lock_path)?;
        let (lock, _) = storage::regular(
            &lock_path,
            OpenOptions::new().read(true).create(true).append(true),
        )?;
        reject_hard_links(&lock)?;
        lock.lock()?;
        let path = self.0.join(NAME);
        let backup = self.0.join("decision_receipts.1.jsonl");
        if storage::regular_exists_no_follow(&backup)? {
            let (bf, _) = storage::regular(&backup, OpenOptions::new().read(true))?;
            reject_hard_links(&bf)?;
        }
        let open = || -> io::Result<fs::File> {
            storage::regular_exists_no_follow(&path)?;
            let (file, _) = storage::regular(&path, OpenOptions::new().create(true).append(true))?;
            reject_hard_links(&file)?;
            Ok(file)
        };
        let mut file = open()?;
        if file.metadata()?.len() > limit - row.len() as u64 {
            drop(file);
            storage::verify_file_no_reparse(&path)?;
            if storage::regular_exists_no_follow(&backup)? {
                let (bf, _) = storage::regular(&backup, OpenOptions::new().read(true))?;
                reject_hard_links(&bf)?;
            }
            fs::rename(&path, &backup)?;
            file = open()?;
        }
        file.write_all(&row)
    }
}
