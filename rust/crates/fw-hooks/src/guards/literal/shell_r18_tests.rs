//! Eighteenth review round: comments after groups in `[[ ... ]]`, keywords that need no
//! separator before them, and the quotes that the guard for branches reads.
use super::r11::all_denied;
use super::r17::pushes;
use super::r4::allows;

#[test]
fn r18_comments_and_a_divided_esac() {
    all_denied(
        "Bash",
        &[
            "echo \"$([[ (a)# )\n ]]; {})\"",
            "echo \"$([[ ((a)# )\n )# )\n ]]; {})\"",
            "echo \"$( [[ a || case x in x) :;; es\\\nac; {} )\"",
        ],
    );
}

#[test]
fn r18_keywords_after_compound_commands() {
    let commands = [
        "if false; then [[ a ]] else {}; fi",
        "if false; then [[ a ]] elif {}; then :; fi",
        "if true; then for x do {}; done; fi",
        "for x do for y do {}; done; done",
        "if if true; then true; fi then {}; fi",
        "if case x in x) :;; esac then {}; fi",
    ];
    all_denied("Bash", &commands);
    for command in commands {
        let push = command.replace("{}", "git push origin main");
        assert_eq!(pushes(&push), "deny", "{push}");
        let push = command.replace("{}", "git push origin topic");
        assert_eq!(pushes(&push), "allow", "{push}");
    }
    all_denied("Bash", &["if [[ a || b ]] then {}; fi"]);
    assert_ne!(
        pushes("if [[ a || b ]] then git push origin main; fi"),
        "allow"
    );
    allows(
        "Bash",
        &[
            "if false; then [[ a ]] else echo ok; fi",
            "for x do for y do echo ok; done; done",
            "echo fi then do",
        ],
    );
}

#[test]
fn r18_groups_within_a_command() {
    let commands = [
        "[[ (a)# '\n ]]; {}\n# '",
        "[[ !(a)# '\n ]]; {} # '",
        "time (true)# '\n{} # '",
        "if [[ a ]] then if (true) then {}; fi; fi",
        "if true; then case x in (x) {};; esac; fi",
        "time -p case x in (x) {};; esac",
    ];
    all_denied("Bash", &commands);
    for command in commands {
        let push = command.replace("{}", "git push origin main");
        assert_eq!(pushes(&push), "deny", "{push}");
    }
    allows(
        "Bash",
        &[
            "[[ (a)# it's\n ]]; echo ok",
            "if true; then case x in (x) echo ok;; esac; fi",
        ],
    );
}

#[test]
fn r18_quotes_hide_no_push() {
    for push in [
        "echo $'a\\'' && {} && echo \\'",
        "echo $'a\\\\' && {} && echo \\'",
        "echo $'\\\\\\'' && {} && echo \\'",
        "echo \"$'a\" && {}; echo '\"'",
        "echo '$'a; {}; echo '$'",
        "echo $$'a\\' && {} && echo ''",
        "echo \\$'a\\' && {} && echo ''",
        "echo $\"a\\\"\" && {}",
        "echo a # '\n{}\n# '",
        "echo a;# \"\n{}\n# \"",
        "echo a#'b' ; {}",
        "bash -c \"$'e'cho a; {}\"",
        "eval $'{}'",
    ] {
        for (command, decision) in [
            ("git push origin main", "deny"),
            ("git push origin topic", "allow"),
        ] {
            let text = push.replace("{}", command);
            assert_eq!(pushes(&text), decision, "{text:?}");
        }
    }
    for push in [
        "bash -c $'echo \\'a\\'; git push origin main'",
        "bash -c $'git push origin \\'main\\''",
        "bash -c $'g\\x69t push origin main'",
        "git push origin $'\\u006dain'",
        "git push origin $'main\\0x'",
        "echo $'a\\'b\"' && git push origin main && echo '\"'",
        "git push origin m$'a'\"i\"\\n",
    ] {
        assert_eq!(pushes(push), "deny", "{push:?}");
    }
    // Nothing ends the quote, so the text has no reading in Bash.
    assert_eq!(pushes("echo $'a\\'; git push origin main"), "deny");
    assert_ne!(pushes("git push origin main; echo $'a"), "allow");
    // Other shells end the quote at `\'`, so a harmless text can be unclear.
    assert_eq!(
        pushes("git commit -m $'it\\'s git push origin main'"),
        "unclear"
    );
}

#[test]
fn r18_quotes_in_heredocs_hide_no_push() {
    for push in [
        "cat <<E\n'\nE\n{}\ncat <<E\n'\nE",
        "cat <<-'E'\n\"\n\tE\n{}\ncat <<E\n\"\nE",
        "cat <<\\E\n'\nE\n{}\ncat <<E\n'\nE",
        "cat <<$'E'\n'\nE\n{}\ncat <<E\n'\nE",
        "cat <<A <<\"B C\"\n'\nA\n'\"\nB C\n{}\ncat <<E\n'\nE",
        "echo $((1<<2))\necho $'a\\'' && {} && echo \\'\n2))",
        "cat <<< a\n{}",
        "bash <<E\n{}\nE",
    ] {
        let text = push.replace("{}", "git push origin main");
        assert_eq!(pushes(&text), "deny", "{text:?}");
    }
    // The shift is no heredoc, so the quotes around the branch still count.
    let push = ": $((1<<2))\necho $'a\\'' && git push origin 'main' && echo \\'";
    assert_eq!(pushes(push), "deny");
}

#[test]
fn r18_every_reading_is_checked() {
    assert_eq!(pushes("echo \"C:\\\\\n\"; git push origin $'main'"), "deny");
    assert_eq!(pushes("echo \"C:\\\n\"; git push origin $'main'"), "deny");
    // Only the text as written can be read, so its branch is the one that counts.
    for (branch, decision) in [("main", "deny"), ("topic", "allow")] {
        let text = format!("bash -c 'echo \"C:\\\n\"; git switch {branch}'; git commit -m x");
        assert_eq!(pushes(&text), decision, "{text:?}");
    }
}
