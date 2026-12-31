//! The command that PowerShell's `Start-Process` runs, and the directory it runs in.
#![forbid(unsafe_code)]

use super::{
    directories::{self, Dir},
    redirects, windows_hardline, wrappers, Checked, Failure,
};

const DASHES: [char; 4] = ['-', '\u{2013}', '\u{2014}', '\u{2015}'];

#[derive(Default)]
struct StartProcess<'a> {
    program: Option<&'a str>,
    /// Each word of the argument list. The commas of an array are still in it.
    arguments: Vec<&'a str>,
    dir: Option<&'a str>,
}

/// Whether `key` is one of the names, cut to `shortest` letters or more.
fn is_name(key: &str, shortest: usize, names: &[&str]) -> bool {
    key.len() >= shortest && names.iter().any(|name| name.starts_with(key))
}

fn parse(args: &[String]) -> Checked<StartProcess<'_>> {
    let mut out = StartProcess::default();
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        i += 1;
        // An array such as `'-c','x'` is no parameter.
        let is_flag = |flag: &&str| !flag.split(':').next().is_some_and(|key| key.contains(','));
        let Some(flag) = arg.strip_prefix(DASHES).filter(is_flag) else {
            if out.program.is_none() {
                out.program = Some(arg);
            } else {
                out.arguments.push(arg);
            }
            continue;
        };
        let (key, attached) = match flag.split_once(':') {
            Some((key, value)) => (key, Some(value.trim_matches(['\'', '"']))),
            None => (flag, None),
        };
        let key = key.to_ascii_lowercase();
        if key.is_empty() {
            return Err(Failure::Invalid);
        }
        let mut value = || {
            attached
                .or_else(|| {
                    i += 1;
                    args.get(i - 1).map(String::as_str)
                })
                .ok_or(Failure::Invalid)
        };
        if key == "fp" || is_name(&key, 1, &["filepath"]) {
            out.program = Some(value()?);
        } else if key == "args" || is_name(&key, 1, &["argumentlist"]) {
            out.arguments.push(value()?);
            // An array value continues past each trailing comma.
            while let Some(more) = args.get(i) {
                let open = out.arguments.last().is_some_and(|v| v.ends_with(','));
                if !open && !more.starts_with(',') {
                    break;
                }
                out.arguments.push(more);
                i += 1;
            }
        } else if key == "wd" || is_name(&key, 2, &["workingdirectory"]) {
            out.dir = Some(value()?);
        } else if matches!(key.as_str(), "verb" | "ws")
            || is_name(&key, 2, &["environment", "credential"])
            || is_name(
                &key,
                3,
                &[
                    "windowstyle",
                    "redirectstandarderror",
                    "redirectstandardinput",
                    "redirectstandardoutput",
                ],
            )
            || windows_hardline::is_ps_non_path_value_flag(&format!("-{key}"))
        {
            value()?;
        } else if !matches!(key.as_str(), "vb" | "db")
            && !is_name(
                &key,
                2,
                &[
                    "wait",
                    "nonewwindow",
                    "passthru",
                    "usenewenvironment",
                    "loaduserprofile",
                    "whatif",
                    "confirm",
                    "verbose",
                    "debug",
                ],
            )
        {
            return Err(Failure::Invalid);
        }
    }
    Ok(out)
}

/// The command as text, once for each way to read the argument list. The elements of an array are
/// joined with spaces, and a program can also get each of them as one argument.
pub(super) fn command(exe: &str, args: &[String]) -> Checked<String> {
    let args = redirects::plain(args);
    let start = match parse(args) {
        Ok(start) => start,
        // The `start` of cmd passes on every option.
        Err(_) if exe == "start" => return Ok(args.join(" ")),
        Err(reason) => return Err(reason),
    };
    let Some(program) = start.program else {
        return Ok(start.arguments.join(" ").replace(',', " "));
    };
    let list = start.arguments.join(" ");
    let mut readings = vec![format!("{program} {}", list.replace(',', " "))
        .trim_end()
        .to_owned()];
    let is_cmd = windows_hardline::normalize_exe(program) == "cmd";
    if !is_cmd && (list.contains(',') || start.arguments.len() > 1) {
        let elements: Vec<&str> = start
            .arguments
            .iter()
            .flat_map(|word| word.split(','))
            .map(str::trim)
            .filter(|element| !element.is_empty())
            .collect();
        let first = elements
            .iter()
            .position(|element| !element.starts_with(['-', '/']))
            .unwrap_or(elements.len());
        let (options, operands) = elements.split_at(first);
        let quoted: Vec<_> = operands.iter().map(|v| wrappers::quote_word(v)).collect();
        // The quotes that made a comma part of one element are gone.
        let whole = operands.join(",");
        for operands in [quoted.join(" "), wrappers::quote_word(&whole).into_owned()] {
            let reading = format!("{program} {} {operands}", options.join(" "));
            if !operands.is_empty() && !readings.contains(&reading) {
                readings.push(reading);
            }
        }
    }
    Ok(readings.join("\n"))
}

/// The directory that `-WorkingDirectory` names for the command.
pub(super) fn dir(exe: &str, args: &[String], current: Option<&str>) -> Dir {
    if !matches!(exe, "start-process" | "saps") && !(exe == "start" && is_alias(args)) {
        return None;
    }
    let to = parse(redirects::plain(args)).ok()?.dir?;
    Some(directories::resolve(current, to).into())
}

/// Whether `start` is used as the PowerShell alias of `Start-Process` rather than the cmd
/// builtin, which takes `/switches` and an optional title.
pub(super) fn is_alias(args: &[String]) -> bool {
    let Some(first) = args.first() else {
        return false;
    };
    if first.starts_with('/') || first.is_empty() {
        return false;
    }
    // The builtin has no option with a dash, so one in front belongs to the alias.
    first.starts_with(DASHES)
        || args.iter().any(|arg| {
            // Only the PowerShell alias takes an argument array.
            (arg.contains(',') && !arg.contains("://"))
                || arg.strip_prefix(DASHES).is_some_and(|flag| {
                    let key = flag.split(':').next().unwrap_or("").to_ascii_lowercase();
                    matches!(key.as_str(), "args" | "fp" | "wd")
                        || is_name(&key, 1, &["argumentlist"])
                        || is_name(&key, 3, &["filepath", "nonewwindow", "workingdirectory"])
                        || key == "wait"
                })
        })
}
