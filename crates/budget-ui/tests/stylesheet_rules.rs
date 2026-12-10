//! Regression tests over the stylesheets served at `/app.css`
//! (`PROC-REGRESSION-TEST-1`): rules whose breakage is a runtime behavior a
//! Rust unit test cannot otherwise see.
//!
//! The parser is deliberately small: it strips comments, walks braces, and
//! yields each innermost `selector { declarations }` block (so rules inside
//! `@media` blocks are included). It is enough for the plain CSS these files
//! hold; it is not a general CSS parser.

#![allow(clippy::expect_used)]
#![allow(clippy::panic)]

/// The four stylesheets, in the order `server.rs` concatenates them.
const SHEETS: [(&str, &str); 4] = [
    ("app.css", include_str!("../static/app.css")),
    ("mobile.css", include_str!("../static/mobile.css")),
    ("xp.css", include_str!("../static/xp.css")),
    ("xp-taskbar.css", include_str!("../static/xp-taskbar.css")),
];

/// One innermost rule: its selector list and its declarations.
struct Rule {
    sheet: &'static str,
    selectors: Vec<String>,
    body: String,
}

fn strip_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        match rest[start + 2..].find("*/") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

fn rules() -> Vec<Rule> {
    let mut found = Vec::new();
    for (sheet, raw) in SHEETS {
        let css = strip_comments(raw);
        // Stack of the text that preceded each open brace.
        let mut preludes: Vec<String> = Vec::new();
        let mut current = String::new();
        for ch in css.chars() {
            match ch {
                '{' => {
                    preludes.push(std::mem::take(&mut current));
                }
                '}' => {
                    let prelude = preludes.pop().unwrap_or_default();
                    let body = std::mem::take(&mut current);
                    // An innermost block has no nested braces in its body.
                    if !prelude.trim_start().starts_with('@') && !body.contains('{') {
                        found.push(Rule {
                            sheet,
                            selectors: prelude
                                .split(',')
                                .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                                .filter(|s| !s.is_empty())
                                .collect(),
                            body,
                        });
                    }
                }
                _ => current.push(ch),
            }
        }
    }
    found
}

/// The value of `property` in a rule body, if declared (last one wins).
fn declared<'a>(body: &'a str, property: &str) -> Option<&'a str> {
    body.split(';')
        .filter_map(|decl| decl.split_once(':'))
        .filter(|(name, _)| name.trim() == property)
        .map(|(_, value)| value.trim())
        .next_back()
}

#[test]
fn the_parser_sees_rules_inside_media_blocks() {
    let all = rules();
    assert!(
        all.iter()
            .any(|r| r.sheet == "mobile.css" && r.selectors.iter().any(|s| s == ".table-scroll"))
    );
    assert!(
        all.iter()
            .any(|r| r.selectors.iter().any(|s| s == ".start-menu__body"))
    );
}

/// Item 12: a wheel or swipe that reaches the end of an inner scroll box must
/// carry on scrolling the page. `overscroll-behavior: contain` (or `none`) on
/// an in-page box stops that, and stopped the page scrolling at all while the
/// pointer was over the envelope summary. Only the Start menu, which floats
/// over the page, may contain its scroll.
#[test]
fn only_the_start_menu_contains_its_scroll() {
    for rule in rules() {
        for property in [
            "overscroll-behavior",
            "overscroll-behavior-y",
            "overscroll-behavior-block",
        ] {
            let Some(value) = declared(&rule.body, property) else {
                continue;
            };
            if !(value.contains("contain") || value.contains("none")) {
                continue;
            }
            for selector in &rule.selectors {
                assert!(
                    selector.starts_with(".start-menu"),
                    "{}: `{selector}` sets {property}: {value}; in-page scroll boxes must let \
                     the page scroll on (only the Start menu may contain its scroll)",
                    rule.sheet
                );
            }
        }
    }
}

/// The `z-index` a rule declares, ignoring `!important`.
fn z_index(rule: &Rule) -> Option<i32> {
    declared(&rule.body, "z-index")
        .and_then(|v| v.trim_end_matches("!important").trim().parse().ok())
}

fn rule_for<'a>(all: &'a [Rule], selector: &str) -> Option<&'a Rule> {
    all.iter()
        .rev()
        .find(|r| r.selectors.iter().any(|s| s == selector))
}

/// Item 14: on the ledger the day table's header row and each expanded day's
/// header row are both chorale sticky headers (`top: 0; z-index: 1`, inline).
/// The day's header must pin directly below the day table's header, which
/// stays on top; and the day tables' roots must not be scroll containers (or
/// their headers never pin). The ledger tables no longer page at all
/// (infinite-scroll mode, every row loaded: `show_every_row` in
/// `views/ledger.rs`), so chorale draws no pager and no CSS hides one.
#[test]
fn ledger_day_headers_pin_below_the_day_table_header() {
    let all = rules();
    let outer = rule_for(
        &all,
        ".ledger-days > .chorale-root > div[id] > table > thead th",
    )
    .expect("a rule for the day table's header cells");
    let inner = rule_for(&all, ".ledger-days .day-detail .chorale-root thead th")
        .expect("a rule for the day detail header cells");
    let root = rule_for(&all, ".ledger-days .day-detail .chorale-root")
        .expect("a rule for the day detail table roots");
    assert!(
        rule_for(
            &all,
            ".ledger-days .day-detail .chorale-root > div:last-child:not([id])",
        )
        .is_none(),
        "no pager-hiding rule: the ledger tables do not page"
    );

    assert_eq!(
        declared(&outer.body, "height"),
        Some("var(--ledger-day-head-h)")
    );
    assert_eq!(
        declared(&inner.body, "top"),
        Some("var(--ledger-day-head-h) !important")
    );
    let (outer_z, inner_z) = (z_index(outer), z_index(inner));
    assert!(
        matches!((outer_z, inner_z), (Some(o), Some(i)) if o > i && i > 1),
        "day table header z-index {outer_z:?} must sit above the day header {inner_z:?}, \
         and both above chorale's inline z-index 1"
    );
    assert!(declared(&outer.body, "z-index").is_some_and(|v| v.ends_with("!important")));
    assert!(declared(&inner.body, "z-index").is_some_and(|v| v.ends_with("!important")));
    assert_eq!(declared(&root.body, "overflow"), Some("visible !important"));
}
