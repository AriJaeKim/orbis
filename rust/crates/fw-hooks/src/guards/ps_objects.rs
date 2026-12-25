//! The commands that PowerShell runs through objects, such as
//! `[powershell]::Create().AddScript('command')` or `[Diagnostics.Process]::Start('git', 'push')`.
//! Text is read, never executed.
#![forbid(unsafe_code)]

use super::ps_constant::constant;
use super::ps_text::arguments;
use regex::Regex;
use std::sync::OnceLock;

/// How a text gets an object that can run a program, such as `WScript.Shell`.
const SHELLS: &str = r"(?i)wscript\.shell|shell\.application|progid|new-object\s[^;|\n]*?-c";

/// The commands of the objects, and whether one of them has a program that is not a constant.
pub(super) fn commands(text: &str) -> (Vec<String>, bool) {
    static CALL: OnceLock<Regex> = OnceLock::new();
    static NEXT: OnceLock<Regex> = OnceLock::new();
    static PART: OnceLock<Regex> = OnceLock::new();
    static SHELL: OnceLock<Regex> = OnceLock::new();
    let call = CALL.get_or_init(|| {
        Regex::new(concat!(
            r#"(?i)\.\s*['"]?(addscript|invokescript|newscriptblock|addcommand|run|exec"#,
            r#"|shellexecute|createpipeline|createnestedpipeline)['"]?\s*\("#,
            r"|\[(?:system\.)?diagnostics\.process(startinfo)?\]\s*::\s*",
            r#"(?:['"]?(?:start|new)['"]?|\([^()]*\))\s*\("#,
            r"|new-object\s+(?:-t\w*[\s:]+)?(?:system\.)?diagnostics\.process(startinfo)\b",
            r"(?:\s+-a\w*[\s:])?\s*()\(?"
        ))
        .unwrap()
    });
    let next = NEXT.get_or_init(|| {
        Regex::new(r#"(?i)^\s*\.\s*['"]?(addargument|addparameter|addstatement)['"]?\s*\("#)
            .unwrap()
    });
    let part =
        PART.get_or_init(|| Regex::new(r"(?i)\b(filename|arguments)['\x22]?\s*=\s*").unwrap());
    let mut found = Vec::new();
    let mut unknown = false;
    let runs_programs = || {
        SHELL
            .get_or_init(|| Regex::new(SHELLS).unwrap())
            .is_match(text)
    };
    // Each call is read to its end, and one can hold others.
    let mut left = 4 * text.len() + 4096;
    for x in call.captures_iter(text) {
        let start = x.get(0).map_or(0, |x| x.end());
        let is_bare = x.get(4).is_some() && !x[0].ends_with('(');
        let given = if is_bare {
            let end = text[start..]
                .find(['\n', ';', '|', ')'])
                .map_or(text.len(), |at| start + at);
            Some((text[start..end].split(',').collect(), end))
        } else {
            arguments(text, start, 0)
        };
        let read = given.as_ref().map_or(text.len(), |(_, stop)| *stop) - start;
        if left < read {
            return (found, true);
        }
        left -= read;
        let Some((given, mut stop)) = given else {
            continue;
        };
        let first = given.first().copied().unwrap_or("");
        if first.trim().is_empty() {
            continue;
        }
        let name = x
            .get(1)
            .map_or(String::new(), |x| x.as_str().to_ascii_lowercase());
        let Some(program) = constant(first) else {
            // `Run` and `Exec` are names of many other methods.
            unknown |= !matches!(name.as_str(), "run" | "exec" | "shellexecute") || runs_programs();
            continue;
        };
        match name.as_str() {
            "" | "shellexecute" => {
                let args = given.get(1).and_then(|x| constant(x));
                let args = args.or_else(|| given.get(1).map(|x| (*x).to_owned()));
                found.push(started(&program, args.as_deref().unwrap_or("")));
            }
            "addcommand" => {
                let mut command = called(&program);
                while let Some(x) = next.captures(&text[stop..]) {
                    let Some((given, end)) = arguments(text, stop + x[0].len(), 0) else {
                        break;
                    };
                    let read = end - stop;
                    if left < read {
                        return (found, true);
                    }
                    left -= read;
                    stop = end;
                    let kind = x[1].to_ascii_lowercase();
                    let mut given = given.iter().map(|x| x.trim()).filter(|x| !x.is_empty());
                    if kind == "addstatement" {
                        break;
                    }
                    if kind == "addparameter" {
                        let name = given.next().and_then(constant).unwrap_or_default();
                        command.push_str(" -");
                        command.push_str(name.trim_start_matches('-'));
                    }
                    for value in given {
                        command.push(' ');
                        command.push_str(&constant(value).map_or(value.to_owned(), |x| quoted(&x)));
                    }
                }
                found.push(command);
            }
            _ => found.push(program),
        }
    }
    // `$p.FileName = 'git'; $p.Arguments = 'push'`
    let mut program = None;
    let mut args = None;
    for x in part.captures_iter(text) {
        let rest = &text[x.get(0).map_or(0, |x| x.end())..];
        let end = super::ps_text::string_end(rest, 0).filter(|&end| end > 0);
        let end = end.unwrap_or_else(|| rest.find(['\n', ';', '}']).unwrap_or(rest.len()));
        let value = constant(&rest[..end]);
        if x[1].eq_ignore_ascii_case("filename") {
            program = value;
        } else {
            args = value;
        }
        if let (Some(program), Some(args)) = (&program, &args) {
            found.push(started(program, args));
        }
        if found.len() > 64 {
            return (found, true);
        }
    }
    (found, unknown)
}

fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn called(program: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "-_.:\\/".contains(c);
    match program.chars().all(plain) {
        true => program.to_owned(),
        false => format!("& {}", quoted(program)),
    }
}

/// A process gets its arguments as one text.
fn started(program: &str, args: &str) -> String {
    format!("{} {args}", called(program)).trim_end().to_owned()
}
