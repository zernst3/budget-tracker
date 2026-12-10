//! A review card's text, shown with its structure: lines that start with
//! "- " (or "• " / "* ") become a bulleted list, other lines are paragraphs,
//! and each `[news:ID]` / `[market:ID]` citation becomes a link to the article,
//! labelled with its source (owner request 2026-12-10). A citation the review
//! was not given stays as plain text, never a guessed link.

use dioxus::prelude::*;

use crate::services::portfolio_review::ReviewNewsDto;

/// One piece of a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inline {
    /// Plain text.
    Text(String),
    /// A citation tag: `news` or `market`, and the item id.
    Cite {
        /// `"news"` or `"market"`.
        kind: &'static str,
        /// The provider's item id.
        id: String,
    },
}

/// A paragraph or a bulleted list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// One line of prose.
    Paragraph(Vec<Inline>),
    /// Consecutive bullet lines.
    Bullets(Vec<Vec<Inline>>),
}

fn bullet_body(line: &str) -> Option<&str> {
    ["- ", "• ", "* "].iter().find_map(|p| line.strip_prefix(p))
}

/// Split one line into text and `[news:ID]` / `[market:ID]` citations. An id is
/// letters, digits, `_` or `-`; anything else stays as text.
#[must_use]
pub fn parse_inline(line: &str) -> Vec<Inline> {
    let mut out: Vec<Inline> = Vec::new();
    let mut text = String::new();
    let mut rest = line;
    while let Some(start) = rest.find('[') {
        let after = &rest[start + 1..];
        let tag = [("news:", "news"), ("market:", "market")]
            .iter()
            .find_map(|(prefix, kind)| after.strip_prefix(prefix).map(|r| (*kind, r)));
        let parsed = tag.and_then(|(kind, r)| {
            let end = r.find(']')?;
            let id = &r[..end];
            let valid = !id.is_empty()
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
            valid.then(|| (kind, id.to_owned(), &r[end + 1..]))
        });
        if let Some((kind, id, remaining)) = parsed {
            text.push_str(&rest[..start]);
            if !text.is_empty() {
                out.push(Inline::Text(std::mem::take(&mut text)));
            }
            out.push(Inline::Cite { kind, id });
            rest = remaining;
        } else {
            text.push_str(&rest[..=start]);
            rest = after;
        }
    }
    text.push_str(rest);
    if !text.is_empty() {
        out.push(Inline::Text(text));
    }
    out
}

/// Split review text into paragraphs and bulleted lists.
#[must_use]
pub fn parse_review_text(text: &str) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(body) = bullet_body(line) {
            let item = parse_inline(body.trim());
            if let Some(Block::Bullets(items)) = blocks.last_mut() {
                items.push(item);
            } else {
                blocks.push(Block::Bullets(vec![item]));
            }
        } else {
            blocks.push(Block::Paragraph(parse_inline(line)));
        }
    }
    blocks
}

/// Only web links become `href`s (never `javascript:` or other schemes).
fn safe_url(url: &str) -> Option<&str> {
    let lower = url.trim_start().to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://")).then_some(url)
}

/// The review text with bullets and linked citations.
#[component]
pub fn ReviewText(
    text: String,
    news: Vec<ReviewNewsDto>,
    market_news: Vec<ReviewNewsDto>,
) -> Element {
    let blocks = parse_review_text(&text);
    let find = move |kind: &str, id: &str| -> Option<ReviewNewsDto> {
        let list = if kind == "news" { &news } else { &market_news };
        list.iter().find(|n| n.id == id).cloned()
    };
    let render_line = move |parts: Vec<Inline>| {
        rsx! {
            for (i, part) in parts.into_iter().enumerate() {
                match part {
                    Inline::Text(t) => rsx! { span { key: "{i}", "{t}" } },
                    Inline::Cite { kind, id } => match find(kind, &id) {
                        Some(item) => match safe_url(&item.url) {
                            Some(url) => rsx! {
                                a {
                                    key: "{i}",
                                    class: "review-cite",
                                    href: "{url}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    title: "{item.headline}",
                                    "({item.source})"
                                }
                            },
                            None => rsx! { span { key: "{i}", class: "review-cite", "({item.source})" } },
                        },
                        None => rsx! { span { key: "{i}", "[{kind}:{id}]" } },
                    },
                }
            }
        }
    };
    rsx! {
        div { class: "insight-rationale",
            for (b, block) in blocks.into_iter().enumerate() {
                match block {
                    Block::Paragraph(parts) => rsx! { p { key: "{b}", {render_line(parts)} } },
                    Block::Bullets(items) => rsx! {
                        ul { key: "{b}", class: "insight-bullets",
                            for (j, parts) in items.into_iter().enumerate() {
                                li { key: "{j}", {render_line(parts)} }
                            }
                        }
                    },
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn cite(kind: &'static str, id: &str) -> Inline {
        Inline::Cite {
            kind,
            id: id.to_owned(),
        }
    }

    #[test]
    fn citations_split_out_of_the_text() {
        assert_eq!(
            parse_inline("Inflation [news:144506042], oil [market:8878158]."),
            vec![
                Inline::Text("Inflation ".to_owned()),
                cite("news", "144506042"),
                Inline::Text(", oil ".to_owned()),
                cite("market", "8878158"),
                Inline::Text(".".to_owned()),
            ]
        );
    }

    #[test]
    fn malformed_tags_and_other_brackets_stay_as_text() {
        assert_eq!(
            parse_inline("a [news:] b [fig:x] c [news:1 2] d [news:9"),
            vec![Inline::Text(
                "a [news:] b [fig:x] c [news:1 2] d [news:9".to_owned()
            )]
        );
    }

    #[test]
    fn bullet_lines_group_into_one_list_between_paragraphs() {
        let blocks = parse_review_text(
            "Holdings fell today.\n- Rates [news:1]\n• Oil [market:2]\n\nNo news for ONMX.",
        );
        assert_eq!(blocks.len(), 3);
        assert_eq!(
            blocks[0],
            Block::Paragraph(vec![Inline::Text("Holdings fell today.".to_owned())])
        );
        match &blocks[1] {
            Block::Bullets(items) => {
                assert_eq!(items.len(), 2);
                assert_eq!(items[1][1], cite("market", "2"));
            }
            other @ Block::Paragraph(_) => panic!("expected bullets, got {other:?}"),
        }
        assert!(matches!(blocks[2], Block::Paragraph(_)));
    }

    #[test]
    fn only_web_links_are_linked() {
        assert!(safe_url("https://finnhub.io/api/news?id=1").is_some());
        assert!(safe_url("javascript:alert(1)").is_none());
        assert!(safe_url("data:text/html,x").is_none());
    }
}
