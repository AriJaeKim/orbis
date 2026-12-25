//! Other ways to write a call of a PowerShell method that runs a text, such as
//! `([scriptblock])::Create.Invoke('text')` or `$shell.('Ru' + 'n')('text')`. Each one gets its plain
//! form here, which the other rules read. Text is read, never executed.
#![forbid(unsafe_code)]

use super::ps_constant::constant;
use super::ps_text::{
    arguments, string_end, strip_block_comments, strip_glued_comments, variable_len,
};
use regex::{Captures, Regex};
use std::borrow::Cow;
use std::sync::OnceLock;

/// The text with plain names of types and methods, and whether it uses such a method in a way that
/// this cannot read.
pub(super) fn reading(text: &str) -> (Option<String>, bool) {
    static USED: OnceLock<Regex> = OnceLock::new();
    static TYPE: OnceLock<Regex> = OnceLock::new();
    static GROUP: OnceLock<Regex> = OnceLock::new();
    static VALUE: OnceLock<Regex> = OnceLock::new();
    static STORED: OnceLock<Regex> = OnceLock::new();
    static COMPUTED: OnceLock<Regex> = OnceLock::new();
    static REFLECT: OnceLock<Regex> = OnceLock::new();
    let used = USED.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)script`?block|powershell|process|runspace|wscript|shell\.application",
            r"|invoke|progid|new-object|executioncontext|setenvironmentvariable",
            r"|type\s*\]|gettype|getmethod|getmember|findmembers|getconstructor",
            r"|getruntimemethod|activator|createinstance|::\W*(?:create|start)",
            r#"|[\w)\]}'"]\s*(?:\.|::)\s*[\($"'\x{2018}-\x{201e}]"#
        ))
        .unwrap()
    });
    if !text.contains(['.', ':']) {
        return (None, false);
    }
    // `[scriptblock]<#x#>::Create('text')` has a comment.
    let plain = strip_glued_comments(text).map_or_else(|| strip_block_comments(text), Cow::Owned);
    if !used.is_match(&plain) {
        return (None, false);
    }
    let typed = with_types(&plain);
    let types = TYPE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)((?:\(\s*)*)\[\s*(?:\w+\s*\.\s*)*(scriptblock|powershell|process(?:startinfo)?)",
            r"\s*\]((?:\s*\))*)\s*::\s*"
        ))
        .unwrap()
    });
    let mut out = types.replace_all(&typed, |x: &Captures| {
        let count = |group: usize, c: char| x[group].matches(c).count();
        let name = x[2].to_ascii_lowercase();
        let module = match name.starts_with("process") {
            true => "diagnostics.",
            false => "",
        };
        let outer = "(".repeat(count(1, '(').saturating_sub(count(3, ')')));
        format!("{outer}[{module}{name}]::")
    });
    // A variable or an expression can hold the type.
    let value = VALUE.get_or_init(|| {
        Regex::new(r#"(?i)([\w)}])\s*::\s*['"]?(create|start)['"]?(\s*(?:\(|\.\s*['"]?invoke))"#)
            .unwrap()
    });
    let lower = text.to_ascii_lowercase();
    let holds = |name: &str| lower.contains(name);
    let (block, process) = (holds("scriptblock"), holds("diagnostics.process"));
    if block || process {
        let with_type = value.replace_all(&out, |x: &Captures| {
            let creates = x[2].eq_ignore_ascii_case("create");
            match (creates && block, !creates && process) {
                (true, _) => format!("{};[scriptblock]::Create{}", &x[1], &x[3]),
                (_, true) => format!("{};[diagnostics.process]::Start{}", &x[1], &x[3]),
                _ => x[0].to_owned(),
            }
        });
        out = with_type.into_owned().into();
    }
    let (named, truncated) = with_names(&out);
    let named = named.unwrap_or(out.into_owned());
    // `x.Run.Invoke('text')` is `x.Run('text')`.
    let group = GROUP.get_or_init(|| {
        Regex::new(concat!(
            r#"(?i)((?:\.|::)\s*['"]?(?:create|start|new|addscript|addcommand|invokescript"#,
            r"|newscriptblock|run|exec|shellexecute|createpipeline|createnestedpipeline)",
            r#"['"]?)\s*\.\s*['"]?invoke['"]?\s*\("#
        ))
        .unwrap()
    });
    let out = group.replace_all(&named, "$1(").into_owned();
    let out = with_variables(out);
    // The method can go to a variable, or to another command.
    let stored = STORED.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)\[(?:scriptblock\]::\s*create|diagnostics\.process\]::\s*start)",
            r"\s*(?:$|[;,)}|\r\n])"
        ))
        .unwrap()
    });
    // The type that a variable or an expression holds can be one that runs a text.
    let computed = COMPUTED.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)(?:\$[\w:.]+(?:\[[^\[\]]*\])?|[)}])\s*::\s*",
            r#"['"]?(?:create|start)['"]?\s*(?:\(|\.\s*['"]?invoke)"#
        ))
        .unwrap()
    });
    // Reflection member lookup/invocation and Activator::CreateInstance can run arbitrary code.
    let reflect = REFLECT.get_or_init(|| {
        Regex::new(concat!(
            r#"(?i)(?:\.|::)\s*['"]?(?:getmethods?|getmembers?|findmembers|getconstructors?"#,
            r#"|getruntimemethods?|invokemember)['"]?"#,
            r#"\s*(?:$|[;,)}|\r\n]|\.\s*['"]?invoke|\()"#,
            r#"|(?:[\w)\]}'"])\s*::\s*['"]?createinstance['"]?\b"#
        ))
        .unwrap()
    });
    let unknown =
        truncated || stored.is_match(&out) || computed.is_match(&out) || reflect.is_match(&out);
    ((out != text).then_some(out), unknown)
}

/// The text with `[name]` for `([type]('na' + 'me'))` and `('na' + 'me' -as [type])`.
fn with_types(text: &str) -> Cow<'_, str> {
    static CAST: OnceLock<Regex> = OnceLock::new();
    static AS: OnceLock<Regex> = OnceLock::new();
    let name = |source: &str| {
        let is_name = |x: &String| x.chars().all(|c| c.is_alphanumeric() || "._".contains(c));
        let name = constant(source).filter(|x| !x.is_empty() && is_name(x));
        name.map(|name| format!("[{name}]"))
    };
    // A group in the group can join the parts of the name.
    let group = r"\((?:[^()]|\((?:[^()]|\([^()]*\))*\))*\)";
    let cast = CAST.get_or_init(|| {
        let text = r#"'[^']*'|"[^"]*""#;
        let cast = r"(?i)\[\s*(?:system\s*\.\s*)?type\s*\]\s*";
        Regex::new(&format!("{cast}({group}|{text})")).unwrap()
    });
    let out = cast.replace_all(text, |x: &Captures| {
        name(&x[1]).unwrap_or_else(|| x[0].to_owned())
    });
    let as_type = AS.get_or_init(|| {
        let cast = r"\s*-as\s*\[\s*(?:system\s*\.\s*)?type\s*\]\s*\)";
        Regex::new(&format!(r"(?i)\(((?:[^()]|{group})*?){cast}")).unwrap()
    });
    let named = as_type.replace_all(&out, |x: &Captures| {
        let whole = || x[0].to_owned();
        name(&format!("({})", &x[1])).map_or_else(whole, |name| format!("({name})"))
    });
    match named {
        Cow::Owned(named) => named.into(),
        _ => out,
    }
}

/// The text with `$env:NAME = 'value'` for `[Environment]::SetEnvironmentVariable('NAME', 'value')`.
fn with_variables(text: String) -> String {
    static SET: OnceLock<Regex> = OnceLock::new();
    let set = SET.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)\[\s*(?:system\s*\.\s*)?environment\s*\]\s*::\s*",
            r#"['"]?setenvironmentvariable['"]?\s*(?:\.\s*['"]?invoke['"]?\s*)?\("#
        ))
        .unwrap()
    });
    let mut out = String::new();
    let mut from = 0;
    for x in set.find_iter(&text) {
        if x.start() < from {
            continue;
        }
        let Some((given, end)) = arguments(&text, x.end(), 0) else {
            break;
        };
        let mut given = given.into_iter().map(constant);
        if let (Some(Some(name)), Some(Some(value))) = (given.next(), given.next()) {
            out.push_str(&text[from..x.start()]);
            out.push_str(&format!("$env:{name}='{}'", value.replace('\'', "''")));
            from = end;
        }
    }
    if from == 0 {
        return text;
    }
    out + &text[from..]
}

/// The text with the plain name of each method that a string, a variable or a group names.
fn with_names(text: &str) -> (Option<String>, bool) {
    static MEMBER: OnceLock<Regex> = OnceLock::new();
    static CALL: OnceLock<Regex> = OnceLock::new();
    static BOUNDARY: OnceLock<Regex> = OnceLock::new();
    let member = MEMBER.get_or_init(|| {
        Regex::new(r#"(\[[\w.]+\]::|[\w)\]}'"]\s*(?:\.|::))\s*([(\$'"\x{2018}-\x{201e}])"#).unwrap()
    });
    let call =
        CALL.get_or_init(|| Regex::new(r#"(?i)^\s*(?:\.\s*['"]?invoke['"]?\s*)?\("#).unwrap());
    let boundary = BOUNDARY.get_or_init(|| Regex::new(r"^\s*(?:$|[;,)}|\r\n])").unwrap());
    let mut out = String::new();
    let mut from = 0;
    // Each name is read to its end, and one can hold others.
    let mut left = 4 * text.len() + 4096;
    for x in member.captures_iter(text) {
        let (Some(owner), Some(start)) = (x.get(1), x.get(2)) else {
            continue;
        };
        let at = start.start();
        if at < from {
            continue;
        }
        let end = match start.as_str() {
            "(" => arguments(text, at + 1, 0).map(|(_, end)| end),
            "$" if text[at..].starts_with("$(") => {
                arguments(text, at + 2, 0).map(|(_, end)| end)
            }
            "$" if text[at..].starts_with("${") => {
                text[at + 2..].find('}').map(|offset| at + 2 + offset + 1)
            }
            "$" => variable_len(&text[at..]).map(|length| at + length),
            _ => string_end(text, at),
        };
        let read = end.unwrap_or(text.len()).saturating_sub(at);
        if left < read {
            return (None, true);
        }
        left -= read;
        let Some(end) = end.filter(|&end| end > at) else {
            continue;
        };
        let tail = &text[end..];
        let is_call = call.is_match(tail);
        let is_boundary = !is_call && boundary.is_match(tail);
        if !is_call && !is_boundary {
            continue;
        }
        let is_name = |x: &String| !x.is_empty() && x.chars().all(|c| c.is_alphanumeric());
        let known = constant(&text[at..end]).filter(is_name);
        if !is_call {
            if let Some(name) = known {
                out.push_str(&text[from..at]);
                out.push_str(&name);
                from = end;
            }
            continue;
        }
        let owner = owner.as_str();
        let name = match owner {
            _ if known.is_some() => known,
            "[scriptblock]::" => Some("Create".to_owned()),
            "[diagnostics.process]::" => Some("Start".to_owned()),
            _ => None,
        };
        if name.is_none() && owner.ends_with("::") && !owner.starts_with('[') {
            // Neither the type nor the method is known.
            return (None, true);
        }
        if let Some(name) = name {
            out.push_str(&text[from..at]);
            out.push_str(&name);
            from = end;
        }
    }
    out.push_str(&text[from..]);
    ((from > 0).then_some(out), false)
}
