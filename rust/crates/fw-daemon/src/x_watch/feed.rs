//! Parsers for the sanctioned account-watch sources: Atom/RSS feeds, the GitHub
//! starred-repositories API and the official X API v2 user timeline.
//! Inputs are untrusted. quick-xml never expands DTD or external entities.

use quick_xml::{Reader, XmlVersion, escape::resolve_predefined_entity, events::Event};
use serde_json::Value;

mod body;
use body::{Body, Source};
pub(crate) use body::{valid_media, valid_summary};
#[cfg(test)]
pub(crate) use body::{MAX_MEDIA_URL_BYTES, MAX_MEDIA_URLS, MAX_SUMMARY_BYTES};

/// Items kept from one fetch. Feeds list newest first.
pub(crate) const MAX_ITEMS_PER_FETCH: usize = 100;
const MAX_ID_BYTES: usize = 512;
const MAX_TITLE_BYTES: usize = 300;
const MAX_LINK_BYTES: usize = 2048;
/// X status IDs are decimal snowflakes of at most 19 digits.
const MAX_STATUS_ID_DIGITS: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FeedItem {
    pub id: String,
    pub title: String,
    pub link: Option<String>,
    /// Plain text of the post body, when the feed has one that differs from the title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_urls: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    None,
    Id,
    Title,
    Link,
}

fn clip(mut text: String, limit: usize) -> String {
    if text.len() > limit {
        let mut end = limit;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

fn http_link(raw: &str) -> Option<String> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let link = raw.trim_matches(' ');
    let lower = link.to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://"))
        .then(|| clip(link.to_owned(), MAX_LINK_BYTES))
}

fn sanitize_inline(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl FeedItem {
    pub(super) fn valid(&self) -> bool {
        !self.id.is_empty()
            && self.id.len() <= MAX_ID_BYTES
            && !self.id.chars().any(char::is_control)
            && self.title.len() <= MAX_TITLE_BYTES
            && !self.title.chars().any(char::is_control)
            && self.link.as_deref().is_none_or(|s| http_link(s).as_deref() == Some(s))
            && self.summary.as_deref().is_none_or(valid_summary)
            && valid_media(self.media_urls.iter().map(String::as_str))
    }
}

fn finish(id: String, title: String, link: Option<String>) -> Option<FeedItem> {
    let id = sanitize_inline(&id);
    let id = if id.is_empty() {
        link.as_deref()?.to_owned()
    } else {
        id
    };
    let title = sanitize_inline(&title);
    Some(FeedItem {
        id: clip(id, MAX_ID_BYTES),
        title: clip(title, MAX_TITLE_BYTES),
        link,
        summary: None,
        media_urls: Vec::new(),
    })
}

/// Parse Atom `<entry>` or RSS `<item>` elements. Returns `None` for input that is
/// not well-formed XML or names neither a feed nor a channel.
pub(crate) fn parse_feed(bytes: &[u8]) -> Option<Vec<FeedItem>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut reader = Reader::from_str(text);
    let mut items = Vec::new();
    let mut is_feed = false;
    let mut in_item = false;
    let mut field = Field::None;
    let (mut id, mut title, mut link) = (String::new(), String::new(), None::<String>);
    let mut link_text = String::new();
    let mut body = Body::default();
    loop {
        match reader.read_event().ok()? {
            Event::Start(tag) if body.is_open() => {
                add_image(&tag, &mut body);
                body.enter();
            }
            Event::Start(tag) => {
                let name = tag.local_name();
                let media = is_media(&tag);
                match name.as_ref() {
                    "feed" | "rss" | "channel" | "RDF" => is_feed = true,
                    "entry" | "item" => {
                        in_item = true;
                        (id, title, link) = (String::new(), String::new(), None);
                        body = Body::default();
                    }
                    "id" | "guid" if in_item => field = Field::Id,
                    "title" if in_item && !media => field = Field::Title,
                    "link" if in_item => {
                        field = Field::Link;
                        link_text.clear();
                        if is_enclosure(&tag) {
                            body.add_media(attr(&tag, "href"));
                        } else {
                            link = link.or_else(|| atom_href(&tag));
                        }
                    }
                    "content" | "thumbnail" | "enclosure" if in_item && (media || name.as_ref() == "enclosure") => {
                        body.add_media(attr(&tag, "url"));
                    }
                    "description" if in_item && media => body.start(Source::Media),
                    "description" | "summary" if in_item => body.start(Source::Summary),
                    "content" | "encoded" if in_item => body.start(Source::Content),
                    _ => {}
                }
            }
            Event::Empty(tag) if body.is_open() => {
                add_image(&tag, &mut body);
                body.push(" ");
            }
            Event::Empty(tag) if in_item => match tag.local_name().as_ref() {
                "link" if is_enclosure(&tag) => body.add_media(attr(&tag, "href")),
                "link" => {
                    // Atom: prefer rel="alternate" (or no rel) over replies.
                    let rel = attr(&tag, "rel");
                    if link.is_none() && rel.as_deref().is_none_or(|r| r == "alternate") {
                        link = atom_href(&tag);
                    }
                }
                "enclosure" => body.add_media(attr(&tag, "url")),
                "content" | "thumbnail" if is_media(&tag) => body.add_media(attr(&tag, "url")),
                _ => {}
            },
            Event::Text(t) if body.is_open() => body.push(&t.xml10_content()),
            Event::CData(t) if body.is_open() => body.push(&t.xml10_content()),
            Event::Text(t) if in_item => push(field, &t.xml10_content(), &mut id, &mut title, &mut link_text),
            Event::CData(t) if in_item => push(field, &t.xml10_content(), &mut id, &mut title, &mut link_text),
            Event::GeneralRef(r) if in_item => {
                let resolved = match r.resolve_char_ref() {
                    Ok(Some(c)) => c.to_string(),
                    _ => resolve_predefined_entity(&r).unwrap_or_default().to_owned(),
                };
                if body.is_open() {
                    body.push(&resolved);
                } else {
                    push(field, &resolved, &mut id, &mut title, &mut link_text);
                }
            }
            Event::End(_) if body.is_open() => body.leave(),
            Event::End(tag) => match tag.local_name().as_ref() {
                "entry" | "item" if in_item => {
                    in_item = false;
                    field = Field::None;
                    let found = std::mem::take(&mut link);
                    if let Some(mut item) = finish(std::mem::take(&mut id), std::mem::take(&mut title), found) {
                        let (summary, media_urls) = std::mem::take(&mut body).finish();
                        item.summary = summary.filter(|text| *text != item.title);
                        item.media_urls = media_urls;
                        items.push(item);
                        if items.len() >= MAX_ITEMS_PER_FETCH {
                            break;
                        }
                    }
                }
                "link" if field == Field::Link => {
                    // RSS: the link is element text.
                    if link.is_none() {
                        link = http_link(&link_text);
                    }
                    field = Field::None;
                }
                "id" | "guid" | "title" => field = Field::None,
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    is_feed.then_some(items)
}

fn push(field: Field, text: &str, id: &mut String, title: &mut String, link: &mut String) {
    let target = match field {
        Field::Id => id,
        Field::Title => title,
        Field::Link => link,
        Field::None => return,
    };
    if target.len() < MAX_LINK_BYTES {
        target.push_str(text);
    }
}

fn attr(tag: &quick_xml::events::BytesStart<'_>, key: &str) -> Option<String> {
    tag.attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == key)
        .and_then(|a| a.normalized_value(XmlVersion::Implicit1_0).ok().map(|v| v.into_owned()))
}

/// Media RSS reuses names such as `title` and `content` for elements about an attachment.
fn is_media(tag: &quick_xml::events::BytesStart<'_>) -> bool {
    tag.name().prefix().is_some_and(|prefix| prefix.as_ref() == "media")
}

fn is_enclosure(tag: &quick_xml::events::BytesStart<'_>) -> bool {
    attr(tag, "rel").as_deref() == Some("enclosure")
}

fn add_image(tag: &quick_xml::events::BytesStart<'_>, body: &mut Body) {
    if tag.local_name().as_ref() == "img" {
        body.add_media(attr(tag, "src"));
    }
}

fn atom_href(tag: &quick_xml::events::BytesStart<'_>) -> Option<String> {
    attr(tag, "href").and_then(|href| http_link(&href))
}

/// `GET /users/{login}/starred` returns an array of repositories, most recently starred first.
pub(crate) fn parse_github_starred(bytes: &[u8]) -> Option<Vec<FeedItem>> {
    let Value::Array(repos) = serde_json::from_slice::<Value>(bytes).ok()? else {
        return None;
    };
    Some(
        repos
            .iter()
            .filter_map(|repo| {
                let name = repo.get("full_name")?.as_str()?;
                let description = repo.get("description").and_then(Value::as_str).unwrap_or("");
                let title = if description.is_empty() {
                    name.to_owned()
                } else {
                    format!("{name}: {description}")
                };
                let link = repo.get("html_url").and_then(Value::as_str).and_then(http_link);
                finish(format!("starred:{name}"), title, link)
            })
            .take(MAX_ITEMS_PER_FETCH)
            .collect(),
    )
}

/// `GET /2/users/{id}/tweets` returns `{"data": [{"id", "text"}]}`, or no `data` when empty.
pub(crate) fn parse_x_timeline(bytes: &[u8], handle: &str) -> Option<Vec<FeedItem>> {
    let body = serde_json::from_slice::<Value>(bytes).ok()?;
    let Some(posts) = body.get("data") else {
        return body.get("meta").map(|_| Vec::new());
    };
    Some(
        posts
            .as_array()?
            .iter()
            .filter_map(|post| {
                let id = post.get("id")?.as_str().filter(|id| is_status_id(id))?;
                let text = post.get("text").and_then(Value::as_str).unwrap_or("");
                let link = format!("https://x.com/{handle}/status/{id}");
                finish(id.to_owned(), text.to_owned(), Some(link))
            })
            .take(MAX_ITEMS_PER_FETCH)
            .collect(),
    )
}

pub(crate) fn is_status_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_STATUS_ID_DIGITS && id.bytes().all(|b| b.is_ascii_digit())
}

/// Extract an X status ID from a feed item's link (`.../status/<digits>`), so items from
/// an RSS bridge share one key with `seen_status_ids`.
pub(crate) fn status_id(item: &FeedItem) -> Option<String> {
    [item.link.as_deref(), Some(item.id.as_str())]
        .into_iter()
        .flatten()
        .find_map(|text| {
            let (_, rest) = text.split_once("/status/")?;
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            is_status_id(&digits).then_some(digits)
        })
        .or_else(|| is_status_id(&item.id).then(|| item.id.clone()))
}
