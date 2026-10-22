//! Trans-Move data model — the description of a transfer and the worker→dialog
//! progress messages.
//!
//! Shared between `ui::trans_move_dialog` (which builds a [`TransMoveRequest`]
//! and renders progress) and `app::trans_move_worker` (which performs the
//! transfer). The types live here, in `backend`, because both layers depend on
//! it and it is egui-free.

use std::path::PathBuf;
use std::sync::Arc;

use crate::backend::DicomBackend;

#[derive(Debug, Clone)]
pub enum TransMoveTransport {
    /// Browser retrieves from source and stores to target (existing behaviour).
    Direct,
    /// Source SCP pushes to an external DIMSE AE Title via C-MOVE.
    CMovePush { destination_aet: String },
    /// DICOMweb origin server pushes to a destination URL via STOW-RS.
    SendRsPush { destination_url: String },
}

// ---------------------------------------------------------------------------
// Worker → dialog channel types
// ---------------------------------------------------------------------------

// Fields are hand-aligned into columns for readability; keep rustfmt off this
// enum so the alignment survives.
#[rustfmt::skip]
pub enum TransMoveUpdate {
    SeriesStart {
        label: String,
        total: usize,
    },
    InstanceDone {
        number: String,
        modality: String,
        done_in_series: usize,
        total_in_series: usize,
        is_error: bool,
        message: String,
    },
    Log {
        message: String,
        is_error: bool,
    },
    /// Emitted by both C-MOVE Push and SEND-RS Push on each poll/RSP.
    ServerPushProgress {
        label:     String,
        completed: u16,
        failed:    u16,
        warning:   u16,
        remaining: u16,
    },
    Done {
        total_done: usize,
        total_errors: usize,
    },
}

// ---------------------------------------------------------------------------
// Source scope (built by app from the tree selection)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct TransMoveInstance {
    pub sop_uid: String,
    pub sop_class_uid: String,
    pub instance_number: String,
}

/// Which instances of a series a transfer covers (plan-67 §3.1).
///
/// "All" and "these" are distinct on purpose: an empty list is not a stand-in
/// for "everything". `Only` with an empty list sends nothing.
#[derive(Clone, Debug)]
pub enum SeriesInstances {
    /// The whole series. `known` is what the browser had already loaded (may
    /// be empty, in which case the worker queries the source); the push
    /// transports ignore it and move the series as one.
    All { known: Vec<TransMoveInstance> },
    /// Exactly these instances, nothing else.
    Only(Vec<TransMoveInstance>),
}

impl SeriesInstances {
    /// The instances the spec lists: the loaded ones for `All`, the chosen
    /// ones for `Only`.
    pub fn listed(&self) -> &[TransMoveInstance] {
        match self {
            SeriesInstances::All { known } => known,
            SeriesInstances::Only(list) => list,
        }
    }
}

/// Which series of a study a transfer covers — the study-level counterpart of
/// [`SeriesInstances`].
#[derive(Clone, Debug)]
pub enum StudySeries {
    /// The whole study. `known` is what the browser had already loaded (may be
    /// empty); every series in it is itself [`SeriesInstances::All`].
    All { known: Vec<TransMoveSeries> },
    /// Exactly these series (each whole or partial), nothing else.
    Only(Vec<TransMoveSeries>),
}

impl StudySeries {
    /// The series the spec lists: the loaded ones for `All`, the chosen ones
    /// for `Only`.
    pub fn listed(&self) -> &[TransMoveSeries] {
        match self {
            StudySeries::All { known } => known,
            StudySeries::Only(list) => list,
        }
    }
}

#[derive(Clone, Debug)]
pub struct TransMoveSeries {
    pub series_uid: String,
    pub series_label: String,
    pub modality: String,
    pub instances: SeriesInstances,
}

#[derive(Clone, Debug)]
pub struct TransMoveStudy {
    pub study_uid: String,
    pub series: StudySeries,
}

/// The complete description of what should be transferred.
#[derive(Clone, Debug)]
pub struct TransMoveSpec {
    pub studies: Vec<TransMoveStudy>,
    /// Human-readable summary shown in the dialog header.
    pub source_label: String,
}

impl TransMoveSpec {
    /// Whether some series is sent only in part — the case a push transport
    /// has to move instance by instance.
    pub fn has_instance_subset(&self) -> bool {
        self.studies.iter().any(|study| match &study.series {
            StudySeries::All { .. } => false,
            StudySeries::Only(series) => series
                .iter()
                .any(|s| matches!(s.instances, SeriesInstances::Only(_))),
        })
    }

    /// What the transfer covers, for the dialog: e.g. "1 whole study,
    /// 3 instances from 1 series". Empty for a spec without studies (a
    /// local-file send carries its files in the source instead).
    pub fn scope_summary(&self) -> String {
        let mut whole_studies = 0usize;
        let mut whole_series = 0usize;
        let mut partial_series = 0usize;
        let mut instances = 0usize;
        for study in &self.studies {
            match &study.series {
                StudySeries::All { .. } => whole_studies += 1,
                StudySeries::Only(series) => {
                    for s in series {
                        match &s.instances {
                            SeriesInstances::All { .. } => whole_series += 1,
                            SeriesInstances::Only(list) => {
                                partial_series += 1;
                                instances += list.len();
                            }
                        }
                    }
                }
            }
        }
        let plural =
            |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let mut parts = Vec::new();
        if whole_studies > 0 {
            parts.push(plural(whole_studies, "whole study", "whole studies"));
        }
        if whole_series > 0 {
            parts.push(plural(whole_series, "whole series", "whole series"));
        }
        if partial_series > 0 {
            parts.push(format!(
                "{} from {}",
                plural(instances, "instance", "instances"),
                plural(partial_series, "series", "series")
            ));
        }
        parts.join(", ")
    }
}

#[derive(Clone, Debug)]
pub struct LocalTransMoveInstance {
    pub path: PathBuf,
    pub instance_number: String,
}

#[derive(Clone, Debug)]
pub struct LocalTransMoveSeries {
    pub series_label: String,
    pub modality: String,
    pub instances: Vec<LocalTransMoveInstance>,
}

#[derive(Clone)]
pub enum TransMoveSource {
    Backend(Arc<dyn DicomBackend>),
    LocalFiles(Vec<LocalTransMoveSeries>),
}

impl TransMoveSource {
    pub fn action_label(&self) -> &'static str {
        match self {
            TransMoveSource::Backend(_) => "Send",
            TransMoveSource::LocalFiles(_) => "Send",
        }
    }

    pub fn supports_send_rs_push(&self) -> bool {
        match self {
            TransMoveSource::Backend(b) => b.as_send_rs_capable().is_some(),
            TransMoveSource::LocalFiles(_) => false,
        }
    }

    pub fn supports_cmove_push(&self) -> bool {
        match self {
            TransMoveSource::Backend(b) => b.as_cmove_push_capable().is_some(),
            TransMoveSource::LocalFiles(_) => false,
        }
    }

    /// Whether C-MOVE Push can move single instances (IMAGE level) from this
    /// source, so a partial series can be pushed without widening it.
    pub fn supports_instance_cmove_push(&self) -> bool {
        match self {
            TransMoveSource::Backend(b) => b
                .as_cmove_push_capable()
                .is_some_and(|c| c.supports_instance_push()),
            TransMoveSource::LocalFiles(_) => false,
        }
    }

    pub fn supports_any_push(&self) -> bool {
        self.supports_send_rs_push() || self.supports_cmove_push()
    }
}

// ---------------------------------------------------------------------------
// Shards — the unit of work of the batched Direct-mode send (plan-10)
// ---------------------------------------------------------------------------

/// How a shard instance's DICOM object is obtained at send time.
#[derive(Clone, Debug)]
pub enum InstanceRef {
    /// Local Part-10 file, opened just before the C-STORE.
    Path(PathBuf),
    /// Retrieved just-in-time from the source backend.
    Remote {
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
    },
}

#[derive(Clone, Debug)]
pub struct ShardInstance {
    pub instance_ref: InstanceRef,
    /// InstanceNumber, for progress display only.
    pub instance_number: String,
}

/// A batch of instances of one SOP class sent over one association.
#[derive(Clone, Debug)]
pub struct Shard {
    pub series_label: String,
    /// Modality of the source series, repeated on each instance log line.
    pub modality: String,
    /// Homogeneous within a shard — one presentation context per association.
    pub sop_class_uid: String,
    /// Transfer syntax to propose, when known up front (local files).
    /// `None` = the store side derives it from the first retrieved object.
    pub transfer_syntax: Option<String>,
    /// Send-order phase (see [`order_rank_for_sop_class`]).
    pub order_rank: u8,
    pub instances: Vec<ShardInstance>,
}

/// Send-order phase for an SOP class: images first, then the RT reference
/// chain in reverse dependency order (RTDose → RTPlan → RTStruct → images),
/// so an SCP that validates references on ingest never sees a dangling one.
pub fn order_rank_for_sop_class(sop_class_uid: &str) -> u8 {
    match sop_class_uid.trim() {
        "1.2.840.10008.5.1.4.1.1.481.3" => 1, // RT Structure Set Storage
        "1.2.840.10008.5.1.4.1.1.481.5" => 2, // RT Plan Storage
        "1.2.840.10008.5.1.4.1.1.481.8" => 2, // RT Ion Plan Storage
        "1.2.840.10008.5.1.4.1.1.481.2" => 3, // RT Dose Storage
        _ => 0,
    }
}

/// Human-readable name of a send phase, used as the progress-group label.
pub fn phase_label(rank: u8) -> &'static str {
    match rank {
        1 => "RT Structure Sets",
        2 => "RT Plans",
        3 => "RT Doses",
        _ => "Images",
    }
}

/// Split one series' instances into shards: group by SOP class UID (a shard
/// is homogeneous so it negotiates a single presentation context), then chunk
/// each group into contiguous batches of at most `chunk_size`.
///
/// Grouping preserves first-seen SOP-class order and instance order within a
/// group, so a normal single-SOP-class series yields shards in input order.
pub fn chunk_into_shards(
    series_label: &str,
    modality: &str,
    transfer_syntax: Option<&str>,
    instances: Vec<(String, ShardInstance)>, // (sop_class_uid, instance)
    chunk_size: usize,
) -> Vec<Shard> {
    let chunk_size = chunk_size.max(1);
    let mut groups: Vec<(String, Vec<ShardInstance>)> = Vec::new();
    for (sop_class_uid, inst) in instances {
        match groups.iter_mut().find(|(sc, _)| *sc == sop_class_uid) {
            Some((_, list)) => list.push(inst),
            None => groups.push((sop_class_uid, vec![inst])),
        }
    }
    let mut shards = Vec::new();
    for (sop_class_uid, group) in groups {
        let order_rank = order_rank_for_sop_class(&sop_class_uid);
        let mut rest = group;
        while !rest.is_empty() {
            let tail = rest.split_off(rest.len().min(chunk_size));
            shards.push(Shard {
                series_label: series_label.to_owned(),
                modality: modality.to_owned(),
                sop_class_uid: sop_class_uid.clone(),
                transfer_syntax: transfer_syntax.map(str::to_owned),
                order_rank,
                instances: rest,
            });
            rest = tail;
        }
    }
    shards
}

/// Returned by the dialog's `show()` when the user presses Send.
pub struct TransMoveRequest {
    pub spec: TransMoveSpec,
    pub source: TransMoveSource,
    /// Target address string (non-empty only for Direct mode).
    pub target_address: String,
    pub transport: TransMoveTransport,
}

#[cfg(test)]
mod tests {
    use super::*;

    const CT: &str = "1.2.840.10008.5.1.4.1.1.2";
    const RTSTRUCT: &str = "1.2.840.10008.5.1.4.1.1.481.3";
    const RTPLAN: &str = "1.2.840.10008.5.1.4.1.1.481.5";
    const RTION: &str = "1.2.840.10008.5.1.4.1.1.481.8";
    const RTDOSE: &str = "1.2.840.10008.5.1.4.1.1.481.2";

    fn inst(n: usize) -> ShardInstance {
        ShardInstance {
            instance_ref: InstanceRef::Remote {
                study_uid: "1.2.3".to_owned(),
                series_uid: "1.2.3.4".to_owned(),
                sop_uid: format!("1.2.3.4.{n}"),
                sop_class_uid: CT.to_owned(),
            },
            instance_number: n.to_string(),
        }
    }

    #[test]
    fn order_rank_images_then_rt_chain() {
        assert_eq!(order_rank_for_sop_class(CT), 0);
        assert_eq!(order_rank_for_sop_class(RTSTRUCT), 1);
        assert_eq!(order_rank_for_sop_class(RTPLAN), 2);
        assert_eq!(order_rank_for_sop_class(RTION), 2);
        assert_eq!(order_rank_for_sop_class(RTDOSE), 3);
        assert_eq!(order_rank_for_sop_class("1.2.840.10008.5.1.4.1.1.4"), 0);
    }

    #[test]
    fn chunking_splits_at_chunk_size_and_preserves_order() {
        let items: Vec<(String, ShardInstance)> =
            (1..=120).map(|n| (CT.to_owned(), inst(n))).collect();
        let shards = chunk_into_shards("CT", "CT", Some("1.2.840.10008.1.2.1"), items, 50);
        assert_eq!(shards.len(), 3);
        assert_eq!(shards[0].instances.len(), 50);
        assert_eq!(shards[1].instances.len(), 50);
        assert_eq!(shards[2].instances.len(), 20);
        assert_eq!(shards[0].instances[0].instance_number, "1");
        assert_eq!(shards[1].instances[0].instance_number, "51");
        assert_eq!(shards[2].instances[19].instance_number, "120");
        assert!(shards.iter().all(|s| s.sop_class_uid == CT));
        assert!(shards.iter().all(|s| s.order_rank == 0));
        assert!(
            shards
                .iter()
                .all(|s| s.transfer_syntax.as_deref() == Some("1.2.840.10008.1.2.1"))
        );
    }

    #[test]
    fn single_instance_rt_series_yields_one_shard() {
        let items = vec![(RTPLAN.to_owned(), inst(1))];
        let shards = chunk_into_shards("RTPlan", "RTPLAN", None, items, 25);
        assert_eq!(shards.len(), 1);
        assert_eq!(shards[0].order_rank, 2);
        assert_eq!(shards[0].instances.len(), 1);
        assert_eq!(shards[0].transfer_syntax, None);
    }

    #[test]
    fn mixed_sop_class_series_shards_stay_homogeneous() {
        // A (pathological) series mixing CT and RTDose instances must split
        // into per-SOP-class shards with their own order ranks.
        let items = vec![
            (CT.to_owned(), inst(1)),
            (RTDOSE.to_owned(), inst(2)),
            (CT.to_owned(), inst(3)),
        ];
        let shards = chunk_into_shards("mixed", "OT", None, items, 25);
        assert_eq!(shards.len(), 2);
        let ct_shard = shards.iter().find(|s| s.sop_class_uid == CT).unwrap();
        let dose_shard = shards.iter().find(|s| s.sop_class_uid == RTDOSE).unwrap();
        assert_eq!(ct_shard.instances.len(), 2);
        assert_eq!(ct_shard.order_rank, 0);
        assert_eq!(dose_shard.instances.len(), 1);
        assert_eq!(dose_shard.order_rank, 3);
    }

    fn series(n: usize, instances: SeriesInstances) -> TransMoveSeries {
        TransMoveSeries {
            series_uid: format!("1.2.3.{n}"),
            series_label: String::new(),
            modality: String::new(),
            instances,
        }
    }

    fn only(count: usize) -> SeriesInstances {
        SeriesInstances::Only(
            (0..count)
                .map(|n| TransMoveInstance {
                    sop_uid: format!("1.2.3.4.{n}"),
                    sop_class_uid: CT.to_owned(),
                    instance_number: n.to_string(),
                })
                .collect(),
        )
    }

    fn spec(studies: Vec<StudySeries>) -> TransMoveSpec {
        TransMoveSpec {
            studies: studies
                .into_iter()
                .enumerate()
                .map(|(n, series)| TransMoveStudy {
                    study_uid: format!("1.2.{n}"),
                    series,
                })
                .collect(),
            source_label: String::new(),
        }
    }

    fn all_series() -> SeriesInstances {
        SeriesInstances::All { known: Vec::new() }
    }

    #[test]
    fn instance_subset_is_detected_only_for_partial_series() {
        let whole = spec(vec![
            StudySeries::All { known: Vec::new() },
            StudySeries::Only(vec![series(0, all_series())]),
        ]);
        assert!(!whole.has_instance_subset());
        let partial = spec(vec![StudySeries::Only(vec![
            series(0, all_series()),
            series(1, only(2)),
        ])]);
        assert!(partial.has_instance_subset());
    }

    #[test]
    fn scope_summary_names_what_is_sent() {
        assert_eq!(
            spec(vec![StudySeries::All { known: Vec::new() }]).scope_summary(),
            "1 whole study"
        );
        assert_eq!(
            spec(vec![
                StudySeries::All { known: Vec::new() },
                StudySeries::All { known: Vec::new() },
                StudySeries::Only(vec![
                    series(0, all_series()),
                    series(1, only(1)),
                    series(2, only(2)),
                ]),
            ])
            .scope_summary(),
            "2 whole studies, 1 whole series, 3 instances from 2 series"
        );
        assert_eq!(
            spec(vec![StudySeries::Only(vec![series(0, only(1))])]).scope_summary(),
            "1 instance from 1 series"
        );
        assert_eq!(spec(Vec::new()).scope_summary(), "");
    }

    #[test]
    fn zero_chunk_size_is_clamped() {
        let items = vec![(CT.to_owned(), inst(1)), (CT.to_owned(), inst(2))];
        let shards = chunk_into_shards("CT", "CT", None, items, 0);
        assert_eq!(shards.len(), 2);
    }
}
