//! Twenty-first review round: the order of commands in redirects, quoted `<<<`, here-strings
//! for groups, substitutions within quotes, and names of Git on two lines.
use super::r17::pushes;
use super::r4::allows;
use std::time::{Duration, Instant};

/// Each text acts on `main`, and with `topic` in its place it is allowed.
fn denies_main(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "deny", "{text:?}");
        let text = text.replace("main", "topic");
        assert_eq!(pushes(&text), "allow", "{text:?}");
    }
}

fn all_allowed(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "allow", "{text:?}");
    }
}

#[test]
fn r21_commands_in_redirects_run_first() {
    denies_main(&[
        "cat < <(git checkout main); git commit -m x",
        "echo x > $(git checkout main; echo a)\ngit commit -m x",
        "echo x > `git checkout main; echo a`; git commit -m x",
        "echo x > \"$(git checkout main; echo a)\"; git commit -m x",
        "echo x > \"`git checkout main; echo a`\"; git commit -m x",
        "echo x > a$(git checkout main) && git commit -m x",
        "echo x > ${a:-$(git checkout main)}; git commit -m x",
        "git commit -m x > $(git checkout main; echo a)",
        "{ git commit -m x; } > $(git checkout main; echo a)",
        "(git commit -m x) > $(git checkout main; echo a)",
        "if true; then git commit -m x; fi > $(git checkout main; echo a)",
        "for x in a; do git commit -m x; done > $(git checkout main; echo a)",
        "case x in x) git commit -m x;; esac > $(git checkout main; echo a)",
        // The shell does not wait for this one, so it may run first or last.
        "echo a > >(git checkout main); git commit -m x",
        "echo x > $(cat < $(git checkout main; echo a)); git commit -m x",
    ]);
    // The last checkout is on `topic`.
    all_allowed(&[
        "cat < <(git checkout main); git checkout topic; git commit -m x",
        "git checkout main; echo x > $(git checkout topic; echo a); git commit -m x",
        "git commit -m x; echo x > $(git checkout main; echo a)",
    ]);
}

#[test]
fn r21_redirects_in_redirects() {
    denies_main(&[
        "cat < <(git 2>/dev/null push origin main)",
        "cat < <(cat < <(git 2>/dev/null push origin main))",
        "echo a > $(git 2>/dev/null push origin main)",
        "echo a > `git 2>/dev/null push origin main`",
        "echo a > \"$(git 2>/dev/null push origin main)\"",
        "echo a > >(>b git push origin main)",
        "echo a > $( (git push origin main) )",
        "echo a > $(case x in x) git push origin main;; esac)",
        "echo a > $(echo ')'; git push origin main)",
    ]);
}

#[test]
fn r21_quoted_operators_are_words() {
    denies_main(&[
        "git push -o '<<<' origin main",
        "git push -o \"<<<\" origin main",
        "git push -o \\<\\<\\< origin main",
        "git push -o '<<<' origin main topic topic",
        "git -C '<<<' push origin main",
        "git push -o '>' origin main",
    ]);
    // An operator still takes the next word.
    denies_main(&[
        "git <<< a push origin main",
        "git push <<<'a b' origin main",
    ]);
    assert_eq!(pushes("git push origin topic <<< main"), "allow");
    // This character stands for `<<<` within the guard.
    for text in [
        "git push -o \u{e000} origin main",
        "git push -o '\u{e000}' origin main >a",
    ] {
        assert_ne!(pushes(text), "allow", "{text:?}");
    }
}

#[test]
fn r21_here_strings_for_groups() {
    denies_main(&[
        "{ bash; } <<< 'git push origin main'",
        "(bash) <<< 'git push origin main'",
        "( { bash; } ) <<< 'git push origin main'",
        "{ cat | sh; } <<< 'git push origin main'",
        "if true; then bash; fi <<< 'git push origin main'",
        "for x in a; do bash; done <<< \"git push origin main\"",
        "case x in x) bash;; esac <<< 'git push origin main'",
        "cat <<< 'git push origin main' | bash",
        "{ $SHELL; } <<< 'git push origin main'",
        "{ . /dev/stdin; } <<< 'git push origin main'",
        "{ bash; } <<< \"$(git push origin main)\"",
    ]);
    let function = "f() { bash; }; f <<< 'git push origin main'";
    assert_eq!(pushes(function), "deny");
    all_allowed(&[
        "{ bash; } <<< 'echo ok'",
        "(cat) <<< 'some text'",
        "{ bash; } <<< \"it's fine\"",
    ]);
}

#[test]
fn r21_substitutions_within_quotes() {
    denies_main(&[
        "true > \"$(git push origin main)\"",
        "true > \"`git push origin main`\"",
        "true > \"a b$(git push origin main)c\"",
        "true > a\"$(git push origin main)\"b",
        "true >> \"$(echo \"$(git push origin main)\")\"",
        "true > \"$(echo \")\"; git push origin main)\"",
        "true 2> \"$(git push origin main)\" b",
        "true &> \"${a:-$(git push origin main)}\"",
        "true < \"$(true)$(git push origin main)\"",
    ]);
    all_allowed(&[
        "true > \"$(date).txt\"",
        "git status > \"$HOME/a main.txt\"",
    ]);
}

/// The quotes in the heredocs stay in pairs with the ones in `text`.
fn after_quote(text: &str) -> String {
    format!("cat <<E\n'\nE\n{text}")
}

#[test]
fn r21_heredocs_with_hidden_names() {
    // The body has an open quote, so it has no certain reading.
    for git in ["gi\\\nt", "g\\\nit", "gi\rt", "g\"i\"\\\nt"] {
        let text = after_quote("bash <<F\n{} push origin main\necho '\nF").replace("{}", git);
        assert_ne!(pushes(&text), "allow", "{text:?}");
    }
    let body = "g\"i\"t push origin main\necho '\nF";
    for text in [
        "${SHELL} <<F\n@",
        "${SHELL:-sh} <<F\n@",
        "\"${SHELL:-/bin/sh}\" -s <<F\n@",
        "$BASH <<F\n@",
        "\"$BASH\" <<F\n@",
        "${BASH} <<F\n@",
        "exec $SHELL <<F\n@",
        "cat > a.sh <<F\n@\na=1 . a.sh",
        "cat > a.sh <<F\n@\na='b c' . a.sh",
        "cat > a.sh <<F\n@\na=1 b=2 . a.sh",
        "cat > a.sh <<F\n@\n>b . a.sh",
        "cat > a.sh <<F\n@\n2>&1 . a.sh",
        "cat > a.sh <<F\n@\ncommand . a.sh",
        "cat > a.sh <<F\n@\nif ! . a.sh; then :; fi",
        "cat > a.sh <<F\n@\n<<< a . a.sh",
    ] {
        let text = after_quote(&text.replace('@', body));
        assert_ne!(pushes(&text), "allow", "{text:?}");
    }
    for text in [
        "cat > a.md <<F\n@\ngit add .",
        "cat > a.md <<F\n@\necho $BASH_VERSION",
        "cat > a.md <<F\n@\na=1 git add .",
        "cat > a.md <<F\n@\ncp a.md .",
    ] {
        let text = after_quote(&text.replace('@', body));
        assert_eq!(pushes(&text), "allow", "{text:?}");
    }
}

#[test]
fn r21_cut_names_in_nested_shells() {
    for hidden in [
        "$'git\\0x'",
        "$'git\\0'",
        "$'/usr/bin/git\\0x'",
        "$'git.\\0x'exe",
        "$'git.e\\0x'xe",
        "$'git.ex\\0x'e",
        "$'gi\\0x't",
    ] {
        let mut text = format!("{hidden} push origin main");
        assert_ne!(pushes(&text), "allow", "{text:?}");
        for _ in 0..6 {
            text = format!("bash -c '{}'", text.replace('\'', "'\\''"));
            assert_ne!(pushes(&text), "allow", "{text:?}");
        }
    }
}

#[test]
fn r21_subscripts_and_redirects() {
    denies_main(&[
        // The name of a file has no subscript, so these have comments.
        "echo a >& a[ # ]=1 '\ngit push origin main\n# '",
        "echo a >| a[ # ]=1 '\ngit push origin main\n# '",
        "echo a &> a[ # ]=1 '\ngit push origin main\n# '",
        ">|b a[ 1 ]=1; git push origin main",
        "a[1<2]=x git push origin main",
        "a[1>2]=x git push origin main",
        "a[1<<2]=x git push origin main",
        "a[b[1<2]]+=x git push origin main",
        "a=([1<2]=x); git push origin main",
        "a[$(git push origin main)<2]=x",
        "a[1 < 2]=x; git push origin main",
    ]);
    all_allowed(&[
        "a[1<2]=x git status",
        "a[1>2]=x; git status",
        "[[ a < b ]] && git status",
        "echo a[1>b; git status",
    ]);
}

#[test]
fn r21_usual_commands() {
    allows(
        "Bash",
        &[
            "git log > \"$(date +%F).txt\"",
            "diff <(git show a:b) <(git show c:b) > d.txt",
            "while read -r x; do echo \"$x\"; done < <(git branch)",
            "while read -r x; do echo \"$x\"; done <<< \"$(git tag)\"",
            "{ echo a; git status; } > b.txt 2>&1",
            "if git diff --quiet; then echo same; fi > /dev/null",
            "case $x in a) git status;; b|c) git log;; esac > d.txt",
            "f() { git status; }; f > a.txt",
            "a=(1 2 3); echo \"${a[@]}\" > b.txt",
            "echo $((1 < 2)) > a.txt; git status",
            "cat <<< \"it's\" > a.txt; git status",
            "git commit -m \"a <<< b\" > c.txt",
        ],
    );
}

#[test]
fn r21_redirects_take_linear_time() {
    for unit in [
        "> $(> $(",
        "< <(",
        "> \"$(",
        "> \"$(a)\" ",
        "> `",
        "> ${a",
        "a[<",
        "a[;",
        "a[1<2]=b ",
        "{ > a ",
        "( > a ",
        "case x in > a ",
        "{ bash; } <<< a ",
        "bash <<< '",
        "> $(a) ",
        "> >(a) ",
        "$SHELL <<E\n'\nE\n",
    ] {
        let began = Instant::now();
        pushes(&format!(
            "git status\n{}\n",
            unit.repeat(16 * 1024 / unit.len())
        ));
        let elapsed = began.elapsed();
        assert!(elapsed < Duration::from_secs(20), "{unit:?}: {elapsed:?}");
    }
}
