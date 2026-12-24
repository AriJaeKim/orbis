use super::feed::{
    FeedItem, MAX_MEDIA_URL_BYTES, MAX_MEDIA_URLS, MAX_SUMMARY_BYTES, parse_feed,
};
use super::*;

fn rss(item: &str) -> FeedItem {
    let feed = format!(
        r#"<rss xmlns:media="http://search.yahoo.com/mrss/"
xmlns:content="http://purl.org/rss/1.0/modules/content/">
<channel><title>Example</title><item><guid>p1</guid><title>Post</title>
<link>https://example.com/p1</link>{item}</item></channel></rss>"#
    );
    parse_feed(feed.as_bytes()).unwrap().remove(0)
}

fn atom(entry: &str) -> FeedItem {
    let feed = format!(
        r#"<feed xmlns="http://www.w3.org/2005/Atom"><entry><id>p1</id><title>Post</title><link href="https://example.com/p1"/>{entry}</entry></feed>"#
    );
    parse_feed(feed.as_bytes()).unwrap().remove(0)
}

fn assert_identity(item: &FeedItem) {
    assert_eq!(
        (item.id.as_str(), item.title.as_str(), item.link.as_deref()),
        ("p1", "Post", Some("https://example.com/p1")),
    );
}

#[test]
fn feed_without_a_body_keeps_its_shape() {
    for item in [rss(""), atom(""), rss("<description/>"), atom("<summary> </summary>")] {
        assert_identity(&item);
        let saved = serde_json::to_value(&item).unwrap();
        assert_eq!(saved, json!({"id": "p1", "title": "Post", "link": "https://example.com/p1"}));
        assert_eq!(serde_json::from_value::<FeedItem>(saved).unwrap(), item);
        assert!(item.valid());
    }
}

#[test]
fn feed_reads_html_bodies_as_plain_text() {
    let expected = "Fast & small renderer. Try it now";
    let html = "<p>Fast &amp; <b>small</b> render<i>er</i>.</p><script>steal()</script><style>p{}</style><p>Try it<br>now</p>";
    let escaped = html.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    for item in [
        rss(&format!("<description><![CDATA[{html}]]></description>")),
        rss(&format!("<description>{escaped}</description>")),
        rss(&format!("<content:encoded><![CDATA[{html}]]></content:encoded>")),
        atom(&format!(r#"<content type="html">{escaped}</content>"#)),
        atom(&format!(r#"<summary type="html">{escaped}</summary>"#)),
    ] {
        assert_identity(&item);
        assert_eq!(item.summary.as_deref(), Some(expected));
        assert!(item.valid());
    }
    // A summary wins over the full content, in either order.
    let both = atom("<content>Long text</content><summary>Short text</summary>");
    assert_eq!(both.summary.as_deref(), Some("Short text"));
    assert_eq!(rss("<description>Post</description>").summary, None, "repeats the title");
}

#[test]
fn feed_nested_xhtml_does_not_replace_the_identity() {
    let item = atom(
        r#"<content type="xhtml"><div><title>Fake</title><id>fake</id><p>Real <a href="https://example.com/x">text</a></p><img src="https://example.com/a.png"/></div></content>"#,
    );
    assert_identity(&item);
    assert_eq!(item.summary.as_deref(), Some("Fake fake Real text"));
    assert_eq!(item.media_urls, ["https://example.com/a.png"]);
}

#[test]
fn feed_collects_media_links_from_every_form() {
    let item = rss(
        r#"<enclosure url="https://example.com/a.mp3" type="audio/mpeg"/>
<media:content url="https://example.com/b.jpg"><media:title>Alt</media:title>
<media:description>Alt text</media:description></media:content>
<media:thumbnail url="http://example.com/c.jpg"/>
<description><![CDATA[<img src="https://example.com/d.png?x=1&amp;y=2">
<img src="https://example.com/b.jpg">]]></description>"#,
    );
    assert_identity(&item);
    assert_eq!(item.media_urls, [
        "https://example.com/a.mp3",
        "https://example.com/b.jpg",
        "http://example.com/c.jpg",
        "https://example.com/d.png?x=1&y=2",
    ]);
    assert_eq!(item.summary.as_deref(), Some("Alt text"));
    assert!(item.valid());

    for link in [
        r#"<link rel="enclosure" href="https://example.com/a.mp4"/>"#,
        r#"<link rel="enclosure" href="https://example.com/a.mp4"></link>"#,
    ] {
        let feed = format!("<feed><entry><id>p1</id><title>Post</title>{link}</entry></feed>");
        let item = parse_feed(feed.as_bytes()).unwrap().remove(0);
        assert_eq!(item.link, None, "an attachment is not the post link");
        assert_eq!(item.media_urls, ["https://example.com/a.mp4"]);
    }
}

#[test]
fn feed_rejects_unsafe_and_oversized_media() {
    let long = format!("https://example.com/{}", "a".repeat(MAX_MEDIA_URL_BYTES));
    let private = concat!("http://10.1.", "1.1/a.png");
    for url in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:image/png;base64,AAAA",
        "/relative.png",
        "https://user:pw@example.com/a.png",
        "http://localhost/a.png",
        private,
        &long,
    ] {
        let item = rss(&format!(
            r#"<enclosure url="{url}"/><media:content url="{url}"/><description><![CDATA[Text <img src="{url}">]]></description>"#
        ));
        assert_identity(&item);
        assert!(item.media_urls.is_empty(), "{url}");
        assert_eq!(item.summary.as_deref(), Some("Text"));
    }
    let many: String = (0..MAX_MEDIA_URLS + 5)
        .map(|i| format!(r#"<enclosure url="https://example.com/{i}.png"/>"#))
        .collect();
    assert_eq!(rss(&many).media_urls.len(), MAX_MEDIA_URLS);
}

#[test]
fn feed_summary_is_cut_on_a_character_boundary() {
    for text in ["é", "漢", "🎨"] {
        let item = rss(&format!("<description>x{}</description>", text.repeat(40_000)));
        let summary = item.summary.as_deref().unwrap();
        assert!(summary.len() <= MAX_SUMMARY_BYTES && summary.len() > MAX_SUMMARY_BYTES - 16);
        assert!(item.valid());
    }
}

#[test]
fn feed_never_expands_declared_entities() {
    let bomb = r#"<?xml version="1.0"?>
<!DOCTYPE rss [<!ENTITY a "aaaaaaaaaa"><!ENTITY b "&a;&a;&a;&a;"><!ENTITY f SYSTEM "file:///etc/passwd">]>
<rss>
<channel><item><guid>p1</guid><title>Post</title>
<description>ok &b;&f; end</description>
<enclosure url="https://example.com/&b;.png"/></item></channel></rss>"#;
    for item in parse_feed(bomb.as_bytes()).unwrap_or_default() {
        let saved = serde_json::to_string(&item).unwrap();
        assert!(!saved.contains("aaaa") && !saved.contains("root:"), "{saved}");
    }
}

#[test]
fn feed_body_reaches_the_saved_wake_payload() {
    let url = "https://github.com/example.atom";
    let mut config = live_like();
    config["accounts"][0]["handle"] = json!("example");
    config["accounts"][0]["source_options"]["github_atom_url"] = json!(url);
    let (_tmp, fw) = setup(config);
    let fetch = FakeFetch::default();
    let entry = |id: u8, extra: &str| {
        format!(r#"<entry><id>p{id}</id><title>Post {id}</title><link href="https://example.com/p{id}"/>{extra}</entry>"#)
    };
    fetch.set(url, Ok(&format!("<feed>{}</feed>", entry(1, ""))));
    tick(&fw, &fetch, now());
    let extra = r#"<summary>Body text</summary><link rel="enclosure" href="https://example.com/a.png"/>"#;
    let feed = format!("<feed>{}{}{}</feed>", entry(3, ""), entry(2, extra), entry(1, ""));
    fetch.set(url, Ok(&feed));
    let (_, out) = tick(&fw, &fetch, now() + chrono::Duration::hours(2));
    let find = |id: &str| &out.iter().find(|(_, p)| p["id"] == id).unwrap().1;
    assert_eq!(find("p2")["summary"], "Body text");
    assert_eq!(find("p2")["media_urls"], json!(["https://example.com/a.png"]));
    assert!(find("p3").get("summary").is_none() && find("p3").get("media_urls").is_none());
}

const PRIVATE_LINKS: [&str; 6] = [
    "http://localhost/p1",
    concat!("http://10.1.", "1.1/p1"),
    concat!("http://169.254.", "169.254/latest"),
    concat!("http://printer.", "local/p1"),
    "https://user:pw@example.com/p1",
    concat!("http://[::", "1]/p1"),
];

fn linked(id: &str, link: &str) -> FeedItem {
    let feed = format!("<rss><channel><item>{id}<title>Post</title><link>{link}</link></item></channel></rss>");
    parse_feed(feed.as_bytes()).unwrap().remove(0)
}

fn payload(item: FeedItem) -> Value {
    crate::x_watch::outbox::Delivery { handle: "example".into(), kind: KIND_X.into(), item }.payload()
}

#[test]
fn feed_drops_private_post_links_but_keeps_the_alert() {
    for link in PRIVATE_LINKS {
        let item = linked("<guid>p1</guid>", link);
        assert_eq!((item.id.as_str(), item.link.as_deref()), ("p1", None), "{link}");
        let entry = format!(r#"<feed><entry><id>p1</id><title>Post</title><link href="{link}"/></entry></feed>"#);
        assert_eq!(parse_feed(entry.as_bytes()).unwrap()[0].link, None, "{link}");

        // Without a guid the link still identifies the post, but it is never shown.
        for item in [linked("", link), linked(&format!("<guid>{link}</guid>"), link)] {
            assert_eq!((item.id.as_str(), item.link.as_deref()), (link, None));
            assert!(item.valid());
            let payload = payload(item);
            assert!(payload["url"].is_null());
            assert!(payload["id"].as_str().unwrap().starts_with("private-link:"), "{payload}");
            assert!(!payload.to_string().contains(link), "{payload}");
        }
    }
    let starred = json!([{"full_name": "a/b", "html_url": PRIVATE_LINKS[0]}]).to_string();
    assert_eq!(feed::parse_github_starred(starred.as_bytes()).unwrap()[0].link, None);
    let item = linked("", "https://example.com/p1");
    assert_eq!(payload(item)["id"], "https://example.com/p1");
}

#[test]
fn feed_private_link_keeps_the_seen_status_key() {
    let item = linked("<guid>abc</guid>", "http://localhost/example/status/1001#m");
    assert_eq!(item.link, None);
    assert_eq!(seen_key(KIND_X, &item), ("1001".into(), true));
}

#[test]
fn saved_batch_with_a_private_link_is_delivered_without_it() {
    let (_tmp, fw) = setup(live_like());
    let link = PRIVATE_LINKS[1];
    let mut config = saved(&fw);
    config["pending_wakes"] = json!({
        "id": "0123456789abcdef0123456789abcdef",
        "thread_id": DEFAULT_TARGET_THREAD,
        "emitted_at": now().to_rfc3339(),
        "items": [{"handle": "dextune", "kind": KIND_GITHUB_ATOM,
            "item": {"id": link, "title": "Post", "link": link}}],
    });
    fs::write(fw.join(CONFIG_FILE), config.to_string()).unwrap();
    let (report, out) = tick(&fw, &FakeFetch::default(), now());
    assert_eq!((report.delivered, report.failed), (1, 0));
    assert!(out[0].1["url"].is_null() && !out[0].1.to_string().contains(link));
    assert!(saved(&fw).get("pending_wakes").is_none());
}

#[test]
fn feed_link_elements_with_a_body_follow_their_rel() {
    let post = r#"<link rel="alternate" href="https://example.com/p1"></link>"#;
    let file = r#"<link rel="enclosure" href="https://example.com/a.mp4">https://example.com/wrong</link>"#;
    let reply = r#"<link rel="replies" href="https://example.com/r">https://example.com/wrong</link>"#;
    for links in [[post, file, reply], [file, reply, post], [reply, post, file]] {
        let feed = format!("<feed><entry><id>p1</id><title>Post</title>{}</entry></feed>", links.concat());
        let item = parse_feed(feed.as_bytes()).unwrap().remove(0);
        assert_identity(&item);
        assert_eq!(item.media_urls, ["https://example.com/a.mp4"]);
    }
    let feed = format!("<feed><entry><id>p1</id><title>Post</title>{file}{reply}</entry></feed>");
    assert_eq!(parse_feed(feed.as_bytes()).unwrap()[0].link, None);
}

#[test]
fn feed_xhtml_scripts_and_styles_are_not_text() {
    let item = atom(
        r#"<content type="xhtml"><div>Before<script>steal(<b>1</b>)<img src="https://example.com/t.png"/></script><STYLE><![CDATA[p{}]]></STYLE><script/> after</div></content>"#,
    );
    assert_identity(&item);
    assert_eq!(item.summary.as_deref(), Some("Before after"));
    assert!(item.media_urls.is_empty());
    let next = atom("<content><script>x</script></content><summary>Text</summary>");
    assert_eq!(next.summary.as_deref(), Some("Text"));
}
