//! HTML email bodies as plain text, for emails with no plain-text part. Ported
//! from the itinerary app's ingest (same Mailgun pipeline, already in
//! production there).

/// The text of `html`: tags dropped, `<style>`/`<script>` contents skipped,
/// block tags turned into line breaks, common entities decoded, blank lines
/// removed and runs of whitespace collapsed.
#[must_use]
pub fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len().min(16_384));
    let mut chars = html.chars();
    let mut skip_until: Option<&'static str> = None;

    while let Some(c) = chars.next() {
        if c != '<' {
            if skip_until.is_none() {
                out.push(c);
            }
            continue;
        }
        let mut tag = String::new();
        for tc in chars.by_ref() {
            if tc == '>' {
                break;
            }
            tag.push(tc);
        }
        let lower = tag.trim().to_ascii_lowercase();
        if let Some(closing) = skip_until {
            if lower.starts_with(closing) {
                skip_until = None;
            }
            continue;
        }
        if lower.starts_with("style") && !lower.ends_with('/') {
            skip_until = Some("/style");
            continue;
        }
        if lower.starts_with("script") && !lower.ends_with('/') {
            skip_until = Some("/script");
            continue;
        }
        let name = lower
            .trim_start_matches('/')
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        if matches!(
            name,
            "br" | "p" | "div" | "tr" | "li" | "h1" | "h2" | "h3" | "h4" | "td" | "table"
        ) {
            out.push('\n');
        } else if name == "sup" {
            out.push(' ');
        }
    }

    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&#160;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&#36;", "$")
        .replace("&amp;", "&");

    decoded
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_styles_and_entities_become_readable_lines() {
        let html = "<html><head><style>.x{color:red}</style></head><body>\
            <table><tr><td>Order&nbsp;#</td><td>112-1</td></tr>\
            <tr><td>Order Total:</td><td>&#36;48.20</td></tr></table>\
            <script>var a = '<b>';</script><p>Tom &amp; Jerry</p></body></html>";
        assert_eq!(
            html_to_text(html),
            "Order #\n112-1\nOrder Total:\n$48.20\nTom & Jerry"
        );
    }

    #[test]
    fn superscript_cents_stay_separated_from_dollars() {
        let html =
            "<table><tr><td>Grand Total:</td><td><span>$12<sup>34</sup></span></td></tr></table>";
        let text = html_to_text(html);
        assert!(
            text.contains("$12 34") || text.contains("$12.34"),
            "expected separated cents, got: {text:?}"
        );
    }
}
