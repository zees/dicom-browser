//! Per-archive verdicts on instance-level query answers (plan-57 §4).
//!
//! An archive can answer the RT sweep's enriched instance query with
//! sequences that look complete and are not — cut to their first item, say.
//! One answer cannot tell an attribute the archive did not return from one the
//! object lacks, so the first answer of each kind is compared against a real
//! header read, once per archive, and the outcome is kept here.
//!
//! A missing row means "not checked yet". Rows of another
//! [`RT_SCAN_GEN`](super::RT_SCAN_GEN) count as missing: the comparison was
//! between infos of that generation.

use rusqlite::{OptionalExtension, params};

use super::schema::{CAPS_TABLE, now_secs, open_db, soft_fail};
use super::{RT_SCAN_GEN, RtBundleCache, RtKind};

/// What a check of one archive's query answers for one RT kind concluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryVerdict {
    /// An answer built the same info as a header read of the same object.
    Verified,
    /// The answers differed from a header read, or every query was refused:
    /// this kind is retrieved, and not asked for again until a re-check.
    Unsupported,
}

impl QueryVerdict {
    fn as_str(self) -> &'static str {
        match self {
            QueryVerdict::Verified => "verified",
            QueryVerdict::Unsupported => "unsupported",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "verified" => Some(QueryVerdict::Verified),
            "unsupported" => Some(QueryVerdict::Unsupported),
            _ => None,
        }
    }
}

impl RtBundleCache {
    /// The stored verdict for this archive and kind; `None` when unchecked.
    pub fn query_verdict(&self, archive_key: &str, kind: RtKind) -> Option<QueryVerdict> {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => {
                soft_fail("open", e);
                return None;
            }
        };
        let row = conn
            .query_row(
                &format!(
                    "SELECT verdict FROM {CAPS_TABLE}
                     WHERE archive_key = ?1 AND kind = ?2 AND scan_gen = ?3"
                ),
                params![archive_key, kind.name(), RT_SCAN_GEN],
                |r| r.get::<_, String>(0),
            )
            .optional();
        match row {
            Ok(v) => v.as_deref().and_then(QueryVerdict::parse),
            Err(e) => {
                soft_fail("query_verdict", e);
                None
            }
        }
    }

    /// Record a verdict, replacing any earlier one.
    pub fn set_query_verdict(&self, archive_key: &str, kind: RtKind, verdict: QueryVerdict) {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        if let Err(e) = conn.execute(
            &format!(
                "INSERT OR REPLACE INTO {CAPS_TABLE}
                    (archive_key, kind, verdict, scan_gen, checked_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)"
            ),
            params![
                archive_key,
                kind.name(),
                verdict.as_str(),
                RT_SCAN_GEN,
                now_secs()
            ],
        ) {
            soft_fail("set_query_verdict", e);
        }
    }

    /// Forget this archive's verdicts, so the next sweep checks again: the
    /// Rescan path and the settings dialog's "Re-check".
    pub fn forget_query_verdicts(&self, archive_key: &str) {
        let conn = match open_db(&self.db_path) {
            Ok(c) => c,
            Err(e) => return soft_fail("open", e),
        };
        if let Err(e) = conn.execute(
            &format!("DELETE FROM {CAPS_TABLE} WHERE archive_key = ?1"),
            [archive_key],
        ) {
            soft_fail("forget_query_verdicts", e);
        }
    }
}
