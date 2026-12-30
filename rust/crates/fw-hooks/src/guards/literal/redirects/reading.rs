//! The ways in which shells read a text.

use crate::guards::literal::keywords::Syntax;

/// How to read a text.
#[derive(Clone, Copy, PartialEq)]
pub(in crate::guards) enum Reading {
    /// As Bash does, once `requote` wrote it.
    Bash,
    /// As Dash does, once `requote` wrote it.
    Dash,
    /// As it was typed, with quotes that nest nothing. `powershell::commands` writes what
    /// PowerShell runs, so this one only finds more.
    Typed,
}

impl Reading {
    /// The first reading that does the same as this one for `text`.
    pub(in crate::guards) fn simplest(self, text: &str) -> Self {
        let digits = |pair: &[u8]| pair.iter().all(u8::is_ascii_digit);
        if !text.contains(['<', '>']) {
            Self::Bash
        } else if self == Self::Typed && text.contains(['(', '`']) {
            self
        } else if self != Self::Bash
            && (text.contains(['[', '{', '`'])
                || text.contains("$(")
                || text.as_bytes().windows(2).any(digits))
        {
            Self::Dash
        } else {
            Self::Bash
        }
    }

    /// Whether a redirect takes `word` as its descriptor, as in `2>a` and `{name}>a`. A
    /// word with quotes is an argument.
    pub(super) fn takes_descriptor(self, word: &str) -> bool {
        let digits = !word.is_empty() && word.bytes().all(|c| c.is_ascii_digit());
        if self != Self::Bash {
            return digits && word.len() == 1;
        }
        // `requote` writes them so, and no other word starts with a plain `{`.
        let named = word == "{_}" || (word.starts_with("{_['") && word.ends_with("']}"));
        named || (digits && word.parse::<i32>().is_ok())
    }

    pub(super) fn shell(self) -> Syntax {
        match self {
            Self::Bash => Syntax::Bash,
            Self::Dash => Syntax::Dash,
            Self::Typed => Syntax::PowerShell,
        }
    }
}
