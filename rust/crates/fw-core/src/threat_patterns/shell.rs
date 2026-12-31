//! Bounded, literal shell tokenizer shared by skill screening and live command guards.
//! No expansions, filesystem access or subprocesses.
#![forbid(unsafe_code)]

use super::{
    balanced::{Lookahead, is_assignment},
    braces::Braces,
    budget::check_nesting,
    command::{Lexed, split_at_keywords},
    groups::{Marks, opens_group, trim_joined_breaks},
    heredoc::{has_unescaped_at, is_here_string_eol},
    heredoc_lines::{Disputes, HeredocTracker, Reading},
    joined::Joined,
    ps_reading::ps_reading,
    readings::lex_posix,
    segments::is_escaped,
    shell_helpers::{
        after_brace, empty_paren_ahead, encoded_escape, ends_command, is_blank, is_descriptor,
        is_invisible, named_descriptor, powershell_assignment, push_word, redirect_op, separator,
        skip_block_comment, track_case,
    },
    stdin_script::add_heredoc_scripts,
    sub::Substitution,
    words::{
        is_paren_control_keyword, is_redirect, paren_starts_argument, push_hashtable_expressions,
    },
};

pub use super::budget::{Budget, LexIssue};
pub use super::command::{CLOSE_BRACE, CommandSegment, NEXT_READING, OPEN_BRACE};

pub const PARAM_PREFIX: [char; 5] = ['-', '/', '\u{2013}', '\u{2014}', '\u{2015}'];
pub const BYTES: usize = 64 * 1024;
pub const STEPS: usize = 48 * 1024;
pub const TOKENS: usize = 4096;
pub const NESTING: usize = 32;

// Keep the original word and separator semantics for branch and Coach callers.
// Each input scalar costs one step and each word or operator costs one token.
pub fn lex(
    text: &str,
    budget: &mut Budget,
    review: &mut Option<LexIssue>,
    scan: bool,
    powershell: bool,
) -> Result<Vec<CommandSegment>, LexIssue> {
    lex_with(text, budget, review, scan, powershell, None)
}

/// [`lex`], or with `braces` the reading described in [`super::braces`].
pub(super) fn lex_with(
    text: &str,
    budget: &mut Budget,
    review: &mut Option<LexIssue>,
    scan: bool,
    powershell: bool,
    braces: Option<&mut Braces>,
) -> Result<Vec<CommandSegment>, LexIssue> {
    if text.len() > BYTES {
        return Err(LexIssue::ParserBudgetExceeded);
    }
    if scan && !powershell {
        let mut lexed = lex_posix(text, budget, review, braces)?;
        split_at_keywords(&mut lexed.cmds);
        add_heredoc_scripts(&mut lexed.cmds, lexed.heredocs);
        return Ok(lexed.cmds);
    }
    let text = if scan { ps_reading(text) } else { text.into() };
    let reading = Reading::default();
    let mut lexed = lex_words(
        &text,
        budget,
        review,
        scan.then_some(powershell),
        braces,
        reading,
    )?;
    if !powershell {
        split_at_keywords(&mut lexed.cmds);
    }
    Ok(lexed.cmds)
}

/// One reading of `text`, before heredocs are matched with the shells that run them.
/// `scan` holds `powershell` when the text is scanned. PowerShell text must come from
/// [`ps_reading`].
pub(super) fn lex_words(
    text: &str,
    budget: &mut Budget,
    review: &mut Option<LexIssue>,
    scan: Option<bool>,
    mut braces: Option<&mut Braces>,
    reading: Reading,
) -> Result<Lexed, LexIssue> {
    use LexIssue::ParserBudgetExceeded as Exhausted;
    let (scan, powershell) = (scan.is_some(), scan == Some(true));
    let posix = scan && !powershell;
    let (mut cmds, mut words, mut word) = (Vec::<CommandSegment>::new(), Vec::new(), String::new());
    let (mut quote, mut started, mut depth) = (None, false, 0usize);
    let mut quoted = Vec::new();
    let mut word_quoted = false;
    let mut backtick = None::<String>;
    let mut dq_subs: Vec<String> = Vec::new();
    let mut text = Joined::new(text);
    let lookahead = Lookahead::for_text(&text);
    let mut chars = text.chars();
    let mut hashtable_depth = 0usize;
    let mut hashtable_body_start: Option<usize> = None;
    let mut comment = false;
    let mut here: Option<char> = None;
    let mut line_start = true;
    let mut escaped = false;
    let mut sub = Substitution::new(reading, lookahead.clone());
    let mut assign_base = 0usize;
    let mut case_depth = 0usize;
    let mut heredocs = HeredocTracker::default();
    let mut heredoc_expect_delim: Option<bool> = None;
    let mut arith_depths: Vec<usize> = Vec::new();
    let (mut heredoc_texts, mut disputed) = (Vec::new(), Disputes::default());
    // `<<` and separators are plain text up to here, as in `a[1<<2]=5`.
    let mut subscript_end = 0usize;
    // In a group within a command, as in `[[ (a) ]]`, and the end of the last one.
    let (mut in_group, mut after_group) = (false, usize::MAX);
    // The ends of `$(a)`, `@(a)` and other words with parentheses.
    let mut marks = Marks::default();
    while let Some(c) = chars.next() {
        budget.charge(1)?;
        if lookahead.is_spent() {
            return Err(Exhausted);
        }
        let mut rest = chars.as_str();
        let end = text.len() - rest.len();
        let at = end - c.len_utf8();
        let source_at = text.original(at);
        let joins = if sub.is_active() {
            sub.joins_after(c)
        } else {
            heredocs.joins_after(c)
        };
        if posix && joins && !comment && quote != Some('\'') && backtick.is_none() {
            let breaks = text.join_operator(c, end, false, &mut subscript_end, &lookahead);
            budget.charge(2 * breaks.len())?;
            budget.folds.extend(breaks);
            chars = text[end..].chars();
            rest = chars.as_str();
        }
        let next = rest.chars().next();
        let after = rest.chars().nth(1);
        if budget.ended_with_closed_backtick && c == '\n' && quote.is_none() {
            budget.after_backticks.push(source_at);
        }
        budget.trailing_line_continuation = false;
        budget.ended_with_closed_backtick = false;
        let at_start = line_start;
        line_start = c == '\n' || (c == '\r' && !posix);
        // Check controls even in comments, here-strings and escaped text.
        if scan && is_invisible(c, word.chars().next_back()) {
            *review = Some(LexIssue::Invisible);
        }
        if comment && !line_start {
            continue;
        }
        comment = false;
        if posix && heredocs.is_active() {
            let inside = sub.is_active() || backtick.is_some();
            let line = heredocs.read_source(&text, (c, end), inside, &mut heredoc_texts);
            disputed.heredocs |= line.disputed;
            if line.closes.is_some() {
                // What a substitution holds may run, even if the heredoc cuts it short.
                sub.flush_unclosed(&mut dq_subs);
                sub.reset();
                dq_subs.extend(backtick.take());
                if !heredocs.is_active()
                    && !dq_subs.is_empty()
                    && let Some(last) = cmds.last_mut()
                {
                    last.double_quoted_subs.append(&mut dq_subs);
                }
                continue;
            }
        }
        if scan && sub.is_active() {
            if !heredocs.is_active() {
                word.push(c);
            }
            sub.push(c, rest, powershell, &mut dq_subs);
            disputed.add(std::mem::take(&mut sub.disputed));
            budget.trailing_line_continuation = sub.trailing_line_continuation;
            if sub.trailing_line_continuation {
                budget.folds.push(source_at);
            }
            if sub.syntax_error {
                review.get_or_insert(LexIssue::Syntax);
            }
            check_nesting(depth + hashtable_depth + sub.depth())?;
            if !sub.is_active() {
                if std::mem::take(&mut in_group) {
                    after_group = end;
                } else {
                    marks.words.push(end);
                }
            }
            continue;
        }
        if scan && !powershell && backtick.is_some() {
            if c == '\\'
                && (matches!(next, Some('\x60' | '$' | '\\'))
                    || (quote == Some('"') && next == Some('"')))
            {
                budget.charge(1)?;
                let esc_ch = chars.next().unwrap();
                if is_invisible(esc_ch, None) {
                    *review = Some(LexIssue::Invisible);
                }
                if !heredocs.is_active() {
                    word.push(c);
                    word.push(esc_ch);
                }
                backtick.as_mut().unwrap().push(esc_ch);
                continue;
            }
            if c == '\x60' {
                dq_subs.push(backtick.take().unwrap());
                if !heredocs.is_active() {
                    word.push(c);
                }
                budget.ended_with_closed_backtick = true;
                continue;
            }
            if !heredocs.is_active() {
                word.push(c);
            }
            backtick.as_mut().unwrap().push(c);
            continue;
        }
        if posix && let Some(active) = &mut heredocs.active {
            if !active.spec.quoted {
                if active.escaped {
                    active.escaped = false;
                    if c == '\n' {
                        budget.trailing_line_continuation = true;
                        budget.folds.push(source_at);
                    }
                    continue;
                }
                if c == '\\' && matches!(next, Some('$' | '\x60' | '\\' | '\n')) {
                    active.escaped = true;
                    continue;
                }
                if c == '$'
                    && let Some(opened) = sub.open_dollar(rest, powershell, false)
                {
                    budget.skip(&mut chars, opened.len() - 1)?;
                    check_nesting(depth + hashtable_depth + sub.depth())?;
                    continue;
                }
                if c == '\x60' {
                    *review = Some(LexIssue::Windows);
                    backtick = Some(String::new());
                    continue;
                }
            }
            continue;
        }
        if escaped {
            // `"\\x41"` still reaches printf as an encoded character.
            if scan && !powershell && c == '\\' && encoded_escape(next, after, &words) {
                *review = Some(LexIssue::Escape);
            }
            word.push(c);
            escaped = false;
            continue;
        }
        if let Some(hq) = here {
            if at_start && c == hq && next == Some('@') {
                here = None;
                quote = None;
                if hashtable_depth > 0 {
                    word.push(c);
                }
                escaped = true;
            } else if hq == '"' && c == '\x60' && next.is_some() {
                if hashtable_depth > 0 {
                    word.push(c);
                }
                escaped = true;
            } else if scan && hq == '"' && c == '$' && next == Some('(') {
                sub.open_paren();
                check_nesting(depth + hashtable_depth + sub.depth())?;
                budget.skip(&mut chars, 1)?;
                word.push_str("$(");
            } else {
                word.push(c);
            }
            continue;
        }
        // Bash reads the brace of `}#` as part of a word.
        if quote.is_none()
            && c == '#'
            && (!started || trim_joined_breaks(&text[..at]).len() == after_group)
            && arith_depths.is_empty()
            && (!scan || powershell || !after_brace(&text[..at]))
        {
            comment = true;
            budget.saw_comment = true;
            continue;
        }
        if scan && powershell && quote.is_none() && c == '<' && next == Some('#') {
            if hashtable_depth == 0 && started {
                let finished = (std::mem::take(&mut word), std::mem::take(&mut word_quoted));
                push_word(finished, (&mut words, &mut quoted), &mut braces, budget)?;
                started = false;
            }
            budget.skip(&mut chars, 1)?;
            if !skip_block_comment(&mut chars, budget, review)? {
                review.get_or_insert(LexIssue::Syntax);
            } else if hashtable_depth > 0 {
                word.push(' ');
            }
            continue;
        }
        if c == '\\' && !powershell && quote != Some('\'') {
            if scan && next == Some('\n') {
                budget.skip(&mut chars, 1)?;
                budget.trailing_line_continuation = true;
                budget.folds.push(text.original(end));
                disputed.heredocs |= quote.is_some() && reading.heredocs.joins_quoted(&mut word);
                continue;
            }
            if scan && quote.is_none() && next.is_some() {
                if encoded_escape(next, after, &words) {
                    *review = Some(LexIssue::Escape);
                }
                word_quoted = true;
                started = true;
                escaped = true;
                continue;
            }
            if match next {
                Some('"' | '\\') => true,
                Some('\'') => quote.is_none(),
                Some('$' | '\x60') => scan,
                _ => false,
            } {
                // Branch and Coach callers keep both backslashes in the word.
                if !scan && next == Some('\\') {
                    word.push(c);
                }
                started = true;
                escaped = true;
                continue;
            }
        }
        if powershell
            && quote.is_none()
            && hashtable_depth == 0
            && word == "@"
            && !is_escaped(text.as_bytes(), at - 1)
            && matches!(c, '\'' | '"')
            && is_here_string_eol(rest)
        {
            here = Some(c);
            started = true;
            word_quoted = true;
            continue;
        }
        if scan {
            if quote == Some('"') && !powershell && c == '\x60' {
                *review = Some(LexIssue::Windows);
                backtick = Some(String::new());
                word.push(c);
                continue;
            }
            if c == '$'
                && (quote == Some('"')
                    || (quote.is_none() && (hashtable_depth == 0 || next != Some('{'))))
                && let Some(opened) = sub.open_dollar(rest, powershell, quote.is_some())
            {
                budget.skip(&mut chars, opened.len() - 1)?;
                check_nesting(depth + hashtable_depth + sub.depth())?;
                started = true;
                word.push_str(opened);
                continue;
            }
            if quote.is_none()
                && !powershell
                && hashtable_depth == 0
                && arith_depths.is_empty()
                && matches!(c, '<' | '>')
                && next == Some('(')
            {
                sub.open_paren();
                budget.skip(&mut chars, 1)?;
                check_nesting(depth + hashtable_depth + sub.depth())?;
                started = true;
                word.push(c);
                word.push('(');
                continue;
            }
            if quote.is_none()
                && !powershell
                && at < subscript_end
                && !matches!(c, '"' | '\'' | '\x60')
            {
                word.push(c);
                continue;
            }
            if quote.is_none() && !powershell && c == '[' && started {
                // A redirect or `time` may come before an assignment. After other words
                // Bash reads these as plain ones too.
                let mut differs = false;
                let len = reading.brackets.subscript_len(
                    &text[..at],
                    (!word_quoted).then_some(word.as_str()),
                    rest,
                    &lookahead,
                    &mut differs,
                );
                disputed.brackets |= differs;
                disputed.plain |= differs
                    && !word.ends_with('$')
                    && !words
                        .iter()
                        .all(|w| is_paren_control_keyword(w) || is_assignment(w));
                if let Some(len) = len {
                    subscript_end = end + len;
                    word.push(c);
                    continue;
                }
            }
            // `<<$"EOF"` ends at `EOF` in Bash and at `$EOF` in other shells.
            if quote.is_none()
                && c == '$'
                && heredoc_expect_delim.is_some()
                && matches!(next, Some('"' | '\''))
            {
                review.get_or_insert(LexIssue::Syntax);
                started = true;
                continue;
            }
            if quote.is_none()
                && hashtable_depth == 0
                && arith_depths.is_empty()
                && c == '('
                && paren_starts_argument(
                    &words,
                    started,
                    &word,
                    empty_paren_ahead(rest),
                    powershell,
                )
            {
                sub.open_paren();
                sub.mark_array(!powershell && word.ends_with('='));
                in_group = !powershell && opens_group(&text[..at], &marks, &lookahead);
                check_nesting(depth + hashtable_depth + sub.depth())?;
                started = true;
                word.push('(');
                continue;
            }
            match c {
                '$' if quote.is_none() && next == Some('\'') => *review = Some(LexIssue::Escape),
                '\\' if encoded_escape(next, after, &words) => *review = Some(LexIssue::Escape),
                '\x60' if quote != Some('\'') => {
                    if !powershell {
                        *review = Some(LexIssue::Windows);
                        backtick = Some(String::new());
                        started = true;
                        word.push(c);
                        continue;
                    }
                    if words.is_empty() && quote.is_none() && started {
                        *review = Some(LexIssue::Windows);
                    }
                    if next.is_some() {
                        // The hashtable body is parsed again, so it keeps its escapes.
                        if hashtable_depth > 0 {
                            word.push(c);
                        } else if quote.is_none()
                            && (next == Some('\n') || (next == Some('\r') && after == Some('\n')))
                        {
                            let len = if next == Some('\r') { 2 } else { 1 };
                            budget.skip(&mut chars, len)?;
                            budget.trailing_line_continuation = true;
                            budget.folds.push(text.original(end + len - 1));
                            continue;
                        } else {
                            // An escaped word is never an operator or a stream number.
                            word_quoted = true;
                        }
                        escaped = true;
                        started = true;
                        continue;
                    }
                }
                _ => {}
            }
        }
        if scan && powershell && hashtable_depth > 0 {
            if let Some(q) = quote {
                if c == q {
                    quote = None;
                }
                word.push(c);
            } else {
                match c {
                    '"' | '\'' if has_unescaped_at(&word) && is_here_string_eol(rest) => {
                        here = Some(c);
                        word.push(c);
                    }
                    '"' | '\'' => {
                        quote = Some(c);
                        word.push(c);
                    }
                    '#' if word.ends_with([' ', '\t', '\n', '\r', ';', '{', '(']) => {
                        comment = true;
                        budget.saw_comment = true;
                    }
                    '{' => {
                        hashtable_depth += 1;
                        check_nesting(depth + hashtable_depth)?;
                        word.push(c);
                    }
                    '}' => {
                        hashtable_depth -= 1;
                        if hashtable_depth == 0
                            && let Some(start) = hashtable_body_start.take()
                        {
                            push_hashtable_expressions(&word[start..], &mut dq_subs);
                        }
                        word.push(c);
                    }
                    _ => word.push(c),
                }
            }
            continue;
        }
        if scan && powershell && quote.is_none() && c == '{' && word.ends_with('@') {
            hashtable_depth = 1;
            check_nesting(depth + hashtable_depth)?;
            word.push(c);
            hashtable_body_start = Some(word.len());
            continue;
        }
        if scan
            && !powershell
            && quote.is_none()
            && !started
            && c == '{'
            && let Some((name, read)) = named_descriptor(chars.clone())
        {
            budget.skip(&mut chars, read)?;
            word = name;
            started = true;
            continue;
        }
        if !powershell
            && quote.is_none()
            && let Some(braces) = &mut braces
            && braces.joins_word(c, next, started, &word, &words)
        {
            started = true;
            word.push(c);
            continue;
        }
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else {
                word.push(c);
            }
        } else if matches!(c, '"' | '\'') {
            started = true;
            quote = Some(c);
            word_quoted = true;
        } else if scan
            && powershell
            && c == '='
            && let Some((target, op)) = powershell_assignment(words.get(assign_base), &word)
        {
            for part in [target, op] {
                if !part.is_empty() {
                    budget.tokens = budget.tokens.checked_sub(1).ok_or(Exhausted)?;
                    quoted.push(false);
                    words.push(part);
                }
            }
            word.clear();
            started = false;
            word_quoted = false;
            assign_base = words.len();
        } else if is_blank(c, posix, powershell)
            || ";|&(){}".contains(c)
            || (!scan && c == '\x60')
            || (scan && matches!(c, '<' | '>'))
        {
            // `2>x` redirects descriptor 2, but `2 >x` passes the argument `2`.
            // In `2>&1>x` the `1` is already the target of `>&`.
            let mut descriptor = String::new();
            if scan
                && started
                && !word_quoted
                && matches!(c, '<' | '>')
                && !braces.as_ref().is_some_and(|b| b.word_has_brace())
                && is_descriptor(&word, powershell)
                && !(quoted.last() == Some(&false) && words.last().is_some_and(|w| is_redirect(w)))
            {
                descriptor = std::mem::take(&mut word);
                started = false;
            }
            if started {
                let (word, word_quoted) =
                    (std::mem::take(&mut word), std::mem::take(&mut word_quoted));
                if let Some(strip_tabs) = heredoc_expect_delim.take()
                    && !heredocs.queue(word.clone(), strip_tabs, word_quoted)
                {
                    review.get_or_insert(LexIssue::Syntax);
                }
                if !powershell && !word_quoted {
                    track_case(&word, &words, &mut case_depth);
                    marks.word(&word, at);
                }
                let finished = (word, word_quoted);
                push_word(finished, (&mut words, &mut quoted), &mut braces, budget)?;
                started = false;
            } else if !c.is_whitespace() && heredoc_expect_delim.take().is_some() {
                review.get_or_insert(LexIssue::Syntax);
            }
            if !c.is_whitespace() {
                budget.tokens = budget.tokens.checked_sub(1).ok_or(Exhausted)?;
                match c {
                    '(' => {
                        let (brackets, other) = (reading.brackets, &mut disputed.brackets);
                        if posix
                            && brackets.arithmetic_command(&text[..at], rest, &lookahead, other)
                        {
                            arith_depths.push(depth);
                        }
                        depth += 1;
                        check_nesting(depth)?;
                    }
                    '{' => {
                        depth += 1;
                        check_nesting(depth)?;
                    }
                    ')' => {
                        if scan && depth == 0 && (powershell || case_depth == 0) {
                            review.get_or_insert(LexIssue::Syntax);
                        }
                        depth = depth.saturating_sub(1);
                        if arith_depths.last() == Some(&depth) {
                            arith_depths.pop();
                        }
                    }
                    '}' => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
            marks.operator(c);
            let op = if scan {
                redirect_op(c, next, after, powershell)
            } else {
                None
            };
            if let Some(op) = op {
                budget.skip(&mut chars, op.len() - 1)?;
                if !powershell && arith_depths.is_empty() && matches!(op, "<<" | "<<-") {
                    heredoc_expect_delim = Some(op == "<<-");
                }
                quoted.push(false);
                words.push(descriptor + op);
            } else if ends_command(c) {
                let sep = separator(c, next, scan, powershell);
                if matches!(sep, " || " | " && ") {
                    budget.skip(&mut chars, 1)?;
                }
                assign_base = 0;
                if let Some(braces) = &mut braces {
                    if powershell
                        && c == '{'
                        && braces.open_block(&mut words, &mut quoted, &mut dq_subs, cmds.len())
                    {
                        continue;
                    }
                    braces.finish_command(&mut words, &mut quoted);
                }
                // In `{1..5};` the command ends at the `;`, not at the brace.
                if words.is_empty()
                    && !matches!(c, '{' | '}')
                    && let Some(last) = cmds.last_mut()
                    && last.separator_after == Some(CLOSE_BRACE)
                {
                    last.separator_after = Some(" ; ");
                }
                if !words.is_empty() {
                    cmds.push(CommandSegment {
                        quoted: std::mem::take(&mut quoted),
                        words: std::mem::take(&mut words),
                        separator_after: Some(sep),
                        double_quoted_subs: std::mem::take(&mut dq_subs),
                    });
                }
                if c == '\n' && posix {
                    heredocs.start_pending(end, reading.heredocs);
                }
                if powershell
                    && c == '}'
                    && let Some(braces) = &mut braces
                {
                    braces.close_block(&mut cmds, &mut words, &mut quoted, &mut dq_subs);
                    assign_base = words.len();
                }
            }
        } else {
            started = true;
            word.push(c);
        }
    }
    if started
        && let Some(strip_tabs) = heredoc_expect_delim.take()
        && !heredocs.queue(word.clone(), strip_tabs, word_quoted)
    {
        review.get_or_insert(LexIssue::Syntax);
    }
    // The last heredoc may end with the text, or be cut short by it.
    let inside = sub.is_active() || backtick.is_some();
    disputed.heredocs |= heredocs.finish(&text, inside, &mut heredoc_texts);
    if disputed.heredocs {
        review.get_or_insert(LexIssue::Syntax);
    }
    let heredoc_unclosed = posix && (heredoc_expect_delim.is_some() || heredocs.has_unclosed());
    if quote.is_some()
        || here.is_some()
        || hashtable_depth > 0
        || sub.is_active()
        || backtick.is_some()
        || heredoc_unclosed
    {
        if let Some(start) = hashtable_body_start.take() {
            push_hashtable_expressions(&word[start..], &mut dq_subs);
        }
        sub.flush_unclosed(&mut dq_subs);
        if let Some(body) = backtick {
            dq_subs.push(body);
        }
        if !scan {
            return Err(LexIssue::Syntax);
        }
        review.get_or_insert(LexIssue::Syntax);
    }
    if started {
        let finished = (word, word_quoted);
        push_word(finished, (&mut words, &mut quoted), &mut braces, budget)?;
    }
    if let Some(braces) = &mut braces {
        braces.finish_command(&mut words, &mut quoted);
    }
    if !words.is_empty() {
        cmds.push(CommandSegment {
            words,
            quoted,
            separator_after: None,
            double_quoted_subs: dq_subs,
        });
    } else if !dq_subs.is_empty()
        && let Some(last) = cmds.last_mut()
    {
        last.double_quoted_subs.append(&mut dq_subs);
    }
    Ok(Lexed {
        cmds,
        heredocs: heredoc_texts,
        disputed,
    })
}
