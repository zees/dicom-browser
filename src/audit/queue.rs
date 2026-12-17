//! Store and forward (plan-70 decision 4): every message is written here
//! before a send is attempted, and a row is deleted only once it was sent.
//!
//! `audit_queue.db` holds patient data (the messages name patients) and lives
//! in the config directory next to the settings.

use std::path::Path;
use std::sync::Mutex;

use chrono::{DateTime, TimeZone, Utc};
use rusqlite::{Connection, params};

const SCHEMA_VERSION: i64 = 1;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS queue (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    created_ms  INTEGER NOT NULL,
    event_id    TEXT    NOT NULL,
    event_type  TEXT    NOT NULL,
    action      TEXT    NOT NULL,
    outcome     INTEGER NOT NULL,
    -- Plan-86 correlation: filled once spans are exported over OTLP.
    trace_id    TEXT,
    span_id     TEXT,
    xml         TEXT    NOT NULL
);
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value INTEGER NOT NULL
);";

/// A message to queue. The event columns duplicate what the XML says, so a
/// transport that needs them (plan-70 decision 11) does not re-parse it.
#[derive(Debug, Clone)]
pub struct NewMessage {
    pub created: DateTime<Utc>,
    pub event_id: String,
    pub event_type: String,
    pub action: String,
    pub outcome: u8,
    pub trace_id: Option<String>,
    pub span_id: Option<String>,
    pub xml: String,
}

impl NewMessage {
    /// This message as if it had been queued as row `id` (the Test button
    /// sends without queueing).
    #[cfg_attr(not(feature = "otlp"), allow(dead_code))]
    pub fn queued(self, id: i64) -> QueuedMessage {
        QueuedMessage {
            id,
            created: self.created,
            event_id: self.event_id,
            event_type: self.event_type,
            action: self.action,
            outcome: self.outcome,
            trace_id: self.trace_id,
            span_id: self.span_id,
            xml: self.xml,
        }
    }
}

/// A queued message, as the sender sees it. The event and trace columns are
/// for the OTLP transport only.
#[derive(Debug, Clone)]
#[cfg_attr(not(feature = "otlp"), allow(dead_code))]
pub struct QueuedMessage {
    pub id: i64,
    pub created: DateTime<Utc>,
    pub event_id: String,
    pub event_type: String,
    pub action: String,
    pub outcome: u8,
    pub trace_id: Option<String>,
    pub span_id: Option<String>,
    pub xml: String,
}

pub struct Queue {
    conn: Mutex<Connection>,
}

impl Queue {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let conn = Connection::open(path)
            .map_err(|e| format!("cannot open audit queue {}: {e}", path.display()))?;
        Self::init(conn)
    }

    #[cfg(test)]
    pub fn in_memory() -> Self {
        Self::init(Connection::open_in_memory().unwrap()).unwrap()
    }

    fn init(conn: Connection) -> Result<Self, String> {
        // FULL, not NORMAL: an audit row must survive a power cut right after
        // the insert returned.
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA busy_timeout=5000;",
        )
        .map_err(|e| format!("cannot configure audit queue: {e}"))?;
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(|e| format!("cannot read audit queue version: {e}"))?;
        if version > SCHEMA_VERSION {
            return Err(format!(
                "audit queue was written by a newer version (schema {version})"
            ));
        }
        conn.execute_batch(SCHEMA)
            .map_err(|e| format!("cannot create audit queue: {e}"))?;
        conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))
            .map_err(|e| format!("cannot set audit queue version: {e}"))?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queue `msg`. When that puts the queue over `cap`, the oldest messages
    /// are dropped and counted; returns how many were dropped now.
    pub fn push(&self, msg: &NewMessage, cap: u64) -> Result<u64, String> {
        let mut conn = self.conn();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO queue (created_ms, event_id, event_type, action, outcome, \
             trace_id, span_id, xml) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                msg.created.timestamp_millis(),
                msg.event_id,
                msg.event_type,
                msg.action,
                msg.outcome,
                msg.trace_id,
                msg.span_id,
                msg.xml,
            ],
        )
        .map_err(|e| format!("cannot queue audit message: {e}"))?;
        let len: i64 = tx
            .query_row("SELECT COUNT(*) FROM queue", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        let cap = i64::try_from(cap.max(1)).unwrap_or(i64::MAX);
        let excess = (len - cap).max(0);
        if excess > 0 {
            tx.execute(
                "DELETE FROM queue WHERE id IN (SELECT id FROM queue ORDER BY id LIMIT ?1)",
                [excess],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "INSERT INTO meta (key, value) VALUES ('dropped', ?1) \
                 ON CONFLICT(key) DO UPDATE SET value = value + ?1",
                [excess],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(excess as u64)
    }

    /// The oldest `n` messages, oldest first.
    pub fn peek(&self, n: usize) -> Result<Vec<QueuedMessage>, String> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, created_ms, event_id, event_type, action, outcome, trace_id, \
                 span_id, xml FROM queue ORDER BY id LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([n as i64], |r| {
                let ms: i64 = r.get(1)?;
                Ok(QueuedMessage {
                    id: r.get(0)?,
                    created: Utc.timestamp_millis_opt(ms).single().unwrap_or_default(),
                    event_id: r.get(2)?,
                    event_type: r.get(3)?,
                    action: r.get(4)?,
                    outcome: r.get(5)?,
                    trace_id: r.get(6)?,
                    span_id: r.get(7)?,
                    xml: r.get(8)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
    }

    /// Delete messages that were sent.
    pub fn ack(&self, ids: &[i64]) -> Result<(), String> {
        let mut conn = self.conn();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        {
            let mut stmt = tx
                .prepare_cached("DELETE FROM queue WHERE id = ?1")
                .map_err(|e| e.to_string())?;
            for id in ids {
                stmt.execute([id]).map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn len(&self) -> Result<u64, String> {
        self.count("SELECT COUNT(*) FROM queue")
    }

    /// Messages dropped for the cap since the counter was last taken.
    pub fn dropped(&self) -> Result<u64, String> {
        self.count("SELECT COALESCE((SELECT value FROM meta WHERE key = 'dropped'), 0)")
    }

    fn count(&self, sql: &str) -> Result<u64, String> {
        self.conn()
            .query_row(sql, [], |r| r.get::<_, i64>(0))
            .map(|n| n.max(0) as u64)
            .map_err(|e| e.to_string())
    }

    /// Reset the dropped counter by `n` (what was reported).
    pub fn forget_dropped(&self, n: u64) -> Result<(), String> {
        self.conn()
            .execute(
                "UPDATE meta SET value = MAX(value - ?1, 0) WHERE key = 'dropped'",
                [i64::try_from(n).unwrap_or(i64::MAX)],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(n: u8) -> NewMessage {
        NewMessage {
            created: Utc
                .timestamp_millis_opt(1_700_000_000_000 + n as i64)
                .unwrap(),
            event_id: "110100".to_owned(),
            event_type: "110120".to_owned(),
            action: "E".to_owned(),
            outcome: n % 2 * 4,
            trace_id: None,
            span_id: None,
            xml: format!("<m{n}/>"),
        }
    }

    #[test]
    fn push_peek_ack_in_order() {
        let q = Queue::in_memory();
        for n in 0..5 {
            assert_eq!(q.push(&msg(n), 100).unwrap(), 0);
        }
        let batch = q.peek(3).unwrap();
        assert_eq!(
            batch.iter().map(|m| m.xml.as_str()).collect::<Vec<_>>(),
            ["<m0/>", "<m1/>", "<m2/>"]
        );
        assert_eq!(batch[1].outcome, 4);
        assert_eq!(
            (
                batch[0].event_id.as_str(),
                batch[0].event_type.as_str(),
                batch[0].action.as_str()
            ),
            ("110100", "110120", "E")
        );
        assert_eq!(batch[0].trace_id, None);
        assert_eq!(batch[0].created.timestamp_millis(), 1_700_000_000_000);
        q.ack(&batch.iter().map(|m| m.id).collect::<Vec<_>>())
            .unwrap();
        assert_eq!(q.len().unwrap(), 2);
        assert_eq!(q.peek(10).unwrap()[0].xml, "<m3/>");
    }

    #[test]
    fn unacked_rows_are_sent_again() {
        let q = Queue::in_memory();
        q.push(&msg(0), 100).unwrap();
        q.push(&msg(1), 100).unwrap();
        let first = q.peek(2).unwrap();
        // The connection dropped after the first write: only it is acked.
        q.ack(&[first[0].id]).unwrap();
        let again = q.peek(2).unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].id, first[1].id);
    }

    #[test]
    fn cap_drops_the_oldest_and_counts() {
        let q = Queue::in_memory();
        for n in 0..3 {
            q.push(&msg(n), 3).unwrap();
        }
        assert_eq!(q.push(&msg(3), 3).unwrap(), 1);
        assert_eq!(q.push(&msg(4), 3).unwrap(), 1);
        assert_eq!(q.len().unwrap(), 3);
        assert_eq!(q.peek(1).unwrap()[0].xml, "<m2/>");
        assert_eq!(q.dropped().unwrap(), 2);
        q.forget_dropped(2).unwrap();
        assert_eq!(q.dropped().unwrap(), 0);
    }

    #[test]
    fn survives_reopening() {
        let dir = std::env::temp_dir().join(format!("audit-queue-test-{}", uuid::Uuid::new_v4()));
        let path = dir.join("audit_queue.db");
        {
            let q = Queue::open(&path).unwrap();
            q.push(&msg(7), 100).unwrap();
        }
        let q = Queue::open(&path).unwrap();
        assert_eq!(q.peek(10).unwrap()[0].xml, "<m7/>");
        drop(q);
        let _ = std::fs::remove_dir_all(dir);
    }
}
