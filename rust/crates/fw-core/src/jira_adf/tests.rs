use super::*;
use serde_json::{json, Map};

/// Far past the cap, yet shallow enough that dropping the test value (recursive in serde_json) is safe.
const HOSTILE_DEPTH: usize = 500;
const HOSTILE_MARKDOWN_DEPTH: usize = 50_000;

fn roundtrip(md: &str) -> String {
    adf_to_markdown(&markdown_to_adf(md))
}

fn text(value: &str) -> Value {
    json!({ "type": "text", "text": value })
}

fn para(value: &str) -> Value {
    json!({ "type": "paragraph", "content": [text(value)] })
}

/// Wraps `child` without cloning it (`json!` would serialize, i.e. deep-copy, the child).
fn wrap(kind: &str, child: Value) -> Value {
    let mut node = Map::new();
    node.insert("type".into(), Value::String(kind.into()));
    node.insert("content".into(), Value::Array(vec![child]));
    Value::Object(node)
}

fn doc(content: Vec<Value>) -> Value {
    let mut node = Map::new();
    node.insert("type".into(), json!("doc"));
    node.insert("version".into(), json!(1));
    node.insert("content".into(), Value::Array(content));
    Value::Object(node)
}

#[test]
fn roundtrips_the_reference_document() {
    let md = [
        "# Crash on launch",
        "Opens **then** *dies* with `EPIPE`, see [the log](https://logs.test/1).",
        "- first\n- second\n  1. nested",
        "```ts\nconst a = 1;\n```",
        "> quoted",
        "- [x] shipped\n- [ ] review",
        "## Release \\#",
        "Line one\\\nline two, [go](https://a.test/a\\)b) and [docs](<https://a.test/a\\\\) b>)",
        "- first\n\n  second\n\n  2. third",
        "| a | b |\n| --- | --- |\n| 1 | 2 |",
        "---",
        r"Typed \*stars\*, \_under\_ but snake_case, \~\~gone\~\~, \[box\] \<b> \& a \\ \`tick\`",
        "\\# heading\n\\> quote\n\\- list\n\\+ list\n1\\. list\n2\\) list\n\\=== setext",
        "Run ``a ` b`` or `` `edge` `` or `  padded  `.",
        "````md\n```\nnested\n```\n````",
    ]
    .join("\n\n");
    assert_eq!(roundtrip(&md), md);
}

#[test]
fn writes_checklists_as_task_lists() {
    let adf = markdown_to_adf("- [x] shipped\n- [ ] review");
    let list = &adf["content"][0];
    assert_eq!(list["type"], "taskList");
    assert_eq!(list["content"][0]["attrs"]["state"], "DONE");
    assert_eq!(list["content"][0]["content"][0]["text"], "shipped");
    assert_eq!(list["content"][1]["attrs"]["state"], "TODO");
}

#[test]
fn mixed_checklist_stays_text() {
    let adf = markdown_to_adf("- \\[x\\] done\n- plain");
    assert_eq!(adf["content"][0]["type"], "bulletList");
    assert_eq!(adf_to_markdown(&adf), "- \\[x\\] done\n- plain");
}

#[test]
fn reads_what_markdown_cannot_say_as_text() {
    let underlined =
        json!({ "type": "text", "text": " today", "marks": [{ "type": "underline" }] });
    let document = doc(vec![
        json!({ "type": "paragraph", "content": [
            { "type": "mention", "attrs": { "id": "1", "text": "@Theo" } },
            text(" see "),
            { "type": "inlineCard", "attrs": { "url": "https://acme.atlassian.net/browse/ENG-1" } },
            text(" is "),
            { "type": "status", "attrs": { "text": "In Progress", "color": "blue" } },
            text(" "),
            { "type": "emoji", "attrs": { "shortName": ":tada:", "text": "🎉" } },
            underlined,
        ]}),
        json!({ "type": "table", "content": [
            { "type": "tableRow", "content": [
                { "type": "tableHeader", "attrs": { "colspan": 2 }, "content": [para("Both")] }
            ]},
            { "type": "tableRow", "content": [
                { "type": "tableCell", "content": [para("1")] },
                { "type": "tableCell", "content": [para("2")] },
            ]},
        ]}),
        json!({ "type": "mediaSingle", "content": [{ "type": "media", "attrs": { "id": "m" } }] }),
    ]);
    assert_eq!(
        adf_to_markdown(&document),
        [
            "@Theo see https://acme.atlassian.net/browse/ENG-1 is In Progress 🎉 today",
            "| Both |  |\n| --- | --- |\n| 1 | 2 |",
            "_(attachment, open in Jira to view)_",
        ]
        .join("\n\n")
    );
}

#[test]
fn null_and_strings_are_handled() {
    assert_eq!(adf_to_markdown(&Value::Null), "");
    assert_eq!(adf_to_markdown(&json!("plain")), "plain");
    assert_eq!(adf_to_markdown(&json!({ "no": "type" })), "");
}

#[test]
fn mention_defaults_and_dates() {
    let document = doc(vec![json!({ "type": "paragraph", "content": [
        { "type": "mention", "attrs": { "id": "1" } },
        text(" "),
        { "type": "date", "attrs": { "timestamp": "1700000000000" } },
        text(" "),
        { "type": "date", "attrs": { "timestamp": "nope" } },
    ]})]);
    assert_eq!(adf_to_markdown(&document), "@someone 2023-11-14 ");
}

#[test]
fn converts_marks_hard_breaks_and_lists() {
    let document = doc(vec![
        json!({ "type": "heading", "attrs": { "level": 9 }, "content": [text("Big")] }),
        json!({ "type": "paragraph", "content": [
            { "type": "text", "text": "bold ", "marks": [{ "type": "strong" }] },
            { "type": "text", "text": "link", "marks": [
                { "type": "em" }, { "type": "strike" },
                { "type": "link", "attrs": { "href": "https://x.test" } } ] },
            { "type": "hardBreak" },
            { "type": "text", "text": "a*b", "marks": [{ "type": "code" }] },
        ]}),
        json!({ "type": "orderedList", "attrs": { "order": 3 }, "content": [
            { "type": "listItem", "content": [para("x")] },
            { "type": "listItem", "content": [para("y")] },
        ]}),
        json!({ "type": "codeBlock", "attrs": { "language": "rs" }, "content": [text("let a = 1;")] }),
        json!({ "type": "blockquote", "content": [para("q1"), para("q2")] }),
    ]);
    assert_eq!(
        adf_to_markdown(&document),
        "###### Big\n\n**bold** [~~*link*~~](https://x.test)\\\n`a*b`\n\n3. x\n4. y\n\n```rs\nlet a = 1;\n```\n\n> q1\n>\n> q2"
    );
}

#[test]
fn writes_expected_adf_shapes() {
    let adf =
        markdown_to_adf("# T\n\nHi **b** [l](https://a.test)\n\n3. a\n4. b\n\n```\nx\n```");
    assert_eq!(adf["version"], 1);
    assert_eq!(adf["type"], "doc");
    assert_eq!(adf["content"][0]["type"], "heading");
    assert_eq!(adf["content"][0]["attrs"]["level"], 1);
    let p = &adf["content"][1]["content"];
    assert_eq!(p[1]["marks"][0]["type"], "strong");
    assert_eq!(p[3]["marks"][0]["attrs"]["href"], "https://a.test");
    assert_eq!(adf["content"][2]["attrs"]["order"], 3);
    assert_eq!(adf["content"][3]["type"], "codeBlock");
    assert!(adf["content"][3].get("attrs").is_none());
}

#[test]
fn code_marks_drop_other_marks_except_links() {
    let adf = markdown_to_adf("**`x`**");
    let marks = adf["content"][0]["content"][0]["marks"].as_array().unwrap();
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0]["type"], "code");
}

#[test]
fn unmatched_delimiters_stay_literal() {
    assert_eq!(roundtrip("a * b and 2 * 3"), "a \\* b and 2 \\* 3");
    assert_eq!(roundtrip("[not a link] (x)"), "\\[not a link\\] (x)");
}

#[test]
fn crlf_input_is_accepted() {
    assert_eq!(roundtrip("a\r\n\r\nb"), "a\n\nb");
}

#[test]
fn adf_deep_nesting_is_capped_not_overflowed() {
    let mut node = para("leaf");
    for _ in 0..HOSTILE_DEPTH {
        node = wrap("blockquote", node);
    }
    let out = adf_to_markdown(&doc(vec![node]));
    assert!(!out.contains("leaf"));
    let mut lists = para("leaf");
    for _ in 0..HOSTILE_DEPTH {
        lists = wrap("bulletList", wrap("listItem", lists));
    }
    assert!(!adf_to_markdown(&doc(vec![lists])).contains("leaf"));
}

#[test]
fn markdown_deep_nesting_is_capped_not_overflowed() {
    let _ = markdown_to_adf(&format!("{}deep", "> ".repeat(HOSTILE_MARKDOWN_DEPTH)));
    let _ = markdown_to_adf(&format!("{}deep", "- ".repeat(HOSTILE_MARKDOWN_DEPTH)));
    let _ = markdown_to_adf(&format!(
        "{}x{}",
        "*".repeat(HOSTILE_MARKDOWN_DEPTH),
        "*".repeat(HOSTILE_MARKDOWN_DEPTH)
    ));
    let _ = markdown_to_adf(&format!(
        "{}x{}",
        "[".repeat(HOSTILE_MARKDOWN_DEPTH),
        "](u)".repeat(HOSTILE_MARKDOWN_DEPTH)
    ));
}

#[test]
fn shallow_nesting_within_the_cap_is_preserved() {
    let mut node = para("leaf");
    for _ in 0..(MAX_NESTING_DEPTH / 4) {
        node = wrap("blockquote", node);
    }
    assert!(adf_to_markdown(&doc(vec![node])).contains("leaf"));
}
