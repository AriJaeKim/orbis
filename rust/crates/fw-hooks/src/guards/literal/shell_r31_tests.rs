//! Thirty-first review round: places where the PowerShell reader took too much for a `--%` that
//! hides the rest of its line, or too little. Also covers what may push in a text that it cannot
//! read, and in the input of a shell.
use super::r17::pushes;
use crate::guards::literal::protected_branches::evaluate;
use serde_json::json;

/// What stands at the end of a line that must not be hidden.
const PUSH: &str = "git push, origin, main";

/// Each text acts on `main`, and with `topic` in its place nothing in it is denied.
fn denies_main(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "deny", "{text:?}");
        let text = text.replace("main", "topic");
        assert_ne!(pushes(&text), "deny", "{text:?}");
    }
}

/// Reads `text` in a block that PowerShell ends in the same line, so that the push after it
/// runs. With a `--%` that stops to parse, the strings after it would hide that push.
fn denies_after(text: &str) {
    for push in [PUSH, "git 2>$null push, origin, main"] {
        denies_main(&[&format!(
            "$f = {{ {text} }}; $a = '\n'; {push}; $b = '\n}} # '"
        )]);
    }
}

fn asks(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "unclear", "{text:?}");
    }
}

fn allows(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "allow", "{text:?}");
    }
}

#[test]
fn r31_a_command_may_have_the_name_of_a_parameter() {
    denies_main(&[
        "$f = { -a: --% }\n}; git push, origin, main",
        "$f = { -a: --% }\n}; git 2>$null push, origin, main",
        "$f = { & -a: --% }\n}; git push, origin, main",
        "$f = { echo >-a: --% }\n}; git push, origin, main",
        "$f = { echo -b:-a: --% }\n}; git push, origin, main",
    ]);
    // After the name of the command, it needs a value.
    denies_main(&["echo -a: --%; git push, origin, main"]);
}

#[test]
fn r31_an_unreadable_text_asks_whatever_stands_before_the_verb() {
    for redirect in [
        "2>$null", "2>&1", "*>&1", "1>&2", ">x", "> x", "2>x", "2> x", "2>>x", "6>>'a b'",
        "3>a 4>b", ">$(1)",
    ] {
        asks(&[
            &format!("}} git {redirect} push, origin, main"),
            &format!("}} git -C x {redirect} push, origin, main"),
            &format!("}} git -C {redirect} x push, origin, main"),
            &format!("}} git push, {redirect} origin, main"),
            &format!("}} git push, origin, main {redirect}"),
        ]);
    }
    for verb in [
        "$x",
        "@x",
        "$(1)",
        "(1)",
        "$x.a",
        "${x}",
        "@(1)",
        "$env:V",
        "\"$x\"",
        "p$x",
        "@('push')",
        // Git gets a block as the text in it.
        "{push}",
        "{$x}",
    ] {
        asks(&[
            &format!("}} git {verb}, origin, main"),
            &format!("}} git -C x {verb}, origin, main"),
            &format!("}} git -C {verb} push, origin, main"),
        ]);
    }
    // A backtick is no escape in single quotes.
    for dir in [
        "'a b`'",
        "'a`'",
        "'a''b`'",
        "\u{2018}a b`\u{2019}",
        "\"a`\"b\"",
    ] {
        asks(&[&format!("}} git -C {dir} push, origin, main")]);
    }
}

#[test]
fn r31_a_push_in_quotes_is_no_push_without_a_branch() {
    for action in ["deny", "ask", "allow"] {
        let opts = json!({"branches": ["main"], "unqualified_push": action, "message": ""});
        let verdict = |text: &str| evaluate(text, &opts).map(|found| found.contains("unqualified"));
        for text in [
            "case $x in a) echo \"git push\";; esac",
            "case $x in a) echo 'git push';; esac",
            "case $x in a) git log -1;; esac # git push",
        ] {
            assert!(matches!(verdict(text), Ok(false)), "{action} {text:?}");
        }
        let text = "case $x in a) git push;; esac";
        assert_eq!(verdict(text).ok(), Some(action != "allow"), "{text:?}");
    }
}

#[test]
fn r31_everyday_bash_stays_allowed() {
    allows(&[
        "case $x in a) git status 2>&1;; esac",
        "case $x in a) git log $y;; esac",
        "case $x in a) git -C $d status;; esac",
        "case $x in a) git push origin topic 2>&1 | tail -3;; esac",
        "case $x in a) git -C \"$(pwd)\" diff main;; esac",
        "git push origin topic <<< '} git push, origin, main'",
        "cat <<< '} git push, origin, main'",
        "case $x in a) git {b[$i]}>x status;; esac",
        "case $x in a) git >$(case x in x) (echo 1);; esac) status;; esac",
        "grep -- '--%' -r .; git status",
    ]);
}

#[test]
fn r31_a_backtick_at_the_line_end_stops_no_parsing() {
    for word in ["--%", "--`%", "-`-%"] {
        for end in ["\n", "\r", "\r\n"] {
            denies_main(&[
                &format!("echo a {word}`{end}; git push, origin, main"),
                &format!("echo {word}`{end};git push, origin, main"),
                &format!("$f = {{ echo {word}`{end} }}; git push, origin, main"),
            ]);
        }
    }
    denies_main(&[
        "echo --`\n%; git push, origin, main",
        "echo -`\n-%; git push, origin, main",
    ]);
    for word in ["--%", "--`%"] {
        for call in ["", "& ", ". "] {
            let text = format!("{call}{word}`\r; git push, origin, main");
            assert_ne!(pushes(&text), "allow", "{text:?}");
        }
    }
}

#[test]
fn r31_a_redirect_is_no_label() {
    for word in ["break", "continue"] {
        for stream in 1..=6 {
            for sign in [">", ">>"] {
                denies_after(&format!("{word} {stream}{sign}--%"));
            }
        }
    }
}

#[test]
fn r31_a_break_may_assign() {
    for sign in ["+=", "-=", "*=", "/=", "%=", "="] {
        for word in ["break", "continue"] {
            denies_main(&[
                &format!("{word} $x{sign}git push, origin, main"),
                &format!("{word} $x{sign} git push, origin, main"),
            ]);
        }
    }
}

#[test]
fn r31_a_clean_block_may_stand_in_the_next_line() {
    // Only newer versions take `clean` for a keyword, so this is worth a question.
    for push in [PUSH, "git 2>$null push, origin, main"] {
        for block in [
            "clean",
            "Clean",
            "clean { 1 } end",
            "clean { 1 }\nend",
            "clean { 1 }\n\nprocess",
            "clean\n{ 1 }\nend",
            "begin { 1 }\nclean",
            "clean #c",
        ] {
            for end in ["\n", "\r\n", "\r", "\n\n", "\n#c\n"] {
                asks(&[
                    &format!("$f = {{ {block}{end}{{ param (1) $x --% }}; $a = '\n}} }}; {push}; $b = '\n}} # '"),
                    &format!("$f = {{ {block}{end}{{ param (1) $x --% }}\n}} }}; {push}"),
                ]);
            }
        }
    }
}

#[test]
fn r31_an_unclear_input_hides_no_push_of_its_command() {
    denies_main(&[
        "sh; git push origin main <<< '} git push, origin, main'",
        "git push origin main <<< '} git push, origin, main'; sh",
        "git push origin main <<< '} git push, origin, main' | sh",
        "sh; git push origin main <<< 'a' <<< '} git push, origin, main'",
        "sh; cat <<< '} git push, origin, main' <<< 'git push origin main'",
    ]);
    asks(&["sh <<< '} git push, origin, main'"]);
}

#[test]
fn r31_a_stop_in_quotes_hides_no_push() {
    let hidden = [
        "<#\ngit push, origin, main\n#>",
        "'\ngit push, origin, main\n# '",
    ];
    for hidden in hidden {
        // This is the name of a command, or an argument with a parameter after it.
        for stop in [
            "'--%'",
            "\"--%\"",
            "\"-`-%\"",
            "\u{2018}--%\u{2019}",
            "@'\n--%\n'@",
        ] {
            asks(&[
                &format!("& {stop} {hidden}"),
                &format!(". {stop} a {hidden}"),
                &format!("& 2>&1 {stop} -a {hidden}"),
                &format!("& {stop}.x {hidden}"),
                &format!("echo {stop} -a {hidden}"),
                &format!("echo {stop} \u{2013}a b {hidden}"),
                &format!("& >x {stop} -a: {hidden}"),
            ]);
        }
    }
    // Any other one is an argument like all others.
    denies_main(&[
        "echo '--%'; git push, origin, main",
        "echo -a '--%' b; git push, origin, main",
        "$x = '--%'; git push, origin, main",
        "git push, origin, main; & '--%'",
        "git push, origin, main; echo '--%' -a <#\n#>",
    ]);
    allows(&["& '--%' a; git status", "rg '--%' -n -g '*.rs'"]);
}
