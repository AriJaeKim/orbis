//! What the descriptors of a command read: files that a substitution lists, the values of shell
//! variables, or the input of the commands around it. Text is read, never executed.
#![forbid(unsafe_code)]

use super::{
    ansi_c, directories, fetch_exec, fetch_subst,
    file_removal::SORT_VALUES,
    listings::{parse, Listing, GREP_VALUES},
    script_text::{redirection, skip, unquote, Document, Places, Script, Separator},
    variables::Variables,
    windows_hardline::normalize_exe,
    wrappers,
};

/// Descriptors 0, 3, and 4, and one entry for all others.
pub(super) const DESCRIPTORS: usize = 4;
/// All descriptors except standard input.
const OTHERS: u8 = 0b1110;
/// Substitutions inside others that are read for one redirection.
const MAX_NESTED: usize = 4;

/// The entry of a descriptor. A number that is not known has no entry.
fn entry(fd: &str) -> Option<usize> {
    if fd.is_empty() || !fd.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(match fd.trim_start_matches('0') {
        "" => 0,
        "3" => 1,
        "4" => 2,
        _ => 3,
    })
}

/// The bits of the entries that a descriptor can have.
pub(super) fn entries(fd: &str) -> u8 {
    entry(fd).map_or(OTHERS, |at| 1 << at)
}

/// What can be read from one descriptor.
#[derive(Clone, Copy, Default)]
pub(super) struct Input {
    /// Files whose names it gives.
    pub files: Listing,
    /// The descriptors of the commands around that it reads, as bits.
    pub around: u8,
    /// The compound commands whose input has the values of the variables that it gives.
    pub waits: u128,
}

impl Input {
    pub(super) fn add(&mut self, other: Input) {
        self.files.add(other.files);
        self.around |= other.around;
        self.waits |= other.waits;
    }
}

pub(super) type Inputs = [Input; DESCRIPTORS];

/// The descriptors of a command without redirections.
pub(super) fn shared() -> Inputs {
    std::array::from_fn(|at| Input {
        around: 1 << at,
        ..Input::default()
    })
}

/// All that some descriptors give.
pub(super) fn select(inputs: &Inputs, entries: u8) -> Input {
    let mut found = Input::default();
    for (at, input) in inputs.iter().enumerate() {
        if entries & (1 << at) != 0 {
            found.add(*input);
        }
    }
    found
}

/// The descriptors that a path such as `/dev/fd/3` names.
fn device(path: &str) -> Option<u8> {
    if !path.starts_with('/') {
        return None;
    }
    let path = directories::normalize(path);
    if path == "/dev/stdin" {
        return Some(1);
    }
    let fd = path.strip_prefix("/dev/fd/").or_else(|| {
        let (_, fd) = path.strip_prefix("/proc/")?.split_once("/fd/")?;
        Some(fd)
    })?;
    Some(entry(fd).map_or(OTHERS | 1, |at| 1 << at))
}

/// Whether a command can write what it reads from standard input.
fn reads_input(exe: &str, args: &[String]) -> bool {
    // The options that take a value, and the number of operands that are no file.
    let (short, long, first): (_, &[&str], _) = match exe {
        "echo" | "printf" | "ls" | "dir" | "find" | "fd" | "fdfind" | "git" | "date" | "seq"
        | "pwd" | "true" | "false" | "test" | "[" | "[[" | ":" | "basename" | "dirname"
        | "realpath" | "readlink" | "stat" | "du" | "df" | "ps" | "cd" | "set" | "export"
        | "local" | "declare" | "compgen" | "type" | "which" | "mktemp" | "curl" | "docker"
        | "npm" | "cargo" | "break" | "continue" | "exit" | "return" | "sleep" | "for" | "case" => {
            return false
        }
        "cat" | "rev" => ("", &[], 0),
        "tac" => ("s", &["separator"], 0),
        "nl" => (
            "bdfhilnsvw",
            &[
                "body-numbering",
                "section-delimiter",
                "footer-numbering",
                "header-numbering",
                "line-increment",
                "join-blank-lines",
                "number-format",
                "number-separator",
                "starting-line-number",
                "number-width",
            ],
            0,
        ),
        "head" => ("nc", &["lines", "bytes"], 0),
        "tail" => (
            "ncs",
            &[
                "lines",
                "bytes",
                "pid",
                "sleep-interval",
                "max-unchanged-stats",
            ],
            0,
        ),
        "cut" => (
            "dfcb",
            &[
                "delimiter",
                "fields",
                "characters",
                "bytes",
                "output-delimiter",
            ],
            0,
        ),
        "sort" => ("ktSTo", SORT_VALUES, 0),
        "uniq" => ("fsw", &["skip-fields", "skip-chars", "check-chars"], 0),
        "fold" => ("w", &["width"], 0),
        "jq" => ("Lf", &["indent", "from-file", "library-path"], 1),
        "sed" => ("efl", &["expression", "file", "line-length"], 1),
        "grep" | "egrep" | "fgrep" => ("efmABCdD", GREP_VALUES, 1),
        "awk" | "gawk" | "mawk" => (
            "fFvieEl",
            &[
                "file",
                "field-separator",
                "assign",
                "include",
                "source",
                "exec",
                "load",
            ],
            1,
        ),
        _ => return true,
    };
    // These options of `jq` take two values.
    let pairs = |arg: &String| {
        ["--arg", "--slurpfile", "--rawfile"]
            .iter()
            .any(|p| arg.starts_with(p))
    };
    if exe == "jq" && args.iter().any(pairs) {
        return true;
    }
    // A long option can be abbreviated.
    let full = |arg: &String| {
        let name = arg.strip_prefix("--").filter(|name| !name.is_empty());
        let named = |option: &&&str| {
            let option = option.trim_start_matches('-');
            name.is_some_and(|name| option.starts_with(name))
        };
        let option = long.iter().find(named);
        option.map_or_else(
            || arg.clone(),
            |option| format!("--{}", option.trim_start_matches('-')),
        )
    };
    let args: Vec<String> = args.iter().map(full).collect();
    let long: Vec<&str> = long
        .iter()
        .map(|option| option.trim_start_matches('-'))
        .collect();
    let (options, operands) = parse(&args, short, &long);
    let script = |(name, _): &(&str, &str)| {
        matches!(
            *name,
            "e" | "f" | "regexp" | "file" | "expression" | "from-file" | "source" | "exec"
        ) || (*name == "E" && exe.ends_with("awk"))
    };
    // The script or the pattern is no file.
    let first = first * usize::from(!options.iter().any(script));
    // `tail +3` starts at a line.
    let count = |operand: &&&str| exe == "tail" && operand.starts_with('+');
    let first = first + operands.iter().take_while(count).count();
    operands.len() <= first || operands[first..].contains(&"-")
}

/// The words of a command without the braces of a group, and the number of compound commands that
/// it closes and opens.
fn edges(words: &[String]) -> (Vec<String>, usize, usize) {
    let (mut closed, mut opened) = (0, 0);
    let mut leading = true;
    let mut plain = words.to_vec();
    plain.retain(|word| {
        closed += usize::from(leading && word == "}");
        opened += usize::from(leading && word == "{");
        let brace = leading && matches!(word.as_str(), "{" | "}");
        leading &= brace || wrappers::is_shell_keyword(word) || word == "time";
        !brace
    });
    let (more_closed, more_opened) = fetch_exec::compound_edges(&plain);
    (plain, closed + more_closed, opened + more_opened)
}

/// Reads redirections with what is known at one place of a script.
#[derive(Clone, Copy)]
pub(super) struct Reader<'a> {
    script: &'a Script<'a>,
    variables: &'a Variables,
    dir: Option<&'a str>,
}

impl<'a> Reader<'a> {
    pub(super) fn new(
        script: &'a Script<'a>,
        variables: &'a Variables,
        dir: Option<&'a str>,
    ) -> Self {
        Self {
            script,
            variables,
            dir,
        }
    }

    /// The descriptors of the command at `start`, where `inputs` are the ones around it.
    pub(super) fn redirected(self, start: usize, inputs: Inputs) -> Inputs {
        self.redirect(start, inputs, 0)
    }

    /// The descriptors of the next command with these words. See [`Places::next`].
    pub(super) fn command(
        self,
        places: &mut Places,
        words: &[String],
        runs: impl Fn(&[String]) -> bool,
    ) -> Inputs {
        let mut found = Inputs::default();
        for start in places.next(words, runs) {
            if self.script.steps().exhausted() {
                break;
            }
            let own = self.redirected(*start, shared());
            for (found, own) in found.iter_mut().zip(own) {
                found.add(own);
            }
        }
        found
    }

    fn redirect(self, start: usize, mut inputs: Inputs, depth: usize) -> Inputs {
        let text = self.script.text;
        let bytes = text.as_bytes();
        let mut i = start;
        while let Some(&b) = bytes.get(i).filter(|_| !self.script.steps().exhausted()) {
            let next = bytes.get(i + 1);
            match b {
                b'&' if next == Some(&b'>') => i += 1,
                b';' | b'\n' | b'|' | b'&' | b')' => break,
                b'#' if ansi_c::is_shell_comment_start(text, i) => break,
                b'(' => i = (fetch_subst::body_end(text, i + 1) + 1).min(text.len()),
                b'<' | b'>' if next != Some(&b'(') => {
                    let (operator, word) = redirection(text, i);
                    let before = text[start..i]
                        .rsplit(|c: char| c.is_whitespace() || "<>&|;()".contains(c))
                        .next()
                        .unwrap_or("");
                    let fd = match before {
                        _ if entry(before).is_some() => before,
                        // `{fd}<` opens a new descriptor.
                        _ if before.starts_with('{') && before.ends_with('}') => "9",
                        _ if b == b'<' => "0",
                        _ => "1",
                    };
                    let at = std::mem::replace(&mut i, word.end);
                    let word = &text[word];
                    let input = match operator {
                        "<<<" => self.text(word, &inputs, depth),
                        "<<" | "<<-" => self.document(&self.script.document(at), &inputs, depth),
                        "<&" | ">&" => match unquote(word).trim_end_matches('-') {
                            "" => Input::default(),
                            fd => select(&inputs, entries(fd)),
                        },
                        "<" | "<>" => self.file(word, &inputs, depth),
                        _ => Input::default(),
                    };
                    let at = entry(fd).unwrap_or(DESCRIPTORS - 1);
                    if at == DESCRIPTORS - 1 {
                        inputs[at].add(input);
                    } else {
                        inputs[at] = input;
                    }
                }
                _ => i = skip(text, i),
            }
        }
        inputs
    }

    /// What a file gives that is opened for reading.
    fn file(self, word: &str, inputs: &Inputs, depth: usize) -> Input {
        if let Some(body) = word.strip_prefix("<(") {
            return self.output(body.strip_suffix(')').unwrap_or(body), inputs, depth);
        }
        device(&unquote(word)).map_or(Input::default(), |entries| select(inputs, entries))
    }

    /// What the text of `<<<` gives.
    fn text(self, text: &str, inputs: &Inputs, depth: usize) -> Input {
        let parts = fetch_subst::outer_substitutions(text).into_iter();
        self.expanded(
            text,
            parts.map(|part| (part.open, part.body)),
            inputs,
            depth,
        )
    }

    /// What the lines of a here-document give. Quotes and `#` have no meaning there.
    fn document(self, document: &Document, inputs: &Inputs, depth: usize) -> Input {
        let text = &self.script.text[document.body.clone()];
        if self.script.steps().exhausted()
            || (document.quoted && !self.script.steps().spend(text.len()))
        {
            return Input::default();
        }
        if document.quoted {
            let mut found = Input::default();
            found.files.grants = Listing::text(text, self.dir).grants;
            return found;
        }
        let parts = fetch_subst::document_substitutions(text);
        self.expanded(text, parts.into_iter(), inputs, depth)
    }

    /// What a text gives. `parts` are the start and the commands of each substitution in it.
    fn expanded(
        self,
        text: &str,
        parts: impl Iterator<Item = (usize, std::ops::Range<usize>)>,
        inputs: &Inputs,
        depth: usize,
    ) -> Input {
        if !self.script.steps().spend(text.len()) {
            return Input::default();
        }
        let mut found = self.variables.named(text, self.dir);
        let mut end = 0;
        for (open, body) in parts {
            found.files.grants |= Listing::text(&text[end..open], self.dir).grants;
            end = (body.end + 1).min(text.len());
            found.add(self.output(&text[body], inputs, depth));
        }
        found.files.grants |= Listing::text(&text[end..], self.dir).grants;
        found
    }

    /// What the commands of a substitution write.
    fn output(self, body: &str, inputs: &Inputs, depth: usize) -> Input {
        if !self.script.steps().spend(body.len()) {
            return Input::default();
        }
        let mut found = self.variables.named(body, self.dir);
        found.files.add(Listing::commands(body, self.dir));
        if depth >= MAX_NESTED {
            return found;
        }
        for part in fetch_subst::outer_substitutions(body) {
            found.add(self.output(&body[part.body], inputs, depth + 1));
        }
        let script = self.script.nested(body);
        let reader = Reader {
            script: &script,
            ..self
        };
        // For each open compound command: whether it reads a pipe, and whether it is in `(...)`.
        let mut groups: Vec<(bool, bool)> = Vec::new();
        let (mut reads_pipe, mut after_group) = (false, false);
        for command in script.commands(0..body.len()) {
            let (words, closed, opened) = edges(&command.words);
            for _ in 0..closed {
                groups.pop_if(|(_, parentheses)| !*parentheses);
            }
            groups.extend(std::iter::repeat_n((reads_pipe, false), opened));
            // The end of a compound command only reads what it redirects.
            let closes = closed > 0 || (after_group && command.words.is_empty());
            let peeled = wrappers::peel_wrappers(&words);
            if closes || peeled.is_some() {
                let mut own = *inputs;
                if reads_pipe || closes {
                    own[0] = Input::default();
                }
                let own = reader.redirect(command.start, own, depth + 1);
                let (program, args) = peeled.unwrap_or(("", &[]));
                if closes || reads_input(&normalize_exe(program), args) {
                    found.add(own[0]);
                }
                for entries in args.iter().filter_map(|arg| device(arg)) {
                    found.add(select(&own, entries));
                }
            }
            after_group = false;
            match command.separator {
                Separator::Pipe => reads_pipe = true,
                Separator::Open => groups.push((reads_pipe, true)),
                Separator::Close | Separator::Other => {
                    after_group = command.separator == Separator::Close
                        && groups.pop_if(|(_, parentheses)| *parentheses).is_some();
                    reads_pipe = groups.last().is_some_and(|(piped, _)| *piped);
                }
            }
        }
        found
    }
}

/// Where a part of a text starts, unless it is a separate text.
pub(super) fn offset(text: &str, part: &str) -> Option<usize> {
    let at = (part.as_ptr() as usize).checked_sub(text.as_ptr() as usize)?;
    (at + part.len() <= text.len()).then_some(at)
}
