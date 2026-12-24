//! Reads the `{a}` or `{a[1]}` with which a redirect names its descriptor.

use super::{is_name, unfold, Reader};

impl Reader<'_> {
    /// Reads the `[`, `]`, `<(` or `(` at `from`, which is not in quotes or an expansion.
    pub(super) fn bracket(&mut self, c: char, from: usize) {
        let (text, end) = (self.text, self.at);
        let top = self.top();
        if top.start || top.words.test() {
            return;
        }
        top.subscript = match (c, top.subscript) {
            ('[', None) => {
                let word = unfold(&text[top.word..from]);
                let named = word.strip_prefix('{').is_some_and(is_name);
                Some((usize::from(named), 0))
            }
            ('[', Some((open, _))) if open > 0 => Some((open + 1, 0)),
            (']', Some((open, _))) if open > 0 => Some((open - 1, end)),
            (_, subscript) => subscript,
        };
        // Bash counts the brackets in `<(...)` and `@(...)`, too.
        let open = top.subscript.is_some_and(|(open, _)| open > 0);
        self.sure &= !open || "[]".contains(c);
    }

    /// Writes the word before the redirect at `from` as `{_}` or `{_[...]}` if it names the
    /// descriptor. No other word starts with a plain `{`. Only its form matters, and the
    /// commands in its subscript, which run.
    pub(super) fn descriptor(&mut self, from: usize) {
        let (text, bash) = (self.text, self.rules.bash);
        let top = self.top();
        let word = &text[top.word..from];
        if top.start || top.words.test() {
            return;
        }
        // It stays as it is, but it is no word of the command.
        if word.bytes().all(|c| c.is_ascii_digit()) && (bash || word.len() == 1) {
            top.start = true;
            return;
        }
        if !bash || !word.starts_with('{') {
            return;
        }
        let (out, start) = (top.out, top.word);
        let subscript = match top.subscript {
            Some((0, end)) if end > 0 && unfold(&text[end..from]) == "}" => {
                let open = word.find('[').unwrap_or(0);
                &word[open + 1..end - 1 - start]
            }
            None => "",
            _ => return,
        };
        let name = unfold(word);
        let name = name
            .strip_prefix('{')
            .and_then(|name| name.strip_suffix('}'));
        if subscript.is_empty() && !name.is_some_and(is_name) {
            return;
        }
        // The word is read again, once for each word that it stands in.
        let Some(steps) = self.steps.checked_sub(subscript.len()) else {
            (self.steps, self.sure) = (0, false);
            return;
        };
        self.steps = steps;
        self.top().start = true;
        if self.raw.is_some() {
            return;
        }
        self.out.truncate(out);
        self.put_text("{_", |_| false);
        if !subscript.is_empty() {
            self.put_text("[", |_| false);
            self.put_raw(subscript);
            self.put_text("]", |_| false);
        }
        self.put_text("}", |_| false);
    }
}
