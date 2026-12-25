//! Twenty-ninth review round: a value may start in a later line, `<` and `>` may name a command,
//! and which words are keywords depends on what stands before them. Also covers what ends the
//! value of a `break`, labels, blocks after a member, and `::` in a command.
use super::r17::pushes;

/// Each text acts on `main`, and with `topic` in its place nothing in it is denied. Bash may
/// be unable to read it, so it may still need approval.
fn denies_main(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "deny", "{text:?}");
        let text = text.replace("main", "topic");
        assert_ne!(pushes(&text), "deny", "{text:?}");
    }
}

/// `text` is a statement that PowerShell ends in the same line, so that the push after it runs.
/// Read in any other way, its `--%` would hide the `}` or go on with the text.
fn denies_after(texts: &[&str]) {
    for text in texts {
        denies_main(&[&format!(
            "$f = {{ {text} --% }}\n}}; git push, origin, main"
        )]);
    }
}

fn allows(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "allow", "{text:?}");
    }
}

#[test]
fn r29_a_value_may_start_in_a_later_line() {
    denies_main(&[
        "@{a=\ngit push, origin, main}",
        "@{a=1 | git push, origin, main}",
        "@{a=\n\n# b\ngit push, origin, main}",
        "@{a=1 |\ngit push, origin, main}",
        "@{a=1;b=\ngit push, origin, main}",
        "@{a=if(1){1}else{2}\nb=git push, origin, main}",
        "@{a=do{1}while(0)\nb=git push, origin, main}",
        "@{a=do{1}until(1)\nb=git push, origin, main}",
        "@{a=try{1}finally{2}\nb=git push, origin, main}",
        "@{a=if(1){1}\nelse{git push, origin, main}}",
        "$x =\ngit push, origin, main",
        "1 |\ngit push, origin, main",
    ]);
    assert_eq!(pushes("$x=@{a=\ng`it push origin ma`in}"), "deny");
}

#[test]
fn r29_an_angle_bracket_may_name_a_command() {
    denies_main(&[
        "<;git push, origin, main",
        "$x=<;git push, origin, main",
        "& >;git push, origin, main",
        "& <;git push, origin, main",
        ". <;git push, origin, main",
        "<a;git push, origin, main",
        "1;< a;git push, origin, main",
        "<# #><;git push, origin, main",
    ]);
}

#[test]
fn r29_a_block_may_follow_a_named_member() {
    denies_main(&[
        "$x=@(1); git >$x.Where{1}push origin main",
        "$x=@(1); git >$x.Where{ <# } #>1} push origin main",
        "$x=@(1); git >$x.\"Where\"{1}push origin main",
        "$x=@(1); $x.ForEach{git push, origin, main}",
    ]);
    // After a blank, it is an argument of its own.
    denies_main(&["echo $x.Where {git push, origin, main}"]);
}

#[test]
fn r29_keywords_stand_only_where_a_statement_starts() {
    denies_main(&[
        ":l data a\ngit push, origin, main",
        "1 | data a\ngit push, origin, main",
        "return data a\ngit push, origin, main",
        "& data a\ngit push, origin, main",
        "(data a\n); git push, origin, main",
        ":l class a\ngit push, origin, main",
        "1 | function a\ngit push, origin, main",
        "$x = if (1) {git push, origin, main}",
        "$x=:l foreach($i in 1){1}git push, origin, main",
        ":l foreach($i in 1){1}git push, origin, main",
    ]);
    denies_after(&[
        "1 | if (1) {1} $x",
        "return if (1) {1} $x",
        "return return $x",
        ":l $x",
        ":l if (1) {1} $x",
        "1; begin {1} $x",
    ]);
}

#[test]
fn r29_a_backtick_ends_a_label() {
    denies_main(&[
        ":l`\n git push, origin, main",
        ":l`\ngit push, origin, main",
        "echo :l`\ngit push, origin, main",
        "break :l`\ngit push, origin, main",
    ]);
    // These are no labels, so the name goes on in the next line.
    allows(&["echo :l-a`\ngit push, origin, main"]);
}

#[test]
fn r29_colons_open_a_member_only_before_its_name() {
    denies_main(&[
        "echo $x::\ngit push, origin, main",
        "echo \"a\"::\ngit push, origin, main",
        "echo $x:: \ngit push, origin, main",
        "git >$x::b push origin main",
        "git >$x::(1) push origin main",
        "$x::\nb; git push, origin, main",
    ]);
}

#[test]
fn r29_versions_differ_in_the_value_of_a_break() {
    denies_main(&[
        "$f = { break 0b1# }; git push, origin, main",
        "$f = { break 0b1# }\n}; git push, origin, main",
        "$f = { break 1u# }; git push, origin, main",
        "$f = { break 1u# }\n}; git push, origin, main",
        "git >$(break 0b1# ) push, origin, main",
    ]);
    // Not each newer version knows this number.
    for end in ["", "\n}"] {
        let text = format!("$f = {{ break 1_000# }}{end}; git push, origin, main");
        assert_ne!(pushes(&text), "allow", "{text:?}");
    }
}

#[test]
fn r29_any_other_character_ends_the_value_of_a_break() {
    denies_main(&[
        "break \"a\"/usr/bin/git push, origin, main",
        "break \"a\"\\git push, origin, main",
        "break \"a\"`g`it push, origin, main",
        "break $x.b/usr/bin/git push, origin, main",
        "$f = { break \"a\"/x --% }\n}; git push, origin, main",
        "break \"a\". git push, origin, main",
        "$f = { break \"a\". echo --% }\n}; git push, origin, main",
        "break (1)git push, origin, main",
        "continue \"a\"/usr/bin/git push, origin, main",
    ]);
    for value in ["\"a\"", "'a'", "$x", "$x.b", "$x[0]", "(1)", "{1}", "@(1)"] {
        for command in [
            "/x", "\\x", "`x", ". echo", "%", "?", "~/x", "*", " :m", "!x",
        ] {
            denies_after(&[&format!("break {value}{command}")]);
        }
    }
    // These go on with it.
    denies_main(&[
        "break $x.b[0]::c;git push, origin, main",
        "git >$(break $x.b# )\n) push origin main",
    ]);
}

#[test]
fn r29_a_sign_may_stand_before_the_value_of_a_break() {
    for sign in ["!", "-", "+", "\u{2013}", "\u{2014}", "\u{2015}"] {
        for value in ["{1}", "(1)"] {
            denies_main(&[&format!("break {sign}{value} git push, origin, main")]);
            denies_after(&[&format!("break {sign}{value} echo")]);
        }
    }
}

#[test]
fn r29_two_dashes_of_any_kind_follow_the_value_of_a_break() {
    let dashes = ["-", "\u{2013}", "\u{2014}", "\u{2015}"];
    for first in dashes {
        for second in dashes {
            for gap in ["", " "] {
                let value = format!("break $x{gap}{first}{second}");
                let hides = format!("$f = {{ {value} echo --% }}\n}}; git push, origin, main");
                for text in [format!("{value} git push, origin, main"), hides] {
                    assert_eq!(pushes(&text), "unclear", "{text:?}");
                }
            }
        }
    }
    // With one of them, a command starts.
    denies_after(&["break $x \u{2013}a", "break $x -a"]);
}

#[test]
fn r29_param_is_a_keyword_only_at_the_start_of_a_script() {
    denies_after(&[
        "[int]; param (1) $x",
        "[int] | param (1) $x",
        "; param (1) $x",
        "1; param (1) $x",
    ]);
    for block in [
        "begin",
        "process",
        "end",
        "dynamicparam",
        "if (1)",
        "while (0)",
    ] {
        denies_main(&[&format!(
            "$f = {{ {block} {{ param (1) $x --% }}\n}} }}; git push, origin, main"
        )]);
    }
    denies_main(&[
        "$f = { switch (1) {1 { param (1) $x --% }\n}} }; git push, origin, main",
        "param() git push, origin, main",
        "[A()]\nparam() git push, origin, main",
        "using namespace a;param() git push, origin, main",
        "using namespace a;;[A()]param() git push, origin, main",
        "& { param($x) git push, origin, main }",
        "begin { git push, origin, main }",
        "param($x)\nbegin {1}\nend { git push, origin, main }",
        "switch (1) { {$_} { git push, origin, main } }",
        "switch -regex (1) { a { 1 } default { git push, origin, main } }",
    ]);
    // Only newer versions take `clean` for a keyword.
    let text = "$f = { clean { param (1) $x --% }\n} }; git push, origin, main";
    assert_ne!(pushes(text), "allow");
}

#[test]
fn r29_everyday_scripts_stay_allowed() {
    allows(&[
        "$x = @{\n  a = 1\n  b = if ($y) { 2 } else { 3 }\n  c = Get-Date\n}; Write-Output $x",
        "$x =\n  Get-Item main",
        "Get-ChildItem |\n  Where-Object { $_.Length -gt 1 } |\n  ForEach-Object { $_.Name }",
        "switch ($x) { 'main' { 'push' } default { git push origin topic } }",
        "function f { param($a) begin { $b = 1 } process { $_ } end { $b } }; f main",
        ":outer foreach ($a in 1..3) { if ($a) { break outer } }; git status",
        "foreach ($a in Get-Content main) { if ($a) { continue }; Write-Output $a }",
        "$x.Where{ $_ -eq 'main' }; $x.ForEach({ $_ })",
        "try { git push origin topic } catch { throw 'main' } finally { Pop-Location }",
        "[Math]::Max(1, 2); Write-Output ([int]::MaxValue)",
    ]);
}
