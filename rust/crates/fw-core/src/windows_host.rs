//! Windows system tools and processor architecture, read from the OS itself.
//!
//! `%SystemRoot%`, `%PATH%` and the current directory belong to whoever started the
//! process, so none of them may choose which `cmd.exe` or `schtasks.exe` runs.
use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf};

/// Processor architecture of this process or of the machine under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Arch {
    Amd64,
    Arm64,
    X86,
    /// A build target outside the three Windows architectures.
    Other,
}

impl Arch {
    /// Short name for people and diagnostics.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Amd64 => "amd64",
            Self::Arm64 => "arm64",
            Self::X86 => "x86",
            Self::Other => std::env::consts::ARCH,
        }
    }

    /// Rust target name, the form update payloads are published under.
    pub fn target_name(self) -> &'static str {
        match self {
            Self::Amd64 => "x86_64",
            Self::Arm64 => "aarch64",
            Self::X86 => "x86",
            Self::Other => std::env::consts::ARCH,
        }
    }

    /// Map an `IMAGE_FILE_MACHINE_*` value. Anything unlisted is unknown.
    pub fn from_machine(machine: u16) -> Option<Self> {
        match machine {
            0x8664 => Some(Self::Amd64),
            0xAA64 => Some(Self::Arm64),
            0x014C => Some(Self::X86),
            _ => None,
        }
    }
}

/// Architecture this binary was built for. Updates must match it, not the machine:
/// an emulated amd64 daemon on an ARM PC still needs the amd64 payload.
pub fn process_arch() -> Arch {
    if cfg!(target_arch = "x86_64") {
        Arch::Amd64
    } else if cfg!(target_arch = "aarch64") {
        Arch::Arm64
    } else if cfg!(target_arch = "x86") {
        Arch::X86
    } else {
        Arch::Other
    }
}

/// Architecture of the machine, or `None` when the OS does not report it.
pub fn native_arch() -> Option<Arch> {
    #[cfg(windows)]
    {
        native::machine().and_then(Arch::from_machine)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Both architectures for diagnostics; `native` is null when unknown.
pub fn architecture() -> serde_json::Value {
    serde_json::json!({
        "process": process_arch().as_str(),
        "native": native_arch().map(Arch::as_str),
    })
}

fn validate_tool_name(name: &str) -> io::Result<()> {
    let stem = name
        .len()
        .checked_sub(4)
        .and_then(|at| Some((name.get(..at)?, name.get(at..)?)))
        .filter(|(_, extension)| extension.eq_ignore_ascii_case(".exe"))
        .map(|(stem, _)| stem);
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if stem.is_some_and(|s| !s.is_empty() && s.chars().all(plain) && !name.contains("..")) {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "expected a bare .exe system tool name",
    ))
}

/// Absolute path of `name` in the Windows system directory.
/// Fails off Windows, and for anything but a bare `.exe` file name.
pub fn system_tool(name: &str) -> io::Result<PathBuf> {
    validate_tool_name(name)?;
    #[cfg(windows)]
    {
        Ok(native::system_directory()?.join(name))
    }
    #[cfg(not(windows))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows system tools are unavailable on this platform",
        ))
    }
}

/// Program to run for `curl`: the Windows system copy, or `curl` by name elsewhere.
/// An unresolved system directory yields an empty program, which cannot spawn.
pub fn curl_program() -> PathBuf {
    if cfg!(windows) {
        system_tool("curl.exe").unwrap_or_default()
    } else {
        PathBuf::from("curl")
    }
}

#[cfg(windows)]
mod native {
    use std::{ffi::OsString, io, os::windows::ffi::OsStringExt, path::PathBuf, sync::OnceLock};
    use windows_sys::Win32::{
        Foundation::HANDLE,
        System::{
            LibraryLoader::{GetModuleHandleW, GetProcAddress},
            SystemInformation::GetSystemDirectoryW,
            Threading::GetCurrentProcess,
        },
    };

    fn read_system_directory() -> io::Result<PathBuf> {
        let mut buffer = vec![0u16; 260];
        loop {
            let capacity = u32::try_from(buffer.len()).map_err(io::Error::other)?;
            // SAFETY: `buffer` is writable for exactly `capacity` UTF-16 units.
            let written = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), capacity) } as usize;
            if written == 0 {
                return Err(io::Error::last_os_error());
            }
            if written < buffer.len() {
                let path = PathBuf::from(OsString::from_wide(&buffer[..written]));
                return if path.is_absolute() {
                    Ok(path)
                } else {
                    Err(io::Error::other("Windows system directory is not absolute"))
                };
            }
            // Too small: `written` is the size needed, including the terminator.
            buffer.resize(written + 1, 0);
        }
    }

    pub(super) fn system_directory() -> io::Result<PathBuf> {
        static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
        if let Some(path) = DIRECTORY.get() {
            return Ok(path.clone());
        }
        let path = read_system_directory()?;
        Ok(DIRECTORY.get_or_init(|| path).clone())
    }

    type IsWow64Process2 = unsafe extern "system" fn(HANDLE, *mut u16, *mut u16) -> i32;

    /// Looked up at run time: a static import would stop the program from
    /// starting on Windows builds that predate the function.
    pub(super) fn machine() -> Option<u16> {
        let kernel32: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
        // SAFETY: the name is NUL-terminated, and kernel32 stays loaded for the
        // life of every Windows process, so the borrowed handle cannot dangle.
        let module = unsafe { GetModuleHandleW(kernel32.as_ptr()) };
        if module.is_null() {
            return None;
        }
        // SAFETY: `module` is a live module handle and the name is NUL-terminated.
        let address = unsafe { GetProcAddress(module, c"IsWow64Process2".as_ptr().cast()) }?;
        // SAFETY: the documented signature of `IsWow64Process2` is
        // `BOOL (HANDLE, USHORT*, USHORT*)`, which `IsWow64Process2` above matches.
        let query = unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, IsWow64Process2>(address)
        };
        let (mut process, mut native) = (0u16, 0u16);
        // SAFETY: the pseudo handle is always valid and both outputs are live `u16`s.
        let ok = unsafe { query(GetCurrentProcess(), &mut process, &mut native) };
        (ok != 0).then_some(native)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_must_be_bare_executables() {
        for bad in [
            "", ".exe", "cmd", "cmd.com", "cmd.exe.", "..", "..exe", "..\\cmd.exe", "../cmd.exe",
            "a/cmd.exe", "a\\cmd.exe", "C:cmd.exe", "cmd.exe:x.exe", "a..b.exe", "cmd .exe",
            "cmd\0.exe", "é.exe",
        ] {
            let error = system_tool(bad).expect_err(bad);
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
    }

    #[test]
    fn machine_values_map_and_everything_else_is_unknown() {
        assert_eq!(Arch::from_machine(0x8664), Some(Arch::Amd64));
        assert_eq!(Arch::from_machine(0xAA64), Some(Arch::Arm64));
        assert_eq!(Arch::from_machine(0x014C), Some(Arch::X86));
        for unknown in [0, 0x01C4, 0x5064, 0xFFFF] {
            assert_eq!(Arch::from_machine(unknown), None);
        }
    }

    #[test]
    fn process_architecture_keeps_the_published_target_name() {
        assert_eq!(process_arch().target_name(), std::env::consts::ARCH);
    }

    #[cfg(windows)]
    #[test]
    fn tools_resolve_inside_the_real_system_directory() {
        for name in ["cmd.exe", "schtasks.exe", "whoami.exe", "taskkill.exe", "tasklist.exe"] {
            let path = system_tool(name).unwrap();
            assert!(path.is_absolute() && path.is_file(), "{path:?}");
        }
        assert!(native_arch().is_some());
    }

    /// The environment is process-wide, so the hostile values live in a child.
    #[cfg(windows)]
    #[test]
    fn hostile_environment_does_not_move_system_tools() {
        if std::env::var_os("FW_TEST_SYSTEM_TOOL_CHILD").is_some() {
            println!("resolved={}", system_tool("cmd.exe").unwrap().display());
            return;
        }
        let expected = system_tool("cmd.exe").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("windows_host::tests::hostile_environment_does_not_move_system_tools")
            .env("FW_TEST_SYSTEM_TOOL_CHILD", "1")
            .env("SystemRoot", "C:/attacker")
            .env("windir", "C:/attacker")
            .env("PATH", "C:/attacker")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains(&format!("resolved={}", expected.display())), "{text}");
    }

    #[cfg(not(windows))]
    #[test]
    fn system_tools_are_unsupported_elsewhere() {
        assert_eq!(system_tool("cmd.exe").unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(curl_program(), PathBuf::from("curl"));
        assert_eq!(native_arch(), None);
    }
}
