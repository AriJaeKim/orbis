//! Commands that run through an alias, which `alias` or the array `BASH_ALIASES` defines. Text only.
#![forbid(unsafe_code)]

use super::evaluated::{self, body, is_prefix, printed_to, references, Statement, Word};
use super::read_inputs::read_values;
use super::text_readings::Readings;
use std::collections::{HashMap, HashSet};

/// The array that holds the aliases.
pub(super) const BASH_ALIASES: &str = "BASH_ALIASES";
/// The most aliases that replace each other, and the most levels of substitutions.
const MAX_ALIASES: usize = 8;
/// The most commands from the values of one alias, and the most values of one alias.
const MAX_LINES: usize = 32;

/// The name of an array and what follows it in a word such as `x[0]=value`.
fn array(word: &str) -> (&str, &str) {
    word.split_at(word.find(['[', '=', '+']).unwrap_or(word.len()))
}

/// The key and the text after it in `[key]`.
fn key(text: &str) -> Option<(&str, &str)> {
    text.strip_prefix('[')?.split_once(']')
}

/// The name and value in `[key]=value`, and whether `+=` appends the value.
fn element(text: &str) -> Option<(String, String, bool)> {
    let (name, value) = key(text)?;
    let appended = value.strip_prefix('+');
    let value = appended.unwrap_or(value).strip_prefix('=')?;
    Some((name.to_owned(), value.to_owned(), appended.is_some()))
}

struct Aliases<'a> {
    values: HashMap<String, Vec<String>>,
    /// The names of the array.
    arrays: HashSet<&'a str>,
}

impl<'a> Aliases<'a> {
    fn new(text: &str, statements: &'a [Statement], left: &mut usize) -> Self {
        let mut aliases = Self {
            values: HashMap::new(),
            arrays: references(statements, BASH_ALIASES),
        };
        for statement in statements {
            aliases.define(statement, 0, left);
            for word in &statement.words {
                let target = word.text.strip_prefix("-v").unwrap_or(&word.text);
                let (name, rest) = array(target);
                if !aliases.arrays.contains(name) {
                    continue;
                }
                if let Some((name, value, appends)) = element(rest) {
                    aliases.add_element(&name, &value, appends);
                } else if let Some((name, _)) = key(rest) {
                    // `printf -v` prints to the element, and `read` writes its input there.
                    let printed = printed_to(statement).map(|x| x.1);
                    let inputs = read_values(statements, statement, &word.text);
                    for value in inputs.into_iter().chain(printed) {
                        aliases.add(name, value.trim_end_matches('\n'));
                    }
                }
                // The quotes count in `BASH_ALIASES=([x]='value')`.
                let list = text[word.raw.clone()].split_once("=(");
                let list = list.map(|(_, list)| evaluated::statements(list, left));
                let words = list.into_iter().flatten().flat_map(|x| x.words);
                let mut plain = Vec::new();
                for word in words {
                    match element(&word.text) {
                        Some((name, value, appends)) => aliases.add_element(&name, &value, appends),
                        None => plain.push(word.text),
                    }
                }
                // `BASH_ALIASES=(x 'value')` gives the names and values in turn.
                let mut plain = plain.into_iter();
                while let (Some(name), Some(value)) = (plain.next(), plain.next()) {
                    aliases.add(&name, &value);
                }
            }
        }
        aliases
    }

    /// Add what the command `alias` defines, also when the command is the value of another alias.
    fn define(&mut self, statement: &Statement, level: usize, left: &mut usize) {
        self.hash(statement);
        let words = statement.words.iter().skip_while(|x| x.text != "alias");
        for word in words.skip(1) {
            let Some((name, value)) = word.text.split_once('=') else {
                continue;
            };
            self.add(name, value);
            if value.contains("alias") && level < MAX_ALIASES {
                for statement in evaluated::statements(value, left) {
                    self.define(&statement, level + 1, left);
                }
            }
        }
    }

    /// Add the names to which `hash -p path` gives the program at the path.
    fn hash(&mut self, statement: &Statement) {
        let words = statement.words.iter().map(|word| word.text.as_str());
        let mut args = words.skip_while(|word| *word != "hash").skip(1);
        while let Some(option) = args.next().and_then(|x| x.strip_prefix('-')) {
            let Some((_, path)) = option.split_once('p') else {
                continue;
            };
            let path = Some(path).filter(|x| !x.is_empty()).or_else(|| args.next());
            for name in args.by_ref() {
                self.add(name, path.unwrap_or_default());
            }
        }
    }

    /// Add the value of an element, also after each value that `+=` appends it to.
    fn add_element(&mut self, name: &str, value: &str, appends: bool) {
        let held = self.values.get(name).filter(|_| appends).cloned();
        for held in held.into_iter().flatten().take(MAX_LINES) {
            self.add(name, &(held + value));
        }
        self.add(name, value);
    }

    fn add(&mut self, name: &str, value: &str) {
        let values = self.values.entry(name.to_owned()).or_default();
        if !values.iter().any(|x| x == value) {
            values.push(value.to_owned());
        }
    }

    /// The values of the word, unless quotes keep it from being an alias.
    fn of(&self, text: &str, word: &Word) -> &[String] {
        let values = self.values.get(&text[word.raw.clone()]);
        values.map_or(&[], Vec::as_slice)
    }

    /// Each value whose first word can be another alias, with the values of that one.
    fn expanded(&self, values: &[String], truncated: &mut bool) -> Vec<String> {
        let mut open: Vec<(String, Vec<&str>)> = values
            .iter()
            .rev()
            .map(|value| (value.clone(), Vec::new()))
            .collect();
        let mut done = Vec::new();
        while let Some((value, mut used)) = open.pop() {
            if done.len() + open.len() >= MAX_LINES || used.len() > MAX_ALIASES {
                *truncated = true;
                break;
            }
            let start = value.trim_start();
            let first = start.split([' ', '\t', ';', '|', '&', '\n']).next();
            let known = self.values.get_key_value(first.unwrap_or(""));
            let Some((name, next)) = known.filter(|(name, _)| !used.contains(&name.as_str()))
            else {
                done.push(value);
                continue;
            };
            used.push(name);
            let rest = &start[name.len()..];
            open.extend(
                next.iter()
                    .rev()
                    .map(|next| ([next, rest].concat(), used.clone())),
            );
        }
        done
    }

    /// The commands of a statement in which one word, and those after a value that ends with a
    /// blank, are replaced.
    fn commands(&self, text: &str, statement: &Statement, left: &mut usize, found: &mut Readings) {
        let words = &statement.words;
        for (at, word) in words.iter().enumerate() {
            let mut lines = self.expanded(self.of(text, word), &mut found.truncated);
            let mut end = word.raw.end;
            for next in words[at + 1..].iter().take(MAX_ALIASES) {
                let others = self.of(text, next);
                let blank = |line: &String| line.ends_with([' ', '\t']);
                if others.is_empty() || !lines.iter().any(blank) {
                    break;
                }
                let others = self.expanded(others, &mut found.truncated);
                let gap = &text[end..next.raw.start];
                let same = [text[next.raw.clone()].to_owned()];
                lines = lines
                    .iter()
                    .flat_map(|line| {
                        let next = if blank(line) { &others[..] } else { &same };
                        next.iter().map(move |next| [line, gap, next].concat())
                    })
                    .collect();
                found.truncated |= lines.len() > MAX_LINES;
                lines.truncate(MAX_LINES);
                end = next.raw.end;
            }
            for mut line in lines {
                line.push_str(&text[end..statement.end]);
                *left = left.saturating_sub(line.len());
                found.add(text, vec![line]);
                if found.truncated || *left == 0 {
                    return;
                }
            }
        }
    }

    /// The text without the definitions, with a value in the place of each alias that is a command:
    /// the one with the number `pick`, or the last one.
    fn replaced(
        &self,
        text: &str,
        pick: usize,
        used: &mut Vec<String>,
        left: &mut usize,
    ) -> String {
        let mut out = String::with_capacity(text.len());
        let mut from = 0;
        *left = left.saturating_sub(text.len());
        for statement in evaluated::statements(text, left) {
            let mut command = true;
            for (at, word) in statement.words.iter().enumerate() {
                let raw = word.raw.clone();
                let target = word.text.strip_prefix("-v").unwrap_or(&word.text);
                let refers = word.text.split_once('=').map_or("", |x| x.1);
                let new = if word.text == "alias" {
                    out.extend([&text[from..raw.start], ":"]);
                    from = statement.end;
                    break;
                } else if self.arrays.contains(array(target).0) || self.arrays.contains(refers) {
                    Some(":".to_owned())
                } else if command && word.text == "eval" {
                    let rest = statement.words[at + 1..].iter();
                    let rest: Vec<_> = rest.map(|word| word.text.as_str()).collect();
                    let line = self.nested(&rest.join(" "), pick, used, left);
                    let line = line.replace('\'', r"'\''");
                    out.extend([&text[from..raw.end], " '", &line, "'"]);
                    from = statement.words.last().map_or(raw.end, |word| word.raw.end);
                    break;
                } else {
                    let values = self.of(text, word);
                    let value = values.get(pick).or(values.last());
                    let value = value.filter(|_| command && !used.contains(&word.text));
                    value.map(|value| {
                        used.push(word.text.clone());
                        let value = self.nested(value, pick, used, left);
                        used.pop();
                        value
                    })
                };
                out.push_str(&text[from..raw.start]);
                from = raw.end;
                match new {
                    Some(new) => {
                        command = new.ends_with([' ', '\t', '|', '&', ';', '(', '\n']);
                        out.push_str(&new);
                    }
                    None => {
                        command = command && is_prefix(word) || matches!(&*word.text, "{" | "}");
                        self.inside(&text[raw], pick, used, left, &mut out);
                    }
                }
            }
        }
        out.push_str(&text[from..]);
        out
    }

    fn nested(&self, text: &str, pick: usize, used: &mut Vec<String>, left: &mut usize) -> String {
        if used.len() > MAX_ALIASES {
            *left = 0;
            return text.to_owned();
        }
        self.replaced(text, pick, used, left)
    }

    /// Write a word, and replace the aliases in its substitutions.
    fn inside(
        &self,
        word: &str,
        pick: usize,
        used: &mut Vec<String>,
        left: &mut usize,
        out: &mut String,
    ) {
        let mut from = 0;
        for (at, mark) in word.match_indices(['$', '`', '<', '>']) {
            if at < from {
                continue;
            }
            if let Some(body) = body(word, at, mark, left) {
                out.push_str(&word[from..body.start]);
                // The empty name stands for one more level.
                used.push(String::new());
                out.push_str(&self.nested(&word[body.clone()], pick, used, left));
                used.pop();
                from = body.end;
            }
        }
        out.push_str(&word[from..]);
    }
}

/// The commands with each alias replaced by its value.
pub(super) fn commands(
    text: &str,
    statements: &[Statement],
    left: &mut usize,
    found: &mut Readings,
) {
    let aliases = Aliases::new(text, statements, left);
    let Some(most) = aliases.values.values().map(Vec::len).max() else {
        return;
    };
    for statement in statements {
        let command = statement.words.iter().find(|word| !is_prefix(word));
        if command.is_none_or(|word| word.text != "alias") {
            aliases.commands(text, statement, left, found);
        }
    }
    found.truncated |= most > MAX_LINES;
    for pick in 0..most.min(MAX_LINES) {
        let replaced = aliases.replaced(text, pick, &mut Vec::new(), left);
        if *left == 0 {
            return;
        }
        found.add(text, vec![replaced]);
    }
}
