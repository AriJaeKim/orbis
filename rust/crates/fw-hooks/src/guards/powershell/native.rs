//! How Windows PowerShell passes arguments to a program, which is not always as they are.

/// Reads a command line as most programs for Windows do.
pub(super) fn split(line: &str) -> Vec<String> {
    let (mut words, mut word, mut quoted) = (Vec::new(), None::<String>, false);
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if !quoted && c.is_ascii_whitespace() {
            words.extend(word.take());
            continue;
        }
        let word = word.get_or_insert_with(String::new);
        match c {
            '\\' => {
                let mut count = 1;
                while chars.next_if_eq(&'\\').is_some() {
                    count += 1;
                }
                // Only before a quote does one escape the next.
                let quote = chars.peek() == Some(&'"');
                let kept = if quote { count / 2 } else { count };
                word.extend(std::iter::repeat_n('\\', kept));
                if quote && count % 2 == 1 {
                    word.extend(chars.next());
                }
            }
            '"' if quoted && chars.next_if_eq(&'"').is_some() => word.push('"'),
            '"' => quoted = !quoted,
            _ => word.push(c),
        }
    }
    words.extend(word);
    words
}

/// Whether PowerShell puts quotes around `arg`. It does not escape the ones in it.
fn needs_quotes(arg: &str) -> bool {
    let (mut quoted, mut before) = (false, ' ');
    arg.chars().any(|c| {
        quoted ^= c == '"' && before != '\\';
        before = c;
        c.is_whitespace() && !quoted
    })
}

/// The arguments that a program gets for `args`.
pub(super) fn pass(args: &[String]) -> Vec<String> {
    let mut line = String::new();
    for arg in args.iter().filter(|arg| !arg.is_empty()) {
        let quote = if needs_quotes(arg) { "\"" } else { "" };
        line.extend([" ", quote, arg, quote]);
    }
    // The line ends at the first zero byte.
    split(line.split('\0').next().unwrap_or_default())
}
