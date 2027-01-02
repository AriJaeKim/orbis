//! Win32 path component and filename normalization guards for shell-free execution.
#![forbid(unsafe_code)]

use std::path::Path;

/// Returns `true` when `path` contains a Windows path component that ends with `.` or ` `,
/// or contains an NTFS alternate data stream colon (`:`) outside a drive/verbatim prefix.
#[cfg(windows)]
pub fn has_invalid_win32_path_component(path: &Path) -> bool {
    path.components().any(|component| match component {
        std::path::Component::Normal(part) => {
            let bytes = part.as_encoded_bytes();
            bytes.contains(&b':') || bytes.ends_with(b".") || bytes.ends_with(b" ")
        }
        _ => false,
    })
}

/// Non-Windows stub: NTFS ADS colons and Win32 trailing dot/space stripping do not apply.
#[cfg(not(windows))]
pub fn has_invalid_win32_path_component(_path: &Path) -> bool {
    false
}

/// Returns the final file name after stripping any NTFS `:stream` suffix (on Windows)
/// and trailing dots/spaces that Win32 strips during path resolution.
pub fn normalized_win32_file_name(path: &Path) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    #[cfg(windows)]
    let base = name.split(':').next().unwrap_or(name);
    #[cfg(not(windows))]
    let base = name;
    let stripped = base.trim_end_matches(['.', ' ']);
    (!stripped.is_empty()).then_some(stripped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_trailing_dots_and_spaces() {
        assert_eq!(normalized_win32_file_name(Path::new("cmd.exe.")), Some("cmd.exe"));
        assert_eq!(normalized_win32_file_name(Path::new("pwsh.exe. ")), Some("pwsh.exe"));
        assert_eq!(normalized_win32_file_name(Path::new("...")), None);
        #[cfg(windows)]
        {
            assert_eq!(
                normalized_win32_file_name(Path::new(r"C:\temp\test.bat::$DATA")),
                Some("test.bat")
            );
            assert_eq!(
                normalized_win32_file_name(Path::new(r"C:\temp\cmd.exe:stream")),
                Some("cmd.exe")
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn detects_invalid_win32_components_and_allows_valid_prefixes() {
        for bad in [
            r"C:\temp\cmd.exe.",
            r"C:\temp\tool.exe ",
            r"C:\temp\dir.\tool.exe",
            r"C:\temp\dir \tool.exe",
            r"C:\temp\tool.exe::$DATA",
            r"C:\temp\tool.exe:stream",
            r"\\?\C:\temp\tool.exe:ads",
        ] {
            assert!(has_invalid_win32_path_component(Path::new(bad)), "{bad}");
        }
        for ok in [
            r"C:\",
            r"C:\Program Files\Git\cmd\git.exe",
            r"\\?\C:\temp\tool.exe",
        ] {
            assert!(!has_invalid_win32_path_component(Path::new(ok)), "{ok}");
        }
    }
}
