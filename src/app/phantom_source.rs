//! Reads the structure set a structure-based phantom is made from
//! (plan-90 §2.1): from the tree's *Create Phantom from Structure Set…*, or
//! by SOP Instance UID for a saved recipe, whose contours are not in it.
//!
//! The worker retrieves the instance, parses it in patient mm (never from a
//! loaded MPR tab, which is in MPR-local mm) and resolves it; the phantom
//! form gets the result by its `TabId`. Logs carry no UIDs and no ROI
//! names (plan-90 §2.3).

use std::sync::Arc;

use log::{info, warn};

use super::DicomBrowserApp;
use super::spawn::spawn_task;
use super::types::{TabContent, TabId, TaskResult};
use crate::backend::references::ReferenceQueryable;
use crate::backend::{DicomBackend, InstanceRef};
use crate::dicomhelper::rt::structure_set::phantom_source;
use crate::model::phantom_structures::ResolvedStructureSet;
use crate::ui::phantom_tab::SourcePurpose;

/// Where the structure set is.
enum Lookup {
    /// A tree node: its location is known.
    Instance(InstanceRef),
    /// A saved recipe's source: found through the local index.
    Sop(String),
}

impl DicomBrowserApp {
    /// *Create Phantom from Structure Set…* on an RTSTRUCT instance: the
    /// phantom form opens (or comes to the front) and gets a new recipe once
    /// the structure set is read.
    pub(super) fn phantom_from_structure_set(&mut self, pi: usize, si: usize, ri: usize, ii: usize) {
        let Some(backend) = self.browser().backend.clone() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let Some(target) = self.tree_instance_ref(pi, si, ri, ii) else {
            self.tree_node_gone();
            return;
        };
        let tab_id = self.open_phantom_tab();
        self.read_phantom_source(tab_id, backend, None, Lookup::Instance(target), SourcePurpose::NewRecipe);
    }

    /// The phantom form `tab_id` holds a recipe whose source is not
    /// attached: look it up in the active connection's index and read it.
    pub(super) fn find_phantom_source(&mut self, tab_id: TabId, sop_uid: String) {
        let Some(backend) = self.browser().backend.clone() else {
            self.phantom_source_ready(
                tab_id,
                SourcePurpose::Attach,
                Err("the source structure set is not available: no active connection".to_owned()),
            );
            return;
        };
        let refs = self.browser().reference_backend.clone();
        self.read_phantom_source(tab_id, backend, refs, Lookup::Sop(sop_uid), SourcePurpose::Attach);
    }

    fn read_phantom_source(
        &mut self,
        tab_id: TabId,
        backend: Arc<dyn DicomBackend>,
        refs: Option<Arc<dyn ReferenceQueryable>>,
        lookup: Lookup,
        purpose: SourcePurpose,
    ) {
        if let Some(TabContent::Phantom { viewer }) =
            self.tab_by_id_mut(tab_id).map(|t| &mut t.content)
        {
            viewer.reading_source();
        }
        self.status = "Reading the structure set…".to_owned();
        spawn_task("phantom-source", self.worker(), move || {
            let result = read_and_resolve(&*backend, refs.as_deref(), lookup);
            match &result {
                Ok(r) => info!(
                    "[PHANTOM] structure set read: {} ROI(s), {} plane(s), {} warning(s)",
                    r.rois.len(),
                    r.contours.planes.len(),
                    r.warnings.len()
                ),
                Err(_) => warn!("[PHANTOM] structure set not read"),
            }
            TaskResult::PhantomSourceReady {
                tab_id,
                purpose,
                result,
            }
        });
    }

    /// Hand a read structure set to the phantom form `tab_id`; dropped when
    /// that tab was closed.
    pub(super) fn phantom_source_ready(
        &mut self,
        tab_id: TabId,
        purpose: SourcePurpose,
        result: Result<Arc<ResolvedStructureSet>, String>,
    ) {
        self.status = match &result {
            Ok(_) => "Structure set read".to_owned(),
            Err(e) => format!("Structure set not read: {e}"),
        };
        if let Some(TabContent::Phantom { viewer }) =
            self.tab_by_id_mut(tab_id).map(|t| &mut t.content)
        {
            viewer.source_ready(purpose, result);
        }
    }
}

/// Find, retrieve, parse and resolve. The errors are for the form: they
/// may name the reason, never a UID.
fn read_and_resolve(
    backend: &dyn DicomBackend,
    refs: Option<&dyn ReferenceQueryable>,
    lookup: Lookup,
) -> Result<Arc<ResolvedStructureSet>, String> {
    const UNAVAILABLE: &str = "the source structure set is not available";
    let target = match lookup {
        Lookup::Instance(target) => target,
        Lookup::Sop(sop_uid) => {
            let refs = refs.ok_or_else(|| {
                format!("{UNAVAILABLE}: the active connection has no local index to find it in")
            })?;
            match refs.study_series_for_sop(&sop_uid) {
                Ok(Some((study, series))) => InstanceRef::new(
                    study,
                    series,
                    sop_uid,
                    dicom_dictionary_std::uids::RT_STRUCTURE_SET_STORAGE,
                ),
                Ok(None) => {
                    return Err(format!("{UNAVAILABLE}: it is not in the active connection's index"));
                }
                Err(e) => return Err(format!("{UNAVAILABLE}: {e}")),
            }
        }
    };
    let obj = backend
        .get_object(&target)
        .map_err(|e| format!("could not retrieve the structure set: {e}"))?;
    let source = phantom_source(&obj);
    if source.rois.is_empty() {
        return Err("the structure set has no ROIs".to_owned());
    }
    ResolvedStructureSet::resolve(&source).map(Arc::new)
}
