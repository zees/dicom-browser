use super::spawn::{spawn_stream, spawn_task};
use log::warn;

use crate::dicomhelper::open::open_lenient;

use crate::ui::attribute_editor::AttributeEditorDialog;
use crate::ui::sr_viewer::SrViewer;

use super::DicomBrowserApp;
use super::instance_title::instance_title;
use super::recent_items::RecentItemMetadata;
use super::types::{
    DiffSource, PatientTag, SpecializedViewAction, TabContent, TabGroup, TabId, TaskResult,
    ViewerTabInit,
};

impl DicomBrowserApp {
    /// Open a loose DICOM file in the viewer that suits it: an Encapsulated
    /// PDF in its preview (plan-63 §6), anything else in the attribute tree.
    pub(super) fn open_local_instance_file(&mut self, path: std::path::PathBuf) {
        self.open_local_file(path, true, true);
    }

    /// Open a loose DICOM file in the attribute tree, whatever it holds.
    pub(super) fn open_local_instance_attributes(&mut self, path: std::path::PathBuf) {
        self.open_local_file(path, false, true);
    }

    /// Open an instance a DICOM trace captured (plan-65). Its file lives in
    /// the trace tab's temporary directory, so it stays out of Recent items.
    pub(super) fn open_captured_instance(&mut self, path: std::path::PathBuf) {
        self.open_local_file(path, true, false);
    }

    fn open_local_file(&mut self, path: std::path::PathBuf, preview_pdf: bool, recent: bool) {
        let obj = open_lenient(&path).ok();
        if recent {
            let recent_metadata = obj
                .as_ref()
                .map(|obj| RecentItemMetadata::from_dicom_object(&path, obj))
                .unwrap_or_else(|| RecentItemMetadata::for_local_path(&path));
            self.record_recent_local_file(&path, Some(&recent_metadata));
        }
        if preview_pdf
            && let Some(obj) = obj
                .as_ref()
                .filter(|o| crate::dicomhelper::encapsulated_doc::object_is_encapsulated_pdf(o))
        {
            self.open_local_pdf_object(&path, obj);
            return;
        }
        let sop_uid = obj
            .as_ref()
            .and_then(|o| {
                o.element_by_name("SOPInstanceUID")
                    .ok()
                    .and_then(|e| e.to_str().ok())
                    .map(|s| s.into_owned())
            })
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let modality = obj
            .as_ref()
            .and_then(|o| {
                o.element_by_name("Modality")
                    .ok()
                    .and_then(|e| e.to_str().ok())
                    .map(|s| s.into_owned())
            })
            .unwrap_or_default();
        let sop_class_uid = obj
            .as_ref()
            .and_then(|o| {
                o.element_by_name("SOPClassUID")
                    .ok()
                    .and_then(|e| e.to_str().ok())
                    .map(|s| s.into_owned())
            })
            .unwrap_or_default();
        let specialized_view = SpecializedViewAction::for_instance(&modality, &sop_class_uid);
        // A file that would not parse has no demographics either; such a tab is
        // filed under the empty patient rather than guessed at.
        let group = TabGroup::of(
            obj.as_ref()
                .map(PatientTag::from_object)
                .unwrap_or_default(),
        );
        // A file that wouldn't parse at all has no attributes to title the tab
        // with; "FS" then marks it as a local-filesystem object.
        let title = obj.as_ref().map(instance_title);

        if let Some(idx) = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Attribute { sop_uid: u, .. } if *u == sop_uid),
        ) {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }

        let mut viewer = AttributeEditorDialog::default();
        match obj {
            Some(o) => viewer.open_object(path.clone(), o),
            None => viewer.open_file(&path),
        }
        // A loose file belongs to no backend, so it is not editable (plan-55
        // decision 1); opening its folder as a connection makes it so.
        viewer.set_edit_capability(crate::ui::attribute_editor::EditCapability::ReadOnly(
            super::attr_edit::READ_ONLY_NOT_FOLDER.to_owned(),
        ));
        let (label, detail) = match title {
            Some(title) => (title.label, title.detail),
            None => ("FS".to_owned(), None),
        };
        self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: group.clone(),
            label,
            detail,
            content: TabContent::Attribute {
                sop_uid: sop_uid.clone(),
                path: path.clone(),
                diff_source: DiffSource::Local {
                    sop_uid,
                    path: path.clone(),
                    label: path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    group,
                },
                specialized_view,
                viewer: Box::new(viewer),
                loading: false,
                edit: None,
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_viewer = true;
    }

    pub(super) fn open_local_structured_report_file(&mut self, path: std::path::PathBuf) {
        let Ok(obj) = open_lenient(&path) else {
            self.status = format!("Could not parse local SR file: {}", path.display());
            return;
        };

        let sop_uid = obj
            .element_by_name("SOPInstanceUID")
            .ok()
            .and_then(|e| e.to_str().ok())
            .map(|s| s.into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());

        if let Some(idx) = self.instance_tabs.iter().position(|t| {
            matches!(&t.content, TabContent::StructuredReport { sop_uid: u, .. } if *u == sop_uid)
        }) {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }

        let mut viewer = SrViewer::default();
        viewer.parse_object(&obj);
        let title = instance_title(&obj);
        let group = TabGroup::of(PatientTag::from_object(&obj));

        self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: group.clone(),
            label: title.label,
            detail: title.detail,
            content: TabContent::StructuredReport {
                sop_uid: sop_uid.clone(),
                diff_source: DiffSource::Local {
                    sop_uid,
                    path: path.clone(),
                    label: path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    group,
                },
                viewer,
                loading: false,
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_viewer = true;
    }

    /// Open the MLC viewer for an RT Plan loaded from disk. Mirrors
    /// [`Self::open_mlc_viewer`] but loads the plan directly by path instead of
    /// re-fetching it through a backend (which a local file lacks).
    pub(super) fn open_local_mlc_viewer(
        &mut self,
        sop_uid: String,
        path: std::path::PathBuf,
        // Patient of the plan tab this was opened from.
        group: TabGroup,
        // Beam Number to open on, when the caller asked for a particular beam.
        preselect_beam: Option<i32>,
    ) -> TabId {
        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::MlcLeaves { sop_uid: u, .. } if *u == sop_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            if let Some(number) = preselect_beam
                && let Some(TabContent::MlcLeaves { viewer, .. }) =
                    self.instance_tabs.get_mut(idx).map(|t| &mut t.content)
            {
                viewer.request_beam_number(number);
            }
            return self.instance_tabs[idx].id;
        }

        let mut viewer = Box::new(crate::ui::mlc_view::MlcView::default());
        if let Some(number) = preselect_beam {
            viewer.request_beam_number(number);
        }
        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group,
            label: "MLC".to_owned(),
            detail: None,
            content: TabContent::MlcLeaves {
                sop_uid,
                viewer,
                loading: true,
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;

        spawn_stream(
            "load_rtplan_for_mlc_tab_from_path",
            self.worker(),
            move |w| {
                super::rtplan_worker::load_rtplan_for_mlc_tab_from_path(path, tab_id, w);
            },
        );

        tab_id
    }

    /// Open the DoseReference viewer for an RT Plan loaded from disk. Mirrors
    /// [`Self::open_dose_ref_viewer`] but loads the plan directly by path
    /// instead of re-fetching it through a backend (which a local file lacks).
    pub(super) fn open_local_dose_ref_viewer(
        &mut self,
        sop_uid: String,
        path: std::path::PathBuf,
        // Patient of the plan tab this was opened from.
        group: TabGroup,
    ) -> TabId {
        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::DoseReference { sop_uid: u, .. } if *u == sop_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return self.instance_tabs[idx].id;
        }

        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group,
            label: "Dose Ref".to_owned(),
            detail: None,
            content: TabContent::DoseReference {
                sop_uid,
                viewer: Box::new(crate::ui::dose_ref_viewer::DoseRefViewer::default()),
                loading: true,
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;

        spawn_stream(
            "load_dose_ref_overview_from_path",
            self.worker(),
            move |w| {
                super::rtplan_worker::load_dose_ref_overview_from_path(path, tab_id, w);
            },
        );

        tab_id
    }

    pub(super) fn process_local_paths(&mut self, local_paths: Vec<std::path::PathBuf>) {
        if local_paths.is_empty() {
            self.status = "Input ignored: no local filesystem path provided".to_owned();
            return;
        }

        if local_paths.len() == 2 {
            let left = local_paths[0].clone();
            let right = local_paths[1].clone();

            if !left.exists() || !right.exists() {
                self.status = "Input ignored: one or more paths do not exist".to_owned();
                return;
            }
            if !left.is_file() || !right.is_file() {
                self.status = "Input ignored: diff requires two files".to_owned();
                return;
            }

            self.open_local_diff_files(left, right);
            return;
        }

        if local_paths.len() != 1 {
            self.status = "Input ignored: provide one file/folder or exactly two files".to_owned();
            return;
        }

        let path = local_paths[0].clone();
        if !path.exists() {
            self.status = format!("Input ignored: path does not exist: {}", path.display());
            return;
        }

        if path.is_file() {
            if path
                .extension()
                .map(|e| e.eq_ignore_ascii_case("zip"))
                .unwrap_or(false)
            {
                self.start_zip_extraction(path);
                return;
            }
            if super::trace_worker::is_capture_file(&path) {
                self.open_trace_file(path);
                return;
            }
            if crate::model::metaimage::is_metaimage_path(&path) {
                self.open_metaimage_file(path);
                return;
            }
            self.open_local_instance_file(path.clone());
            self.status = format!("Opened file: {}", path.display());
            return;
        }

        // A folder opens beside what is already browsed rather than replacing
        // it — whether dropped on the window, forwarded from a second instance
        // (dropped on the exe or a shortcut), or picked from a menu: give it its
        // own tree tab unless the active one is still blank (the connection
        // picker). Replacing a tree stays the address bar's job.
        if self.browser().connection.is_some() {
            self.new_browser_tab();
        }

        let path_text = path.to_string_lossy().into_owned();
        self.address_bar.current = path_text.clone();
        self.address_bar.editing = path_text.clone();
        self.address_bar.search.clear();

        self.connect_to_address();
    }

    pub(super) fn record_recent_local_file(
        &mut self,
        path: &std::path::Path,
        metadata: Option<&RecentItemMetadata>,
    ) {
        let Some(store) = self.recent_items.as_mut() else {
            return;
        };
        if let Err(error) = store.record_local_file(path, metadata) {
            self.recent_items_error = Some(error.clone());
            warn!("[APP] recent-item recording failed: {error}");
        }
    }

    pub(super) fn handle_os_drop(&mut self, ctx: &egui::Context) {
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if hovering {
            self.show_os_drop_overlay(ctx);
            ctx.request_repaint();
        }

        let dropped_files = ctx.input(|i| i.raw.dropped_files.clone());
        if dropped_files.is_empty() {
            return;
        }

        let dropped_paths: Vec<std::path::PathBuf> = dropped_files
            .into_iter()
            .map(|file| file.path().to_path_buf())
            .filter(|path| !path.as_os_str().is_empty())
            .collect();
        if dropped_paths.is_empty() {
            self.status =
                "Input ignored: dropped items did not contain local filesystem paths".to_owned();
            ctx.request_repaint();
            return;
        }
        // Onto a tab that can receive DICOM, the drop asks: open or import
        // (plan-85). Otherwise — or when nothing dropped is importable — it
        // opens, as it always has.
        if self.offer_drop_import(dropped_paths.clone()).is_err() {
            self.process_local_paths(dropped_paths);
        }
        ctx.request_repaint();
    }

    pub(super) fn start_zip_extraction(&mut self, zip_path: std::path::PathBuf) {
        self.status = format!("Extracting {}…", zip_path.display());
        let zip_name = zip_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        spawn_task("zip-extract", self.worker(), move || {
            match crate::app::zip_extract::extract_zip_to_temp(&zip_path) {
                Ok(guard) => TaskResult::ZipExtracted {
                    temp_guard: std::sync::Arc::new(guard),
                    zip_name,
                },
                Err(e) => TaskResult::ZipExtractFailed { error: e },
            }
        });
    }

    pub(super) fn request_foreground(&self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
            egui::UserAttentionType::Critical,
        ));
        #[cfg(windows)]
        unsafe {
            windows_raise_current_window();
        }
    }
}

#[cfg(windows)]
type Hwnd = isize;

#[cfg(windows)]
type HwndInsertAfter = isize;

#[cfg(windows)]
type Bool = i32;

#[cfg(windows)]
type Lparam = isize;

#[cfg(windows)]
const SW_RESTORE: i32 = 9;

#[cfg(windows)]
const SW_SHOW: i32 = 5;

#[cfg(windows)]
const SWP_NOMOVE: u32 = 0x0002;

#[cfg(windows)]
const SWP_NOSIZE: u32 = 0x0001;

#[cfg(windows)]
const SWP_SHOWWINDOW: u32 = 0x0040;

#[cfg(windows)]
const HWND_TOPMOST: HwndInsertAfter = -1;

#[cfg(windows)]
const HWND_NOTOPMOST: HwndInsertAfter = -2;

#[cfg(windows)]
unsafe fn windows_raise_current_window() {
    unsafe {
        let mut hwnd: Hwnd = 0;
        let hwnd_ptr = &mut hwnd as *mut Hwnd;
        EnumWindows(Some(enum_windows_proc), hwnd_ptr as Lparam);
        if hwnd == 0 {
            return;
        }

        let foreground = GetForegroundWindow();
        let current_thread = GetCurrentThreadId();
        let mut foreground_thread = 0u32;
        if foreground != 0 {
            foreground_thread = GetWindowThreadProcessId(foreground, std::ptr::null_mut());
        }

        if foreground_thread != 0 && foreground_thread != current_thread {
            let _ = AttachThreadInput(foreground_thread, current_thread, 1);
        }

        if IsIconic(hwnd) != 0 {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }

        let _ = BringWindowToTop(hwnd);
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        let _ = SetWindowPos(
            hwnd,
            HWND_NOTOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        let _ = SetForegroundWindow(hwnd);
        let _ = SetActiveWindow(hwnd);
        let _ = SetFocus(hwnd);

        if foreground_thread != 0 && foreground_thread != current_thread {
            let _ = AttachThreadInput(foreground_thread, current_thread, 0);
        }
    }
}

#[cfg(windows)]
unsafe extern "system" fn enum_windows_proc(hwnd: Hwnd, lparam: Lparam) -> Bool {
    unsafe {
        if IsWindowVisible(hwnd) == 0 {
            return 1;
        }

        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != std::process::id() {
            return 1;
        }

        let slot = lparam as *mut Hwnd;
        if !slot.is_null() {
            *slot = hwnd;
        }
        0
    }
}

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn AttachThreadInput(id_attach: u32, id_attach_to: u32, attach: Bool) -> Bool;
    fn BringWindowToTop(hwnd: Hwnd) -> Bool;
    fn EnumWindows(
        lp_enum_func: Option<unsafe extern "system" fn(Hwnd, Lparam) -> Bool>,
        lparam: Lparam,
    ) -> Bool;
    fn GetCurrentThreadId() -> u32;
    fn GetForegroundWindow() -> Hwnd;
    fn GetWindowThreadProcessId(hwnd: Hwnd, lpdw_process_id: *mut u32) -> u32;
    fn IsIconic(hwnd: Hwnd) -> Bool;
    fn IsWindowVisible(hwnd: Hwnd) -> Bool;
    fn SetActiveWindow(hwnd: Hwnd) -> Hwnd;
    fn SetFocus(hwnd: Hwnd) -> Hwnd;
    fn SetForegroundWindow(hwnd: Hwnd) -> Bool;
    fn SetWindowPos(
        hwnd: Hwnd,
        hwnd_insert_after: HwndInsertAfter,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        u_flags: u32,
    ) -> Bool;
    fn ShowWindow(hwnd: Hwnd, n_cmd_show: i32) -> Bool;
}
