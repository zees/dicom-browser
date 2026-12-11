mod common;
mod maintenance;
mod read;
mod schema;
mod write;

// Flat re-exports so the rest of `backend::filesystem` (`scan.rs`,
// `backend_impl.rs`, `references.rs`, `delete_impl.rs`) can keep importing
// `db::function_name` exactly as it did when this module was a single file.
pub(in crate::backend::filesystem) use common::{
    NEWEST_COPY_FIRST, REFERENCES_FROM_SQL, root_scope_params,
};
pub(in crate::backend::filesystem) use maintenance::{delete_sops_in_root_txn, stamp_root};
pub(in crate::backend::filesystem) use read::{
    file_path_for_sop_in_root, file_paths_for_patient_in_root, load_all_for_root,
    load_file_mtimes_for_root, paths_for_series_in_root, query_references, record_for_sop_in_root,
    records_for_scope, referrers_in_root, series_for_study_in_root,
};
pub(in crate::backend::filesystem) use schema::{
    close_db_connection, finalize_db_connection, migrate_db_schema, open_db,
    recover_db_after_unclean_shutdown,
};
#[cfg(test)]
pub(in crate::backend::filesystem) use write::insert_reference;
pub(in crate::backend::filesystem) use write::{
    delete_outgoing_references, insert_instance, store_references, sweep_orphan_uids,
};
