//! Twenty-fifth review round: `case` and heredocs within a `$(...)` end where the shell ends
//! them, and a descriptor's subscript hides no quoted command.
use super::r17::pushes;
use std::time::{Duration, Instant};

/// Each text acts on `main`, and with `topic` in its place it is allowed.
fn denies_main(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "deny", "{text:?}");
        let text = text.replace("main", "topic");
        assert_eq!(pushes(&text), "allow", "{text:?}");
    }
}

fn denies(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "deny", "{text:?}");
    }
}

fn all_allowed(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "allow", "{text:?}");
    }
}

#[test]
fn r25_a_parenthesis_may_follow_esac() {
    denies_main(&[
        "git >$(case x in x) echo 1;; esac) push origin main",
        "git >$(case x in (x) echo 1;; esac) push origin main",
        "git >$(case x in x|y) echo 1;;esac) push origin main",
        "git >$(case x in $(echo x)) echo 1;; esac) push origin main",
        "git >$(case x in # c )\n x) echo 1;; esac) push origin main",
        "git >$(case x in x) { echo 1; };; *) :;; esac | cat) push origin main",
        "git >$(f() case x in x) echo 1;; esac; f) push origin main",
        "git >$(case x in x) cat <<E;; esac\n)\nE\n) push origin main",
        "git >$(case x in x) echo 1; esac) push origin main",
        "git >$(case x in x) echo 1\nesac) push origin main",
        "git >/dev/null$(case x in esac) push origin main",
        "git >/dev/null$(case x in\nesac) push origin main",
        "git >$(case x in x) case y in y) echo 1;; esac;; esac) push origin main",
        "git >$(case x in x) case y in y) echo 1;; esac esac) push origin main",
        "git >$(case x in x) (echo 1);; esac) push origin main",
        "git >$(case $(echo x) in x) echo 1;; esac) push origin main",
        "declare -A a; git {a[$(case x in x) echo 1;; esac)\"$(git push origin main)\"]}>/dev/null status",
    ]);
    all_allowed(&[
        "git >$(case x in x) echo 1;; esac) log main",
        "git >$(case x in x) echo 1;; esac) status; echo push origin main",
    ]);
}

#[test]
fn r25_patterns_may_look_like_keywords() {
    denies(&[
        "git >$(case case in case) echo 1;; esac) push origin main",
        "git >$(case if in if) echo 1;; esac) push origin main",
        "git >$(case esac in a|esac) echo 1;; esac) push origin main",
        "git >$(case case in a|case) echo 1;; esac) push origin main",
        "git >$(case case in a) :;; case) echo 1;; esac) push origin main",
        "git >$(case esac in (esac) echo 1;; esac) push origin main",
        "git >$(case esac in (a|esac) echo 1;; esac) push origin main",
        "git >$(case esac in a) :;; (esac) echo 1;; esac) push origin main",
        "git >$(for case in x; do echo 1; done) push origin main",
        "git >$(case in in in) echo 1;; esac) push origin main",
        "git >$(function if { echo 1; }; echo 1) push origin main",
        "git >$(coproc case x in x) echo 1;; esac; echo 1) push origin main",
    ]);
}

#[test]
fn r25_heredocs_in_file_names_end_at_their_line() {
    denies_main(&[
        "git >$(cat <<E\n)\nE\n) push origin main",
        "git >$(cat <<'E'\n)\nE\n) push origin main",
        "git >$(cat <<E\n(\nE\n) push origin main",
        "git >$(cat <<'E'\n(\nE\n) push origin main",
        "git >$(cat <<E\n:)\nE\n) push origin main",
        "git >$(cat <<'E'\na[\nE\n) push origin main",
        "git >/dev/null$(cat >/dev/null <<'E'\ncase x in\nE\n) push origin main",
        "git >$(cat <<-E\n\t)\n\tE\n) push origin main",
        "git >$(cat <<E <<F\n)\nE\n)\nF\n) push origin main",
        "git >$({ cat <<E; }\n)\nE\n) push origin main",
        "git >$(cat <<\"E F\"\n)\nE F\n) push origin main",
        "git >$(cat <<E|cat\n)\nE\n) push origin main",
        "git >\"$(cat <<E\n)\nE\n)\" push origin main",
        "git >$(echo $(cat <<E\n)\nE\n)) push origin main",
        "git >x$(echo 1\n) <<E push origin main\n)\nE",
        "git >$(cat <<'case'\n)\ncase\n) push origin main",
        "git >$(bash <<'E'\ncat <<'F'\n)\nF\nE\n) push origin main",
        "bash <<'E'\ngit >$(cat <<'F'\n)\nF\n) push origin main\nE",
        "declare -A a; git {a[$(cat <<E\n)\nE\n)\"$(git push origin main)\"]}>/dev/null status",
    ]);
    denies(&["bash <<'E'\ngit push origin main\n)\nE"]);
    all_allowed(&[
        "git >$(cat <<E\n)\nE\n) log main",
        "cat <<E\n) git\nE\ngit status",
        "cat <<'E' >notes.txt\n1) push origin main (soon)\nE\ngit status",
    ]);
}

#[test]
fn r25_unusual_heredocs_are_not_allowed() {
    for text in [
        "git >$(cat <<'E'\n`\nE\n) push origin main",
        "git >$(cat <<'E'\n>`\nE\n) push origin main",
        "git >$(cat <<'E'\n>$(\nE\n) push origin main",
        "git >$(cat <<'E'\n>${a\nE\n) push origin main",
        "git >$(cat <<'('\n)\n(\n) push origin main",
        "git >$(cat <<\\'\n)\n'\n) push origin main",
        "git >/dev/null$(cat >/dev/null <<'E'\n'E'\n)\nE\n) push origin main",
        "git >/dev/null$(cat >/dev/null <<'E'\nE\\\n\n)\nE\n) push origin main",
        "git >/dev/null$(cat >/dev/null <<E\n\\\nE\n) push origin main\nE\n)",
        "git >/dev/null$(cat >/dev/null <<E\nfoo\\\nE\n)\nE\n) push origin main",
        "cat <<E\nfoo\\\nE\n'\nE\ngit push origin main\n#'",
        "cat <<E\nfoo\\\nE\n: '\nE\ngit push origin main\n#'",
        "cat <<E\n\\\nE\ngit push origin main\nE",
        // Bash ends these at the `E` before the backslash, and Dash does not.
        "git >/dev/null$(cat >/dev/null <<E\nE\\\n\n) push origin main\nE\n)",
        "git >/dev/null$(cat >/dev/null <<E\nE\\\n\n)\nE\n) push origin main",
    ] {
        assert_ne!(pushes(text), "allow", "{text:?}");
    }
}

#[test]
fn r25_subscripts_hide_no_quoted_command() {
    denies_main(&[
        "git {a[$(echo \"$(git push origin main)\")]}>x status",
        "git {a[$(echo \"`git push origin main`\")]}>x status",
        "git {a[`echo \"$(git push origin main)\"`]}>x status",
        "git {a['$(git push origin main)']}>x status",
    ]);
}

#[test]
fn r25_nested_texts_take_linear_time() {
    let mut texts: Vec<String> = [
        "git >$(cat <<E\n)\n",
        "cat <<E\n)\nE\n",
        "git >$(case x in x) echo 1;; esac) a\n",
        "cat <<E <<F\n",
        "case a in (a|esac) ",
    ]
    .iter()
    .map(|unit| unit.repeat(16 * 1024 / unit.len()))
    .collect();
    let nested = (0..300).map(|n| format!("bash <<'E{n}'\ngit >$(cat <<F\n"));
    let ends = (0..300).rev().map(|n| format!("F\n) a\nE{n}\n"));
    texts.push(nested.chain(ends).collect());
    for (open, close) in [
        ("{a[$(echo \"$(", ")\")]}>b"),
        (">$(cat <<E\n", "\nE\n)"),
        ("{a['$(", ")']}>b"),
    ] {
        let depth = 16 * 1024 / (open.len() + close.len());
        texts.push(open.repeat(depth) + &close.repeat(depth));
    }
    for text in texts {
        let began = Instant::now();
        pushes(&format!("git status\n{text}\n"));
        let elapsed = began.elapsed();
        let start = &text[..24];
        assert!(elapsed < Duration::from_secs(20), "{start:?}: {elapsed:?}");
    }
}
