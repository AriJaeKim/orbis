//! Twenty-eighth review round: PowerShell takes any dash for a minus, attributes may stand
//! before a keyword, its versions differ in what a number is, and a limit that a heredoc hits
//! still counts when the text is read again. Also covers where keywords, labels and members
//! may stand, and line breaks after a backtick.
use super::r17::pushes;
use crate::guards::literal::bash_quotes::{requote, Heredocs, Rules};
use crate::guards::literal::redirects::{drop_redirects, Reading};

const DASHES: [&str; 4] = ["-", "\u{2013}", "\u{2014}", "\u{2015}"];

/// Each text acts on `main`, and with `topic` in its place nothing in it is denied. Bash may
/// be unable to read it, so it may still need approval.
fn denies_main(texts: impl IntoIterator<Item = String>) {
    for text in texts {
        assert_eq!(pushes(&text), "deny", "{text:?}");
        let text = text.replace("main", "topic");
        assert_ne!(pushes(&text), "deny", "{text:?}");
    }
}

fn each(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|&text| text.to_owned()).collect()
}

/// A comment hides the first `)` where `start` begins an expression.
fn in_expression(start: &str) -> String {
    format!("git >$({start}<# ) #>) push origin main")
}

/// The first `)` ends the group where `start` is the name of a command.
fn in_name(start: &str) -> String {
    format!("git >$({start}# ) push origin main")
}

#[test]
fn r28_any_dash_starts_an_expression() {
    for dash in DASHES {
        for value in [
            "1", "$x", "\"a\"", ".5", "(1)", "[int]1", "0x1f", "+1", "!$x",
        ] {
            denies_main([in_expression(&format!("{dash}{value}"))]);
        }
        for operator in ["not", "bnot", "join", "split", "NOT"] {
            denies_main([
                format!("git >$({dash}{operator}<# ) #>1) push origin main"),
                format!("git >$({dash}{operator} <# ) #>1) push origin main"),
            ]);
        }
        denies_main([in_expression(&format!("1e{dash}5"))]);
    }
}

#[test]
fn r28_signs_and_operators_may_follow_each_other() {
    denies_main(
        [
            "-!-not 1",
            "\u{2013}+\u{2013}not 1",
            "!!-bnot 1",
            "-not-1",
            "\u{2014}not\u{2013}1",
            "-not$x",
            "-join1",
            "--$x",
            "\u{2013}\u{2013}$x",
        ]
        .map(in_expression),
    );
    // These are the names of commands.
    denies_main(["-is", "!not", "\u{2013}x", "-nota", "!x"].map(in_name));
}

#[test]
fn r28_attributes_may_stand_before_a_keyword() {
    denies_main(each(&[
        "[CmdletBinding()] param() git push, origin, main",
        "& { [CmdletBinding()] param() git push, origin, main }",
        "[OutputType([void])] param() git push, origin, main",
        "[CmdletBinding()]param()git push, origin, main",
        "[CmdletBinding()]\nparam()\ngit push, origin, main",
        "[A()][B()]param() git push, origin, main",
        "[A()] [B()] param([int]$a) git push, origin, main",
        "[A(b=1)] <# #> param <# #> () git push, origin, main",
        "[A()] PARAM() git push, origin, main",
        "[Flags()] enum E { A } git push, origin, main",
        "[A()] param() begin { git push, origin, main }",
        "[A()] param() process { } end { git push, origin, main }",
        "[A()] param() if (1) { } git push, origin, main",
        "function f { [A()] param() git push, origin, main }",
        // Without attributes.
        "param() git push, origin, main",
        "enum E { A } git push, origin, main",
        "trap [int] { } git push, origin, main",
        "try { } catch [int], [a.b] { } git push, origin, main",
        // Here `param` is a name, and the push is its value.
        "@{param=git push, origin, main}",
    ]));
}

#[test]
fn r28_numbers_depend_on_the_version() {
    for number in [
        "0b101",
        "0B101",
        "1_000",
        "1u",
        "1U",
        "1y",
        "1s",
        "1n",
        "1ul",
        "1uy",
        "1us",
        "1UL",
        "0b1u",
        "0b1kb",
        "1_0.5",
        "1ukb",
        "0x1u",
        "1.5u",
        "-1u",
        "\u{2013}0b1",
    ] {
        // PowerShell 7 reads a number, and Windows PowerShell the name of a command.
        denies_main([in_expression(number), in_name(number)]);
    }
    for number in [
        "1", "1d", "1l", "1.5l", "0x1l", "1kb", "1lkb", "1.", ".5", "1e5",
    ] {
        denies_main([in_expression(number)]);
    }
    for name in ["7z", "0b", "0b2", "0x", "1a", "1ux", "1u_", "1kbu", "1__a"] {
        denies_main([in_name(name)]);
    }
}

#[test]
fn r28_versions_may_differ_in_more_than_one_number() {
    // Each version reads both in the same way.
    denies_main(each(&[
        "git >$(0b1<# ) #>) >$(1u<# ) #>) push origin main",
        "git >$(0b1# ) >$(1u# ) push origin main",
    ]));
    // One may know only one of the two.
    for text in [
        "git >$(0b1<# ) #>) >$(1_0# ) push origin main",
        "git >$(1_0# ) >$(0b1<# ) #>) push origin main",
        "git >$(300y# ) >$(1u<# ) #>) push origin main",
    ] {
        assert_ne!(pushes(text), "allow", "{text:?}");
    }
}

#[test]
fn r28_names_hold_letters_and_digits_only() {
    // The word goes on, so the `#` starts no comment.
    denies_main(
        [
            "$\u{b2}",
            "$\u{2167}",
            "$\u{1d400}",
            "$\u{301}",
            "1\u{b2}",
            "1\u{1f600}",
        ]
        .map(in_name),
    );
    denies_main(["$\u{e9}", "$\u{661}", "$\u{aa}", "$a_1"].map(in_expression));
}

/// Whether the reader of redirects reads all of `text` as Bash does.
fn is_read(text: &str) -> bool {
    let (bash, heredocs) = (true, Heredocs::Commands);
    drop_redirects(&requote(text, Rules { bash, heredocs }).0, Reading::Bash).1
}

#[test]
fn r28_a_limit_counts_when_a_text_is_read_again() {
    let (open, close) = ("\"$(echo ".repeat(12), ")\"".repeat(12));
    let body = format!("cat <<E\necho >{open}a{close}\nE\n");
    // The bracket has no end, so all is read twice.
    for end in ["", "echo a[", "echo a[1", "echo >${a"] {
        let text = format!("{body}{end}");
        assert!(!is_read(&text), "{text:?}");
    }
    let near = "cat <<E\necho >\"$(echo a)\"\nE\necho a[";
    assert!(is_read(near));
}

#[test]
fn r28_a_group_in_quotes_ends_at_its_first_parenthesis() {
    denies_main(each(&[
        "echo \"$(git push origin main '(' ))\"",
        "echo \"$(git push origin main) '(' \"",
        "echo \"$(git push origin main '(' ) } )\"",
    ]));
}

#[test]
fn r28_a_member_may_follow_its_dot_at_a_distance() {
    denies_main(each(&[
        "git >$x.<# ) #>git push origin main",
        "git >$x.<##>b push origin main",
        "git >$($x.<# ) #>b) push origin main",
        "git >$($x.\nb<# ) #>) push origin main",
        "git >$($x<# ) #>.b) push origin main",
        "git >$(1<##>.\nb# )\n) push origin main",
        "git >$x.@(1) push origin main",
        "git >$x.(1) push origin main",
        // The dot of an argument such as this starts a word of its own.
        "git >$(echo .\"a\"# )\n) push origin main",
    ]));
    // After a type and a blank, only a comment makes this a member.
    let text = "git >$([int] <##>.\nb# )\n) push origin main";
    assert_eq!(pushes(text), "unclear");
}

#[test]
fn r28_keywords_count_only_in_their_place() {
    // Out of place, each is the name of a command, so `--%` ends its quotes and comments.
    denies_main(
        [
            "catch {}",
            "else {}",
            "until (1)",
            "param",
            "end",
            "finally {}",
        ]
        .map(|name| format!("git >$({name} --% )\n) push origin main")),
    );
    denies_main(each(&[
        "if (1) { } else { git push, origin, main }",
        "if (1) { }\nelseif (1) { }\nelse { } git push, origin, main",
        "try { } catch { } finally { } git push, origin, main",
        "do { } until (1) git push, origin, main",
        "[A()]\nparam() git push, origin, main",
        "data a\n{} git push, origin, main",
        "class C\n{} git push, origin, main",
        "function f\n{} git push, origin, main",
    ]));
}

#[test]
fn r28_a_loop_label_is_one_value() {
    denies_main(each(&[
        "break a git push, origin, main",
        "continue a git push, origin, main",
        "break (1)git push, origin, main",
        "break $x.\"b\"git push, origin, main",
        "break (1).{1}git push, origin, main",
        "break; git push, origin, main",
        "break\ngit push, origin, main",
    ]));
    for value in ["! 1", "$x ++", "$x ..1", "$x =1"] {
        let text = format!("break {value} git push, origin, main");
        assert_eq!(pushes(&text), "unclear", "{text:?}");
    }
}

#[test]
fn r28_a_windows_line_break_ends_an_escaped_word() {
    // Within a word the backtick escapes only the `\r`, so the `\n` ends the command.
    denies_main(
        ["a", "$x", "a\"b\"", "-a", "a$(1)"]
            .map(|word| format!("echo {word}`\r\ngit push, origin, main")),
    );
    // After a blank or a string it goes on with the next line, as after a plain `\n`.
    denies_main(each(&[
        "git push `\r\n origin `\r\n main",
        "git push `\n origin `\n main",
        "git push \"origin\"`\r\n main",
        "git >$x`\n.b push origin main",
    ]));
    for text in [
        "echo `\r\ngit push, origin, main",
        "echo `\ngit push, origin, main",
    ] {
        assert_eq!(pushes(text), "allow", "{text:?}");
    }
}

#[test]
fn r28_everyday_powershell_stays_allowed() {
    for text in [
        "[CmdletBinding()] param([string]$Branch = 'main') git push origin topic",
        "[int]$n = 1_000; git status",
        "1u; 0b101; git push origin topic",
        "foreach ($i in 0b1, 1u) { git log --oneline -n $i }",
        "$x = \u{2013}1; git push origin topic",
        "[Flags()] enum Color { Red = 1; Main = 2 }; git status",
        "7z a main.7z .; git push origin topic",
        "foreach ($i in 1..3) { if ($i -gt 1) { break } }; git push origin topic",
        "git log `\r\n --oneline `\r\n main",
        "data Names { 'main' }; git push origin topic",
        "try { git fetch } catch { throw } finally { git status }",
    ] {
        assert_eq!(pushes(text), "allow", "{text:?}");
    }
}
