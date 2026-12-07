//! Investment-advisor adapters for AI Portfolio Insights
//! (`docs/AI_FEATURE_DESIGN.md §Phase 4`).
//!
//! - [`wire`] — the Gemini wire DTOs + `parse_advisor_response`, the single
//!   wire→domain boundary (§0.3/§0.5). `pub(crate)`: never crosses the crate
//!   surface (the domain types do).
//! - [`mock`] — [`MockInvestmentAdvisor`], the fixture-driven advisor that parses
//!   captured Gemini-shaped JSON through the SAME `parse_advisor_response` path
//!   the real (Phase-6) adapter will. The whole reconciliation firewall is proven
//!   against this mock before any real Gemini byte.
//!
//! - [`gemini`] — the real [`GeminiAdvisor`] HTTP adapter (Phase 6): builds the
//!   grounding prompt, calls Google's Generative Language `generateContent`
//!   endpoint with the §0.5 `responseSchema`, hashes the prompt, and parses the
//!   response through the SAME `parse_advisor_response` path the mock uses.
//! - [`triage`] — [`GeminiTriageSuggester`] + deterministic offline heuristic
//!   for pending-inbox auto-fill suggestions (never mutates DB state).
//! - [`assistant`] — [`GeminiBudgetAssistant`] + deterministic offline parser
//!   for natural-language Propose -> Confirm budget actions.

pub mod assistant;
pub mod gemini;
pub mod mock;
pub mod trade_intake;
pub mod triage;
pub(crate) mod wire;

pub use assistant::{
    AssistantAction, AssistantContext, AssistantProposal, AssistantTxnRef, GeminiBudgetAssistant,
    PendingPlaceholderItem, propose_budget_action_heuristic,
};
pub use gemini::{GEMINI_API_KEY_SECRET, GeminiAdvisor};
pub use mock::{MOCK_MODEL_ID, MockInvestmentAdvisor, MockMode};
pub use trade_intake::{
    GeminiTradeIntake, ParsedTradeAction, TradeConfirmationProposal, TradeEventKind,
    parse_gemini_trade_response, parse_trade_confirmation_heuristic,
};
pub use triage::{
    GeminiTriageSuggester, SuggestedTreatment, TriageLearnedExample, TriagePromptCategory,
    TriagePromptFund, TriagePromptRow, TriageSuggestion, normalize_merchant_key,
    suggest_triage_heuristic, suggest_triage_heuristic_with_history,
};
