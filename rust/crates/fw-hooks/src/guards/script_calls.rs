//! The commands that a script of `awk`, `perl`, `ruby`, `php` or `vim` runs when an expression makes
//! them, as in `system("r" . 'm -r x')`. Text is read, never executed.
#![forbid(unsafe_code)]

use super::script_tokens::{tokens, Kind, Language, Part, Token};
use super::wrappers::{self, quote_word};
use super::{evaluated, fetch_exec, held_commands};
use std::collections::HashMap;

/// A command that both guards ask about, for a text that is not known.
pub(super) const UNKNOWN: &str = "bash <(eval)";
/// Stands for a part of a value that is not known.
const HOLE: char = '\u{fffc}';
const MAX_DEPTH: usize = 16;
const MAX_VALUE: usize = 1 << 14;

/// Calls whose arguments keep their variables as they are.
const READERS: [&str; 20] = [
    "system",
    "systemlist",
    "exec",
    "readpipe",
    "spawn",
    "popen",
    "shell_exec",
    "passthru",
    "print",
    "printf",
    "say",
    "puts",
    "echo",
    "close",
    "if",
    "while",
    "return",
    "die",
    "my",
    "local",
];

/// The options of Vim that hold a command, such as the one of `:make`.
const PROGRAMS: [&str; 10] = [
    "makeprg",
    "mp",
    "grepprg",
    "gp",
    "formatprg",
    "fp",
    "equalprg",
    "ep",
    "keywordprg",
    "kp",
];

/// The commands that the script runs. `given` has the variables that the arguments set.
pub(super) fn commands(
    script: &str,
    language: Language,
    given: &[(String, String)],
) -> Vec<String> {
    let mut out = Vec::new();
    // An expression can hold others, and a variable can stand for one.
    let mut left = 8 * script.len() + 4096;
    scripts(script, language, given, &mut left, &mut out, 0);
    if left == 0 {
        out.push(UNKNOWN.to_owned());
    }
    out
}

fn scripts(
    script: &str,
    language: Language,
    given: &[(String, String)],
    left: &mut usize,
    out: &mut Vec<String>,
    depth: usize,
) {
    if depth > 4 {
        *left = 0;
        return;
    }
    let tokens = tokens(script, language);
    let mut reader = Reader {
        tokens: &tokens,
        language,
        variables: HashMap::new(),
        left,
    };
    reader.assignments(given);
    let mut code = Vec::new();
    for at in 0..tokens.len() {
        if *reader.left == 0 {
            break;
        }
        reader.call(at, out, &mut code);
    }
    for script in code {
        scripts(&script, language, given, left, out, depth + 1);
    }
}

#[derive(Clone)]
enum Variable {
    Given(String),
    /// Where the only value that the script gives it starts.
    At(usize),
    Changed,
}

struct Reader<'a> {
    tokens: &'a [Token],
    language: Language,
    variables: HashMap<String, Variable>,
    left: &'a mut usize,
}

impl Reader<'_> {
    fn mark(&self, at: usize) -> &str {
        match self.tokens.get(at).map(|x| &x.kind) {
            Some(Kind::Mark(mark)) => mark,
            Some(Kind::Line) => "\n",
            _ => "",
        }
    }

    fn name(&self, at: usize) -> &str {
        match self.tokens.get(at).map(|x| &x.kind) {
            Some(Kind::Name(name)) => name,
            _ => "",
        }
    }

    fn is_variable(&self, name: &str) -> bool {
        match self.language {
            Language::Perl | Language::Php => name.starts_with(['$', '@']),
            _ => !name.is_empty(),
        }
    }

    /// Finds the variables that have just one value.
    fn assignments(&mut self, given: &[(String, String)]) {
        for (name, value) in given {
            let new = match self.variables.contains_key(name) {
                true => Variable::Changed,
                false => Variable::Given(value.clone()),
            };
            self.variables.insert(name.clone(), new);
        }
        // The groups around the token, and whether the call of one can change a variable.
        let mut around: Vec<bool> = Vec::new();
        for at in 0..self.tokens.len() {
            let changes = around.last().copied().unwrap_or(false);
            match self.mark(at) {
                "(" => {
                    let name = at.checked_sub(1).map_or("", |at| self.name(at));
                    let calls = !name.is_empty() && !self.is_reader(name);
                    around.push(changes || calls);
                }
                "{" | "[" => around.push(changes),
                ")" | "}" | "]" => {
                    around.pop();
                }
                _ => {}
            }
            let name = self.name(at).to_owned();
            if !self.is_variable(&name) {
                continue;
            }
            let before = at.checked_sub(1);
            let word = before.map_or("", |at| self.name(at));
            let after = self.mark(at + 1);
            let changed = matches!(after, "op=" | "++" | "--" | "=~" | "<<")
                || before.is_some_and(|at| matches!(self.mark(at), "++" | "--" | "\\" | "&"))
                || changes && after != "("
                || !word.is_empty() && !self.is_reader(word) && !self.is_variable_word(word);
            let new = match after {
                "=" if !changed && !self.variables.contains_key(&name) => Variable::At(at + 2),
                _ if changed || after == "=" => Variable::Changed,
                _ => continue,
            };
            self.variables.insert(name, new);
        }
    }

    fn is_reader(&self, name: &str) -> bool {
        READERS.contains(&name) || matches!(name, "let" | "call" | "our" | "BEGIN" | "END")
    }

    /// Whether a word before a variable is a variable too, as in `awk`, where that joins them.
    fn is_variable_word(&self, word: &str) -> bool {
        match self.language {
            Language::Awk => !matches!(word, "getline" | "in" | "delete"),
            Language::Vim => true,
            _ => self.is_variable(word) || matches!(word, "and" | "or" | "not" | "unless" | "do"),
        }
    }

    /// Whether the name at a place calls the function of that name.
    fn is_call(&self, at: usize) -> bool {
        let before = at.checked_sub(1).map_or("", |at| self.mark(at));
        let owner = at.checked_sub(2).map_or("", |at| self.name(at));
        let owned = match before {
            "->" => true,
            "." if self.language == Language::Ruby => !matches!(
                owner,
                "Kernel" | "Process" | "IO" | "Open3" | "PTY" | "self"
            ),
            _ => false,
        };
        let is_key = matches!(self.mark(at + 1), "=>" | "=" | "op=" | "," | ")" | ":")
            || before == "{" && self.mark(at + 1) == "}";
        !owned && !is_key
    }

    fn call(&mut self, at: usize, out: &mut Vec<String>, code: &mut Vec<String>) {
        let language = self.language;
        match &self.tokens[at].kind {
            Kind::Code(parts) => {
                let text = self.joined(parts, 0);
                push(vec![text], out);
                return;
            }
            Kind::Script(script) => {
                code.push(script.clone());
                return;
            }
            Kind::Mark(mark) if language == Language::Awk => {
                if mark == "|" || mark == "|&" {
                    self.awk_pipe(at, out);
                } else if mark == "@" && !self.name(at + 1).is_empty() && self.mark(at + 2) == "(" {
                    out.push(UNKNOWN.to_owned());
                }
                return;
            }
            _ => {}
        }
        let name = self.name(at).rsplit("::").next().unwrap_or("").to_owned();
        self.stored(at, &name, out);
        if name.is_empty() || !self.is_call(at) {
            return;
        }
        let one = match (language, name.as_str()) {
            (Language::Awk | Language::Vim, "system") => true,
            (Language::Awk, _) => return,
            (
                Language::Vim,
                "systemlist" | "termopen" | "jobstart" | "term_start" | "job_start" | "popen",
            ) => true,
            (Language::Vim, "exe" | "exec" | "execu" | "execut" | "execute") => {
                // `os.execute` of Lua runs a command, and `:execute` an editor command.
                let is_method = at.checked_sub(1).is_some_and(|at| self.mark(at) == ".");
                let items = self.arguments(at + 1);
                let text = items.join(if is_method { "" } else { " " });
                match is_method || text.contains(HOLE) {
                    true => push(vec![text], out),
                    false => super::tool_commands::editor_commands(&text, out),
                }
                return;
            }
            (Language::Vim, _) => return,
            (_, "eval" | "instance_eval" | "class_eval") => {
                if self.mark(at + 1) != "{" {
                    let text = self.arguments(at + 1).concat();
                    match text.contains(HOLE) {
                        true => out.push(UNKNOWN.to_owned()),
                        false => code.push(text),
                    }
                }
                return;
            }
            (Language::Perl | Language::Ruby, "open") => {
                self.opened_command(at, out);
                return;
            }
            (Language::Php, "system" | "exec" | "shell_exec" | "passthru" | "popen") => true,
            (Language::Php, "proc_open") => true,
            (Language::Php, "pcntl_exec") => false,
            (Language::Php, _) => return,
            (_, "system" | "exec" | "readpipe" | "spawn") => false,
            (Language::Ruby, "popen") => true,
            (Language::Ruby, "capture2" | "capture2e" | "capture3" | "popen2" | "popen3") => false,
            (Language::Perl, "open2" | "open3") => {
                // The handles come first.
                let items = self.arguments(at + 1);
                let handles = if name == "open3" { 3 } else { 2 };
                let items: Vec<_> = items.into_iter().skip(handles).collect();
                self.written(&items, out);
                push(items, out);
                return;
            }
            _ => return,
        };
        let mut items;
        if language == Language::Perl && self.mark(at + 1) == "{" {
            // `system {'program'} 'name', 'argument'`
            let (program, end) = self.list(at + 2, 0);
            items = self.arguments(end + 1);
            let program = program.join(" ");
            match items.first_mut() {
                Some(first) => *first = program,
                None => items.push(program),
            }
        } else {
            items = self.arguments(at + 1);
        }
        if items.is_empty() && language != Language::Php {
            // The default is a variable, as in `perl -ne system`.
            if language == Language::Perl {
                out.push(UNKNOWN.to_owned());
            }
            return;
        }
        let input = items.get(1).cloned();
        if one {
            items.truncate(1);
        }
        match (language, input) {
            // `system('sh', 'ls')` gives the shell its input.
            (Language::Vim, Some(input)) if name.starts_with("system") => {
                if runs_input(&command_line(&items), self.left) {
                    push(vec![input], out);
                }
            }
            _ if name.starts_with("popen")
                || name.starts_with("capture")
                || name == "proc_open" =>
            {
                let is_input = |x: &&String| !x.contains("stdin_data");
                let words: Vec<_> = items.iter().take_while(is_input).cloned().collect();
                self.written(&words, out);
            }
            _ => {}
        }
        push(items, out);
    }

    /// The commands that a script keeps for later, as in `let &makeprg = "ls"`, and the files of
    /// `perl` that are commands, as in `@ARGV = ("ls|")`.
    fn stored(&mut self, at: usize, name: &str, out: &mut Vec<String>) {
        let after = self.mark(at + 1);
        let is_set = matches!(after, "=" | "op=");
        if self.language == Language::Vim {
            let before = at.checked_sub(1).map_or("", |at| self.mark(at));
            let is_option = name.starts_with('&') || matches!(before, "&" | ":");
            if is_set && is_option && PROGRAMS.contains(&name.trim_start_matches('&')) {
                let value = self.value(at + 2, 0).0;
                push(vec![value], out);
            }
        } else if self.language == Language::Perl && name == "@ARGV" && (is_set || after == ",") {
            let items = self.list(at + 2, 0).0;
            out.extend(items.iter().filter_map(|item| piped_file(item)));
        }
    }

    /// A program that runs its input gets text that is not known here.
    fn written(&mut self, items: &[String], out: &mut Vec<String>) {
        if runs_input(&command_line(items), self.left) {
            out.push(UNKNOWN.to_owned());
        }
    }

    /// `open(F, "command|")` and `open(F, "-|", "command")`.
    fn opened_command(&mut self, at: usize, out: &mut Vec<String>) {
        let start = at + 1;
        let items = self.arguments(start);
        let is_perl = self.language == Language::Perl;
        let mode = items.get(1).map_or("", |x| x.trim()).to_owned();
        let unknown = is_perl && items.len() > 2 && mode.contains(HOLE);
        if unknown || matches!(mode.as_str(), "-|" | "|-") {
            let words: Vec<_> = items.into_iter().skip(2).collect();
            if unknown || words.is_empty() && mode == "|-" {
                out.push(UNKNOWN.to_owned());
            } else if mode == "|-" {
                self.written(&words, out);
            }
            push(words, out);
            return;
        }
        // A file name can be a command, and what is not known of it can have the `|`.
        let Some(text) = items.get(usize::from(is_perl)).map(|x| x.trim()) else {
            return;
        };
        if let Some(command) = text.strip_prefix('|') {
            self.written(&[command.to_owned()], out);
            push(vec![command.to_owned()], out);
        } else if let Some(command) = text.strip_suffix('|').filter(|_| is_perl) {
            push(vec![command.to_owned()], out);
        } else if text.starts_with(HOLE)
            || is_perl && text.ends_with(HOLE) && !text.starts_with(['<', '>', '+'])
        {
            out.push(UNKNOWN.to_owned());
        }
    }

    /// `print x | "command"` and `"command" | getline`.
    fn awk_pipe(&mut self, at: usize, out: &mut Vec<String>) {
        if self.name(at + 1) == "getline" {
            // The operands before the pipe make the command.
            let mut start = at;
            let mut depth = 0usize;
            while let Some(before) = start.checked_sub(1) {
                *self.left = self.left.saturating_sub(1);
                match &self.tokens[before].kind {
                    Kind::Mark(mark) => match mark.as_str() {
                        ")" | "]" => depth += 1,
                        "(" | "[" if depth > 0 => depth -= 1,
                        _ if depth > 0 => {}
                        "$" | "\\" => {}
                        _ => break,
                    },
                    Kind::Line if depth == 0 => break,
                    Kind::Name(name) if matches!(name.as_str(), "print" | "return") => break,
                    _ => {}
                }
                start = before;
            }
            let value = self.value(start, 0).0;
            push(vec![value], out);
            return;
        }
        let (target, _) = self.value(at + 1, 0);
        let program = target.split_whitespace().next().unwrap_or("");
        if fetch_exec::is_shell_sink(evaluated::base(program)) || runs_input(&target, self.left) {
            // The shell runs what `print` gives it.
            let boundary = |x: &Token| match &x.kind {
                Kind::Mark(mark) => matches!(mark.as_str(), ";" | "{" | "}"),
                kind => matches!(kind, Kind::Line),
            };
            let before = self.tokens[..at].iter().rposition(boundary);
            let start = before.map_or(0, |at| at + 1);
            let print = (start..at).find(|&at| matches!(self.name(at), "print" | "printf"));
            *self.left = self.left.saturating_sub(at - start);
            let items = print.map_or(Vec::new(), |at| self.arguments(at + 1));
            let formats = print.is_some_and(|at| self.name(at) == "printf");
            let text = if items.is_empty() || items.iter().any(|x| x.contains(HOLE)) {
                HOLE.to_string()
            } else if formats {
                let words: Vec<_> = ["printf".to_owned()].into_iter().chain(items).collect();
                held_commands::printed(&words).map_or(HOLE.to_string(), |x| x.1)
            } else {
                items.join(" ")
            };
            push(vec![text], out);
        }
        push(vec![target], out);
    }

    /// The values of a call, with or without parentheses.
    fn arguments(&mut self, mut at: usize) -> Vec<String> {
        while matches!(self.mark(at), "+") {
            at += 1;
        }
        if self.mark(at) == "(" {
            let (items, end) = self.list(at + 1, 0);
            // `system ("a") . "b"` ends at the parenthesis, and `exe ("a") . "b"` does not.
            if self.language != Language::Vim || !matches!(self.mark(end + 1), "." | "..") {
                return items;
            }
        }
        self.list(at, 0).0
    }

    /// The values up to the end of the group or the statement, and where that is.
    fn list(&mut self, mut at: usize, depth: usize) -> (Vec<String>, usize) {
        let mut items = Vec::new();
        loop {
            if self.ends(at) {
                return (items, at);
            }
            if matches!(self.mark(at), "," | "=>") {
                at += 1;
                continue;
            }
            if let Some(Kind::Words(words)) = self.tokens.get(at).map(|x| &x.kind) {
                items.extend(words.iter().cloned());
                at += 1;
                continue;
            }
            if self.mark(at) == "(" && depth < MAX_DEPTH {
                // A list in a list is one list.
                let (inner, end) = self.list(at + 1, depth + 1);
                if inner.len() > 1 && (self.ends(end + 1) || self.mark(end + 1) == ",") {
                    items.extend(inner);
                    at = end + 1;
                    continue;
                }
            }
            let name = self.name(at).to_owned();
            if name.starts_with('@') && (self.ends(at + 1) || self.mark(at + 1) == ",") {
                let values = match self.variables.get(&name) {
                    Some(Variable::At(from)) if depth < MAX_DEPTH => {
                        let from = *from;
                        self.list(from, depth + 1).0
                    }
                    _ => vec![HOLE.to_string()],
                };
                items.extend(values);
                at += 1;
                continue;
            }
            let (value, next) = self.value(at, depth);
            items.push(value);
            // A token that no expression has must not stop the reader.
            at = next.max(at + 1);
        }
    }

    fn ends(&self, at: usize) -> bool {
        match self.tokens.get(at).map(|x| &x.kind) {
            None => true,
            Some(Kind::Line) => !matches!(self.language, Language::Perl | Language::Php),
            Some(Kind::Mark(mark)) => match mark.as_str() {
                ";" | ")" | "}" | "]" => true,
                "|" | "|&" => matches!(self.language, Language::Awk | Language::Vim),
                ">" | ">>" => self.language == Language::Awk,
                "&&" | "||" => !matches!(self.language, Language::Awk),
                _ => false,
            },
            Some(Kind::Name(name)) => match self.language {
                Language::Perl | Language::Ruby => matches!(
                    name.as_str(),
                    "if" | "unless" | "for" | "foreach" | "while" | "until" | "or" | "and" | "do"
                ),
                _ => false,
            },
            _ => false,
        }
    }

    /// The value of an expression up to a comma or its end, and where that is.
    fn value(&mut self, mut at: usize, depth: usize) -> (String, usize) {
        let mut out = String::new();
        let mut operand = false;
        while !self.ends(at) && !matches!(self.mark(at), "," | "=>") {
            if *self.left == 0 || depth > MAX_DEPTH || out.len() > MAX_VALUE {
                *self.left = 0;
                return (HOLE.to_string(), self.tokens.len());
            }
            *self.left -= 1;
            let joins = match self.language {
                Language::Awk => true,
                Language::Ruby => matches!(self.tokens[at].kind, Kind::Text(_)),
                _ => false,
            };
            let was_operand = operand;
            operand = true;
            match &self.tokens[at].kind {
                Kind::Text(parts) => {
                    let text = self.joined(parts, depth);
                    out.push_str(&text);
                    at += 1;
                }
                Kind::Number(number) => {
                    out.push_str(number);
                    at += 1;
                }
                Kind::Name(name) => {
                    let name = name.clone();
                    let after = self.mark(at + 1);
                    if matches!(after, "(" | "[" | "{" | "->" | "::") {
                        out.push(HOLE);
                        at += 1;
                        if self.language != Language::Awk || after == "(" {
                            at = self.closed(at);
                        }
                    } else {
                        let value = self.variable(&name, depth);
                        out.push_str(&value);
                        at += 1;
                    }
                }
                Kind::Mark(mark) => match mark.as_str() {
                    "(" => {
                        let (items, end) = self.list(at + 1, depth + 1);
                        out.push_str(&items.join(" "));
                        at = end + 1;
                    }
                    "[" if !was_operand => {
                        let (items, end) = self.list(at + 1, depth + 1);
                        let words: Vec<_> = items.iter().map(|x| quote_word(x)).collect();
                        out.push_str(&words.join(" "));
                        at = end + 1;
                    }
                    "[" | "{" => {
                        out.push(HOLE);
                        at = self.closed(at);
                    }
                    "." | ".." if self.language != Language::Ruby => {
                        operand = false;
                        at += 1;
                    }
                    "+" if self.language == Language::Ruby || !was_operand => {
                        operand = false;
                        at += 1;
                    }
                    _ => {
                        out.push(HOLE);
                        operand = false;
                        at += 1;
                    }
                },
                _ => {
                    out.push(HOLE);
                    at += 1;
                }
            }
            if was_operand && operand && !joins {
                out.push(HOLE);
            }
        }
        if out.len() > MAX_VALUE {
            *self.left = 0;
        }
        *self.left = self.left.saturating_sub(out.len() / 8);
        (out, at)
    }

    /// The place after the group that starts here.
    fn closed(&mut self, at: usize) -> usize {
        let mut depth = 0usize;
        for i in at..self.tokens.len() {
            *self.left = self.left.saturating_sub(1);
            match self.mark(i) {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return i + 1;
                    }
                }
                _ if depth == 0 => return i + 1,
                _ => {}
            }
        }
        self.tokens.len()
    }

    fn variable(&mut self, name: &str, depth: usize) -> String {
        match self.variables.get(name).cloned() {
            Some(Variable::Given(value)) => value,
            Some(Variable::At(at)) if depth < MAX_DEPTH => self.value(at, depth + 1).0,
            _ => HOLE.to_string(),
        }
    }

    fn joined(&mut self, parts: &[Part], depth: usize) -> String {
        let mut out = String::new();
        for part in parts {
            match part {
                Part::Plain(text) => out.push_str(text),
                Part::Variable(name) => out.push_str(&self.variable(name, depth)),
                Part::Unknown => out.push(HOLE),
            }
        }
        out
    }
}

/// Adds the command with these words.
fn push(items: Vec<String>, out: &mut Vec<String>) {
    if items.iter().any(|x| x.contains(HOLE)) {
        out.push(UNKNOWN.to_owned());
    }
    out.push(command_line(&items));
}

/// The command with these words. One word is a command line.
fn command_line(items: &[String]) -> String {
    let text = match items {
        [one] => one.clone(),
        many => {
            let words: Vec<_> = many.iter().map(|x| quote_word(x)).collect();
            words.join(" ")
        }
    };
    // What is known of it can be enough.
    text.replace(HOLE, "$x")
}

/// The command that `perl` runs for a file name such as `ls|`.
pub(super) fn piped_file(file: &str) -> Option<String> {
    let file = file.trim();
    let command = file.strip_prefix('|').or_else(|| file.strip_suffix('|'))?;
    Some(command.replace(HOLE, "$x"))
}

/// Whether a stage of the command runs its input, as in `cat | env sh`.
fn runs_input(command: &str, left: &mut usize) -> bool {
    let stages = evaluated::statements(command, left);
    stages.iter().any(|stage| {
        let words: Vec<_> = stage.words.iter().map(|word| word.text.clone()).collect();
        wrappers::peel_wrappers(&words)
            .is_some_and(|(exe, args)| fetch_exec::executes_stdin(evaluated::base(exe), args, 0))
    })
}
