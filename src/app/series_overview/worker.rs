//! The Series Overview worker: metadata sweep, then a thumbnail pool.

use std::collections::HashSet;
use std::sync::{Arc, mpsc};

use log::{debug, info, warn};

use crate::backend::{DicomBackend, Instance, QueryCancel, is_image_modality};
use crate::model::{SeriesPreviewRow, ThumbImage, ThumbState, sort_newest_first};
use crate::preview_cache::{CachedPreview, CachedThumb, PreviewCache};

use super::queue::{QueueItem, SeriesMeta, ThumbQueue};
use super::thumb;
use crate::app::types::TaskResult;

/// One study in the overview's scope, with the descriptive fields the series
/// query does not return. They come from the browser tree, which already holds
/// them from the study-level query — without them a "Group by study" heading
/// would have nothing to name itself with.
#[derive(Debug, Clone)]
pub(in crate::app) struct StudyScope {
    pub uid: String,
    pub description: String,
    pub date: String,
}

/// Everything one Series Overview run needs. Assembled by `tree_actions`, which
/// is the only place that knows about the browser tab.
pub(in crate::app) struct SeriesOverviewRequest {
    pub backend: Arc<dyn DicomBackend>,
    /// Index of the `PatientOverview` viewer tab that asked, so a late reply
    /// lands on the tab that started the run rather than on whichever is
    /// active when it lands.
    pub tab_idx: usize,
    /// Bumped per open; results from a superseded run are dropped by the UI.
    pub generation: u64,
    /// Identifies this thumbnail pool, so a stopped pool's completion cannot be
    /// mistaken for a resumed one's.
    pub pool_id: u64,
    pub archive_key: String,
    pub patient_id: String,
    pub studies: Vec<StudyScope>,
    pub thumb_px: u32,
    pub parallelism: usize,
    pub cancel: QueryCancel,
    pub queue: Arc<ThumbQueue>,
    pub cache: PreviewCache,
    pub tx: mpsc::Sender<TaskResult>,
    pub ctx: egui::Context,
}

/// Start the run on a coordinator thread. Returns immediately.
pub(in crate::app) fn run_series_overview_worker(req: SeriesOverviewRequest) {
    std::thread::spawn(move || {
        let SeriesOverviewRequest {
            backend,
            tab_idx,
            generation,
            pool_id,
            archive_key,
            patient_id,
            studies,
            thumb_px,
            parallelism,
            cancel,
            queue,
            cache,
            tx,
            ctx,
        } = req;

        // ── Instant paint from the cache ────────────────────────────────────
        //
        // Metadata here may be a little stale; the live query below overwrites
        // it within moments. Its only job is that the panel is never blank.
        let scope: HashSet<&str> = studies.iter().map(|s| s.uid.as_str()).collect();
        let cached = cache.patient_rows(&archive_key, &patient_id);
        let mut cached_rows: Vec<SeriesPreviewRow> = cached
            .values()
            .filter(|c| scope.contains(c.study_instance_uid.as_str()))
            .map(|c| row_from_cached(c, None))
            .collect();
        if !cached_rows.is_empty() {
            sort_newest_first(&mut cached_rows);
            send(
                &tx,
                &ctx,
                TaskResult::SeriesOverviewRows {
                    tab_idx,
                    generation,
                    replace: true,
                    rows: cached_rows,
                    study_uid: String::new(),
                    tree_series: Vec::new(),
                },
            );
        }

        // ── Phase A: the authoritative series list ──────────────────────────
        let mut live_uids: Vec<String> = Vec::new();
        let mut queued: Vec<QueueItem> = Vec::new();
        let mut failures = 0usize;
        let mut last_error = String::new();

        for study in &studies {
            if cancel.is_cancelled() {
                return;
            }
            let study_uid = &study.uid;
            let series = match backend.query_series(study_uid) {
                Ok(s) => s,
                Err(e) => {
                    warn!("[series_overview] query_series failed for study {study_uid}: {e}");
                    failures += 1;
                    last_error = e.to_string();
                    continue;
                }
            };

            let mut rows: Vec<SeriesPreviewRow> = Vec::with_capacity(series.len());
            for s in &series {
                let live_count = s.number_of_series_related_instances;
                let meta = SeriesMeta {
                    series_number: s.series_number.clone(),
                    series_description: s.series_description.clone(),
                    series_date: s.series_date.clone(),
                    series_time: s.series_time.clone(),
                    study_date: study.date.clone(),
                    study_description: study.description.clone(),
                };
                let mut row = SeriesPreviewRow {
                    series_instance_uid: s.series_instance_uid.clone(),
                    study_instance_uid: study_uid.clone(),
                    study_description: meta.study_description.clone(),
                    modality: s.modality.clone(),
                    series_number: meta.series_number.clone(),
                    series_description: meta.series_description.clone(),
                    series_date: meta.series_date.clone(),
                    series_time: meta.series_time.clone(),
                    study_date: meta.study_date.clone(),
                    instance_count: live_count,
                    thumb_sop_uid: String::new(),
                    thumb: ThumbState::Pending,
                };

                if !is_image_modality(&s.modality) {
                    // No pixel data to show: a glyph, and never a retrieval.
                    row.thumb = ThumbState::NotApplicable;
                } else {
                    match cached.get(&s.series_instance_uid) {
                        // A cached thumbnail is only good while the series has
                        // not grown — otherwise "the middle" has moved.
                        Some(c) if c.matches_live_count(live_count) => {
                            row.thumb_sop_uid = c.thumb_sop_uid.clone();
                            row.thumb = thumb_state_from_cached(c);
                        }
                        _ => {
                            queued.push(QueueItem {
                                series_uid: s.series_instance_uid.clone(),
                                study_uid: study_uid.clone(),
                                modality: s.modality.clone(),
                                reported_count: live_count,
                                meta,
                            });
                        }
                    }
                }

                live_uids.push(s.series_instance_uid.clone());
                rows.push(row);
            }

            if cancel.is_cancelled() {
                return;
            }
            send(
                &tx,
                &ctx,
                TaskResult::SeriesOverviewRows {
                    tab_idx,
                    generation,
                    replace: false,
                    rows,
                    study_uid: study_uid.clone(),
                    // Handing the tree the very series we just queried is what
                    // lets a card's menu and its double-click address the
                    // series by tree index without a second query.
                    tree_series: series,
                },
            );
        }

        let all_failed = failures > 0 && failures == studies.len();
        send(
            &tx,
            &ctx,
            TaskResult::SeriesOverviewQueryDone {
                tab_idx,
                generation,
                live_uids: live_uids.clone(),
                error: all_failed
                    .then(|| format!("No series could be queried for this scope: {last_error}")),
            },
        );
        if all_failed || cancel.is_cancelled() {
            return;
        }

        // Keep what the user just looked at from being the first thing evicted.
        cache.touch(&archive_key, &live_uids);

        // ── Phase B: thumbnails ─────────────────────────────────────────────
        info!(
            "[series_overview] {} series in scope, {} thumbnail(s) to build",
            live_uids.len(),
            queued.len()
        );
        queue.extend(queued);
        run_thumb_pool(ThumbPool {
            backend,
            tab_idx,
            generation,
            archive_key,
            patient_id,
            thumb_px,
            parallelism,
            cancel,
            queue,
            cache,
            tx: tx.clone(),
            ctx: ctx.clone(),
        });
        send(
            &tx,
            &ctx,
            TaskResult::SeriesOverviewThumbsDone {
                tab_idx,
                generation,
                pool_id,
            },
        );
    });
}

/// Phase B on its own: pick up the thumbnails a stopped run left behind.
///
/// No metadata re-query — the series list is already on screen and unchanged —
/// and nothing already fetched is refetched, because the caller only passes the
/// rows still outstanding.
pub(in crate::app) fn resume_thumbnails(req: SeriesOverviewRequest, items: Vec<QueueItem>) {
    std::thread::spawn(move || {
        let SeriesOverviewRequest {
            backend,
            tab_idx,
            generation,
            pool_id,
            archive_key,
            patient_id,
            thumb_px,
            parallelism,
            cancel,
            queue,
            cache,
            tx,
            ctx,
            ..
        } = req;
        queue.extend(items);
        run_thumb_pool(ThumbPool {
            backend,
            tab_idx,
            generation,
            archive_key,
            patient_id,
            thumb_px,
            parallelism,
            cancel,
            queue,
            cache,
            tx: tx.clone(),
            ctx: ctx.clone(),
        });
        send(
            &tx,
            &ctx,
            TaskResult::SeriesOverviewThumbsDone {
                tab_idx,
                generation,
                pool_id,
            },
        );
    });
}

struct ThumbPool {
    backend: Arc<dyn DicomBackend>,
    tab_idx: usize,
    generation: u64,
    archive_key: String,
    patient_id: String,
    thumb_px: u32,
    parallelism: usize,
    cancel: QueryCancel,
    queue: Arc<ThumbQueue>,
    cache: PreviewCache,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
}

/// Run the pool to exhaustion. Blocks the coordinator thread, not the UI.
///
/// No per-backend pool sizing: `DimseBackend` already limits itself to the
/// connection's `max_associations` inside `get_instance_object`, so extra
/// workers simply queue there rather than overwhelming the archive.
fn run_thumb_pool(pool: ThumbPool) {
    let ThumbPool {
        backend,
        tab_idx,
        generation,
        archive_key,
        patient_id,
        thumb_px,
        parallelism,
        cancel,
        queue,
        cache,
        tx,
        ctx,
    } = pool;

    let n = parallelism.clamp(1, 16);
    let progress_queue = Arc::clone(&queue);
    std::thread::scope(|scope| {
        for _ in 0..n {
            let (backend, queue, cache, tx, ctx, cancel) = (
                Arc::clone(&backend),
                Arc::clone(&queue),
                cache.clone(),
                tx.clone(),
                ctx.clone(),
                cancel.clone(),
            );
            let (archive_key, patient_id) = (archive_key.clone(), patient_id.clone());
            scope.spawn(move || {
                while let Some(item) = queue.take_next() {
                    if cancel.is_cancelled() {
                        return;
                    }
                    send(
                        &tx,
                        &ctx,
                        TaskResult::SeriesOverviewThumb {
                            tab_idx,
                            generation,
                            series_uid: item.series_uid.clone(),
                            thumb: ThumbState::Loading,
                            sop_uid: None,
                        },
                    );

                    let outcome = build_one(
                        backend.as_ref(),
                        &item,
                        thumb_px,
                        &patient_id,
                        &archive_key,
                        &cache,
                    );
                    if cancel.is_cancelled() {
                        return;
                    }
                    send(
                        &tx,
                        &ctx,
                        TaskResult::SeriesOverviewThumb {
                            tab_idx,
                            generation,
                            series_uid: item.series_uid.clone(),
                            thumb: outcome.0,
                            sop_uid: outcome.1,
                        },
                    );
                }
            });
        }
    });
    debug!(
        "[series_overview] thumbnail pool finished with {} item(s) unclaimed",
        progress_queue.len()
    );
}

/// Retrieve and render one series' thumbnail, and file it in the cache.
///
/// Exactly one instance is retrieved — never the series. The instance query
/// that picks it also yields the true instance count, which is what makes a
/// grown series refetch next time.
fn build_one(
    backend: &dyn DicomBackend,
    item: &QueueItem,
    thumb_px: u32,
    patient_id: &str,
    archive_key: &str,
    cache: &PreviewCache,
) -> (ThumbState, Option<String>) {
    let instances = match backend.query_instances(&item.study_uid, &item.series_uid, &item.modality)
    {
        Ok(v) => v,
        Err(e) => {
            let msg = format!("instance query failed: {e}");
            store(
                cache,
                archive_key,
                patient_id,
                item,
                "",
                0,
                CachedThumb::Error(msg.clone()),
                None,
            );
            return (ThumbState::Failed(msg), None);
        }
    };
    if instances.is_empty() {
        let msg = "series reports no instances".to_owned();
        store(
            cache,
            archive_key,
            patient_id,
            item,
            "",
            0,
            CachedThumb::None,
            Some(0),
        );
        return (ThumbState::Failed(msg), None);
    }

    let count = instances.len();
    let chosen = middle_instance(&instances);
    let sop_uid = chosen.sop_instance_uid.clone();

    let obj = match backend.get_instance_object(
        &item.study_uid,
        &item.series_uid,
        &sop_uid,
        &chosen.sop_class_uid,
    ) {
        Ok(o) => o,
        Err(e) => {
            let msg = format!("retrieval failed: {e}");
            store(
                cache,
                archive_key,
                patient_id,
                item,
                &sop_uid,
                0,
                CachedThumb::Error(msg.clone()),
                Some(count),
            );
            return (ThumbState::Failed(msg), Some(sop_uid));
        }
    };

    match thumb::render_thumbnail(&obj, thumb_px) {
        Ok(rendered) => {
            store(
                cache,
                archive_key,
                patient_id,
                item,
                &sop_uid,
                rendered.frame,
                CachedThumb::Ok {
                    png: rendered.png,
                    w: rendered.w,
                    h: rendered.h,
                },
                Some(count),
            );
            (
                ThumbState::Ready(Arc::new(ThumbImage {
                    rgba: rendered.rgba,
                    w: rendered.w,
                    h: rendered.h,
                })),
                Some(sop_uid),
            )
        }
        Err(e) => {
            debug!(
                "[series_overview] no thumbnail for series {}: {e}",
                item.series_uid
            );
            // An image-modality instance we cannot render is cached as "none"
            // rather than retried on every open — the next open would fail the
            // same way.
            store(
                cache,
                archive_key,
                patient_id,
                item,
                &sop_uid,
                0,
                CachedThumb::None,
                Some(count),
            );
            (ThumbState::NotApplicable, Some(sop_uid))
        }
    }
}

/// The instance at the middle of the series, by InstanceNumber where the
/// archive supplies one and by returned order where it does not.
fn middle_instance(instances: &[Instance]) -> &Instance {
    let mut ordered: Vec<(i64, usize)> = instances
        .iter()
        .enumerate()
        .map(|(i, inst)| {
            (
                inst.instance_number
                    .trim()
                    .parse::<i64>()
                    .unwrap_or(i64::MAX),
                i,
            )
        })
        .collect();
    ordered.sort();
    &instances[ordered[ordered.len() / 2].1]
}

#[allow(clippy::too_many_arguments)]
fn store(
    cache: &PreviewCache,
    archive_key: &str,
    patient_id: &str,
    item: &QueueItem,
    sop_uid: &str,
    frame: u32,
    thumb: CachedThumb,
    count: Option<usize>,
) {
    cache.put(
        archive_key,
        &CachedPreview {
            series_instance_uid: item.series_uid.clone(),
            study_instance_uid: item.study_uid.clone(),
            patient_id: patient_id.to_owned(),
            modality: item.modality.clone(),
            series_number: item.meta.series_number.clone(),
            series_description: item.meta.series_description.clone(),
            series_date: item.meta.series_date.clone(),
            series_time: item.meta.series_time.clone(),
            study_date: item.meta.study_date.clone(),
            study_description: item.meta.study_description.clone(),
            instance_count: count.or(item.reported_count),
            thumb_sop_uid: sop_uid.to_owned(),
            thumb_frame: frame,
            thumb,
        },
    );
}

/// Metadata-only row rebuilt from a cache entry, for the instant first paint.
fn row_from_cached(c: &CachedPreview, live_count: Option<usize>) -> SeriesPreviewRow {
    SeriesPreviewRow {
        series_instance_uid: c.series_instance_uid.clone(),
        study_instance_uid: c.study_instance_uid.clone(),
        study_description: c.study_description.clone(),
        modality: c.modality.clone(),
        series_number: c.series_number.clone(),
        series_description: c.series_description.clone(),
        series_date: c.series_date.clone(),
        series_time: c.series_time.clone(),
        study_date: c.study_date.clone(),
        instance_count: live_count.or(c.instance_count),
        thumb_sop_uid: c.thumb_sop_uid.clone(),
        thumb: thumb_state_from_cached(c),
    }
}

fn thumb_state_from_cached(c: &CachedPreview) -> ThumbState {
    match &c.thumb {
        CachedThumb::Ok { png, w, h } => match thumb::decode_cached_png(png, *w, *h) {
            Ok(img) => ThumbState::Ready(Arc::new(img)),
            Err(e) => ThumbState::Failed(e),
        },
        // "Nothing renderable here" — a glyph, not an error, and not retried.
        CachedThumb::None => ThumbState::NotApplicable,
        CachedThumb::Error(msg) => ThumbState::Failed(msg.clone()),
    }
}

fn send(tx: &mpsc::Sender<TaskResult>, ctx: &egui::Context, msg: TaskResult) {
    if tx.send(msg).is_ok() {
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Instance;

    fn inst(number: &str, uid: &str) -> Instance {
        Instance {
            sop_instance_uid: uid.to_owned(),
            sop_class_uid: String::new(),
            instance_number: number.to_owned(),
            attributes: Vec::new(),
        }
    }

    #[test]
    fn picks_the_middle_instance_by_instance_number() {
        let v = vec![inst("3", "c"), inst("1", "a"), inst("2", "b")];
        assert_eq!(middle_instance(&v).sop_instance_uid, "b");
    }

    #[test]
    fn falls_back_to_returned_order_without_instance_numbers() {
        let v = vec![inst("", "a"), inst("", "b"), inst("", "c")];
        // All unparseable numbers tie, so the sort keeps the original order.
        assert_eq!(middle_instance(&v).sop_instance_uid, "b");
    }

    #[test]
    fn handles_a_single_instance_series() {
        let v = vec![inst("1", "only")];
        assert_eq!(middle_instance(&v).sop_instance_uid, "only");
    }

    #[test]
    fn handles_an_even_count() {
        let v = vec![inst("1", "a"), inst("2", "b")];
        assert_eq!(middle_instance(&v).sop_instance_uid, "b");
    }
}
