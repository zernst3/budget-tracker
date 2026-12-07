//! In-app "Import Bank CSV" modal dialog for `/pending` (`RUST-DIOXUS-1`,
//! `RUST-DIOXUS-2`, `RUST-DIOXUS-7`, `SPIRIT-FILE-SIZE-1`).
//!
//! Lets the user pick one or more `.csv` statement exports from Bank of America,
//! Synchrony, Chase, or any bank directly in the browser — or paste CSV text as
//! a fallback — without dropping files into `./imports/bank/`. All parsing,
//! account-digit scrubbing, `tracking_start_date` cutover filtering, and
//! deterministic deduplication run server-side via [`upload_bank_csv`].

use dioxus::prelude::*;

use crate::services::csv_import::MAX_UPLOAD_FILE_BYTES;
use crate::services::{CsvScanResultDto, UploadedCsvFileDto, upload_bank_csv};

/// One browser-selected CSV file staged for upload, with a stable monotonic key
/// so list removal never falls back to loop indices (`RUST-DIOXUS-8`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct StagedCsvFile {
    id: u64,
    filename: String,
    content: String,
    byte_len: usize,
}

/// Props for [`CsvImportDialog`] (`RUST-DIOXUS-2`).
#[derive(Props, Clone, PartialEq)]
pub struct CsvImportDialogProps {
    /// Whether the modal dialog is visible.
    pub open: bool,
    /// Invoked when the user cancels or dismisses the dialog.
    pub on_close: EventHandler<()>,
    /// Invoked with the server summary after an upload finishes.
    pub on_imported: EventHandler<CsvScanResultDto>,
}

/// Build the wire payload from browser-selected files plus optional pasted CSV
/// text. Empty paste buffers are ignored.
#[must_use]
pub(crate) fn build_upload_payload(
    files: &[(String, String)],
    pasted_csv: &str,
) -> Vec<UploadedCsvFileDto> {
    let mut payload: Vec<UploadedCsvFileDto> = files
        .iter()
        .map(|(filename, content)| UploadedCsvFileDto {
            filename: filename.clone(),
            content: content.clone(),
        })
        .collect();
    if !pasted_csv.trim().is_empty() {
        payload.push(UploadedCsvFileDto {
            filename: "pasted.csv".to_owned(),
            content: pasted_csv.to_owned(),
        });
    }
    payload
}

/// Format a [`CsvScanResultDto`] into a concise plain-language status message
/// (`Ok` when error-free, `Err` when any file reported an error).
pub(crate) fn format_upload_summary(result: &CsvScanResultDto) -> Result<String, String> {
    let mut msg = format!(
        "Imported {} new transaction(s) from {} file(s) ({} duplicate(s) skipped, {} pre-cutover skipped",
        result.imported,
        result.files_processed,
        result.skipped_duplicates,
        result.skipped_before_cutover,
    );
    if result.skipped_pending > 0 {
        msg.push_str(&format!(", {} pending skipped", result.skipped_pending));
    }
    msg.push_str(&format!(
        "). {} awaiting triage.",
        result.pending_inbox_size
    ));

    if result.errors.is_empty() {
        Ok(msg)
    } else {
        msg.push_str(&format!(" Notes: {}", result.errors.join(" | ")));
        Err(msg)
    }
}

/// Format byte sizes cleanly for the staged file list (plain integer math).
#[must_use]
fn format_file_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KB", bytes / 1024)
    } else {
        format!("{}.{} MB", bytes / (1024 * 1024), (bytes / 102_400) % 10)
    }
}

/// Dismiss the dialog only when no file read or upload is in flight, clearing
/// staged files and errors so reopening always starts clean.
fn try_close_dialog(
    uploading: Signal<bool>,
    reading_files: Signal<bool>,
    mut staged_files: Signal<Vec<StagedCsvFile>>,
    mut pasted_csv: Signal<String>,
    mut error_msg: Signal<Option<String>>,
    on_close: EventHandler<()>,
) {
    if *uploading.read() || *reading_files.read() {
        return;
    }
    staged_files.set(Vec::new());
    pasted_csv.set(String::new());
    error_msg.set(None);
    on_close.call(());
}

/// Modal dialog for selecting or pasting bank/credit-card CSV exports on
/// `/pending` (`RUST-DIOXUS-2`, `RUST-DIOXUS-3`, `RUST-DIOXUS-7`).
#[component]
#[must_use]
pub fn CsvImportDialog(props: CsvImportDialogProps) -> Element {
    let mut staged_files = use_signal(Vec::<StagedCsvFile>::new);
    let mut next_file_id = use_signal(|| 1_u64);
    let mut input_key = use_signal(|| 1_u64);
    let mut pasted_csv = use_signal(String::new);
    let mut reading_files = use_signal(|| false);
    let mut uploading = use_signal(|| false);
    let mut error_msg = use_signal(|| Option::<String>::None);

    if !props.open {
        return rsx! {};
    }

    let on_close_cb = props.on_close;
    let on_imported_cb = props.on_imported;

    let on_files_change = move |evt: FormEvent| {
        let files = evt.files();
        if files.is_empty() {
            return;
        }
        reading_files.set(true);
        error_msg.set(None);
        spawn(async move {
            let mut read_errors = Vec::new();
            let max_bytes = u64::try_from(MAX_UPLOAD_FILE_BYTES).unwrap_or(u64::MAX);
            for file in files {
                let name = file.name();
                if file.size() > max_bytes {
                    read_errors.push(format!("{name}: exceeds the 5 MB per-file limit"));
                    continue;
                }
                match file.read_string().await {
                    Ok(content) => {
                        if content.trim().is_empty() {
                            read_errors.push(format!("{name}: file is empty"));
                            continue;
                        }
                        let id = *next_file_id.read();
                        next_file_id.set(id + 1);
                        let byte_len = content.len();
                        staged_files.with_mut(|list| {
                            list.push(StagedCsvFile {
                                id,
                                filename: name,
                                content,
                                byte_len,
                            });
                        });
                    }
                    Err(e) => read_errors.push(format!("{name}: could not read file ({e})")),
                }
            }
            if !read_errors.is_empty() {
                error_msg.set(Some(read_errors.join(" | ")));
            }
            // Remount the native file input so removing and re-picking the
            // same file triggers `onchange` reliably.
            let next_key = *input_key.read() + 1;
            input_key.set(next_key);
            reading_files.set(false);
        });
    };

    let on_submit = move |_| {
        if *uploading.read() || *reading_files.read() {
            return;
        }
        let pairs: Vec<(String, String)> = staged_files
            .read()
            .iter()
            .map(|f| (f.filename.clone(), f.content.clone()))
            .collect();
        let paste = pasted_csv.read().clone();
        let payload = build_upload_payload(&pairs, &paste);
        if payload.is_empty() {
            error_msg.set(Some(
                "Choose one or more CSV files or paste CSV text first.".to_owned(),
            ));
            return;
        }

        uploading.set(true);
        error_msg.set(None);
        spawn(async move {
            match upload_bank_csv(payload).await {
                Ok(result) => {
                    if result.files_processed == 0 && !result.errors.is_empty() {
                        error_msg.set(Some(result.errors.join(" | ")));
                        uploading.set(false);
                    } else {
                        staged_files.set(Vec::new());
                        pasted_csv.set(String::new());
                        uploading.set(false);
                        on_imported_cb.call(result);
                    }
                }
                Err(e) => {
                    error_msg.set(Some(format!("Upload failed: {e}")));
                    uploading.set(false);
                }
            }
        });
    };

    let file_count = staged_files.read().len();
    let has_paste = !pasted_csv.read().trim().is_empty();
    let total_sources = file_count + usize::from(has_paste);
    let busy = *uploading.read() || *reading_files.read();
    let import_label = if *uploading.read() {
        "Importing…".to_owned()
    } else if total_sources > 1 {
        format!("Import {total_sources} CSVs")
    } else {
        "Import CSV".to_owned()
    };

    rsx! {
        div {
            class: "modal-backdrop",
            onclick: move |_| try_close_dialog(
                uploading,
                reading_files,
                staged_files,
                pasted_csv,
                error_msg,
                on_close_cb,
            ),
            onkeydown: move |evt: KeyboardEvent| {
                if evt.key() == Key::Escape {
                    try_close_dialog(
                        uploading,
                        reading_files,
                        staged_files,
                        pasted_csv,
                        error_msg,
                        on_close_cb,
                    );
                }
            },
            div {
                class: "modal-dialog",
                role: "dialog",
                aria_modal: "true",
                aria_labelledby: "csv-import-dialog-title",
                tabindex: "-1",
                onmounted: move |evt| {
                    spawn(async move {
                        let _ = evt.set_focus(true).await;
                    });
                },
                onclick: move |evt| evt.stop_propagation(),

                div { class: "modal-dialog__header",
                    h2 { id: "csv-import-dialog-title", class: "modal-dialog__title",
                        "Import Bank / Card CSV"
                    }
                    button {
                        r#type: "button",
                        class: "modal-dialog__close",
                        aria_label: "Close import dialog",
                        disabled: busy,
                        onclick: move |_| try_close_dialog(
                            uploading,
                            reading_files,
                            staged_files,
                            pasted_csv,
                            error_msg,
                            on_close_cb,
                        ),
                        "×"
                    }
                }

                div { class: "modal-dialog__body",
                    p { class: "modal-dialog__hint",
                        "Select one or more CSV exports from Bank of America, Synchrony, Chase, or any bank. Account numbers are scrubbed automatically, rows before your tracking start date are skipped, and overlapping exports deduplicate."
                    }

                    label { class: "csv-dropzone",
                        span { class: "csv-dropzone__title",
                            if *reading_files.read() {
                                "Reading selected CSV file(s)…"
                            } else {
                                "Choose CSV file(s) from your computer"
                            }
                        }
                        span { class: "csv-dropzone__sub",
                            "Supports multiple .csv files at once (up to 5 MB each)"
                        }
                        input {
                            key: "{input_key}",
                            class: "csv-dropzone__input",
                            r#type: "file",
                            accept: ".csv,text/csv",
                            multiple: true,
                            disabled: busy,
                            onchange: on_files_change,
                        }
                    }

                    if !staged_files.read().is_empty() {
                        div { class: "csv-file-list",
                            for file in staged_files.read().iter() {
                                {
                                    let remove_id = file.id;
                                    let size_label = format_file_size(file.byte_len);
                                    rsx! {
                                        div { key: "{file.id}", class: "csv-file-chip",
                                            span { class: "csv-file-chip__name", "{file.filename}" }
                                            span { class: "csv-file-chip__size", "{size_label}" }
                                            button {
                                                r#type: "button",
                                                class: "csv-file-chip__remove",
                                                aria_label: "Remove {file.filename}",
                                                disabled: busy,
                                                onclick: move |_| {
                                                    staged_files.with_mut(|list| {
                                                        list.retain(|f| f.id != remove_id);
                                                    });
                                                },
                                                "Remove"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    label { class: "csv-paste-label", r#for: "csv-paste-textarea",
                        "Or paste CSV rows directly (optional)"
                    }
                    textarea {
                        id: "csv-paste-textarea",
                        class: "csv-paste-box",
                        rows: "4",
                        placeholder: "Date,Description,Amount\n12/02/2026,ShopRite,-54.12",
                        disabled: busy,
                        value: "{pasted_csv}",
                        oninput: move |evt| pasted_csv.set(evt.value()),
                    }

                    if let Some(err) = error_msg.read().as_ref() {
                        p { class: "modal-dialog__error", role: "alert", "{err}" }
                    }
                }

                div { class: "modal-dialog__footer",
                    button {
                        r#type: "button",
                        class: "btn--ghost",
                        disabled: busy,
                        onclick: move |_| try_close_dialog(
                            uploading,
                            reading_files,
                            staged_files,
                            pasted_csv,
                            error_msg,
                            on_close_cb,
                        ),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "pull-btn",
                        disabled: busy || total_sources == 0,
                        onclick: on_submit,
                        "{import_label}"
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn build_upload_payload_combines_files_and_non_empty_paste() {
        let files = vec![(
            "bofa_dec.csv".to_owned(),
            "Date,Description,Amount\n12/01/2026,Rent,-2400.00\n".to_owned(),
        )];
        let only_file = build_upload_payload(&files, "   \n  ");
        assert_eq!(only_file.len(), 1);
        assert_eq!(only_file[0].filename, "bofa_dec.csv");

        let both = build_upload_payload(
            &files,
            "Date,Description,Amount\n12/02/2026,Trader Joes,-48.20\n",
        );
        assert_eq!(both.len(), 2);
        assert_eq!(both[1].filename, "pasted.csv");

        assert!(build_upload_payload(&[], "").is_empty());
    }

    #[test]
    fn format_upload_summary_distinguishes_clean_and_error_outcomes() {
        let clean = CsvScanResultDto {
            folder: "upload".to_owned(),
            files_processed: 2,
            imported: 14,
            skipped_duplicates: 3,
            skipped_before_cutover: 5,
            skipped_pending: 1,
            pending_inbox_size: 14,
            errors: vec![],
        };
        let ok_msg = format_upload_summary(&clean).expect("clean summary returns Ok");
        assert!(ok_msg.contains("14 new transaction(s)"));
        assert!(ok_msg.contains("2 file(s)"));
        assert!(ok_msg.contains("3 duplicate(s) skipped"));
        assert!(ok_msg.contains("5 pre-cutover skipped"));
        assert!(ok_msg.contains("1 pending skipped"));
        assert!(ok_msg.contains("14 awaiting triage"));

        let with_err = CsvScanResultDto {
            errors: vec!["bad.csv: no recognizable bank CSV rows found".to_owned()],
            ..clean
        };
        let err_msg = format_upload_summary(&with_err).expect_err("errors return Err");
        assert!(err_msg.contains("bad.csv"));
    }
}
