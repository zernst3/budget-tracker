//! Data Backups card rendered on `/account` (Settings).
//!
//! Displays the configured backup destination (`BACKUP_DIR`, e.g. Google Drive),
//! the automatic change-detected backup cadence, recent dated `.dump` snapshots,
//! and a one-click **Back up now** button.

use dioxus::prelude::*;

use crate::services::{BackupStatusDto, get_backup_status, trigger_manual_backup};

/// Data Backups card for `/account`.
#[component]
#[must_use]
pub fn BackupCard() -> Element {
    let mut refresh = use_signal(|| 0_u32);
    let mut backing_up = use_signal(|| false);
    let mut banner: Signal<Option<Result<String, String>>> = use_signal(|| None);

    let status_res = use_resource(move || {
        let _ = refresh();
        async move { get_backup_status().await }
    });

    let on_backup_now = move |_| {
        if backing_up() {
            return;
        }
        backing_up.set(true);
        banner.set(None);
        spawn(async move {
            match trigger_manual_backup().await {
                Ok(res) => {
                    let size_lbl = format_bytes(res.size_bytes);
                    let prune_note = if res.pruned > 0 {
                        format!(" (pruned {} older)", res.pruned)
                    } else {
                        String::new()
                    };
                    banner.set(Some(Ok(format!(
                        "Saved {} ({size_lbl}){prune_note}.",
                        res.filename
                    ))));
                    refresh.set(refresh().wrapping_add(1));
                }
                Err(e) => banner.set(Some(Err(format!("Backup failed: {e}")))),
            }
            backing_up.set(false);
        });
    };

    rsx! {
        section { class: "account-card account-card--wide",
            h2 { class: "account-card__title", "Database backups" }
            p { class: "account-card__lead",
                "While the app is open, it automatically checks for data changes and saves "
                "a dated Postgres snapshot only when something changed (pointing "
                code { "BACKUP_DIR" }
                " at your Google Drive folder syncs every snapshot automatically)."
            }

            match &*status_res.read() {
                None => rsx! { p { class: "loading-text", "Loading backup status…" } },
                Some(Err(e)) => rsx! {
                    p { class: "account-card__error", role: "alert",
                        "Could not load backup status: {e}"
                    }
                },
                Some(Ok(snap)) => rsx! {
                    BackupStatusBody {
                        snap: snap.clone(),
                        backing_up: backing_up(),
                        banner: banner(),
                        on_backup_now,
                    }
                },
            }
        }
    }
}

#[component]
fn BackupStatusBody(
    snap: BackupStatusDto,
    backing_up: bool,
    banner: Option<Result<String, String>>,
    on_backup_now: EventHandler<MouseEvent>,
) -> Element {
    let schedule_label = if snap.interval_secs == 0 {
        "Auto-backup paused (BACKUP_INTERVAL_SECS=0)".to_owned()
    } else if snap.interval_secs.is_multiple_of(60) {
        let mins = snap.interval_secs / 60;
        format!("Auto-backup every {mins} min when data changes")
    } else {
        format!(
            "Auto-backup every {}s when data changes",
            snap.interval_secs
        )
    };

    let last_summary = match (&snap.last_filename, snap.last_size_bytes) {
        (Some(name), Some(sz)) => format!("{name} ({})", format_bytes(sz)),
        _ => "No dated backups yet".to_owned(),
    };

    rsx! {
        div { class: "backup-meta",
            p { class: "text-muted",
                strong { "Folder: " }
                code { "{snap.backup_dir}" }
            }
            p { class: "text-muted",
                strong { "Schedule: " }
                "{schedule_label} · Keeps latest {snap.keep_count} dated snapshots"
            }
            p { class: "text-muted",
                strong { "Latest snapshot: " }
                "{last_summary}"
            }
        }

        div { class: "settings-income-row",
            button {
                class: "pull-btn",
                r#type: "button",
                disabled: backing_up,
                onclick: move |evt| on_backup_now.call(evt),
                if backing_up { "Backing up…" } else { "Back up now" }
            }
            span { class: "text-muted", "{snap.last_outcome}" }
        }

        if let Some(err) = &snap.last_error {
            p { class: "text-error", role: "alert", "Last auto-backup error: {err}" }
        }
        if let Some(res) = &banner {
            match res {
                Ok(msg) => rsx! { p { class: "pull-status pull-status--ok", "{msg}" } },
                Err(msg) => rsx! { p { class: "pull-status pull-status--err", role: "alert", "{msg}" } },
            }
        }

        if !snap.recent_files.is_empty() {
            div { class: "envelope-table-wrap", style: "margin-top: 0.9rem;",
                table { class: "envelope-table",
                    thead {
                        tr {
                            th { "Recent dated snapshots" }
                            th { "Size" }
                        }
                    }
                    tbody {
                        for file in snap.recent_files.iter() {
                            tr { key: "{file.filename}",
                                td { code { "{file.filename}" } }
                                td { "{format_bytes(file.size_bytes)}" }
                            }
                        }
                    }
                }
            }
        }

        p { class: "account-card__hint",
            "Restore any snapshot with: "
            code { "pg_restore --clean --if-exists -d \"$DATABASE_URL\" <snapshot>.dump" }
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes >= MIB {
        let tenths = (bytes * 10) / MIB;
        format!("{}.{} MB", tenths / 10, tenths % 10)
    } else if bytes >= KIB {
        let tenths = (bytes * 10) / KIB;
        format!("{}.{} KB", tenths / 10, tenths % 10)
    } else {
        format!("{bytes} B")
    }
}
