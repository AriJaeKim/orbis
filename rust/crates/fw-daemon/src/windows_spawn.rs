//! Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! Pure builders for Unicode Windows process arguments and environment entries.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::io::{Error, ErrorKind, Result};

const LINE_BREAK_OR_NUL: [char; 3] = ['\r', '\n', '\0'];
const CMD_PREFIX: &str = "/d /e:on /v:off /s /c \"";

/// Quote one data argument for a native executable using Microsoft CRT parsing.
/// Pass the result verbatim. Program selection and argv[0] are separate.
pub fn quote_windows_argument(arg: &str) -> Result<String> {
    quoted_argument(arg, false)
}

fn quoted_argument(arg: &str, batch: bool) -> Result<String> {
    if arg.contains(LINE_BREAK_OR_NUL) || (batch && arg.contains('%')) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "unrepresentable argument",
        ));
    }
    let mut result = String::from("\"");
    let mut slashes = 0;
    for ch in arg.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        result.extend(std::iter::repeat_n('\\', slashes));
        if ch == '"' {
            result.extend(std::iter::repeat_n('\\', slashes));
            // Doubled CRT quotes keep cmd's quote state balanced around the pair.
            result.push(if batch { '"' } else { '\\' });
        }
        slashes = 0;
        result.push(ch);
    }
    // Double backslashes immediately preceding the closing quote.
    result.extend(std::iter::repeat_n('\\', slashes));
    result.extend(std::iter::repeat_n('\\', slashes));
    result.push('"');
    Ok(result)
}

/// Build the raw argument tail for a trusted cmd.exe and a trusted .cmd/.bat
/// shim forwarding %* once to a modern Microsoft CRT executable. Pass it once
/// via CommandExt::raw_arg. Percent expansion precedes quote processing, so
/// percent signs are rejected. The shim must keep delayed expansion off and
/// must not reparse with CALL or interpolate individual arguments.
pub fn batch_command_line(shim: &str, args: &[&str]) -> Result<String> {
    let extension = shim.rsplit_once('.').map(|(_, extension)| extension);
    if !extension
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
        || shim.contains(['"', '%', '*', '?'])
    {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "expected a literal batch shim path",
        ));
    }
    let mut line = String::from(CMD_PREFIX);
    line.push_str(&quoted_argument(shim, true)?);
    for arg in args {
        line.push(' ');
        line.push_str(&quoted_argument(arg, true)?);
    }
    line.push('"');
    Ok(line)
}

/// Construct a command for a resolved, trusted batch shim.
#[cfg(windows)]
pub(crate) fn batch_command(shim: &std::path::Path, args: &[&str]) -> Result<std::process::Command> {
    use std::{os::windows::process::CommandExt, path::PathBuf, process::Command};

    let shim = shim
        .to_str()
        .filter(|_| shim.is_absolute())
        .ok_or_else(|| {
            Error::new(ErrorKind::InvalidInput, "expected an absolute Unicode shim path")
        })?;
    let tail = batch_command_line(shim, args)?;
    let system_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| Error::new(ErrorKind::NotFound, "Windows system directory unavailable"))?;
    let mut command = Command::new(system_root.join("System32").join("cmd.exe"));
    command.raw_arg(tail);
    Ok(command)
}

/// Normalize inherited names and then apply overrides. Last entry wins.
/// Values may be empty or contain equals signs. Drive-current-directory
/// pseudo-variables (e.g. =C:) are outside the child CLI configuration format.
pub fn merge_windows_environment<'a>(
    inherited: impl IntoIterator<Item = (&'a str, &'a str)>,
    overrides: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    for (name, value) in inherited.into_iter().chain(overrides) {
        if name.is_empty() || name.contains(['=', '\0']) || value.contains('\0') {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "invalid environment entry",
            ));
        }
        result.insert(name.to_uppercase(), value.to_owned());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_crt_quotes() {
        for (arg, expected) in [
            ("", "\"\""),
            ("a b", "\"a b\""),
            ("a\\b", "\"a\\b\""),
            ("a\\\\", "\"a\\\\\\\\\""),
            ("a\\\"b", "\"a\\\\\\\"b\""),
            ("%PATH%", "\"%PATH%\""),
        ] {
            assert_eq!(quote_windows_argument(arg).unwrap(), expected);
        }
    }

    #[test]
    fn batch_shims_quote_each_argument() {
        for shim in ["claude.cmd", "C:\\Tools & Apps\\codex.CMD", "cli.BaT"] {
            let tail = batch_command_line(shim, &["", "a&b | <c> (^!)", "a\\\"b", "t\\"]).unwrap();
            assert_eq!(
                tail,
                format!(
                    "{CMD_PREFIX}\"{shim}\" \"\" \"a&b | <c> (^!)\" \"a\\\\\"\"b\" \"t\\\\\"\""
                )
            );
        }
    }

    #[test]
    fn rejects_unsafe_or_invalid_fields() {
        for invalid in ["a\0b", "a\rb", "a\nb"] {
            assert!(quote_windows_argument(invalid).is_err());
            assert!(batch_command_line("c.cmd", &[invalid]).is_err());
            assert!(batch_command_line(&format!("{invalid}.cmd"), &[]).is_err());
        }
        for path in ["file.exe", "x\".cmd", "%dir%\\x.cmd", "*.bat"] {
            assert!(batch_command_line(path, &[]).is_err());
        }
        assert!(batch_command_line("a.cmd", &["%PATH%"]).is_err());
    }

    #[test]
    fn merges_environment_in_order_without_aliases() {
        let base = [("Path", "old"), ("PATH", "last"), ("keep", "a=b")];
        assert_eq!(merge_windows_environment(base, []).unwrap()["PATH"], "last");
        let merged = merge_windows_environment(base, [("paTH", "new"), ("path", "")]).unwrap();
        assert_eq!(
            merged,
            BTreeMap::from([("PATH".into(), "".into()), ("KEEP".into(), "a=b".into())])
        );
        for invalid in [("", "v"), ("a=b", "v"), ("a\0b", "v"), ("a", "v\0")] {
            assert!(merge_windows_environment([], [invalid]).is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    fn cmd_forwards_actual_argv_to_child() {
        use std::fs;
        let dir =
            std::env::temp_dir().join(format!("fw shim {}", crate::storage::nonce().unwrap()));
        fs::create_dir(&dir).unwrap();
        let shim = dir.join("codex.cmd");
        fs::write(
            &shim,
            "@python -I -c \"import json,sys;print(json.dumps(sys.argv[1:]))\" %*\r\n",
        )
        .unwrap();
        let args = [
            "",
            "a b",
            "a&b|c<d>e",
            "(^!)",
            "!PATH!",
            "a\\\"&b",
            "z\\\\",
            "\"\"",
            "snow 雪",
        ];
        let output = batch_command(&shim, &args).unwrap().output().unwrap();
        fs::remove_file(shim).unwrap();
        fs::remove_dir(dir).unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<Vec<String>>(&output.stdout).unwrap(),
            args
        );
    }
}
