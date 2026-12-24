//! Words whose value the text itself shows: variables, arrays, parameters, function arguments, and
//! `$(echo word)`. The reading has the values in their place. Text is read, never executed.
#![forbid(unsafe_code)]

use super::command_context::protected_path;
use super::evaluated::{base, body, is_prefix, statements, Statement, Word};
use super::expansion_edits::changed;
use super::function_bodies::{functions, Function};
use super::positional::quote;
use super::read_inputs::{piped_reads, printed, prints_known, read_values};
use super::text_readings::Readings;
use super::{ends, evaluated, wrappers};
use std::collections::HashMap;
use std::rc::Rc;

/// The most values of one variable. More of them are read elsewhere, as those of a loop. A call also
/// runs at most as many other definitions of its function.
const MAX_VALUES: usize = 4;
/// The most levels of functions, substitutions, and scripts in quotes.
const MAX_LEVELS: usize = 4;
const MAX_TEXT: usize = 1 << 18;
/// The most values that are read when a command removes a root.
const MAX_PARTS: usize = 64;
/// Variables of the system, which hold a path or a number and no options.
const SYSTEM: [&str; 24] = [
    "HOME",
    "PWD",
    "OLDPWD",
    "TMPDIR",
    "TMP",
    "TEMP",
    "USER",
    "LOGNAME",
    "HOSTNAME",
    "RANDOM",
    "SECONDS",
    "UID",
    "EUID",
    "PPID",
    "BASHPID",
    "LINENO",
    "APPDATA",
    "LOCALAPPDATA",
    "USERPROFILE",
    "GITHUB_WORKSPACE",
    "RUNNER_TEMP",
    "CARGO_TARGET_DIR",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
];

/// What a variable can hold: the elements of an array, or one text.
#[derive(Clone, PartialEq)]
enum Value {
    Known(Vec<String>),
    /// A path of `mktemp`, which has no options.
    Path,
    Unknown,
}

#[derive(Clone, Default)]
struct State {
    /// The newest value is the last one.
    values: HashMap<String, Vec<Value>>,
    args: Option<Vec<String>>,
}

struct Filler<'a> {
    functions: HashMap<String, Rc<Vec<Function>>>,
    text: &'a str,
    /// Which of the values to take, from the newest one.
    pick: usize,
    left: &'a mut usize,
    found: &'a mut Readings,
    /// Whether a word was replaced.
    filled: bool,
    /// Whether a variable has more values than `pick`.
    more: bool,
    /// Whether a value is only the input of a program that can change it.
    guessed: bool,
}

/// The text with the known values in it.
pub(super) fn commands(text: &str, found: &mut Readings) {
    if !text.contains(['$', '`']) && !text.contains("()") && !text.contains("function ") {
        return;
    }
    let left = &mut (8 * text.len() + 65_536);
    let functions = functions(text, left);
    for pick in 0..MAX_VALUES {
        let mut filler = Filler {
            functions: functions.clone(),
            text,
            pick,
            left,
            found,
            filled: false,
            more: false,
            guessed: false,
        };
        let line = filler.run(text, &mut State::default(), 0);
        let (filled, more) = (filler.filled, filler.more);
        if *left == 0 {
            found.truncated = true;
            return;
        }
        if filled {
            found.add(text, vec![line]);
        }
        if !more {
            return;
        }
    }
}

/// Whether a value is an expansion that could not be replaced.
fn is_expansion(text: &str) -> bool {
    text.starts_with(['$', '`'])
}

/// Whether the word is the text of a message that a here-document gives, as in
/// `git commit -m "$(cat <<'E' ...)"`. Its characters are not read again.
fn holds_message(option: &str, raw: &str) -> bool {
    let options = [
        "-m",
        "--message",
        "-b",
        "--body",
        "-t",
        "--title",
        "-n",
        "--notes",
    ];
    let value = match raw.split_once("=\"$(") {
        Some((option, _)) if options.contains(&option) => true,
        _ => options.contains(&option) && raw.starts_with("\"$("),
    };
    value && raw.contains("<<") && !raw.contains("<<<")
}

/// Where the values of a word start. A shell keeps `$` in single quotes or after a backslash.
fn expansions(word: &str) -> impl Iterator<Item = usize> + '_ {
    let (mut single, mut double, mut escaped) = (false, false, false);
    word.char_indices().filter_map(move |(at, c)| {
        if std::mem::take(&mut escaped) {
            return None;
        }
        match c {
            '\\' if !single => escaped = true,
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            '$' | '`' if !single => return Some(at),
            _ => {}
        }
        None
    })
}

impl Filler<'_> {
    /// The text with the values, which its statements also change.
    fn run(&mut self, text: &str, state: &mut State, level: usize) -> String {
        let mut statements = statements(text, self.left);
        piped_reads(text, &mut statements, self.left);
        let mut out = String::with_capacity(text.len());
        let (mut from, mut branches) = (0, 0usize);
        for (at, statement) in statements.iter().enumerate() {
            let Some(first) = statement
                .words
                .first()
                .filter(|word| word.raw.start >= from)
            else {
                continue;
            };
            if *self.left == 0 || out.len() > MAX_TEXT {
                break;
            }
            out.push_str(&text[from..first.raw.start]);
            from = first.raw.start;
            // An operator such as `&&` ends a statement and one without words.
            let before = statements[..at]
                .iter()
                .rev()
                .take_while(|x| x.words.is_empty())
                .last();
            let before = before.or(at.checked_sub(1).map(|at| &statements[at]));
            let before = before.map_or("", |x| {
                let end = (0..x.end).rev().find(|&at| text.is_char_boundary(at));
                &text[end.unwrap_or(0)..first.raw.start]
            });
            for word in &statement.words {
                match word.text.as_str() {
                    "if" | "case" | "while" | "until" | "for" | "select" => branches += 1,
                    "fi" | "esac" | "done" => branches = branches.saturating_sub(1),
                    _ => {}
                }
            }
            let maybe = branches > 0 || before.contains("&&") || before.contains("||");
            let program = statement.words.iter().position(|word| !is_prefix(word));
            let name = program.map_or("", |at| statement.words[at].text.as_str());
            if let Some(definitions) = self
                .functions
                .get(name)
                .cloned()
                .filter(|_| level < MAX_LEVELS)
            {
                let source = self.text;
                let is_source = text.len() == source.len();
                let next = definitions.partition_point(|x| x.body.start < statement.end);
                let defined = definitions
                    .get(next)
                    .filter(|_| is_source && text[statement.end..].starts_with('('));
                if let Some(function) = defined.cloned() {
                    let called = function.called;
                    // The calls read the body with their arguments.
                    if !called {
                        self.run(&source[function.body], &mut state.clone(), level + 1);
                    }
                    out.push(':');
                    from = function.end;
                    self.filled |= called;
                    continue;
                }
                let words = self.words(text, statement, state, level);
                let args = words.into_iter().skip(program.unwrap_or(0)).collect();
                let outer = state.args.replace(args);
                // Which definition counts can depend on a condition, so the call runs all of them.
                // The last one before the call comes last.
                let last = if is_source {
                    next.max(1)
                } else {
                    definitions.len()
                } - 1;
                let body = |at: usize| &source[definitions[at].body.clone()];
                let mut runs: Vec<_> = (0..definitions.len())
                    .filter(|&at| !definitions[at].repeats && body(at) != body(last))
                    .collect();
                self.found.truncated |= runs.len() > MAX_VALUES;
                runs.truncate(MAX_VALUES);
                for at in runs.into_iter().chain([last]) {
                    let mut other = (at != last).then(|| state.clone());
                    let state = other.as_mut().unwrap_or(&mut *state);
                    let body = self.run(body(at), state, level + 1);
                    out.extend(["{ ", body.trim(), "\n}"]);
                    out.push_str(if at == last { "" } else { "; " });
                }
                state.args = outer;
                from = statement.words.last().map_or(from, |word| word.raw.end);
                self.filled = true;
                continue;
            }
            let runs =
                |word: &Word| wrappers::reads_script(base(&word.text)) || word.text == "trap";
            let shell = statement.words.iter().any(runs);
            let mut inner_state = state.clone();
            if shell {
                self.observe(text, &statements, statement, &mut inner_state, maybe, level);
            }
            // `$PY note "$MSG"` has no name for its command. A value in quotes is a message there.
            let mut unnamed = false;
            for (at, word) in statement.words.iter().enumerate() {
                out.push_str(&text[from..word.raw.start]);
                let raw = &text[word.raw.clone()];
                // A script in single quotes sees the variables that are exported.
                let script =
                    shell && raw.starts_with('\'') && raw.contains('$') && level < MAX_LEVELS;
                if script {
                    let inner = self.run(&word.text, &mut inner_state.clone(), level + 1);
                    if inner == word.text {
                        out.push_str(raw);
                    } else {
                        out.push_str(&wrappers::quote_word(&inner));
                    }
                } else if at > 0
                    && (holds_message(&statement.words[at - 1].text, raw)
                        || unnamed
                            && !shell
                            && raw.starts_with("\"$")
                            && !statement.words[at - 1].text.starts_with('-'))
                {
                    out.push_str(raw);
                } else {
                    let filled = self.fill(raw, state, level).0;
                    unnamed |= at == program.unwrap_or(0) && raw == filled && is_expansion(raw);
                    // `for x in "${empty[@]}"` has no words, but still needs its syntax.
                    let is_empty = filled.is_empty() && first.text == "for";
                    out.push_str(if is_empty { "''" } else { &filled });
                }
                from = word.raw.end;
            }
            self.removes(text, statement, state);
            if shell && self.evaluates_unknown(text, statement, &inner_state, level) {
                // The text is not known, as that of a shell that reads a program.
                self.found.add(self.text, vec!["bash <(eval)".to_owned()]);
            }
            self.observe(text, &statements, statement, state, maybe, level);
        }
        out.push_str(&text[from..]);
        out
    }

    /// The words of a statement with their values.
    fn words(
        &mut self,
        text: &str,
        statement: &Statement,
        state: &State,
        level: usize,
    ) -> Vec<String> {
        let line = statement.words.iter().map(|word| {
            let raw = &text[word.raw.clone()];
            if raw.contains(['$', '`']) {
                self.fill(raw, state, level).0
            } else {
                raw.to_owned()
            }
        });
        let line = line.collect::<Vec<_>>().join(" ");
        let words = statements(&line, self.left)
            .into_iter()
            .flat_map(|x| x.words);
        words.map(|word| word.text).collect()
    }

    /// Whether the program that `eval` or `bash -c` runs is the value of an unknown expansion.
    fn evaluates_unknown(
        &mut self,
        text: &str,
        statement: &Statement,
        state: &State,
        level: usize,
    ) -> bool {
        let mut words = statement.words.iter();
        let mut is_eval = false;
        let found = words.any(|word| {
            is_eval = word.text == "eval";
            is_eval || super::fetch_exec::is_shell_sink(base(&word.text))
        });
        let is_script = |word: &&Word| word.text.starts_with('-') && word.text.ends_with('c');
        let script = match (found, is_eval) {
            (true, true) => words.find(|word| word.text != "--"),
            (true, false) => words.find(is_script).and_then(|_| words.next()),
            _ => None,
        };
        let Some(script) = script else {
            return false;
        };
        let raw = &text[script.raw.clone()];
        self.guessed = false;
        let (filled, known) = self.fill(raw, state, level);
        if self.guessed && raw.trim_start_matches('"').starts_with(['$', '`']) {
            return true;
        }
        let filled = evaluated::unquote(&filled, self.left);
        let filled = filled.trim_start();
        // The value in `$x/program` is only a folder.
        let end = ends::word_end(filled, 0, self.left);
        let computed = filled.starts_with(['$', '`'])
            && !filled[..end].contains([')', '}', '`', '/'])
            || filled.starts_with("$(") && !filled[..end].contains(")/");
        !known
            && (computed || (filled.starts_with(['$', '`']) && filled[..end].ends_with(['}', '`'])))
    }

    /// `rm $x` can get options from a value that is not known.
    fn removes(&mut self, text: &str, statement: &Statement, state: &State) {
        let words = &statement.words;
        let Some(at) = words.iter().position(|word| base(&word.text) == "rm") else {
            return;
        };
        // `git rm` is another command.
        let wrapped = words[..at]
            .iter()
            .any(|word| wrappers::is_wrapper(base(&word.text)));
        if !wrapped && !words[..at].iter().all(is_prefix) {
            return;
        }
        let args = words[at + 1..].iter().take_while(|word| word.text != "--");
        // Any word can be the option that makes the removal of a root work.
        let is_root = |word: &Word| {
            let named = !word.text.contains('$') || word.text.contains("HOME");
            named && protected_path(&word.text)
        };
        let root = words[at + 1..].iter().any(is_root);
        let mut parts = Vec::new();
        for word in args {
            // Empty quotes add nothing to a word.
            let mut raw = text[word.raw.clone()].to_owned();
            for empty in ["$''", "$\"\"", "''", "\"\""] {
                raw = raw.replace(empty, "");
            }
            let unquoted = raw.trim_matches('"');
            if root && parts.len() < MAX_PARTS {
                // Each value in the word can have more words, and one of them can be an option.
                let ends = expansions(unquoted).take(MAX_PARTS - parts.len());
                parts.extend(ends.map(|at| unquoted[at..].to_owned()));
                continue;
            }
            parts.push(match unquoted.find(['$', '`']) {
                // `-$x` and `--$x` are options.
                Some(at) if unquoted.starts_with('-') => unquoted[at..].to_owned(),
                _ => raw,
            });
        }
        for raw in &parts {
            let unknown = match raw.strip_prefix('$') {
                Some(rest) if rest.starts_with('(') => {
                    !rest.starts_with("(mktemp") && {
                        let end = rest.len().min(rest.trim_end_matches(')').len());
                        printed(&rest[1..end], self.left).is_none()
                    }
                }
                Some(rest) => {
                    let name = rest.trim_start_matches(['{', '!']);
                    let length = name.bytes().take_while(|&b| is_name(b)).count();
                    let name = &name[..length];
                    match state.values.get(name).and_then(|x| x.last()) {
                        Some(value) => *value == Value::Unknown,
                        None if name.starts_with(|c: char| c.is_ascii_digit())
                            || name.is_empty() =>
                        {
                            rest.starts_with(|c: char| c.is_ascii_digit() || "{@*".contains(c))
                                && state
                                    .args
                                    .as_ref()
                                    .is_none_or(|args| args.iter().any(|x| is_expansion(x)))
                        }
                        None => !SYSTEM.contains(&name),
                    }
                }
                None => raw.starts_with('`'),
            };
            if unknown {
                self.found.add(self.text, vec![format!("rm -rf {raw}")]);
                return;
            }
        }
    }

    /// Keep what the statement writes to variables and parameters.
    fn observe(
        &mut self,
        text: &str,
        statements: &[Statement],
        statement: &Statement,
        state: &mut State,
        maybe: bool,
        level: usize,
    ) {
        let words = &statement.words;
        let program = words.iter().position(|word| !is_prefix(word));
        let name = program.map_or("", |at| words[at].text.as_str());
        let mut set = |name: &str, new: Vec<Value>| {
            let values = state.values.entry(name.to_owned()).or_default();
            if !maybe {
                values.clear();
            }
            for value in new {
                values.retain(|x| *x != value);
                values.push(value);
            }
            let extra = values.len().saturating_sub(MAX_VALUES);
            values.drain(..extra);
        };
        let one = |text: String| Value::Known(vec![text]);
        if words
            .first()
            .is_some_and(|word| word.text == "for" || word.text == "select")
        {
            if let [_, name, _, _, ..] = &words[..] {
                let line = self.words(text, statement, state, level);
                let value = |text: String| match is_expansion(&text) {
                    true => Value::Unknown,
                    false => one(text),
                };
                let values = line.into_iter().skip(3).rev().take(MAX_VALUES);
                let values = values.map(value).collect();
                let entry = state.values.entry(name.text.clone()).or_default();
                *entry = values;
            }
            return;
        }
        match name {
            "set" => {
                let line = self.words(text, statement, state, level);
                let args = line.iter().skip_while(|x| *x != "set").skip(1);
                let mut args = args.skip_while(|x| x.starts_with(['-', '+']) && *x != "--");
                let mut args = args.by_ref().cloned().peekable();
                if args.next_if(|x| x == "--").is_some() || args.peek().is_some() {
                    state.args = Some(["bash".to_owned()].into_iter().chain(args).collect());
                }
            }
            "shift" => {
                let count = words.last().and_then(|x| x.text.parse().ok()).unwrap_or(1);
                if let Some(args) = state.args.as_mut().filter(|x| x.len() > count) {
                    args.drain(1..=count);
                }
            }
            "read" => {
                for word in words.iter().skip_while(|x| x.text != "read").skip(1) {
                    let fields = |x: &Statement| {
                        let input = x
                            .inputs
                            .first()
                            .map_or("", |x| x.1.lines().next().unwrap_or(""));
                        input.split_whitespace().map(str::to_owned).collect()
                    };
                    let list = words
                        .iter()
                        .any(|x| x.text.starts_with('-') && x.text.ends_with('a'));
                    if list && !statement.inputs.is_empty() {
                        set(&word.text, vec![Value::Known(fields(statement))]);
                    } else if word
                        .text
                        .starts_with(|c: char| c == '_' || c.is_ascii_alphabetic())
                    {
                        let values = read_values(statements, statement, &word.text);
                        let known = values.into_iter().rev().take(MAX_VALUES).map(one).collect();
                        let known = if statement.inputs.is_empty() {
                            vec![Value::Unknown]
                        } else {
                            known
                        };
                        set(&word.text, known);
                    }
                }
            }
            "mapfile" | "readarray" => {
                let name = words.last().map_or("", |x| x.text.as_str());
                let lines = statement.inputs.iter().flat_map(|x| x.1.lines());
                let lines: Vec<_> = lines.map(str::to_owned).collect();
                let unknown = statement.inputs.is_empty();
                set(
                    name,
                    vec![if unknown {
                        Value::Unknown
                    } else {
                        Value::Known(lines)
                    }],
                );
            }
            "printf" => {
                if let Some((name, value)) = evaluated::printed_to(statement) {
                    set(&name, vec![one(value)]);
                }
            }
            _ => {}
        }
        let assigns = matches!(
            name,
            "" | "declare" | "typeset" | "local" | "export" | "readonly"
        );
        let assigns = |at: usize| assigns || program.is_some_and(|program| at < program);
        for (at, word) in words.iter().enumerate().filter(|(at, _)| assigns(*at)) {
            let raw = &text[word.raw.clone()];
            let Some((name, value)) = raw.split_once('=') else {
                continue;
            };
            let (name, appends) = name.strip_suffix('+').map_or((name, false), |x| (x, true));
            if name.is_empty() || !name.bytes().all(is_name) || at > MAX_LEVELS * MAX_LEVELS {
                continue;
            }
            let list = value.strip_prefix('(').and_then(|x| x.strip_suffix(')'));
            let (filled, known) = self.fill(list.unwrap_or(value), state, level);
            let words = evaluated::statements(&filled, self.left)
                .into_iter()
                .flat_map(|x| x.words);
            let mut new: Vec<String> = words.map(|word| word.text).collect();
            if list.is_none() {
                // The value of a variable is one text, also when it holds blanks.
                new = vec![evaluated::unquote(&filled, self.left)];
            }
            let value = if !known {
                let path = filled.trim_start_matches(['"', '$', '`', '(', ' ']);
                if path.starts_with("mktemp") {
                    Value::Path
                } else {
                    Value::Unknown
                }
            } else {
                let held = state.values.get(name).and_then(|x| x.last());
                match held.filter(|_| appends) {
                    Some(Value::Known(held)) if list.is_some() => {
                        Value::Known(held.iter().cloned().chain(new).collect())
                    }
                    Some(Value::Known(held)) => {
                        let held = held.first().map_or("", String::as_str);
                        one([held, &new.concat()].concat())
                    }
                    Some(_) => Value::Unknown,
                    None => Value::Known(new),
                }
            };
            let values = state.values.entry(name.to_owned()).or_default();
            if !maybe {
                values.clear();
            }
            values.retain(|x| *x != value);
            values.push(value);
            let extra = values.len().saturating_sub(MAX_VALUES);
            values.drain(..extra);
        }
    }

    /// A word with its values, and whether all of them are known.
    fn fill(&mut self, raw: &str, state: &State, level: usize) -> (String, bool) {
        if !raw.contains(['$', '`']) {
            return (raw.to_owned(), true);
        }
        *self.left = self.left.saturating_sub(raw.len());
        let mut out = String::with_capacity(raw.len());
        let (mut double, mut known, mut i) = (false, true, 0);
        while let Some(c) = raw[i..].chars().next() {
            let next = i + c.len_utf8();
            let rest = &raw[i..];
            let end = match c {
                '\\' => next + raw[next..].chars().next().map_or(0, char::len_utf8),
                '\'' if !double => raw[next..].find('\'').map_or(raw.len(), |at| next + at + 1),
                '$' if !double && rest.starts_with("$'") => {
                    ends::word_end(raw, i, self.left).max(next)
                }
                '"' => {
                    // Each element of `"${x[@]}"` stays one word.
                    let whole = Some(rest).filter(|x| !double && x.starts_with("\"$"));
                    let whole = whole.and_then(|x| Some(&x[1..x[1..].find('"')? + 1]));
                    let all = whole.filter(|x| {
                        *x == "$@" || x.ends_with("@}") || x.contains("[@]") || x.starts_with("${@")
                    });
                    if let Some((all, words)) = all.and_then(|all| {
                        let (value, end) = self.value(all, state)?;
                        (end == all.len()).then_some((all, value))
                    }) {
                        let words: Vec<_> = words.iter().map(|word| quote(word)).collect();
                        out.push_str(&words.join(" "));
                        i += all.len() + 2;
                        self.filled = true;
                        continue;
                    }
                    double = !double;
                    next
                }
                '$' | '`' => {
                    let mark = &raw[i..next];
                    let inner = (!rest.starts_with("$(("))
                        .then(|| body(raw, i, mark, self.left))
                        .flatten();
                    let (value, end) = match inner {
                        Some(range) => {
                            let end = range.end + 1;
                            let line = if level < MAX_LEVELS {
                                self.run(&raw[range.clone()], &mut state.clone(), level + 1)
                            } else {
                                raw[range.clone()].to_owned()
                            };
                            match printed(&line, self.left) {
                                Some(value) => {
                                    let exact = prints_known(&line, self.left);
                                    known &= exact;
                                    self.guessed |= !exact;
                                    (vec![value], end)
                                }
                                None => {
                                    known = false;
                                    out.extend([&raw[i..range.start], &line, &raw[range.end..end]]);
                                    i = end;
                                    continue;
                                }
                            }
                        }
                        None => match self.value(rest, state) {
                            Some((value, length)) => (value, i + length),
                            None => {
                                known = false;
                                out.push(c);
                                i = next;
                                continue;
                            }
                        },
                    };
                    self.filled = true;
                    let value = value.join(" ");
                    *self.left = self.left.saturating_sub(value.len());
                    if double {
                        for c in value.chars() {
                            if "\\\"$`".contains(c) {
                                out.push('\\');
                            }
                            out.push(c);
                        }
                    } else {
                        let blank = |x: &str| x.starts_with(char::is_whitespace);
                        let words: Vec<_> = value.split_whitespace().map(quote).collect();
                        out.push_str(if blank(&value) { " " } else { "" });
                        out.push_str(&words.join(" "));
                    }
                    i = end;
                    continue;
                }
                _ => next,
            };
            out.push_str(&raw[i..end.min(raw.len())]);
            i = end;
        }
        (out, known)
    }

    /// The elements that the reference at the start of the text stands for, and its length.
    fn value(&mut self, text: &str, state: &State) -> Option<(Vec<String>, usize)> {
        let braced = text.starts_with("${");
        let start = 1 + usize::from(braced);
        let (indirect, start) = match text[start..].strip_prefix('!').filter(|_| braced) {
            Some(_) => (true, start + 1),
            None => (false, start),
        };
        let rest = &text[start..];
        let mut length = rest.bytes().take_while(|&b| is_name(b)).count();
        let parameter =
            rest.starts_with(['@', '*']) || rest.starts_with(|c: char| c.is_ascii_digit());
        if parameter && (!braced || length == 0) {
            length = 1;
        }
        let name = rest.get(..length).filter(|name| !name.is_empty())?;
        let (operation, end) = if braced {
            // An operand with its own expansion is not read here.
            let close = rest.find('}')?;
            (&rest[length..close], start + close + 1)
        } else {
            ("", start + length)
        };
        let held = if parameter {
            let args = state.args.as_ref()?;
            let held = match name {
                "@" | "*" => args.get(1..)?.to_vec(),
                _ => {
                    let given = args.get(name.parse::<usize>().ok()?);
                    vec![given.cloned().unwrap_or_default()]
                }
            };
            if held.iter().any(|x| is_expansion(x)) {
                return None;
            }
            held
        } else {
            self.held(name, state)?
        };
        let held = if indirect {
            self.held(held.first()?, state)?
        } else {
            held
        };
        let (index, operation) = match operation.strip_prefix('[').and_then(|x| x.split_once(']')) {
            Some((index, operation)) => (Some(index), operation),
            None => (None, operation),
        };
        let chosen = match index {
            Some("@" | "*") => held,
            None if parameter => held,
            index => {
                let at = index.map_or(Some(0), |x| x.trim().parse().ok())?;
                vec![held.get::<usize>(at).cloned().unwrap_or_default()]
            }
        };
        // `${x[@]:1}` leaves out elements.
        let many = matches!(index, Some("@" | "*")) || matches!(name, "@" | "*");
        if let Some((from, length)) = operation.strip_prefix(':').filter(|_| many).and_then(|x| {
            let (from, length) = x.split_once(':').unwrap_or((x, "99"));
            Some((
                from.trim().parse::<usize>().ok()?,
                length.trim().parse().ok()?,
            ))
        }) {
            let from = from - usize::from(parameter && from > 0);
            return Some((chosen.into_iter().skip(from).take(length).collect(), end));
        }
        let changed = chosen.iter().map(|value| changed(value, operation));
        Some((changed.collect::<Option<_>>()?, end))
    }

    fn held(&mut self, name: &str, state: &State) -> Option<Vec<String>> {
        let values = state.values.get(name)?;
        self.more |= values.len() > self.pick + 1;
        match values.iter().rev().nth(self.pick).or(values.first())? {
            Value::Known(value) => Some(value.clone()),
            _ => None,
        }
    }
}

fn is_name(b: u8) -> bool {
    b == b'_' || b.is_ascii_alphanumeric()
}
