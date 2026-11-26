//! MetaImage (`.mha` / `.mhd`) files in the MPR viewer (plan-79 Phase 1).
//!
//! An in-memory volume, like the phantom: the worker sends `SeriesViewerWl`
//! and `MprVolumeReady`, never `SeriesViewerDone` (that would rebuild the
//! volume from the empty streamed-frame inbox). No DICOM is created; the tab's
//! patient is a placeholder named after the file's folder, so the files of one
//! folder group together.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::Instant;

use log::{info, warn};
use sha2::{Digest, Sha256};

use super::DicomBrowserApp;
use super::recent_items::RecentItemMetadata;
use super::tab_ids::CancelOnDrop;
use super::tree_actions::patient_info_from_tag;
use super::types::{PatientTag, TabContent, TabGroup, TabId, TaskResult, ViewerTabInit};
use crate::model::metaimage::{self, MetaImageHeader, ModalityChoice};
use crate::ui::metaimage_list::{MetaImageEntry, MetaImageListAction, MetaImageListTab};
use crate::ui::mpr_viewer::MprViewer;

/// Dedup-key prefix of a MetaImage MPR tab: `metaimage:<canonical path>`.
/// Such a tab lives only in memory (a workspace does not save it).
pub(super) const METAIMAGE_TAB_PREFIX: &str = "metaimage:";

impl DicomBrowserApp {
    /// A `.mha` / `.mhd` opened like any other file (menu, drop, CLI, recent).
    pub(super) fn open_metaimage_file(&mut self, path: PathBuf) {
        if self.open_metaimage(&path, ModalityChoice::Auto) {
            self.record_recent_local_file(&path, Some(&RecentItemMetadata::for_local_path(&path)));
        }
    }

    /// Open `path` into an MPR tab, or focus the tab it already has. Returns
    /// whether a tab shows it now.
    fn open_metaimage(&mut self, path: &Path, modality: ModalityChoice) -> bool {
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let series_uid = format!("{METAIMAGE_TAB_PREFIX}{}", path.display());
        if let Some(idx) = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Mpr { series_uid: u, .. } if *u == series_uid),
        ) {
            self.active_tab = idx;
            self.show_viewer = true;
            if modality != ModalityChoice::Auto {
                self.status = format!(
                    "{} is already open; close its tab to open it as {}",
                    file_name(&path),
                    modality.label()
                );
            }
            return true;
        }
        // The header is a few hundred bytes: read here, so a file that is not
        // a readable MetaImage never opens a tab.
        let header = match metaimage::read_header(&path) {
            Ok(h) => h,
            Err(e) => {
                warn!("[MHA] {}: {e}", path.display());
                self.status = format!("Cannot open {}: {e}", file_name(&path));
                return false;
            }
        };

        let patient = placeholder_patient(&path);
        let mut viewer = MprViewer::new(patient_info_from_tag(&patient));
        viewer.warnings.extend(
            header
                .notices
                .iter()
                .map(|n| format!("MetaImage header: {n}")),
        );
        let (idx, tab_id) = self.push_tab(ViewerTabInit {
            label: path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "MetaImage".to_owned()),
            detail: Some(format!(
                "MetaImage {}\n{}",
                path.display(),
                header.summary()
            )),
            content: TabContent::Mpr {
                series_uid,
                viewer: Box::new(viewer),
                loading: true,
                total_frames: 0,
                retrieved_instances: 0,
                total_instances: 0,
                reg_sop_uid: None,
            },
            origin_address: String::new(),
            group: TabGroup::of(patient),
        });
        self.active_tab = idx;
        self.show_viewer = true;

        let cancel = Arc::new(AtomicBool::new(false));
        self.tab_pending
            .workers
            .insert(tab_id, CancelOnDrop(Arc::clone(&cancel)));
        let tx = self.task_tx.clone();
        let ctx = self.egui_ctx.clone();
        self.status = format!("Reading {}…", file_name(&path));
        std::thread::spawn(move || load_into_tab(path, header, modality, tab_id, tx, ctx, cancel));
        true
    }

    /// *File → Open MetaImage Folder…*: a list tab of the folder's files,
    /// or the one already listing it.
    pub(super) fn open_metaimage_folder(&mut self, folder: PathBuf) {
        let folder = std::fs::canonicalize(&folder).unwrap_or(folder);
        if let Some(idx) = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::MetaImageList { viewer } if viewer.folder == folder),
        ) {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }
        let rx = self.spawn_metaimage_listing(folder.clone());
        let label = folder
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| folder.display().to_string());
        let (idx, _) = self.push_tab(ViewerTabInit {
            label: format!("MHA {label}"),
            detail: Some(format!("MetaImage files in {}", folder.display())),
            content: TabContent::MetaImageList {
                viewer: Box::new(MetaImageListTab::new(folder, rx)),
            },
            origin_address: String::new(),
            group: TabGroup::Misc,
        });
        self.active_tab = idx;
        self.show_viewer = true;
    }

    pub(super) fn handle_metaimage_list_action(
        &mut self,
        tab_id: TabId,
        action: MetaImageListAction,
    ) {
        match action {
            MetaImageListAction::Open(files) => {
                let n = files.len();
                let mut opened = 0;
                for (path, modality) in files {
                    opened += usize::from(self.open_metaimage(&path, modality));
                }
                if n > 1 {
                    self.status = format!("Opened {opened} of {n} MetaImage files");
                }
            }
            MetaImageListAction::Refresh => {
                let Some(folder) =
                    self.instance_tabs
                        .iter()
                        .find(|t| t.id == tab_id)
                        .and_then(|t| match &t.content {
                            TabContent::MetaImageList { viewer } => Some(viewer.folder.clone()),
                            _ => None,
                        })
                else {
                    return;
                };
                let rx = self.spawn_metaimage_listing(folder);
                if let Some(TabContent::MetaImageList { viewer }) = self
                    .instance_tabs
                    .iter_mut()
                    .find(|t| t.id == tab_id)
                    .map(|t| &mut t.content)
                {
                    viewer.set_listing(rx);
                }
            }
        }
    }

    /// Read the headers of `folder`'s MetaImage files on a worker.
    fn spawn_metaimage_listing(&self, folder: PathBuf) -> mpsc::Receiver<Vec<MetaImageEntry>> {
        let (tx, rx) = mpsc::channel();
        let ctx = self.egui_ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(list_folder(&folder));
            ctx.request_repaint();
        });
        rx
    }
}

/// The MetaImage files directly in `folder` (not in subfolders), by name.
fn list_folder(folder: &Path) -> Vec<MetaImageEntry> {
    let started = Instant::now();
    let mut paths: Vec<PathBuf> = match std::fs::read_dir(folder) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_file() && metaimage::is_metaimage_path(p))
            .collect(),
        Err(e) => {
            warn!("[MHA] cannot list {}: {e}", folder.display());
            return Vec::new();
        }
    };
    paths.sort_by_key(|p| file_name(p).to_lowercase());
    let entries: Vec<MetaImageEntry> = paths
        .into_iter()
        .map(|path| MetaImageEntry {
            name: file_name(&path),
            file_bytes: std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0),
            header: metaimage::read_header(&path).map_err(|e| e.to_string()),
            path,
        })
        .collect();
    info!(
        "[MHA] listed {} files in {} ({:.0} ms)",
        entries.len(),
        folder.display(),
        started.elapsed().as_secs_f64() * 1000.0
    );
    entries
}

/// The voxels of `path` into tab `tab_id`. Stops early once `cancel` is set
/// (the tab was closed).
fn load_into_tab(
    path: PathBuf,
    header: MetaImageHeader,
    modality: ModalityChoice,
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
    cancel: Arc<AtomicBool>,
) {
    let started = Instant::now();
    let voxels = match metaimage::read_voxels(&path, &header, &cancel) {
        Ok(v) => v,
        Err(_) if cancel.load(std::sync::atomic::Ordering::Relaxed) => {
            info!("[MHA] tab {tab_id} closed, read cancelled");
            return;
        }
        Err(e) => {
            warn!("[MHA] {}: {e}", path.display());
            let _ = tx.send(TaskResult::SeriesViewerError {
                tab_id,
                error: format!("Cannot read {}: {e}", file_name(&path)),
            });
            ctx.request_repaint();
            return;
        }
    };
    let modality = modality.resolve(&header, &voxels);
    let (wc, ww) = metaimage::initial_window(modality, &voxels);
    let volume = metaimage::to_image_volume(&header, voxels, modality);
    let _ = tx.send(TaskResult::SeriesViewerWl { tab_id, wc, ww });
    let _ = tx.send(TaskResult::MprVolumeReady { tab_id, volume });
    ctx.request_repaint();
    info!(
        "[MHA] tab {tab_id}: {} as {modality} ({}) in {:.1} s",
        path.display(),
        header.summary(),
        started.elapsed().as_secs_f64()
    );
}

/// The made-up patient of a file: one per folder. MetaImage carries no
/// identity, so nothing here comes from the data.
fn placeholder_patient(path: &Path) -> PatientTag {
    let folder = path.parent().unwrap_or(path);
    let hash = Sha256::digest(folder.to_string_lossy().as_bytes());
    let name = folder
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "FOLDER".to_owned());
    PatientTag {
        id: format!("MHA-{}", hex::encode(&hash[..4])),
        name: format!("MHA^{name}"),
        birth_date: String::new(),
        sex: String::new(),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn placeholder_patient_is_per_folder() {
        let a = placeholder_patient(Path::new("/data/case1/ct.mha"));
        let b = placeholder_patient(Path::new("/data/case1/mask.mha"));
        let c = placeholder_patient(Path::new("/data/case2/ct.mha"));
        assert_eq!(a.id, b.id);
        assert_ne!(a.id, c.id);
        assert_eq!(a.name, "MHA^case1");
    }

    #[test]
    fn worker_sends_window_then_volume() {
        let dir = std::env::temp_dir().join(format!("dcmb-mha-w-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("v.mha");
        let mut f = std::fs::File::create(&path).unwrap();
        write!(
            f,
            "NDims = 3\nDimSize = 2 2 2\nElementSpacing = 1 1 2.5\nOffset = -5 -6 -7\n\
             ElementType = MET_SHORT\nElementDataFile = LOCAL\n"
        )
        .unwrap();
        for v in [-1024i16, 0, 40, 100, 200, 300, 1000, -1000] {
            f.write_all(&v.to_le_bytes()).unwrap();
        }
        drop(f);
        let header = metaimage::read_header(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        let id = TabId::FIRST;
        load_into_tab(
            path,
            header,
            ModalityChoice::Auto,
            id,
            tx,
            egui::Context::default(),
            Arc::new(AtomicBool::new(false)),
        );
        let msgs: Vec<TaskResult> = rx.try_iter().collect();
        assert!(matches!(
            msgs[0],
            TaskResult::SeriesViewerWl {
                wc: 40.0,
                ww: 400.0,
                ..
            }
        ));
        let TaskResult::MprVolumeReady { volume, .. } = &msgs[1] else {
            panic!("second message is not the volume");
        };
        assert_eq!(volume.data.shape(), &[2, 2, 2]);
        assert_eq!(volume.origin, [-5.0, -6.0, -7.0]);
        assert_eq!(volume.modality.as_deref(), Some("CT"));
        assert_eq!(msgs.len(), 2, "no SeriesViewerDone for an in-memory volume");
        let _ = std::fs::remove_dir_all(dir);
    }
}
