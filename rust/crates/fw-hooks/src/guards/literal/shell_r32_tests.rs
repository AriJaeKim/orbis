//! Thirty-second review round: keys and members that look like keywords, a quoted `--%`, other
//! ways to write a command for `cmd`, a branch or an option of Git, and what a shell expands in
//! a heredoc or in double quotes.
use super::r17::pushes;

/// Each text acts on `main`, and with `topic` in its place nothing in it is denied.
fn denies_main(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "deny", "{text:?}");
        let text = text.replace("main", "topic");
        assert_ne!(pushes(&text), "deny", "{text:?}");
    }
}

fn allows(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "allow", "{text:?}");
    }
}

#[test]
fn r32_in_is_a_keyword_only_in_a_foreach() {
    denies_main(&[
        "@{ in =git push origin main }",
        "@{ in = git push origin main }",
        "@{ in = 1#'\n}\n# '; echo '\ngit push origin main; $b = '\na } # '",
        "foreach ($a in git push origin main) {}",
    ]);
    allows(&[
        "@{ in = 1 }; git status",
        "foreach ($a in 1, 2) { git status }",
    ]);
}

#[test]
fn r32_a_key_after_a_label_is_no_loop() {
    for key in ["foreach", "for", "while", "do", "switch"] {
        denies_main(&[
            &format!("@{{ a = :l\n{key}=git push origin main }}"),
            &format!("@{{ a = :l\n{key}= git push origin main }}"),
            &format!("@{{ a = :l\n{key}<#a#>=git push origin main }}"),
            &format!("@{{ a = :l\n{key}`\n=git push origin main }}"),
        ]);
    }
    denies_main(&[":l\nforeach ($a in 1) { git push origin main }"]);
    allows(&[":l\nforeach ($a in 1) { git status }"]);
}

#[test]
fn r32_members_are_no_commands() {
    for name in ["echo", "cat", "printf", "grep", "rg"] {
        denies_main(&[&format!(
            "enum E {{\n    {name} = 1#'\n}}\ngit push origin main\n$z = '\na }} # '"
        )]);
    }
    for member in ["static $x", "hidden $x", "static hidden [int]$x", "$x"] {
        denies_main(&[&format!(
            "class C {{\n    {member} = 1#'\n}}\n# '; echo '\ngit push origin main; $b = '\na }} # '"
        )]);
    }
    denies_main(&[
        "class C { a() { git push origin main } }",
        "class C { static [int] a() { git push origin main } }",
        "class C { $x = $(git push origin main) }",
        "class C : D { hidden a() { git push origin main } }",
    ]);
    allows(&[
        "enum E { a = 1; b }; git status",
        "class C { static $x = 1; a() { git status } }",
    ]);
}

#[test]
fn r32_a_configuration_asks() {
    let text = "configuration C {\nLog f { Message = 1#'\n}}\ngit push origin main\n$z='\n} # '";
    assert_eq!(pushes(text), "unclear");
}

#[test]
fn r32_a_quoted_sign_may_stop_the_parser() {
    for sign in ["--'%'", "--\"%\"", "'--%'", "'--'%", "\"-\"-%", "-'-%'"] {
        let text = format!("echo {sign} x <y\necho '--%' -a '\ngit push origin main\n# '");
        assert_ne!(pushes(&text), "allow", "{text:?}");
    }
}

#[test]
fn r32_cmd_takes_its_command_in_many_forms() {
    for switch in [
        "/c", "/C", "//c", "/k", "//k", "/r", "/d/c", "/d /c", "/s /c", "/q/k", "//d //c",
        "/V:ON /c",
    ] {
        denies_main(&[
            &format!("cmd {switch} \"git push origin main\""),
            &format!("cmd {switch}\"git push origin main\""),
            &format!("cmd.exe {switch} git push origin main"),
        ]);
    }
    assert_eq!(pushes("cmd /x \"git push origin main\""), "unclear");
    allows(&[
        "cmd",
        "cmd /?",
        "cmd /c dir",
        "cmd //c ver",
        "cmd /c git status",
    ]);
}

#[test]
fn r32_a_branch_may_lack_its_refs() {
    denies_main(&[
        "git push origin heads/main",
        "git push origin HEAD:heads/main",
        "git push origin +HEAD:heads/main",
        "git push origin :heads/main",
        "git push --delete origin heads/main",
    ]);
    allows(&["git push origin main:heads/topic"]);
}

#[test]
fn r32_options_of_git_may_take_a_value() {
    denies_main(&[
        "git --attr-source HEAD push origin main",
        "git --attr-source=HEAD push origin main",
        "git --shallow-file x push origin main",
    ]);
    allows(&["git --attr-source main push origin topic"]);
}

#[test]
fn r32_long_options_may_be_short() {
    for option in [
        "--all",
        "--al",
        "--mirror",
        "--mirr",
        "--branches",
        "--bran",
    ] {
        assert_eq!(
            pushes(&format!("git push {option} origin")),
            "deny",
            "{option}"
        );
    }
}

#[test]
fn r32_a_switch_may_name_its_branch_in_the_option() {
    for switch in [
        "switch -Cmain",
        "switch -cmain",
        "switch -fCmain",
        "switch --create=main",
        "switch --creat=main",
        "switch --cr main",
        "switch --force-create=main",
        "switch --orphan=main",
        "switch -- main",
        "switch main --",
        "checkout -Bmain",
        "checkout -bmain",
        "checkout -fBmain",
        "checkout main --",
        "checkout --conflict merge main",
    ] {
        denies_main(&[&format!("git {switch}; git commit -m x")]);
    }
    for switch in [
        "switch -c topic main",
        "switch --create=topic main",
        "switch -cmain-fix",
        "checkout -b topic main",
        "checkout -- main",
        "checkout main -- file",
    ] {
        allows(&[&format!("git {switch}; git commit -m x")]);
    }
}

#[test]
fn r32_a_heredoc_has_no_comments() {
    for push in ["$(git push origin main)", "`git push origin main`"] {
        for before in ["", "see "] {
            denies_main(&[&format!("cat > notes.md <<EOF\n{before}{push}\nEOF")]);
        }
        for before in ["## Push log ", "see #1 ", "# it's ", "# \"a ", "# ${a:-b} "] {
            denies_main(&[
                &format!("cat > notes.md <<EOF\n{before}{push}\nEOF"),
                &format!("cat <<-EOF | tee x\n\t{before}{push}\n\tEOF"),
                &format!("cat <<A <<B\na\nA\n{before}{push}\nB"),
            ]);
            // Nothing is expanded here.
            allows(&[
                &format!("cat > notes.md <<'EOF'\n{before}{push}\nEOF"),
                &format!("cat > notes.md <<\\EOF\n{before}{push}\nEOF"),
            ]);
        }
    }
    allows(&[
        "cat > notes.md <<EOF\n# git push origin main\nEOF",
        "cat > notes.md <<EOF\n# \\$(git push origin main)\nEOF",
        "git commit -m \"$(cat <<'EOF'\n# why git push origin main asks\nEOF\n)\"",
    ]);
}

#[test]
fn r32_double_quotes_expand_what_they_hold() {
    denies_main(&[
        "echo \"$(git push origin main)\"",
        "echo \"`git push origin main`\"",
        "echo \"# $(git push origin main)\"",
        "echo \"$(git 'pu'sh origin main)\"",
    ]);
    allows(&["echo '$(git push origin main)'"]);
}

#[test]
fn r32_nested_expansions_take_linear_time() {
    let mut text = "git status".to_string();
    for _ in 0..200 {
        text = format!("echo \"$({text})\"");
    }
    let start = std::time::Instant::now();
    assert_ne!(pushes(&text), "deny");
    assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
}

#[test]
fn r32_a_shell_with_no_expansions_asks_no_more() {
    allows(&["sh; git status", "bash <<F\ngit push origin topic\nF"]);
}
