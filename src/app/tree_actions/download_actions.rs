use std::sync::Arc;

use crate::backend::trans_move::{TransMoveSource, TransMoveSpec};
use crate::config::AppSettings;

use super::super::DicomBrowserApp;

impl DicomBrowserApp {
    /// Open a "Download…" folder picker for the selected scope and, once a
    /// folder is chosen, start the transfer into it (plan-42 §3.2).
    ///
    /// The scope is built by the same [`build_trans_move_spec`] Trans-Move uses,
    /// so all four levels work and an unexpanded tree is filled in by the worker
    /// (`build_shards` queries any series or instance list left empty).
    ///
    /// [`build_trans_move_spec`]: DicomBrowserApp::build_trans_move_spec
    pub(super) fn handle_download(
        &mut self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
        ctx: &egui::Context,
    ) {
        let Some(backend) = self.browser().backend.as_ref() else {
            self.status = "No active backend to download from.".to_owned();
            return;
        };
        let source = TransMoveSource::Backend(Arc::clone(backend));

        let Some(spec) = self.build_trans_move_spec(pi, si, ri, ii) else {
            self.status = "Nothing to download for this selection.".to_owned();
            return;
        };

        self.pick_folder_and_download(spec, source, ctx);
    }

    /// Ask for a target folder and download `spec` into it. Shared by the
    /// tree's *Download…* and the selection tab's (plan-78).
    pub(super) fn pick_folder_and_download(
        &mut self,
        spec: TransMoveSpec,
        source: TransMoveSource,
        ctx: &egui::Context,
    ) {
        // Before the picker: a folder picked for a download that cannot start
        // is a question asked for nothing.
        if self.trans_move_dialog.is_running() {
            self.trans_move_dialog.open = true;
            self.status = super::super::trans_move::TRANSFER_BUSY.to_owned();
            return;
        }

        // The native picker blocks the frame while it is open, as everywhere
        // else in the app (Create Zip, Anonymize, Extract Data).
        let mut dialog = rfd::FileDialog::new().set_title("Download to folder");
        if let Some(start) = AppSettings::load_or_default().download_start_dir() {
            dialog = dialog.set_directory(start);
        }
        let Some(dir) = dialog.pick_folder() else {
            // Cancelled — nothing started, nothing to report.
            return;
        };
        AppSettings::remember_download_dir(&dir);

        self.start_download(spec, source, &dir, ctx);
    }
}
