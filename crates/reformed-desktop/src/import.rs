//! The import page: previews, then runs, `reformed migrate --into-existing` from a Hermes Agent
//! home into this profile. The run itself happens off the paint thread (see `app`).

use eframe::egui::{self, Ui};

use crate::engine::MigrateOutcome;
use crate::proposal_review::sanitize_plain_text;
use crate::ui::styled_button;

/// The last line after a successful import.
pub const RESTART_NOTE: &str = "Reopen the app to use imported settings.";

/// The import page's state.
#[derive(Debug, Default)]
pub struct ImportFlow {
    /// The Hermes home to read; empty means Hermes's own default.
    pub source: String,
    pub busy: bool,
    /// The trimmed source of the last successful preview.
    pub previewed: Option<String>,
    /// What the last run printed.
    pub lines: Vec<String>,
    /// The last import succeeded.
    pub imported: bool,
}

/// The `migrate` arguments for `source` (empty or blank: Hermes's default home).
pub fn args(source: &str, apply: bool) -> Vec<String> {
    let mut args = Vec::new();
    let source = source.trim();
    if !source.is_empty() {
        args.extend(["--from".to_owned(), source.to_owned()]);
    }
    // The profile's home always exists here, and migrate refuses one without this, even to preview.
    args.push("--into-existing".to_owned());
    if apply {
        args.push("--apply".to_owned());
    }
    args
}

impl ImportFlow {
    /// Nothing is running and the folder is the one last previewed successfully.
    pub fn can_import(&self) -> bool {
        !self.busy && self.previewed.as_deref() == Some(self.source.trim())
    }

    /// Marks a run as started and returns its arguments, or `None` when it may not start.
    pub fn begin(&mut self, apply: bool) -> Option<Vec<String>> {
        let allowed = if apply { self.can_import() } else { !self.busy };
        if !allowed {
            return None;
        }
        self.busy = true;
        Some(args(&self.source, apply))
    }

    /// Records how the run for the trimmed `source` ended.
    pub fn finish(&mut self, apply: bool, source: String, result: Result<MigrateOutcome, String>) {
        self.busy = false;
        let ok = matches!(result, Ok(MigrateOutcome { ok: true, .. }));
        self.lines = match result {
            Ok(outcome) => outcome.lines,
            Err(err) => vec![err],
        };
        if !apply {
            self.previewed = ok.then_some(source);
            return;
        }
        self.imported = ok;
        if ok {
            self.lines.push(RESTART_NOTE.to_owned());
        }
    }

    /// Draws the page; returns `(apply, arguments)` for a run the user started.
    pub fn show(&mut self, ui: &mut Ui) -> Option<(bool, Vec<String>)> {
        ui.heading("Import from Hermes Agent");
        ui.label(
            "Preview first to see what would be copied. Import then adds only what this \
             profile lacks and replaces nothing.",
        );
        ui.horizontal(|ui| {
            let label = ui.label("Hermes folder");
            ui.add(
                egui::TextEdit::singleline(&mut self.source)
                    .hint_text("Leave empty for Hermes's default folder"),
            )
            .labelled_by(label.id);
        });
        let mut run = None;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!self.busy, styled_button("Preview"))
                .clicked()
            {
                run = Some(false);
            }
            if ui
                .add_enabled(self.can_import(), styled_button("Import"))
                .clicked()
            {
                run = Some(true);
            }
            if self.busy {
                ui.label("Working…");
            }
        });
        egui::ScrollArea::vertical().show(ui, |ui| {
            for line in &self.lines {
                ui.label(sanitize_plain_text(line));
            }
        });
        let apply = run?;
        self.begin(apply).map(|args| (apply, args))
    }
}
