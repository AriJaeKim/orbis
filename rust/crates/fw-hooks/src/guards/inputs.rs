//! What the descriptors of a command read: files that a substitution lists, the values of shell
//! variables, or the input of the commands around it. Text is read, never executed.
#![forbid(unsafe_code)]

use super::{
    ansi_c, directories, fetch_exec, fetch_subst,
    listings::{parse, Listing},
    redirects,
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

/// The offset after the quote, the expansion, or the character at `i`.
fn skip(text: &str, i: usize) -> usize {
    let bytes = text.as_bytes();
    let next = bytes.get(i + 1).copied();
    let end = match bytes[i] {
        b'\\' => i + 2,
        b'\'' => i + 2 + text[i + 1..].find('\'').unwrap_or(text.len()),
        b'$' | b'<' | b'>' if next == Some(b'(') => fetch_subst::body_end(text, i + 2) + 1,
        quote @ (b'"' | b'`') => {
            let mut at = i + 1;
            while at < bytes.len() && bytes[at] != quote {
                at = match bytes[at] {
                    b'\\' => at + 2,
                    b'$' if quote == b'"' => skip(text, at),
                    _ => at + 1,
                };
            }
            at + 1
        }
        b'$' if next == Some(b'{') => {
            let mut at = i + 2;
            while at < bytes.len() && bytes[at] != b'}' {
                at = skip(text, at);
            }
            at + 1
        }
        _ => i + 1,
    };
    end.min(text.len())
}

/// The word after a redirection operator.
fn target(text: &str, mut i: usize) -> std::ops::Range<usize> {
    let bytes = text.as_bytes();
    loop {
        match bytes.get(i..) {
            Some([b' ' | b'\t' | b'\r', ..]) => i += 1,
            Some([b'\\', b'\n', ..]) => i += 2,
            Some([b'\\', b'\r', b'\n', ..]) => i += 3,
            _ => break,
        }
    }
    let start = i;
    while let Some(b) = bytes.get(i) {
        let substitution = matches!(b, b'<' | b'>') && bytes.get(i + 1) == Some(&b'(');
        if !substitution && (b.is_ascii_whitespace() || b";|&()<>".contains(b)) {
            break;
        }
        i = skip(text, i);
    }
    start..i
}

fn unquote(word: &str) -> String {
    word.replace(['\'', '"', '\\'], "")
}

/// The lines of the here-document that starts after the line at `from`.
fn document<'a>(text: &'a str, from: usize, delimiter: &str) -> &'a str {
    let Some(start) = text[from..].find('\n').map(|at| from + at + 1) else {
        return "";
    };
    let mut end = start;
    for line in text[start..].split_inclusive('\n') {
        if line.trim_end().trim_start_matches('\t') == delimiter {
            break;
        }
        end += line.len();
    }
    &text[start..end]
}

/// Whether a command can write what it reads from standard input.
fn reads_input(exe: &str, args: &[String]) -> bool {
    let (options, first) = match exe {
        "echo" | "printf" | "ls" | "dir" | "find" | "fd" | "fdfind" | "git" | "date" | "seq"
        | "pwd" | "true" | "false" | "test" | "[" | "[[" | ":" | "basename" | "dirname"
        | "realpath" | "readlink" | "stat" | "du" | "df" | "ps" | "cd" | "set" | "export"
        | "local" | "declare" | "compgen" | "type" | "which" | "mktemp" | "curl" | "docker"
        | "npm" | "cargo" | "break" | "continue" | "exit" | "return" | "sleep" => return false,
        "cat" | "tac" | "nl" | "rev" => ("", 0),
        "head" | "tail" => ("nc", 0),
        "cut" => ("dfcb", 0),
        "sort" => ("ktSTo", 0),
        "uniq" => ("fsw", 0),
        "fold" => ("w", 0),
        "jq" => ("L", 1),
        "sed" | "grep" | "egrep" | "fgrep" => ("efmABC", 1),
        "awk" | "gawk" | "mawk" => ("fFv", 1),
        _ => return true,
    };
    let (options, operands) = parse(args, options, &[]);
    let script = |(name, _): &(&str, &str)| matches!(*name, "e" | "f" | "regexp" | "file");
    // The script or the pattern is no file.
    let first = first * usize::from(!options.iter().any(script));
    operands.len() <= first || operands[first..].contains(&"-")
}

/// Reads redirections with what is known at one place of a script.
#[derive(Clone, Copy)]
pub(super) struct Reader<'a> {
    pub variables: &'a Variables,
    pub dir: Option<&'a str>,
}

impl Reader<'_> {
    /// The descriptors of the command at `start`, where `inputs` are the ones around it.
    pub(super) fn redirected(self, text: &str, start: usize, inputs: Inputs) -> Inputs {
        self.redirect(text, start, inputs, 0)
    }

    fn redirect(self, text: &str, start: usize, mut inputs: Inputs, depth: usize) -> Inputs {
        const OPERATORS: [&str; 10] = ["<<<", "<<-", "<<", "<&", "<>", "<", ">>", ">|", ">&", ">"];
        let bytes = text.as_bytes();
        let mut i = start;
        while let Some(&b) = bytes.get(i) {
            let next = bytes.get(i + 1);
            match b {
                b'&' if next == Some(&b'>') => i += 1,
                b';' | b'\n' | b'|' | b'&' | b')' => break,
                b'#' if ansi_c::is_shell_comment_start(text, i) => break,
                b'(' => i = fetch_subst::body_end(text, i + 1) + 1,
                b'<' | b'>' if next != Some(&b'(') => {
                    let rest = &text[i..];
                    let operator = OPERATORS.into_iter().find(|op| rest.starts_with(op));
                    let operator = operator.unwrap_or("<");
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
                    let word = target(text, i + operator.len());
                    i = word.end.max(i + operator.len());
                    let word = &text[word];
                    let input = match operator {
                        "<<<" => self.text(word, &inputs, depth),
                        "<<" | "<<-" => {
                            self.text(document(text, i, &unquote(word)), &inputs, depth)
                        }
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

    /// What the text of `<<<` or of a here-document gives.
    fn text(self, text: &str, inputs: &Inputs, depth: usize) -> Input {
        let mut found = self.variables.named(text, self.dir);
        let mut end = 0;
        for part in fetch_subst::outer_substitutions(text) {
            found.files.grants |= Listing::text(&text[end..part.open], self.dir).grants;
            end = (part.body.end + 1).min(text.len());
            found.add(self.output(&text[part.body], inputs, depth));
        }
        found.files.grants |= Listing::text(&text[end..], self.dir).grants;
        found
    }

    /// What the commands of a substitution write.
    fn output(self, body: &str, inputs: &Inputs, depth: usize) -> Input {
        let mut found = self.variables.named(body, self.dir);
        found.files.add(Listing::commands(body, self.dir));
        if depth >= MAX_NESTED {
            return found;
        }
        for part in fetch_subst::outer_substitutions(body) {
            found.add(self.output(&body[part.body], inputs, depth + 1));
        }
        // Whether each open group, and the next command, reads a pipe.
        let mut groups = Vec::new();
        let mut piped = false;
        for stage in fetch_exec::split_pipe_stages(body, false) {
            let around = groups.last().copied().unwrap_or(false);
            match stage {
                "(" => {
                    groups.push(piped);
                    continue;
                }
                ")" => {
                    groups.pop();
                    piped = true;
                    continue;
                }
                ";" | "||" => {
                    piped = around;
                    continue;
                }
                _ => {}
            }
            let reads_pipe = std::mem::replace(&mut piped, true);
            let commands = super::shell::split_lenient(stage, false).unwrap_or_default();
            let words = commands.first().map_or(&[][..], Vec::as_slice);
            let (closed, opened) = fetch_exec::compound_edges(words);
            groups.truncate(groups.len().saturating_sub(closed));
            groups.extend(std::iter::repeat_n(reads_pipe, opened));
            let Some((program, args)) = wrappers::peel_wrappers(words) else {
                continue;
            };
            let mut own = *inputs;
            // The end of a compound command only reads what it redirects.
            if reads_pipe || closed > 0 {
                own[0] = Input::default();
            }
            let own = self.redirect(body, offset(body, stage).unwrap_or(0), own, depth + 1);
            let args = redirects::plain(args);
            if reads_input(&normalize_exe(program), args) {
                found.add(own[0]);
            }
            for entries in args.iter().filter_map(|arg| device(arg)) {
                found.add(select(&own, entries));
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
