//! The commands that GNU `parallel` builds from its template and its arguments.
#![forbid(unsafe_code)]

use super::command_context::short_value;
use super::wrappers::{takes_next_word, wrapper_tail};
use super::{redirects, wrapper_options::wrapper_options};
use regex::Regex;
use std::sync::LazyLock;

const MAX_BYTES: usize = 64 * 1024;
/// Placeholders times argument bytes. Past this the command is only reported as unknown.
const MAX_FALLBACK_WORK: usize = 1 << 20;
/// The opening of a numbered placeholder, such as `{2` or `{-1`.
static NUMBERED_PLACEHOLDER: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\{-?\d+").ok());

/// The word that `-I`, `-i`, or `--replace` of `xargs` or `parallel` puts in place of `{}`. BSD
/// `xargs` also has `-J`. The last option counts.
pub(super) fn replace_str<'a>(exe: &str, args: &'a [String]) -> Option<&'a str> {
    replacement(exe, args).map(|(word, _)| word)
}

/// [`replace_str`], and whether some programs append the arguments instead. After `-I`, a number of
/// lines or of more than one argument turns the replacement off in GNU `xargs`, but not in the ones
/// of BSD, macOS, and BusyBox. Nothing turns `-J` off.
pub(super) fn replacement<'a>(exe: &str, args: &'a [String]) -> Option<(&'a str, bool)> {
    let (flags, values) = wrapper_options(exe);
    let short = values.iter().filter_map(|v| v.strip_prefix('-'));
    // `-i`, `-e`, and `-l` take a value only from the same word.
    let takes_value: String = short.filter(|v| v.len() == 1).chain(["iel"]).collect();
    let several = |count: Option<&str>| {
        exe == "xargs" && count.is_some_and(|n| n.trim().parse::<u64>().is_ok_and(|n| n != 1))
    };
    let mut found = None;
    let mut appends = false;
    let mut only_replaces = false;
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        if arg == "--" || !arg.starts_with('-') {
            break;
        }
        i += 1;
        if let Some(long) = arg.strip_prefix("--") {
            let (name, attached) = long
                .split_once('=')
                .map_or((long, None), |(name, value)| (name, Some(value)));
            let next = args.get(i).map(String::as_str);
            if "replace".starts_with(name) {
                (found, appends, only_replaces) = (Some(attached.unwrap_or("")), false, false);
            } else if !flags.contains(&arg.as_str()) && takes_next_word(exe, values, arg) {
                i += 1;
            }
            let names = |option: &str| name.len() > 4 && option.starts_with(name);
            if (exe == "xargs" && names("max-lines"))
                || (names("max-args") && several(attached.or(next)))
            {
                appends = true;
            }
            continue;
        }
        match short_value(arg, &takes_value) {
            Some((option @ ('I' | 'J' | 'i'), value)) => {
                (appends, only_replaces) = (false, option == 'J');
                found = Some(value);
                if value.is_empty() && option != 'i' {
                    found = args.get(i).map(String::as_str);
                    i += 1;
                }
            }
            Some(('e', _)) | None => {}
            Some((option, value)) => {
                let next = args.get(i).map(String::as_str);
                i += usize::from(value.is_empty() && option != 'l');
                let count = Some(value).filter(|v| !v.is_empty()).or(next);
                if (exe == "xargs" && matches!(option, 'l' | 'L'))
                    || (option == 'n' && several(count))
                {
                    appends = true;
                }
            }
        }
    }
    let word = found.map(|value| if value.is_empty() { "{}" } else { value });
    word.map(|word| (word, appends && !only_replaces))
}

/// How many arguments one job takes: `-n`/`-N`, or all of them with `-X`/`-m`.
fn job_size(args: &[String]) -> usize {
    let values = wrapper_options("parallel").1;
    let mut size = 1;
    let mut i = 0;
    while let Some(arg) = args.get(i).filter(|a| a.starts_with('-') && *a != "--") {
        i += 1;
        if matches!(arg.as_str(), "-X" | "-m" | "--xargs") {
            size = usize::MAX;
        }
        let count = if matches!(arg.as_str(), "-n" | "-N" | "--max-args") {
            args.get(i).map(String::as_str)
        } else {
            arg.strip_prefix("--max-args=")
                .or_else(|| arg.strip_prefix("-n"))
                .or_else(|| arg.strip_prefix("-N"))
        };
        if let Some(count) = count.and_then(|n| n.parse::<usize>().ok()) {
            size = size.max(count);
        }
        i += usize::from(values.contains(&arg.as_str()));
    }
    size
}

/// `{}`, `{2}`, `{-1}`, `{1/}` and the replacement string.
fn placeholders(args: &[String]) -> Option<Regex> {
    let token = replace_str("parallel", args);
    let token = token.map_or_else(String::new, |t| format!("|{}", regex::escape(t)));
    Regex::new(&format!(r"\{{(-?\d*)(//|/\.|[./])?\}}{token}")).ok()
}

fn without_extension(path: &str) -> &str {
    match path.rsplit_once('.') {
        Some((stem, ext)) if !ext.contains('/') => stem,
        _ => path,
    }
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Fill the template for one job. A position that the job does not have stands for every
/// argument, because the real value is not known here.
fn fill(template: &str, pattern: &Regex, job: &[&str]) -> String {
    let all = job.join(" ");
    if !pattern.is_match(template) {
        return format!("{template} {all}").trim().to_owned();
    }
    pattern
        .replace_all(template, |cap: &regex::Captures<'_>| {
            let position = cap.get(1).and_then(|n| n.as_str().parse::<isize>().ok());
            let value = position
                .and_then(|n| match n {
                    1.. => job.get(n.unsigned_abs() - 1),
                    0 => None,
                    _ => job.len().checked_sub(n.unsigned_abs()).map(|at| &job[at]),
                })
                .copied()
                .unwrap_or(&all);
            match cap.get(2).map_or("", |m| m.as_str()) {
                "." => without_extension(value).to_owned(),
                "/" => base_name(value).to_owned(),
                "/." => without_extension(base_name(value)).to_owned(),
                "//" => match value.rsplit_once('/') {
                    Some(("", _)) => "/".to_owned(),
                    Some((dir, _)) => dir.to_owned(),
                    None => ".".to_owned(),
                },
                _ => value.to_owned(),
            }
        })
        .into_owned()
}

/// Every combination of one value per `:::` group, or `None` when they are too many.
fn jobs<'a>(groups: &[Vec<&'a str>], size: usize, width: usize) -> Option<Vec<Vec<&'a str>>> {
    if let ([values], true) = (groups, size > 1) {
        return Some(values.chunks(size).map(<[&str]>::to_vec).collect());
    }
    let mut out: Vec<Vec<&str>> = vec![Vec::new()];
    for values in groups {
        let bytes = width + values.iter().map(|v| v.len()).max().unwrap_or(0) + 1;
        if out
            .len()
            .checked_mul(values.len())
            .and_then(|n| n.checked_mul(bytes))
            .is_none_or(|n| n > MAX_BYTES)
        {
            return None;
        }
        out = out
            .iter()
            .flat_map(|job| {
                values.iter().map(|value| {
                    let mut job = job.clone();
                    job.push(value);
                    job
                })
            })
            .collect();
    }
    Some(out)
}

/// GNU parallel hands its template to a shell once per combination of `:::` values, or runs
/// the values themselves when there is no template.
pub(super) fn command(args: &[String]) -> String {
    let rest = redirects::plain(wrapper_tail("parallel", args));
    let split = rest.iter().position(|a| a.starts_with(":::"));
    let (template, values) = rest.split_at(split.unwrap_or(rest.len()));
    let template = template.join(" ");
    let mut groups: Vec<Vec<&str>> = Vec::new();
    for value in values {
        if value.starts_with(":::") {
            groups.push(Vec::new());
        } else if let Some(group) = groups.last_mut() {
            group.push(value);
        }
    }
    groups.retain(|group| !group.is_empty());
    if groups.is_empty() {
        return template;
    }
    let everything = groups.concat().join(" ");
    let Some(pattern) = placeholders(args) else {
        return format!("{template} {everything}");
    };
    if let Some(jobs) = jobs(&groups, job_size(args), template.len()) {
        let mut out = String::new();
        for job in &jobs {
            if out.len() > MAX_BYTES {
                break;
            }
            out.push_str(&fill(&template, &pattern, job));
            out.push('\n');
        }
        if out.len() <= MAX_BYTES {
            return out.trim_end_matches('\n').to_owned();
        }
    }
    // Too many combinations: give each position all of its values at once.
    let count = pattern.find_iter(&template).count();
    if count.saturating_mul(everything.len()) > MAX_FALLBACK_WORK {
        return format!("$parallel {everything}");
    }
    let joined: Vec<String> = groups.iter().map(|group| group.join(" ")).collect();
    let joined: Vec<&str> = joined.iter().map(String::as_str).collect();
    fill(&template, &pattern, &joined)
}

/// The commands that `parallel` builds from its standard input. It reads none with `:::`.
pub(super) fn input_command(args: &[String], input: &str) -> Option<String> {
    if args.iter().any(|a| a.starts_with(":::")) {
        return None;
    }
    let template = redirects::plain(wrapper_tail("parallel", args)).join(" ");
    let input = input.replace('\0', "\n");
    let input = input.trim();
    if template.is_empty() {
        return Some(input.to_owned());
    }
    // Each line is one value, and an empty input still names the command.
    let mut lines: Vec<&str> = input.lines().collect();
    if lines.is_empty() || lines.len().saturating_mul(template.len()) > MAX_FALLBACK_WORK {
        lines = vec![input];
    }
    let Some(pattern) = placeholders(args) else {
        let commands = lines.iter().map(|line| format!("{template} {line}"));
        return Some(commands.collect::<Vec<_>>().join("\n"));
    };
    if pattern
        .find_iter(&template)
        .count()
        .saturating_mul(input.len())
        > MAX_FALLBACK_WORK
    {
        return Some(format!("$parallel {input}"));
    }
    // Columns are not split, so every numbered position may be any part of the input.
    let whole = NUMBERED_PLACEHOLDER.as_ref()?.replace_all(&template, "{");
    let commands = lines.iter().map(|line| fill(&whole, &pattern, &[line]));
    Some(commands.collect::<Vec<_>>().join("\n"))
}
