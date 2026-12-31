//! Nineteenth review round: escapes, expansions, shifts and heredocs that the guard for
//! branches reads, and comments after negated groups and arrays.
use super::r11::all_denied;
use super::r17::pushes;
use super::r4::allows;
use std::time::{Duration, Instant};

/// A push to `main` in place of `{}` is denied, and one to `topic` is allowed.
pub(super) fn hides_no_push(texts: &[&str]) {
    for text in texts {
        for (command, decision) in [
            ("git push origin main", "deny"),
            ("git push origin 'main'", "deny"),
            ("git push origin topic", "allow"),
        ] {
            let text = text.replace("{}", command);
            assert_eq!(pushes(&text), decision, "{text:?}");
        }
    }
}

/// Like [`hides_no_push`], but the text as another shell reads it has an open quote, so a
/// push to `topic` needs a review.
fn hides_no_push_from_review(texts: &[&str]) {
    for text in texts {
        for command in ["git push origin main", "git push origin 'main'"] {
            let text = text.replace("{}", command);
            assert_eq!(pushes(&text), "deny", "{text:?}");
        }
        let text = text.replace("{}", "git push origin topic");
        assert_eq!(pushes(&text), "unclear", "{text:?}");
    }
}

#[test]
fn r19_escapes() {
    for push in [
        "git push origin $'\\x{6d}ain'",
        "git push origin $'\\x{16d}ain'",
        "git push origin ma$'\\x{69'n",
        "git push origin $'main\\x{}x'",
        "bash -c $'g\\x{69}t push origin main'",
        "bash -c \"g$'\\x69't push origin main\"",
        "bash -c \"g$'\\151't push origin main\"",
        "bash -c \"$'gi\\0x't push origin main\"",
    ] {
        assert_eq!(pushes(push), "deny", "{push:?}");
    }
    assert_eq!(pushes("git push origin $'\\x{74}opic'"), "allow");
    hides_no_push(&[
        "echo $'\\c\\\\' && echo $'a\\'' && {} && echo \\'",
        "echo $'\\c' && {} && echo \\'",
        "echo $'\\c\\'' && {} && echo \\'",
    ]);
}

#[test]
fn r19_expansions_within_quotes() {
    hides_no_push(&[
        "echo \"$(echo '\"')\" && echo $'a\\'' && {} && echo \\'",
        "echo \"`echo '\"'`\" && echo $'a\\'' && {} && echo \\'",
        "echo \"$(echo \"$(echo '\"')\")\"; {}; echo '\"'",
        "echo \"${x:-\"'\"}\"; {}; echo \"${x:-\"'\"}\"",
        "echo \"${x:-it's}\"; {}; echo \\'",
    ]);
    hides_no_push_from_review(&[
        "echo \"${x#'\"'}\"; {}; echo '\"'",
        "echo \"$(echo a # )\"\n)\"; {}; echo '\"'",
        "echo \"$(case x in x) echo '\"';; esac)\"; {}; echo '\"'",
        "echo \"$(echo $'a\\'\"')\"; {}; echo '\"'",
    ]);
    for text in [
        "git commit -m \"$(cat <<'EOF'\nfix: it's \"ok\" :)\n\nEOF\n)\"",
        "git commit -m \"$(date)\"",
        "git commit -m \"a`nb\" -m \"c`nd\"",
        "git commit -m \"a`nb\"",
        "git commit -m \"${m:-it's}\"",
        "git log --format=\"$(echo '%h')\" | awk '{print \"x\"}'",
    ] {
        assert_eq!(pushes(text), "allow", "{text:?}");
    }
}

#[test]
fn r19_comments_and_words() {
    hides_no_push(&[
        "echo `# '`; {}; echo `# '`",
        "echo ${x/ #/a}; {}",
        "a=(b)# '\n'; {} # '",
        "echo $(a)# '\n'; {} # '",
        "[[ a =~ (#) ]]; {}",
        "[[ a =~ b|(#) ]]; {}",
        "[[ a == @(#|b) ]]; {}",
        "[[ !(a)# '\n ]]; {} # '",
        "f()# '\n{ {}; } # '\nf",
        "echo a}b; {}",
    ]);
    // Bash goes on after the mistake.
    assert_eq!(pushes("echo `'`; git push origin main; echo `'`"), "deny");
    // The name of the remote has a brace.
    assert_eq!(pushes("git push a}b main"), "deny");
}

#[test]
fn r19_shifts_are_no_heredocs() {
    hides_no_push(&[
        ": $((1<<2))\ncat <<E\n'\nE\n{}\n# '",
        "((x=1<<2))\ncat <<E\n'\nE\n{}\n# '",
        ": $[1<<2]\ncat <<E\n'\nE\n{}\n# '",
        ": $(( (1<<2) # a\n))\n{}",
        "for ((i=1<<2;i<4;i++)); do :; done\n{}",
        // Two groups, so this is a heredoc.
        "((cat <<E\n'\nE\n) )\n{}\n# '",
        "echo $((cat <<E\n'\nE\n) )\n{}\n# '",
    ]);
}

#[test]
fn r19_heredocs() {
    hides_no_push(&[
        "cat <<$'E\\''\n'\nE'\n{}\n# '",
        "(cat <<E)\n'\nE\n{}\n# '",
        "echo $(cat <<E\n'\nE\n)\n{}\n# '",
        "cat <<'E' # '\na\\\nE\n{}\n# '",
        "bash <<F\n{}\nF",
        "cat <<E\n'\nE\nbash <<F\n{}\nF\ncat <<E\n'\nE",
    ]);
    hides_no_push_from_review(&[
        "cat <<E\n'\nE\nbash <<'F' # '\n{}\nF\ncat <<E\n'\nE",
        "cat <<E\r\n'\r\nE\r\n{}\r\ncat <<E\r\n'\r\nE",
    ]);
    for push in [
        "cat <<E\n'\nE\nbash <<F\ngit push origin \"main\"\nF\ncat <<E\n'\nE",
        "cat <<E\n'\nE\nbash <<F\ngit push origin ma\\\nin\nF\ncat <<E\n'\nE",
        "cat <<E\n'\nE\r\ngit push origin main\ncat <<E\n'\nE",
    ] {
        assert_eq!(pushes(push), "deny", "{push:?}");
    }
    // Not every shell ends these heredocs at the same line, or at all.
    for text in [
        "cat <<E\na\nE\r\ngit status",
        "cat <<E\ngit status",
        "bash <<E\necho '\nE\ngit status",
    ] {
        assert_eq!(pushes(text), "unclear", "{text:?}");
    }
}

#[test]
fn r19_a_protected_branch_counts_in_every_reading() {
    for text in [
        "bash -c 'echo $((1<<2))\ngit switch \"{}\"'; git commit -m x",
        "bash -c 'cat <<E\n\"\nE\ngit switch \"{}\" # \"'; git commit -m x",
    ] {
        assert_eq!(pushes(&text.replace("{}", "main")), "deny", "{text:?}");
        assert_eq!(pushes(&text.replace("{}", "topic")), "allow", "{text:?}");
    }
}

#[test]
fn r19_comments_after_negated_groups_and_arrays() {
    let commands = [
        "time -p !(true)# '\n{}\n# '",
        "time -- !(true)# '\n{}\n# '",
        "time -p -- ! !(true)# '\n{}\n# '",
        "{ !(true)# '\n{}\n# '\n}",
        "echo \"$( a=(b)# )\"; {}; : \"\n)\"",
        "echo \"$( a+=(b)# )\"; {}; : \"\n)\"",
    ];
    all_denied("Bash", &commands);
    for command in commands {
        let push = command.replace("{}", "git push origin main");
        assert_eq!(pushes(&push), "deny", "{push:?}");
    }
    allows(
        "Bash",
        &[
            "time -p !(true)# it's\necho ok",
            "{ !(true)# it's\necho ok\n}",
            "echo \"$( a=(b); echo ok )\"",
        ],
    );
}

#[test]
fn r19_quotes_take_linear_time() {
    for unit in [
        "((",
        "$((",
        "$(( ) ",
        "\"$(",
        "\"${x:-",
        "`",
        "`a` ",
        "<<E ",
        "cat <<E\nE\n",
        "cat <<E\n",
        "$'\\x{",
        "$[",
        "@(",
        "case x in x) ",
        "{ ",
        "\"$((\"",
        "[[ a =~ (",
    ] {
        let began = Instant::now();
        let text = format!("git status\n{}\n", unit.repeat(16 * 1024 / unit.len()));
        pushes(&text);
        let elapsed = began.elapsed();
        assert!(elapsed < Duration::from_secs(20), "{unit:?}: {elapsed:?}");
    }
}
