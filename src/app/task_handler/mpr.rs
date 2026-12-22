use crate::app::spawn::spawn_stream;
use crate::model::{ImageVolume, RawFrame};
use crate::ui::mpr_viewer::LoadedInstanceRef;
use crate::ui::radial_viewer::RadialViewer;

use super::super::DicomBrowserApp;
use super::super::tab_ids::tab_mut;
use super::super::types::{TabContent, TabId, TaskResult};

impl DicomBrowserApp {
    pub(super) fn on_series_viewer_wl(&mut self, tab_id: TabId, wc: f64, ww: f64) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.window_center = wc;
            viewer.window_width = ww;
        }
    }

    /// Progress of an RT object the tab is downloading; `None` drops its line.
    pub(super) fn on_object_download(
        &mut self,
        tab_id: TabId,
        sop_uid: String,
        download: Option<crate::model::ObjectDownload>,
    ) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            match download {
                Some(d) => {
                    viewer.object_downloads.insert(sop_uid, d);
                }
                None => {
                    viewer.object_downloads.remove(&sop_uid);
                }
            }
        }
    }

    pub(super) fn on_series_viewer_total(&mut self, tab_id: TabId, total: usize) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { total_frames, .. } = &mut tab.content
        {
            *total_frames = total;
        }
    }

    pub(super) fn on_series_viewer_retrieve_progress(
        &mut self,
        tab_id: TabId,
        retrieved: usize,
        total: usize,
    ) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr {
                retrieved_instances,
                total_instances,
                ..
            } = &mut tab.content
        {
            *retrieved_instances = retrieved;
            *total_instances = total;
        }
    }

    pub(super) fn on_series_viewer_frame(
        &mut self,
        tab_id: TabId,
        instance_order: usize,
        frame_in_instance: usize,
        frame: RawFrame,
        sop_uid: String,
    ) {
        // Buffered, then handed over in `release_pending_frames`. A frame for
        // a closed tab is dropped here, once, rather than per lookup later.
        if self.tab_idx_by_id(tab_id).is_none() {
            return;
        }
        self.tab_pending.frame_inbox.push_back((
            tab_id,
            instance_order,
            frame_in_instance,
            frame,
            sop_uid,
        ));
    }

    pub(super) fn on_series_viewer_error(&mut self, tab_id: TabId, error: String) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id) {
            if let TabContent::Mpr {
                viewer, loading, ..
            } = &mut tab.content
            {
                viewer.error = Some(error.clone());
                *loading = false;
                // No image is coming: let a waiting dose go ahead.
                viewer.first_image_signal = None;
            }
            tab.label = "!".to_owned();
        }
        self.status = format!("Series viewer error: {error}");
    }

    /// A non-fatal load problem: keep the tab loading/usable, just record the
    /// notice for the viewer's banner and the status line.
    pub(super) fn on_series_viewer_warning(&mut self, tab_id: TabId, message: String) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.warnings.push(message.clone());
        }
        self.status = format!(
            "Series viewer warning: {}",
            message.lines().next().unwrap_or(&message)
        );
    }

    pub(super) fn on_series_viewer_done(&mut self, tab_id: TabId) {
        // Mark as done; finalized in `finalize_completed_mpr_builds` once
        // `frame_inbox` is empty for this tab so we don't clear loading
        // prematurely.
        log::info!(
            "[load-timing] tab {tab_id}: SeriesViewerDone received, {} frame(s) still waiting for handover",
            self.tab_pending
                .frame_inbox
                .iter()
                .filter(|(i, ..)| *i == tab_id)
                .count()
        );
        if self.tab_idx_by_id(tab_id).is_some() {
            self.tab_pending.done.insert(tab_id);
        }
    }

    pub(super) fn on_series_viewer_spacing(&mut self, tab_id: TabId, spacing_mm: (f32, f32, f32)) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.pending.spacing_mm = Some(spacing_mm);
        }
    }

    pub(super) fn on_series_viewer_iop(&mut self, tab_id: TabId, iop: [f32; 6]) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.pending.iop = Some(iop);
        }
    }

    pub(super) fn on_series_viewer_patient_position(
        &mut self,
        tab_id: TabId,
        patient_position: crate::model::PatientPosition,
    ) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.image_patient_position = Some(patient_position);
        }
    }

    pub(super) fn on_series_viewer_modality(&mut self, tab_id: TabId, modality: String) {
        // Stage the modality so the streaming-build thread can
        // attach it to the finished ImageVolume. The viewer reads
        // modality back out of the volume in apply_volume.
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.pending.modality = Some(modality);
        }
    }

    pub(super) fn on_series_viewer_mr_acquisition(
        &mut self,
        tab_id: TabId,
        mr: crate::model::MrAcquisition,
    ) {
        // Staged like the modality above: the build thread attaches it to the
        // finished ImageVolume, and the 3D pane reads it back from there.
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.pending.mr = Some(mr);
        }
    }

    pub(super) fn on_series_viewer_native_ref(
        &mut self,
        tab_id: TabId,
        instance: crate::backend::InstanceRef,
        modality: String,
        frame_of_reference_uid: String,
    ) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
            && viewer.native_instance_ref.is_none()
        {
            if !frame_of_reference_uid.is_empty() {
                viewer.deface.frame_of_reference_uid = Some(frame_of_reference_uid);
            }
            viewer.native_instance_ref = Some(LoadedInstanceRef::of_modality(&modality, instance));
        }
    }

    pub(super) fn on_mpr_build_progress(&mut self, tab_id: TabId, done: usize, total: usize) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.build_progress = Some((done, total));
        }
    }

    pub(super) fn on_mpr_build_stage(&mut self, tab_id: TabId, label: String) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.set_build_stage(label);
        }
    }

    pub(super) fn on_mpr_volume_ready(&mut self, tab_id: TabId, volume: ImageVolume) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr {
                viewer, loading, ..
            } = &mut tab.content
        {
            let (missing, filled) = (volume.missing_slices(), volume.filled_slices());
            // A header spacing that contradicts the positions, or a
            // non-uniform slice axis, is reported to the user (plan-76).
            let spacing_notice = volume.spacing_notice.clone();
            let t_apply = std::time::Instant::now();
            viewer.apply_volume(volume);
            if let Some(signal) = viewer.first_image_signal.take() {
                let _ = signal.send(());
            }
            log::info!(
                "[load-timing] tab {tab_id}: volume applied in {:.1} ms — first image can render",
                t_apply.elapsed().as_secs_f64() * 1000.0
            );
            *loading = false;
            if let Some(notice) = missing_slice_notice(missing, filled) {
                viewer.warnings.push(notice);
            }
            if let Some(notice) = spacing_notice {
                viewer.warnings.push(notice);
            }
            self.status = "MPR volume ready".to_owned();
        }
        // Apply workspace-restored settings now the volume exists. RT tabs also
        // wait for their structures (see `on_structures3d_ready`) before the
        // entry is dropped so per-structure settings land too.
        self.apply_pending_workspace_mpr(tab_id, false);
    }

    pub(super) fn on_mpr_slice_sop_uids(&mut self, tab_id: TabId, sop_uids: Vec<String>) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.slice_sop_uids = sop_uids;
        }
    }

    /// Hand every buffered frame to its viewer.
    ///
    /// This used to release four frames per repaint so a progress bar would
    /// visibly advance, which tied loading to the display rate: a 112-image
    /// series waited ~330 ms in the inbox after its last image had arrived.
    /// Handing a frame over is three `Vec` pushes, and nothing on screen needs
    /// the metering — the loading screen gives way as soon as the first frame
    /// lands, and its retrieve bar counts instances, not handed-over frames.
    ///
    /// Must run (via `process_background_results`) after `drain_task_results`
    /// and before `finalize_completed_mpr_builds` — see the ordering note on
    /// `process_background_results`.
    pub(super) fn release_pending_frames(&mut self) {
        while let Some((tab_id, instance_order, frame_in_instance, frame, sop_uid)) =
            self.tab_pending.frame_inbox.pop_front()
        {
            if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
                && let TabContent::Mpr { viewer, .. } = &mut tab.content
            {
                viewer.add_frame_with_order(frame, instance_order, frame_in_instance, sop_uid);
            }
        }
    }

    /// Finalize tabs whose `SeriesViewerDone` arrived (see `on_series_viewer_done`)
    /// and whose `frame_inbox` is now fully drained for that tab. Spawns the
    /// volume-build thread, which sends `MprVolumeReady` (see
    /// `on_mpr_volume_ready`) and `MprSliceSopUids` (see
    /// `on_mpr_slice_sop_uids`) back through the same channel once done.
    ///
    /// Must run (via `process_background_results`) after `release_pending_frames`
    /// — finalizing before the inbox is drained would rebuild the volume from an
    /// incomplete frame set. Note `MprVolumeReady` has three OTHER producers
    /// besides this one: `seg_worker.rs`, `dose_worker.rs`, and `kos_worker.rs`
    /// send it directly for in-memory volumes that never go through
    /// `SeriesViewerDone`/`frame_inbox` at all (see CLAUDE.md's worker-completion
    /// contract — those paths must NOT also send `SeriesViewerDone`). Don't
    /// "simplify" this by assuming this thread is the only sender.
    /// Swap a finished series tab over to the radial viewer if its geometry
    /// turns out to be a spoke sweep rather than a slice stack. Returns whether
    /// it did.
    ///
    /// The check has to live here rather than at tab-open time: it needs every
    /// instance's `ImageOrientationPatient`, and the archive index does not
    /// carry those — only the decoded frames do. The tab has shown nothing but
    /// a progress spinner until now, so the swap is invisible.
    fn try_convert_to_radial(&mut self, tab_id: TabId) -> bool {
        let replacement = {
            let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id) else {
                return false;
            };
            let TabContent::Mpr {
                viewer, series_uid, ..
            } = &mut tab.content
            else {
                return false;
            };
            let Some(radial) = crate::model::detect_radial(viewer.frames()) else {
                return false;
            };
            log::info!(
                "Radial series detected: {} spokes, {:.1}° step, {:.1}° sweep, axis {:?}",
                radial.spokes.len(),
                radial.step_deg,
                radial.span_deg,
                radial.axis
            );

            let series_uid = series_uid.clone();
            let provenance = viewer
                .native_instance_ref
                .clone()
                .or_else(|| viewer.loaded_instances.first().cloned());
            let patient = viewer.patient.clone();
            let description = viewer.series_description.clone();
            let instance_numbers = viewer.frame_instance_numbers();
            let (frames, ..) = viewer.prepare_for_build();

            let mut radial_viewer = RadialViewer::new(&radial, &frames, &instance_numbers, patient);
            radial_viewer.series_description = description;
            TabContent::Radial {
                series_uid,
                provenance,
                viewer: Box::new(radial_viewer),
            }
        };
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id) {
            tab.content = replacement;
        }
        true
    }

    pub(super) fn finalize_completed_mpr_builds(&mut self) {
        let pending = &self.tab_pending;
        let finalized: Vec<TabId> = pending
            .done
            .iter()
            .filter(|&&id| pending.frame_inbox.iter().all(|(i, ..)| *i != id))
            .copied()
            .collect();
        for tab_id in finalized {
            self.tab_pending.done.remove(&tab_id);
            log::info!("[load-timing] tab {tab_id}: all frames handed over to the viewer");
            // A radial series has no slice axis and no volume, so it must not
            // reach the volume builder at all — see `model::radial_series`.
            // This is the first point where the per-instance orientations are
            // all in hand, so it is where the tab changes viewer.
            if self.try_convert_to_radial(tab_id) {
                self.status = "Radial series — opened in the spoke viewer".to_owned();
                continue;
            }
            let worker = self.worker();
            if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
                && let TabContent::Mpr {
                    loading, viewer, ..
                } = &mut tab.content
            {
                // Hand off the heavy build to a background thread so
                // the UI stays responsive (the spinner keeps animating).
                let (frames, order, spacing_mm, iop, modality, sop_uids, mr) =
                    viewer.prepare_for_build();
                // Read once here rather than per volume inside the thread; it
                // only takes effect for series opened from now on either way.
                let fill_single_slice_gaps =
                    crate::config::AppSettings::load_or_default().fill_single_slice_gaps;
                spawn_stream("mpr-volume-build", worker, move |w| {
                    let t_build = std::time::Instant::now();
                    // Compute slice normal from IOP via cross product of
                    // the row and column direction cosines.  Falls back
                    // to (0,0,1) when IOP is absent.
                    let normal: [f32; 3] = if let Some(o) = iop {
                        let r = [o[0], o[1], o[2]];
                        let c = [o[3], o[4], o[5]];
                        [
                            r[1] * c[2] - r[2] * c[1],
                            r[2] * c[0] - r[0] * c[2],
                            r[0] * c[1] - r[1] * c[0],
                        ]
                    } else {
                        [0.0, 0.0, 1.0]
                    };

                    // Sort by IPP · normal (ascending = inferior → superior).
                    // Falls back to (instance_order, frame_in_instance) when
                    // IPP is missing.  Carry sop_uids through the sort so
                    // the final Vec aligns with volume Z indices.
                    let mut combined: Vec<_> =
                        frames.into_iter().zip(order).zip(sop_uids).collect();
                    combined.sort_by(|((fa, oa), _), ((fb, ob), _)| {
                        let along = |f: &RawFrame| {
                            f.image_position()
                                .map(|p| p[0] * normal[0] + p[1] * normal[1] + p[2] * normal[2])
                        };
                        match (along(fa), along(fb)) {
                            (Some(a), Some(b)) => a.partial_cmp(&b).unwrap_or_else(|| oa.cmp(ob)),
                            _ => oa.cmp(ob),
                        }
                    });
                    let sorted_sop_uids: Vec<String> =
                        combined.iter().map(|(_, s)| s.clone()).collect();
                    let sorted: Vec<_> = combined.into_iter().map(|((f, _), _)| f).collect();
                    let total = sorted.len();
                    // `build` returns `None` for these; say why instead of
                    // leaving the tab on its spinner forever.
                    let rejection = unbuildable_reason(&sorted);
                    // Extract origin IPP from the first spatially-sorted frame so the
                    // primary volume's patient-coordinate math works for the REG overlay.
                    let origin = sorted.first().and_then(RawFrame::image_position);
                    // Report progress at most ~50 times to avoid flooding the channel.
                    let step = (total / 50).max(1);
                    let w_prog = w.clone();
                    let volume = crate::model::ImageVolume::build(
                        &sorted,
                        spacing_mm,
                        origin,
                        iop,
                        modality,
                        move |done| {
                            if done % step == 0 || done == total {
                                w_prog.send(TaskResult::MprBuildProgress {
                                    tab_id,
                                    done,
                                    total,
                                });
                            }
                        },
                    );
                    if let Some(mut volume) = volume {
                        // Not a `build` parameter: it says nothing about the
                        // lattice, it only travels with the finished volume.
                        volume.mr = mr;
                        if fill_single_slice_gaps {
                            volume.fill_single_slice_gaps();
                        }
                        // The builder inserts slices where the series is
                        // missing instances, so Z indices no longer line up
                        // with the frame list — re-index the UIDs through the
                        // volume's own layout. Gaps get none, a copied slice
                        // included: it has a neighbour's pixels, not its
                        // identity, and must not open as that instance.
                        let sop_uids = match &volume.slice_source {
                            Some(slots) => slots
                                .iter()
                                .map(|slot| {
                                    slot.instance()
                                        .and_then(|i| sorted_sop_uids.get(i).cloned())
                                        .unwrap_or_default()
                                })
                                .collect(),
                            None => sorted_sop_uids,
                        };
                        log::info!(
                            "[load-timing] tab {tab_id}: volume built from {total} frame(s) in {:.0} ms (sort + build)",
                            t_build.elapsed().as_secs_f64() * 1000.0
                        );
                        w.send(TaskResult::MprVolumeReady { tab_id, volume });
                        w.send(TaskResult::MprSliceSopUids { tab_id, sop_uids });
                    } else {
                        let error = rejection.unwrap_or_else(|| {
                            "Could not build an MPR volume from this series".to_owned()
                        });
                        log::warn!("[mpr] tab {tab_id}: {error}");
                        w.send(TaskResult::SeriesViewerError { tab_id, error });
                    }
                });
                *loading = true; // stays loading until MprVolumeReady arrives
                self.status = "Building MPR volume…".to_owned();
            }
        }
    }
}

/// Why [`ImageVolume::build`] would reject `frames`, worded for the user, or
/// `None` if it has no up-front objection. Mirrors `build`'s pre-validation.
fn unbuildable_reason(frames: &[RawFrame]) -> Option<String> {
    let Some(first) = frames.first() else {
        return Some("The series has no decodable image frames".to_owned());
    };
    if frames.iter().any(|f| f.is_rgb() != first.is_rgb()) {
        return Some(
            "This series mixes colour (RGB) and grayscale images, which cannot form one \
             volume. Open the instance's attributes to view its frames."
                .to_owned(),
        );
    }
    let (rows, cols) = first.dims();
    frames
        .iter()
        .position(|f| f.dims() != (rows, cols))
        .map(|i| {
            let (r, c) = frames[i].dims();
            format!(
                "Frame {i} is {r}×{c} but frame 0 is {rows}×{cols} — an MPR volume needs \
                 every frame to have the same size"
            )
        })
}

/// Wording for the viewer's banner when a series arrived with holes in it.
///
/// `missing` counts every slice with no acquired instance, `filled` how many of
/// those carry a copy of a neighbour instead of nothing. `None` for a complete
/// series — there is nothing to say.
fn missing_slice_notice(missing: usize, filled: usize) -> Option<String> {
    if missing == 0 {
        return None;
    }
    let blank = missing - filled;
    let slices = |n: usize| {
        if n == 1 {
            "1 slice".to_owned()
        } else {
            format!("{n} slices")
        }
    };
    let head = format!("This series is missing {}", slices(missing));
    Some(match (filled, blank) {
        (0, _) => format!(
            "{head} — the gaps are left blank so the images that are present keep their true              spatial position."
        ),
        (_, 0) => {
            format!("{head} — each gap is one slice wide and holds a copy of the slice below it.")
        }
        _ => format!(
            "{head} — {} filled with a copy of the slice below, {} left blank (those gaps are              wider than one slice).",
            slices(filled),
            slices(blank),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::missing_slice_notice;

    #[test]
    fn a_complete_series_says_nothing() {
        assert!(missing_slice_notice(0, 0).is_none());
    }

    #[test]
    fn wording_tracks_what_was_actually_done() {
        let unfilled = missing_slice_notice(3, 0).expect("notice");
        assert!(unfilled.contains("missing 3 slices"), "{unfilled}");
        assert!(unfilled.contains("left blank"), "{unfilled}");

        let filled = missing_slice_notice(1, 1).expect("notice");
        assert!(filled.contains("missing 1 slice"), "{filled}");
        assert!(filled.contains("copy of the slice below"), "{filled}");
        assert!(!filled.contains("blank"), "{filled}");

        let mixed = missing_slice_notice(4, 1).expect("notice");
        assert!(mixed.contains("1 slice filled"), "{mixed}");
        assert!(mixed.contains("3 slices left blank"), "{mixed}");
    }
}
