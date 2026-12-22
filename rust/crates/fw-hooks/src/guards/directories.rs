//! Commands that change the current directory, and where a relative one leads.
#![forbid(unsafe_code)]

use super::windows_hardline::{is_ps_path_param, ps_param_value};

/// Expects a normalized lowercase program name.
pub(super) fn is_change(exe: &str) -> bool {
    matches!(
        exe,
        "cd" | "chdir" | "sl" | "set-location" | "pushd" | "push-location"
    )
}

/// The directory operand, including an attached `-Path:C:\`.
pub(super) fn target(args: &[String]) -> Option<&str> {
    args.iter().rev().find_map(|arg| match ps_param_value(arg) {
        Some((key, value)) => (is_ps_path_param(&key) && !value.is_empty()).then_some(value),
        None => (!arg.starts_with('-') && !arg.eq_ignore_ascii_case("/d")).then_some(arg.as_str()),
    })
}

fn is_absolute(path: &str) -> bool {
    path.starts_with(['/', '\\', '~', '$', '%']) || path.contains(':')
}

/// Join `target` to the known directory and resolve `.` and `..`. Without a known absolute
/// directory a relative target is kept as written.
pub(super) fn resolve(current: Option<&str>, target: &str) -> String {
    let path = target.replace('\\', "/");
    let climbs = path.split('/').any(|part| part == "..");
    if is_absolute(target) && !climbs {
        return target.to_owned();
    }
    let (base, relative) = if is_absolute(target) {
        ("", path.as_str())
    } else {
        match current.filter(|dir| is_absolute(dir)) {
            Some(dir) => (dir, path.as_str()),
            None => return target.to_owned(),
        }
    };
    let full = format!("{}/{relative}", base.replace('\\', "/"));
    let full = if base.is_empty() { relative } else { &full };
    let rooted = full.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in full.split('/') {
        match part {
            "" | "." => {}
            ".." => match parts.last() {
                Some(last) if parts.len() == 1 && last.ends_with(':') => {}
                Some(last) if parts.len() == 1 && is_home(last) => return "/home".to_owned(),
                Some(last) if last.starts_with(['$', '%', '~']) || *last == ".." => {
                    parts.push(part);
                }
                Some(_) => {
                    parts.pop();
                }
                None if rooted => {}
                None => parts.push(part),
            },
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if rooted {
        format!("/{joined}")
    } else if joined.ends_with(':') {
        format!("{joined}/")
    } else {
        joined
    }
}

fn is_home(part: &str) -> bool {
    matches!(
        part.to_ascii_lowercase().as_str(),
        "~" | "$home" | "${home}" | "$env:userprofile" | "%userprofile%"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_directories_are_normalized() {
        for (current, target, expected) in [
            (Some("/tmp"), "..", "/"),
            (Some("/tmp/a"), "..", "/tmp"),
            (Some("/tmp/a"), "../../..", "/"),
            (Some("/tmp"), "/a/../b", "/b"),
            (Some(r"C:\Users\example"), r"..\..", "C:/"),
            (Some(r"C:\"), "..", "C:/"),
            (Some("C:/a"), "b", "C:/a/b"),
            (Some("~"), "..", "/home"),
            (Some("~/a"), "..", "~"),
            (Some("$X"), "..", "$X/.."),
            (None, "..", ".."),
            (None, "/etc", "/etc"),
            (Some("/tmp"), "~", "~"),
        ] {
            assert_eq!(resolve(current, target), expected, "{current:?} {target:?}");
        }
    }
}
