//! Nineteenth review round: form feeds, commands inside substitutions that are not in quotes, the
//! `$$` before a quote or a parenthesis, and texts with many here-documents that do not end.
//! Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, coded, denied};
use super::script_text::Script;
use super::shell::{inspect, Finding};
use std::time::{Duration, Instant};

const REPO: &str = "self_repo_guard";
/// Far more than the slowest debug build needs, and far less than a scan without a limit.
const LIMIT: Duration = Duration::from_secs(20);

#[test]
fn a_form_feed_separates_words() {
    coded(
        REPO,
        &[
            "read -r f \x0c< <(find .collab -type f); rm -f \"$f\"",
            "\x0cread -r f < <(find .collab -type f); rm -f \"$f\"",
            "find .collab -type f | while \x0cread -r f; do rm -f \"$f\"; done",
            "x=$(\x0cread -r f < \x0c<(find .collab -type f); rm -f \"$f\")",
        ],
        false,
    );
    allowed(
        &[
            "echo x | \x0cread -r f",
            "echo x |\x0c",
            "\x0c|\x0c\x0cread -r f",
            "echo x | read -r f\x0c",
            "echo x |\x0c\x0c\n\x0cread\x0c-r\x0cf\x0c;\x0c",
        ],
        false,
    );
}

#[test]
fn each_character_moves_the_reader_on() {
    // Each text ends the reader's loop, whatever the answer is.
    for byte in 0..=0x7f_u8 {
        let c = char::from(byte);
        for text in [
            format!("echo x | {c}read -r f"),
            format!("echo x | read{c}"),
            format!("echo x | read -r f <{c}<(ls build)"),
            format!("x=$({c}read -r f{c} < <(ls build){c})"),
        ] {
            for ps in [false, true] {
                let _ = inspect(&text, Some("/src/example"), ps);
            }
        }
    }
}

#[test]
fn reads_inside_substitutions_take_their_own_input() {
    coded(
        REPO,
        &[
            r#"x=$(read -r f < <(find .collab -type f); rm -f "$f")"#,
            r#"echo $(read -r f < <(find .collab -type f); rm -f "$f")"#,
            r#"x=$(exec 3< <(find .collab -type f); read -r -u 3 f; rm -f "$f")"#,
            r#"x=`read -r f < <(find .collab -type f); rm -f "$f"`"#,
            r#"cat <(read -r f < <(find .collab -type f); rm -f "$f")"#,
            r#"cat < <(read -r f < <(find .collab -type f); rm -f "$f")"#,
            r#"echo $(echo $(read -r f < <(find .collab -type f); rm -f "$f"))"#,
            r#"x=($(read -r f < <(find .collab -type f); rm -f "$f"))"#,
            r#"echo ${x:-$(read -r f < <(find .collab -type f); rm -f "$f")}"#,
            r#"x=$({ read -r f < <(find .collab -type f); rm -f "$f"; })"#,
            r#"x=$(while read -r f; do rm -f "$f"; done < <(find .collab -type f))"#,
            r#"x=$(mapfile -t f < <(find .collab -type f); rm -f "${f[@]}")"#,
            r#"x=$(read -r f <<< "$(find .collab -type f)"; rm -f "$f")"#,
            r#"x=$(case a in a) read -r f < <(find .collab -type f); rm -f "$f";; esac)"#,
            r#"x=$(true) read -r f < <(find .collab -type f); rm -f "$f""#,
            r#"< <(find .collab -type f) read -r f; rm -f "$f""#,
            r#"x=$(< <(find .collab -type f) read -r f; rm -f "$f")"#,
        ],
        false,
    );
    allowed(
        &[
            r#"x=$(read -r f < <(find build -type f); rm -f "$f")"#,
            r#"echo $(read -r f < <(ls build); rm -f "$f")"#,
            r#"x=$(exec 3< <(find build -type f); read -r -u 3 f; rm -f "$f")"#,
            r#"x=$(while read -r f; do rm -f "$f"; done < <(find build -type f))"#,
            r#"x=$(read -r f < <(find .collab -type f); echo "$f")"#,
            r#"x=$(read -r f < <(find .collab -type f)); read -r g < <(ls build); rm -f "$g""#,
        ],
        false,
    );
}

#[test]
fn a_command_that_looks_the_same_does_not_hide_another() {
    coded(
        REPO,
        &[
            r#"echo "$(read -r f)" $(read -r f < <(find .collab -type f); rm -f "$f")"#,
            r#"echo <(read -r f) $(read -r f < <(find .collab -type f); rm -f "$f")"#,
            r#"echo $(read -r f < <(find .collab -type f); rm -f "$f"); read -r f"#,
            r#"echo $(read -r f); read -r f < <(find .collab -type f); rm -f "$f""#,
            r#"echo ${x:-;read -r f}; read -r f < <(find .collab -type f); rm -f "$f""#,
            r#"echo ${x:-$(read -r f)}; read -r f < <(find .collab -type f); rm -f "$f""#,
            r#"echo "${x:-$(read -r f; echo "a")}"; read -r f < <(find .collab -type f); rm -f "$f""#,
            r#"read -r $'\x66' < <(find .collab -type f); rm -f "$f"; read -r f"#,
            r#"read -r $'\x67'; read -r $'\x66' < <(find .collab -type f); rm -f "$f""#,
        ],
        false,
    );
}

#[test]
fn a_process_id_does_not_start_a_quote() {
    coded(
        REPO,
        &[
            r#"echo $$'\'; read -r f < <(find .collab -type f); rm -f "$f""#,
            r#"echo $$'\' | cat; read -r f < <(find .collab -type f); rm -f "$f""#,
            r#"read -r f 3<<< $$'\' < <(find .collab -type f); rm -f "$f""#,
            r#"read -r f < <(echo $$'\'; find .collab -type f); rm -f "$f""#,
            r#"read -r f < <(echo $$$'\''; find .collab -type f); rm -f "$f""#,
            r#"read -r f < <(echo $$$$'\'; find .collab -type f); rm -f "$f""#,
            r#"read -r f < <(echo \$'\'; find .collab -type f); rm -f "$f""#,
            r#"read -r f < <(echo \\$'\''; find .collab -type f); rm -f "$f""#,
            r#"read -r f < <(echo \$$'\''; find .collab -type f); rm -f "$f""#,
            r#"read -r f < <(echo \$$$'\'; find .collab -type f); rm -f "$f""#,
            r#"read -r f <<< "$$'$(find .collab -type f)"; rm -f "$f""#,
            r#"read -r f 3<<< "$$(" < <(find .collab -type f); rm -f "$f""#,
        ],
        false,
    );
    denied(
        &[
            r#"echo $$'\'; rm -rf /"#,
            r#"x=$(echo $$'\'); rm -rf /"#,
            r#"echo $$'\' | sh -c 'rm -rf /'"#,
        ],
        false,
    );
    allowed(
        &[
            r"echo $$'\'",
            r"echo $$'\' | cat",
            r#"read -r f < <(echo a$$'a\'; ls build); rm -f "$f""#,
        ],
        false,
    );
}

#[test]
fn many_open_documents_are_read_in_bounded_time() {
    let line = "a\n".repeat(12_000);
    let operators = "<<A ".repeat(6_000);
    let separate = "cat <<A\n".repeat(5_000);
    for (text, exhausted) in [
        (format!("read -r f {operators}\n{line}"), true),
        (separate.clone(), true),
        (
            format!("read -r f {operators}\n{}", "a".repeat(24_000)),
            true,
        ),
        (format!("read -r f <<A\n{line}"), false),
        (format!("read -r f <<A\n{line}A\n"), false),
        ("cat <<A\nx\nA\n".repeat(4_000), false),
    ] {
        let start = Instant::now();
        let script = Script::new(&text);
        let taken = start.elapsed();
        assert!(taken < LIMIT, "{taken:?}: {:?}", &text[..24]);
        assert_eq!(script.steps().exhausted(), exhausted, "{:?}", &text[..24]);
    }
    for text in [
        format!("read -r f {operators}\n{line}"),
        separate,
        format!("x=$(read -r f {operators}\n{line})"),
        format!("read -r f < <(cat {operators}\n{line})"),
        format!("echo x | read -r f; echo $(cat {operators}\n{line})"),
    ] {
        let start = Instant::now();
        let found = inspect(&text, Some("/src/example"), false);
        let taken = start.elapsed();
        assert!(taken < LIMIT, "{taken:?}: {:?}", &text[..24]);
        // A text that was not read to the end is never allowed.
        assert_eq!(
            found,
            Some(Finding::ParserBudgetExceeded),
            "{:?}",
            &text[..24]
        );
    }
}
