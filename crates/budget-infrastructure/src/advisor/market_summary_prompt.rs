//! The market-summary review (owner decision 2026-12-10): while the goals
//! section is switched off, the review is one summary of today's market and
//! the holdings' moves, each reason taken only from a cited news item.
//!
//! The app turns each `[news:ID]` / `[market:ID]` tag into a link labelled with
//! the item's source, so the model writes only the tag.

/// The one title the market summary uses.
pub const MARKET_SUMMARY_TITLE: &str = "Today's market";

/// Append the market-summary request to `prompt` (after the market context).
pub fn render_market_summary_request(prompt: &mut String) {
    prompt.push_str(
        "\n=== WRITE TODAY'S MARKET SUMMARY ===\n\
         Return exactly ONE recommendation, titled \"",
    );
    prompt.push_str(MARKET_SUMMARY_TITLE);
    prompt.push_str(
        "\", and no other. Its rationale is the summary, in this shape:\n\
         - First line: one sentence on the overall picture: whether the \
         holdings, and the broad index funds among them, moved up or down \
         today, from the moves listed under MARKET CONTEXT.\n\
         - Then a bullet list. Put each bullet on its OWN line: write a \
         newline (\\n in the JSON string) before each bullet, and start the \
         line with \"- \". First the main likely reasons for the market's move, then the \
         holdings that moved notably, each with its likely reason. Put holdings \
         that share a reason in one bullet.\n\
         - A last bullet naming the holdings with no news found for their move, \
         if any.\n\
         Every reason MUST come from a news item listed under MARKET CONTEXT, \
         cited right after the reason as [news:ID] or [market:ID], and worded \
         as a possible cause. Write only the tag: the app turns it into a link \
         labelled with the source, so do not also write the source name. Never \
         guess a reason, an event or a number that is not written in an item. \
         Give no advice, targets or predictions. Keep it to about 120 to 200 \
         words. Return an empty claims list: this summary cites news, not \
         snapshot figures. Set confidence to how well the cited news explains \
         the moves.\n",
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_asks_for_one_bulleted_summary_citing_only_news() {
        let mut p = String::new();
        render_market_summary_request(&mut p);
        assert!(p.contains("exactly ONE recommendation, titled \"Today's market\""));
        assert!(p.contains("Put each bullet on its OWN line"));
        assert!(p.contains("start the line with \"- \""));
        assert!(p.contains("Return an empty claims list"));
        assert!(p.contains("[news:ID] or [market:ID]"));
        assert!(p.contains("Never guess a reason"));
        assert!(p.contains("Give no advice"));
    }
}
