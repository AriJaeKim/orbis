//! Twenty-second review round: quoted descriptors, quotes within redirect targets,
//! subscripts in other shells, `$0` as a shell and input for `xargs git`.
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
fn r22_quoted_descriptors_are_words() {
    denies_main(&[
        "git push -o '2'>x origin main",
        "git -C '2'>x push origin main",
        "git push -o \"2\">x origin main",
        "git -C \"2\">x push origin main",
        "git -C \\2>x push origin main",
        "git -C $'2'>x push origin main",
        "git -C ''2>x push origin main",
        "git -C '2'<x push origin main",
        "git -C '{a}'>x push origin main",
        "git -C 99999999999>x push origin main",
        "bash -c \"git -C '2'>x push origin main\"",
    ]);
    // These name a descriptor, so Git does not see them.
    denies_main(&[
        "git 2>x push origin main",
        "git push 2>x origin main",
        "git 12>x push origin main",
        "git {a}>x push origin main",
        "git {a[1]}>x push origin main",
        "git push origin main 2>&1",
    ]);
}

#[test]
fn r22_quotes_within_redirect_targets() {
    denies_main(&[
        "echo x > \"$(echo \"a b\" \"${a:-\"c)\"}\" >/dev/null; git push origin main)\"",
        "echo x > \"$(echo \"a b\" \"$(: \")\")\"; git push origin main)\"",
        "echo x > \"`git push origin \\\"main\\\"`\"",
        "echo x > \"$(echo \"$(echo \"a b\"; git push origin main)\")\"",
        "echo x > \"$(git push origin $'main')\"",
        "echo x > \"$(git push origin \"main\")\"",
        "echo x > \"a$(true)b$(git push origin main)c\"",
        "echo x > `echo \\`git push origin main\\``",
        "echo x > `echo \\`git push origin $'main'\\``",
        "echo x > \"${a:-\"$(git push origin main)\"}\"",
        "echo x > \"$(bash <<E\ngit push origin 'main'\nE\n)\"",
        "cat < \"$(echo \"a b\" \"$(: \")\")\"; git push origin main)\"",
    ]);
    // The guard is not sure of a quote without a pair.
    denies(&["echo x > \"$(echo '\"'; git push origin main)\""]);
    all_allowed(&[
        "echo x > \"$(echo \"a b\" \"$(: \")\")\"; echo main)\"",
        "echo x > \"$(git log \"$(echo main)\")\"",
    ]);
}

#[test]
fn r22_subscripts_only_in_bash() {
    denies_main(&[
        "a[1 </dev/null; git push origin main; : ]",
        "a[1 >/dev/null; git push origin main; : ]",
        "a[1 2>x; git push origin main; : ]=1",
        // The name of a file has no subscript in Bash either.
        ">a[ ; git push origin main; : ]",
        ">a[ ; git push origin $'main'; : ]",
    ]);
    all_allowed(&["a[1 < 2]=x; git status", "a[1<2]=x git status"]);
}

#[test]
fn r22_the_name_of_the_shell() {
    denies_main(&[
        "{ $0; } <<< 'git push origin main'",
        "{ ${0}; } <<< 'git push origin main'",
        "{ \"$0\"; } <<< 'git push origin main'",
        "{ \"${0}\"; } <<< 'git push origin main'",
        "{ ${0##*/}; } <<< 'git push origin main'",
        "{ exec \"$0\"; } <<< 'git push origin main'",
    ]);
    // Like `$SHELL`, it may stand for any command, so the guard asks about other branches.
    denies(&[
        "$0 <<< 'git push origin main'",
        "$0 -s <<< 'git push origin main'",
        "$0 <<E\ngit push origin main\nE",
        "${0} <<E\ngit push origin main\nE",
    ]);
    allows(
        "Bash",
        &[
            "echo $0; git status",
            "echo \"usage: ${0} main\"",
            "awk '{print $0}' a.txt",
            "cd \"$(dirname \"$0\")\" && git status",
        ],
    );
}

#[test]
fn r22_input_for_xargs() {
    denies_main(&[
        "{ xargs git; } <<< 'push origin main'",
        "xargs git <<< 'push origin main'",
        "xargs git push <<< 'origin main'",
        "xargs git push origin <<< main",
    ]);
    all_allowed(&[
        "xargs git show <<< main",
        "xargs echo <<< 'push origin main'",
    ]);
}

#[test]
fn r22_nested_quotes_take_linear_time() {
    for unit in [
        "> \"$(\"$(",
        "> \"${a:-\"",
        "> \"`\\\"",
        "> \"$(a \"b\")\" ",
        "> \"`a \\\"b\\\"`\" ",
        "'2'>a ",
        "{a}>b ",
        "{a[1>b ",
        "{a[",
        "a[1 <b; ",
        "$0 <<< a ",
        "xargs git <<< a ",
        "${0",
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
