//! Gemini model tiers (backlog item 29, owner decision 2026-12-11).
//!
//! The app offers three tiers. Each is either the owner's pick, saved in
//! `ai_model_tiers` (m0026), or, when unset, the model at that position in
//! `GEMINI_MODEL_IDS`. Google's model list (`GET /v1beta/models`) says which
//! models a key can use, but carries no tier, stability or retirement date
//! (checked 2026-12-11, `ORCH-TRAINING-CUTOFF-1`). So the app never guesses a
//! tier: it flags a picked model Google stopped listing, shows the other text
//! models on offer, and the owner picks.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::error::RepositoryError;
use crate::ids::UserId;

/// One of the three model tiers, in `GEMINI_MODEL_IDS` order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModelTier {
    /// The most capable (and busiest) model.
    Pro,
    /// The everyday model.
    Flash,
    /// The light, high-quota model.
    Lite,
}

impl ModelTier {
    /// Every tier, in list order.
    pub const ALL: [Self; 3] = [Self::Pro, Self::Flash, Self::Lite];

    /// The stored name (`ai_model_tiers.tier`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pro => "pro",
            Self::Flash => "flash",
            Self::Lite => "lite",
        }
    }

    /// The name shown to the owner.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pro => "Pro",
            Self::Flash => "Flash",
            Self::Lite => "Lite",
        }
    }

    /// Parse a stored or submitted tier name.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.as_str() == s.trim())
    }

    /// The tier's position in `GEMINI_MODEL_IDS`.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Pro => 0,
            Self::Flash => 1,
            Self::Lite => 2,
        }
    }
}

/// The owner's saved pick for one tier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierPick {
    /// Which tier.
    pub tier: ModelTier,
    /// Google's model id.
    pub model_id: String,
    /// Google's display name when it was picked.
    pub display_name: Option<String>,
    /// When it was last set.
    pub modified_on: DateTime<Utc>,
}

/// One model from Google's model list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogModel {
    /// The id without the `models/` prefix, e.g. `gemini-3.8-flash`.
    pub id: String,
    /// Google's display name.
    pub display_name: String,
    /// Whether it supports `generateContent` (every call the app makes).
    pub generate_content: bool,
}

impl CatalogModel {
    /// Whether this is a model the app could use: a text `generateContent`
    /// model, not a speech, image, video, music, live, embedding or robotics
    /// variant (judged by Google's id naming, since the list has no type).
    #[must_use]
    pub fn is_text_model(&self) -> bool {
        const NOT_TEXT: [&str; 14] = [
            "tts",
            "image",
            "imagen",
            "veo",
            "lyria",
            "live",
            "embedding",
            "robotics",
            "audio",
            "genie",
            "banana",
            "aqa",
            "learnlm",
            "computer-use",
        ];
        let id = self.id.to_ascii_lowercase();
        self.generate_content
            && id.starts_with("gemini")
            && !NOT_TEXT.iter().any(|w| id.contains(w))
    }

    /// Whether Google marks it preview or experimental in its id.
    #[must_use]
    pub fn is_preview(&self) -> bool {
        let id = self.id.to_ascii_lowercase();
        id.contains("preview") || id.contains("exp")
    }
}

/// Where a tier's model comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TierSource {
    /// The owner picked it in the app.
    Picked,
    /// Its position in `GEMINI_MODEL_IDS`.
    Config,
}

/// The model each tier uses: the owner's pick, else the configured model at
/// that position. A tier with neither is left out.
#[must_use]
pub fn effective_tiers(
    configured: &[String],
    picks: &[TierPick],
) -> Vec<(ModelTier, String, TierSource)> {
    ModelTier::ALL
        .into_iter()
        .filter_map(|tier| {
            if let Some(p) = picks.iter().find(|p| p.tier == tier) {
                Some((tier, p.model_id.clone(), TierSource::Picked))
            } else {
                configured
                    .get(tier.index())
                    .map(|m| (tier, m.clone(), TierSource::Config))
            }
        })
        .collect()
}

/// The allow-list the app uses, in tier order (Pro, Flash, Lite), then any
/// further configured models; each model once.
#[must_use]
pub fn effective_model_ids(configured: &[String], picks: &[TierPick]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let tiers = effective_tiers(configured, picks);
    let extras = configured.iter().skip(ModelTier::ALL.len());
    for m in tiers.into_iter().map(|(_, m, _)| m).chain(extras.cloned()) {
        if !out.contains(&m) {
            out.push(m);
        }
    }
    out
}

/// Persistence for the owner's tier picks (`ai_model_tiers`, m0026).
#[async_trait]
pub trait ModelTierRepository: Send + Sync {
    /// Every saved pick (at most one per tier).
    ///
    /// # Errors
    /// [`RepositoryError`] on any persistence failure.
    async fn list(&self) -> Result<Vec<TierPick>, RepositoryError>;

    /// Save `model_id` as `tier`'s model (insert or replace).
    ///
    /// # Errors
    /// [`RepositoryError`] on any persistence failure.
    async fn set(
        &self,
        tier: ModelTier,
        model_id: &str,
        display_name: Option<&str>,
        by: UserId,
        now: DateTime<Utc>,
    ) -> Result<(), RepositoryError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(tier: ModelTier, id: &str) -> TierPick {
        TierPick {
            tier,
            model_id: id.to_owned(),
            display_name: None,
            modified_on: Utc::now(),
        }
    }

    fn cfg() -> Vec<String> {
        [
            "gemini-4-hydrogen",
            "gemini-3.8-flash",
            "gemini-3.5-flash-lite",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    #[test]
    fn with_no_picks_the_config_list_is_unchanged() {
        assert_eq!(effective_model_ids(&cfg(), &[]), cfg());
        let tiers = effective_tiers(&cfg(), &[]);
        assert!(tiers.iter().all(|(_, _, s)| *s == TierSource::Config));
        assert_eq!(
            tiers[1],
            (
                ModelTier::Flash,
                "gemini-3.8-flash".to_owned(),
                TierSource::Config
            )
        );
    }

    #[test]
    fn a_pick_replaces_only_its_tier() {
        let ids = effective_model_ids(&cfg(), &[pick(ModelTier::Pro, "gemini-4-carbon")]);
        assert_eq!(
            ids,
            [
                "gemini-4-carbon",
                "gemini-3.8-flash",
                "gemini-3.5-flash-lite"
            ]
        );
    }

    #[test]
    fn a_model_in_two_tiers_is_listed_once_and_extras_follow() {
        let mut c = cfg();
        c.push("gemini-extra".to_owned());
        let ids = effective_model_ids(&c, &[pick(ModelTier::Lite, "gemini-3.8-flash")]);
        assert_eq!(
            ids,
            ["gemini-4-hydrogen", "gemini-3.8-flash", "gemini-extra"]
        );
    }

    #[test]
    fn picks_fill_tiers_the_config_does_not_have() {
        let ids = effective_model_ids(&[], &[pick(ModelTier::Flash, "gemini-3.8-flash")]);
        assert_eq!(ids, ["gemini-3.8-flash"]);
    }

    #[test]
    fn tiers_round_trip_their_names() {
        for t in ModelTier::ALL {
            assert_eq!(ModelTier::parse(t.as_str()), Some(t));
        }
        assert_eq!(ModelTier::parse("ultra"), None);
    }

    #[test]
    fn only_text_generate_content_models_count() {
        let m = |id: &str, gc: bool| CatalogModel {
            id: id.to_owned(),
            display_name: id.to_owned(),
            generate_content: gc,
        };
        assert!(m("gemini-4-carbon", true).is_text_model());
        assert!(m("gemini-3.1-pro-preview", true).is_text_model());
        assert!(m("gemini-3.1-pro-preview", true).is_preview());
        assert!(!m("gemini-3.8-flash-tts", true).is_text_model());
        assert!(!m("gemini-3.1-flash-image", true).is_text_model());
        assert!(!m("gemini-embedding-2", false).is_text_model());
        assert!(!m("gemini-3.8-live", true).is_text_model());
        assert!(!m("gemini-4-carbon", false).is_text_model());
        assert!(!m("gemma-4", true).is_text_model());
    }
}
