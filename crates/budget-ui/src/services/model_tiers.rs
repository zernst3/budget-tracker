//! Gemini model tiers: the daily model check and one-click tier picks
//! (backlog item 29, owner decision 2026-12-11).
//!
//! - **Check:** Google's model list (`GET /v1beta/models`) is read at most once
//!   a day per server process (when the AI review panel asks, or on "Check
//!   now"). It flags a tier whose model Google no longer lists and shows the
//!   other text models the key can use. Google's list has no tier, stability
//!   or retirement date (`ORCH-TRAINING-CUTOFF-1`), so the app never assigns a
//!   tier on its own.
//! - **Pick:** the owner sets a tier's model with one click; the pick is saved
//!   in `ai_model_tiers` (m0026) and takes over that tier's slot in
//!   `GEMINI_MODEL_IDS` for every AI feature ([`allowed_model_ids`]).
//!
//! [`allowed_model_ids`]: crate::services::portfolio_review::allowed_model_ids

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

/// One tier as the panel shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TierStatusDto {
    /// The stored tier name (`pro`, `flash`, `lite`), sent back to pick.
    pub tier: String,
    /// "Pro", "Flash" or "Lite".
    pub label: String,
    /// The model the tier uses.
    pub model_id: String,
    /// Google's display name, when known.
    pub display_name: Option<String>,
    /// Whether the owner picked it here (else it comes from `GEMINI_MODEL_IDS`).
    pub picked: bool,
    /// Whether Google's list still offers it; `None` when the list could not
    /// be read.
    pub listed: Option<bool>,
}

/// A text model Google offers that no tier uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferedModelDto {
    /// Google's model id.
    pub id: String,
    /// Google's display name.
    pub display_name: String,
    /// Marked preview or experimental in its id.
    pub preview: bool,
}

/// The model check the panel renders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCheckDto {
    /// Pro, Flash, Lite (those with a model).
    pub tiers: Vec<TierStatusDto>,
    /// Other text models on offer, stable ones first.
    pub offered: Vec<OfferedModelDto>,
    /// When Google's list was last read (home time zone), if it was.
    pub checked_at: Option<String>,
    /// Why the list is missing, when it is.
    pub note: Option<String>,
}

#[cfg(feature = "server")]
pub(crate) mod server {
    //! Process-wide caches: the saved picks (so the sync allow-list reads them)
    //! and Google's list (read at most once a day, `SPIRIT-OPTIMIZE-1`).

    use std::sync::{Mutex, RwLock};
    use std::time::{Duration, Instant};

    use budget_domain::ai_models::{
        CatalogModel, ModelTier, TierPick, TierSource, effective_tiers,
    };
    use chrono::{DateTime, Utc};

    use super::{ModelCheckDto, OfferedModelDto, TierStatusDto};
    use crate::server_state::{PortfolioAdvisorMode, PortfolioState};

    /// How long a read of Google's list is reused.
    const CATALOG_TTL: Duration = Duration::from_hours(24);

    static PICKS: RwLock<Vec<TierPick>> = RwLock::new(Vec::new());
    /// When the list was read (for the TTL), when (for display), and the list.
    type CachedCatalog = Option<(Instant, DateTime<Utc>, Vec<CatalogModel>)>;
    static CATALOG: Mutex<CachedCatalog> = Mutex::new(None);

    /// The last-read saved picks (empty until first read).
    pub(crate) fn cached_picks() -> Vec<TierPick> {
        PICKS.read().map(|p| p.clone()).unwrap_or_default()
    }

    /// Re-read the saved picks into the cache. A failed read keeps the last
    /// known picks and is logged: the tiers then fall back as before.
    pub(crate) async fn refresh_picks(state: &PortfolioState) {
        let Some(repo) = &state.model_tiers else {
            return;
        };
        match repo.list().await {
            Ok(picks) => {
                if let Ok(mut guard) = PICKS.write() {
                    *guard = picks;
                }
            }
            Err(e) => tracing::warn!(error = %e, "model tiers: could not read saved picks"),
        }
    }

    /// Google's list, from the cache unless `force` or a day has passed.
    pub(crate) async fn catalog(
        state: &PortfolioState,
        force: bool,
    ) -> Result<(DateTime<Utc>, Vec<CatalogModel>), String> {
        if !force
            && let Ok(guard) = CATALOG.lock()
            && let Some((at, when, list)) = guard.as_ref()
            && at.elapsed() < CATALOG_TTL
        {
            return Ok((*when, list.clone()));
        }
        let PortfolioAdvisorMode::Real { vault } = &state.advisor_mode else {
            return Err(
                "The model check needs a Gemini key (it is off with AI_MODE=mock).".to_owned(),
            );
        };
        let list = budget_infrastructure::list_gemini_models(vault.as_ref())
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "model tiers: Google's model list could not be read");
                "Google's model list could not be read right now; try Check now later.".to_owned()
            })?;
        let now = Utc::now();
        if let Ok(mut guard) = CATALOG.lock() {
            *guard = Some((Instant::now(), now, list.clone()));
        }
        Ok((now, list))
    }

    /// Build the panel's view from the configured list, the picks and
    /// (when read) Google's list.
    pub(crate) fn check_dto(
        configured: &[String],
        picks: &[TierPick],
        catalog: Result<(DateTime<Utc>, Vec<CatalogModel>), String>,
    ) -> ModelCheckDto {
        let (checked_at, models, note) = match catalog {
            Ok((when, list)) => (
                Some(crate::services::portfolio_review::format_et(when)),
                Some(list),
                None,
            ),
            Err(note) => (None, None, Some(note)),
        };
        let tiers: Vec<(ModelTier, String, TierSource)> = effective_tiers(configured, picks);
        let used: Vec<&str> = tiers.iter().map(|(_, m, _)| m.as_str()).collect();
        let tier_dtos = tiers
            .iter()
            .map(|(tier, model_id, source)| {
                let listed = models
                    .as_ref()
                    .map(|l| l.iter().find(|m| &m.id == model_id));
                TierStatusDto {
                    tier: tier.as_str().to_owned(),
                    label: tier.label().to_owned(),
                    model_id: model_id.clone(),
                    display_name: listed
                        .flatten()
                        .map(|m| m.display_name.clone())
                        .or_else(|| {
                            picks
                                .iter()
                                .find(|p| p.tier == *tier)
                                .and_then(|p| p.display_name.clone())
                        }),
                    picked: *source == TierSource::Picked,
                    listed: listed.map(|m| m.is_some()),
                }
            })
            .collect();
        let mut offered: Vec<OfferedModelDto> = models
            .unwrap_or_default()
            .into_iter()
            .filter(|m| m.is_text_model() && !used.contains(&m.id.as_str()))
            .map(|m| OfferedModelDto {
                preview: m.is_preview(),
                id: m.id,
                display_name: m.display_name,
            })
            .collect();
        // Stable first, then newest-looking ids first (Google's list has no
        // dates; ids carry the version).
        offered.sort_by(|a, b| a.preview.cmp(&b.preview).then(b.id.cmp(&a.id)));
        ModelCheckDto {
            tiers: tier_dtos,
            offered,
            checked_at,
            note,
        }
    }

    #[cfg(test)]
    mod tests {
        #![allow(clippy::unwrap_used)]

        use super::*;

        fn cat(ids: &[&str]) -> Vec<CatalogModel> {
            ids.iter()
                .map(|id| CatalogModel {
                    id: (*id).to_owned(),
                    display_name: format!("Name {id}"),
                    generate_content: true,
                })
                .collect()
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
        fn a_model_google_stopped_listing_is_flagged_and_others_are_offered() {
            let list = cat(&[
                "gemini-3.8-flash",
                "gemini-3.5-flash-lite",
                "gemini-4-carbon",
                "gemini-3.1-pro-preview",
                "gemini-3.8-flash-tts",
            ]);
            let dto = check_dto(&cfg(), &[], Ok((Utc::now(), list)));
            assert_eq!(dto.tiers.len(), 3);
            assert_eq!(dto.tiers[0].listed, Some(false), "hydrogen is gone");
            assert_eq!(dto.tiers[1].listed, Some(true));
            assert!(!dto.tiers[0].picked);
            let ids: Vec<&str> = dto.offered.iter().map(|o| o.id.as_str()).collect();
            assert_eq!(
                ids,
                ["gemini-4-carbon", "gemini-3.1-pro-preview"],
                "stable first, no tts"
            );
            assert!(dto.note.is_none() && dto.checked_at.is_some());
        }

        #[test]
        fn without_googles_list_the_tiers_still_show_with_a_note() {
            let dto = check_dto(&cfg(), &[], Err("offline".to_owned()));
            assert_eq!(dto.tiers.len(), 3);
            assert!(dto.tiers.iter().all(|t| t.listed.is_none()));
            assert!(dto.offered.is_empty());
            assert_eq!(dto.note.as_deref(), Some("offline"));
        }

        #[test]
        fn a_pick_shows_as_picked_with_its_name() {
            let picks = vec![TierPick {
                tier: ModelTier::Pro,
                model_id: "gemini-4-carbon".to_owned(),
                display_name: Some("Gemini 4 Carbon".to_owned()),
                modified_on: Utc::now(),
            }];
            let dto = check_dto(&cfg(), &picks, Err("offline".to_owned()));
            assert_eq!(dto.tiers[0].model_id, "gemini-4-carbon");
            assert!(dto.tiers[0].picked);
            assert_eq!(
                dto.tiers[0].display_name.as_deref(),
                Some("Gemini 4 Carbon")
            );
        }
    }
}

/// The model check: each tier's model (flagged when Google stopped listing
/// it) and the other text models on offer. `force` re-reads Google's list
/// now instead of using today's copy.
///
/// # Errors
/// `ServerFnError` (401) without a valid session.
#[allow(clippy::unused_async)]
#[server]
pub async fn model_check(force: bool) -> Result<ModelCheckDto, ServerFnError> {
    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let _user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;
    server::refresh_picks(&state).await;
    let configured = crate::services::portfolio_review::configured_model_ids();
    let catalog = server::catalog(&state, force).await;
    Ok(server::check_dto(
        &configured,
        &server::cached_picks(),
        catalog,
    ))
}

/// Use `model_id` for `tier` (`pro`, `flash` or `lite`). The model must be one
/// Google's list offers for text `generateContent` (read fresh, never typed).
///
/// # Errors
/// `ServerFnError` (401) without a valid session; 400 for an unknown tier or a
/// model Google does not offer; 503 when Google's list cannot be read; 500 on
/// a save failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn set_model_tier(
    tier: String,
    model_id: String,
) -> Result<ModelCheckDto, ServerFnError> {
    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;
    use budget_domain::ai_models::ModelTier;

    let bad = |message: String, code: u16| ServerFnError::ServerError {
        message,
        code,
        details: None,
    };
    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;
    let tier = ModelTier::parse(&tier).ok_or_else(|| bad(format!("unknown tier '{tier}'"), 400))?;
    let Some(repo) = state.model_tiers.clone() else {
        return Err(bad("model picks are not available here".to_owned(), 503));
    };
    let (when, list) = server::catalog(&state, true)
        .await
        .map_err(|e| bad(e, 503))?;
    let model = list
        .iter()
        .find(|m| m.id == model_id && m.is_text_model())
        .ok_or_else(|| {
            bad(
                format!("Google does not offer '{model_id}' as a text model"),
                400,
            )
        })?;
    repo.set(
        tier,
        &model.id,
        Some(model.display_name.as_str()),
        user.id(),
        chrono::Utc::now(),
    )
    .await
    .map_err(|e| bad(e.to_string(), 500))?;
    tracing::info!(tier = tier.as_str(), model = %model.id, "model tiers: owner picked a model");
    server::refresh_picks(&state).await;
    let configured = crate::services::portfolio_review::configured_model_ids();
    Ok(server::check_dto(
        &configured,
        &server::cached_picks(),
        Ok((when, list)),
    ))
}
