# Plan 41 — Mark patients with new data from an archive change feed

> **Status: implemented.** See "Implementation notes" at the end.

> *Poll a DICOMweb archive's `/changes` feed and mark the affected patient in the
> tree, the way a watched folder already flags a tab when its contents change.*

Companion plan: **dicom-gateway plan 16** defines and serves the endpoint. §4
here restates only what the client depends on; the contract lives there.

---

## 1. Problem

A DICOMweb connection is a dead tree. Instances arrive at the archive while the
user is looking at it and nothing in the UI ever says so — the only way to find
out is to press ⟳ and compare by eye.

Filesystem connections already solve this (plan 35): a `notify` watcher feeds
`WatchableRoot::sync_paths`, the resulting `IndexDelta` is applied to the tree in
place by `app::tree_update`, and when that cannot be done the tab shows an amber
dot (`app/shell/browser_body.rs:407`, driven by `BrowserTab::folder_changed`,
`app/browser_tab.rs:102`).

Two things are missing for an archive connection:

1. **No event source.** There is no filesystem under a DICOMweb connection and
   nothing to watch. Gateway plan 16 supplies one.
2. **No per-patient granularity.** `folder_changed` is a single `bool` on the
   tab. It answers "something changed somewhere", which is the right answer for
   a dropped-in folder and the wrong one for an archive holding hundreds of
   patients where exactly one got a new series.

## 2. Scope

**In:**
- A `ChangeFeed` backend capability, implemented for `DicomwebBackend`.
- A polling task shaped after `app::folder_watch`.
- A per-patient marker in the tree, keyed by patient ID.
- Capability discovery, so a server that does not serve the feed is never asked.

**Out (deliberately):**
- Applying changes to the tree in place. The user is *told* something is new and
  presses ⟳. Reusing `tree_update::apply_study_refresh` here is phase 2 (§10) —
  it is the part of plan 35 that carried the real risk, and it should not ride
  along with a new event source on its first outing.
- Any polling of QIDO. If the feed is absent, nothing happens. A client-side
  diff of query results is what this whole design exists to avoid.
- Persisting cursors across sessions.
- DIMSE and FHIR connections. FHIR already has its push channel
  (`app::fhir_state`); DIMSE has no feed to poll.

## 3. The capability

`WatchableRoot` (`src/backend/watch.rs`) is filesystem-shaped — `watch_root()`
returns a `PathBuf` and `sync_paths` takes paths. None of that has meaning for an
archive, and widening it would give the filesystem backend methods it cannot
implement.

So: a second optional capability, in the same style and the same file, handed out
by `build_backend` like the other three.

```rust
/// A backend that can report what changed on the server since a cursor.
///
/// Unlike [`WatchableRoot`], nothing local is reconciled — the server holds the
/// log and the answer is already in terms of patient identity, so there is no
/// index to sync and no paths to walk.
pub trait ChangeFeed: Send + Sync {
    /// Changes after `since`. `None` establishes a cursor without replaying
    /// history — the first call after connecting must not light up every
    /// patient in the tree.
    fn poll_changes(
        &self,
        since: Option<u64>,
    ) -> Result<ChangeBatch, BackendError>;
}

pub struct ChangeBatch {
    /// The cursor for the next call.
    pub last: u64,
    /// Patient IDs touched. Empty is the common case.
    pub patients: Vec<String>,
    /// Entries were lost (server-side retention, or a dropped event). The tree
    /// cannot be trusted for *any* patient and the tab badge is the honest
    /// signal.
    pub truncated: bool,
}
```

Added to `BuiltBackend` (`src/backend/mod.rs:51`) as
`changes: Option<Arc<dyn ChangeFeed>>`, and to `BrowserTab` as
`change_backend`, mirroring `watch_backend` (`app/browser_tab.rs:99`).

**Why `level=patient` and not the raw log:** the trait deals in patient IDs
because that is the granularity the tree marks at. Asking the server to collapse
(plan 16 §4.2) means a 3000-instance send is one small response instead of 30
paginated round trips. The client never sees an instance-level entry.

Note the trait takes no patient filter even though the endpoint offers one. A
tab shows every patient it has loaded, so a per-patient subscription would mean
one request per visible patient. The unfiltered feed is one request for all of
them. The `patient=` parameter exists for other clients; this one does not use
it.

## 4. Discovery — ask the capabilities document, don't probe

A DICOMweb connection may point at anything. Orthanc, dcm4chee, a cloud service
— none serve a change feed, and none should produce an error the user has to
dismiss. Requesting the endpoint to see whether it 404s would mean every
non-gateway connection starts its life with a failed request.

The right question is already answerable. This app **parses the PS3.18 Annex H
capabilities document today**: `query_capabilities` issues `OPTIONS` on the base
URL and deserializes the body into `CapabilitiesBody` / `ResourceCapabilities` /
`ServiceCapabilities` (`src/backend/dicomweb/mod.rs:31-68`). Gateway plan 16
§3.1 adds a `changes` resource to that document, shaped exactly like the
existing `SEND-RS` entry.

```rust
// src/backend/dicomweb/mod.rs — both fields Option, so nothing breaks either way
pub struct CapabilitiesBody {
    pub studies: Option<ResourceCapabilities>,
    pub changes: Option<ResourceCapabilities>,   // new
}

pub struct ResourceCapabilities {
    …
    #[serde(rename = "CHANGES-RS")]
    pub changes_rs: Option<ServiceCapabilities>, // new
}
```

serde ignores unknown keys by default, so this is compatible in both
directions without a version negotiation: an old build against a new gateway
ignores `changes`, and this build against an old gateway gets `None`.

**Feature-test, don't version-test.** `ServiceCapabilities.query_parameters` is
already parsed. The poller requires `level=patient` (§3) and checks for it
rather than assuming a gateway version:

```rust
let usable = caps.changes.as_ref()
    .and_then(|c| c.changes_rs.as_ref())
    .is_some_and(|s| s.query_parameters.iter().any(|p| p == "level"));
```

A gateway advertising the feed without `level` is treated as no feed — polling
the raw instance log would mean paginating thousands of entries to learn which
patients changed, which is the thing §3 exists to avoid.

### 4.1 When discovery runs

`query_capabilities` exists but is currently called from exactly one place — the
connection settings dialog (`src/ui/connection_settings_dialog.rs:1157`), behind
a user-initiated test. It needs to run **on connect** for a DICOMweb connection,
on the worker thread that already performs connection setup, with the result
stored on the tab. That is one OPTIONS request per connection, against a
`LazyLock` static server-side.

If the capabilities call itself fails (timeout, a proxy that mangles OPTIONS, a
server returning an HTML error page), the outcome is **no feed** — not a
fallback probe of `/changes`. A server whose capabilities cannot be read is
exactly the server most likely to answer a speculative request confusingly.

### 4.2 Runtime failures, after discovery succeeded

Discovery decides *whether* to poll. Once polling, the feed can still fail:

| Response | Then |
|---|---|
| 200 + valid JSON | Normal. Advance the cursor. |
| 404 / 501 | The gateway advertised it and does not serve it — a server bug. One `warn!`, stop polling for the life of the backend. |
| 401 / 403 | The endpoint is restricted although QIDO works. One `warn!`, stop polling. |
| Timeout / transport error | Transient. Keep the cursor, retry next interval, `debug!`. Three consecutive failures → one `warn!`, then quiet. |

Nothing here sets the tab badge. A failed poll is not evidence that data
changed, and claiming otherwise would train the user to ignore the signal.

`DicomwebBackend` already carries what the request needs: `base_url` is the
mount (`src/backend/dicomweb/mod.rs:70`) so the URL is `{base_url}/changes`, and
`client` is the authenticated `reqwest::Client`. No new config for the address.

## 5. The poller

New `src/app/change_poll.rs`, deliberately the same shape as
`app/folder_watch.rs`: app-owned state, background work, drained once per frame
by `pump()`, stopped on `Drop`.

```rust
pub struct ChangePollState { /* keyed by connection address */ }

pub struct PollRequest {
    pub browser_id: u64,
    pub feed: Arc<dyn ChangeFeed>,
}

pub struct ChangeReport {
    pub browser_ids: Vec<u64>,
    pub patients: Vec<String>,
    pub truncated: bool,
}
```

Reconciled from the tab list by the same signature-hash trick as the folder
watcher (`app/folder_watch.rs`, `pump_folder_watch`) so two tabs on one archive share a single
poller and one cursor.

**Threading.** The poll is a blocking HTTP call and must not run on the UI
thread. Following the repo's rule, the poller owns one thread per feed which
sleeps the interval, calls `poll_changes`, and sends a `TaskResult` on the
existing `mpsc` channel plus `ctx.request_repaint()` — the same path
`gather_folder_update` uses (`app/folder_watch.rs`). `pump()` exists to
reconcile which feeds should be running, not to do I/O.

**Interval.** New field on `DicomWebConfig` (`src/config/connections.rs:33`):

```rust
/// Seconds between change-feed polls. 0 disables polling entirely.
#[serde(default = "default_change_poll_secs")]
pub change_poll_secs: u64,   // default 30
```

30 s because the request is one index seek server-side and the cost of being
30 s stale is a dot appearing slightly late. Exposed in the connection settings
dialog next to `query_on_connect`.

**`done: false`.** When the server says more entries are already waiting, poll
again immediately with the new cursor rather than sleeping — otherwise a large
backlog drains at one page per interval.

**Cursor lifetime.** Held in the poller, in memory. Established by the first
call (`since: None`) and dropped when the last tab on that connection closes.
Reconnecting starts from head, so nothing that happened while disconnected is
reported — correct, because the tab is re-queried on connect anyway.

## 6. The per-patient marker

This is the new UI concept and the part worth being careful about.

```rust
// on BrowserTab, next to folder_changed
/// Patient IDs with data on the server that this tree does not show.
///
/// Keyed by patient ID — **identity, not position**. `search_marks` is keyed by
/// index into `patients` and must be cleared whenever the tree changes shape
/// (`app/task_handler/browser.rs:124`); these marks are set by a background
/// poll that knows nothing about the current tree and must survive inserts,
/// removals and re-sorts.
pub changed_patients: HashSet<String>,
```

`show_tree` (`src/ui/tree_view.rs:1062`) takes `&HashSet<String>` and renders in
the patient row's `ui.horizontal` (`tree_view.rs:1120-1132`), beside the existing
search-hit dot:

```rust
if changed_patients.contains(&patient.patient_id) {
    ui.label(RichText::new("✚").color(CHANGED_COLOR).small())
        .on_hover_text("New data on the server — press ⟳ to reload.");
}
```

`CHANGED_COLOR` is the amber already used for the tab badge
(`Color32::from_rgb(0xE8, 0xA3, 0x3D)`, `shell/browser_body.rs:409`), so the two
signals read as the same idea at two scopes. A different **glyph** rather than a
different colour keeps it distinct from `SEARCH_HIT_COLOR`'s `●`
(`tree_view.rs:49`), which is a near-identical orange — two amber dots on one row
meaning unrelated things is the thing to avoid. Glyph choice is a manual-test
question; `✚`, `▲` and `🔔` are all candidates.

### 6.1 Which signal fires

| Report contains | Result |
|---|---|
| A patient ID present in `tab.patients` | Mark that patient. |
| A patient ID **not** in `tab.patients` | Set `folder_changed` — a new patient exists and there is no row to mark. |
| `truncated: true` | Set `folder_changed`, clear `changed_patients`. Per-patient marks would be a lie about completeness. |

The existing tab badge thus keeps a coherent meaning: *something is new that you
cannot see from here*. Its hover text needs widening from the folder-specific
wording at `browser_body.rs:411` — it is now also "the server has data this tree
does not show".

### 6.2 Clearing

- A patient's mark clears when that patient's studies are re-queried — the
  points where its subtree is replaced with server truth.
- All marks and `folder_changed` clear on a full tab refresh, at the two places
  that already reset `folder_changed` (`app/navigation.rs:163` and `:452`).
- Marks are **not** cleared by expanding a patient, and not by time. The user
  dismisses them by refreshing.

Because the set is keyed by patient ID, no clearing is needed when the tree
changes shape — the reason for choosing identity over position.

## 7. Files touched

| File | Change |
|---|---|
| `src/backend/watch.rs` | `ChangeFeed` trait + `ChangeBatch` |
| `src/backend/mod.rs` | `BuiltBackend.changes`; populate in `build_backend` for `Connection::DicomWeb` |
| `src/backend/dicomweb/mod.rs` | `CapabilitiesBody.changes` + `ResourceCapabilities.changes_rs`; `impl ChangeFeed`; polling-disabled state as an `AtomicBool` |
| `src/backend/dicomweb/json.rs` | Parse the `level=patient` response |
| `src/app/navigation.rs` | Run `query_capabilities` on connect for a DICOMweb connection; store the result on the tab |
| `src/config/connections.rs` | `DicomWebConfig::change_poll_secs` |
| `src/ui/connection_settings_dialog.rs` | Expose the interval |
| `src/app/change_poll.rs` | **new** — the poller |
| `src/app/mod.rs` | Own `ChangePollState`; call `pump` per frame |
| `src/app/browser_tab.rs` | `change_backend`, `changed_patients` |
| `src/app/types.rs` | `TaskResult::ChangesPolled { browser_ids, patients, truncated }` |
| `src/app/task_handler/browser.rs` | Handle it per §6.1 |
| `src/app/navigation.rs` | Clear marks alongside `folder_changed` |
| `src/app/change_poll.rs` | Reconcile pollers from the tab list (`pump_change_poll`) |
| `src/app/shell/browser_body.rs` | Widen the badge hover text |
| `src/ui/tree_view.rs` | `CHANGED_COLOR`, new `show_tree` parameter, patient-row glyph |

`show_tree` already carries `#[allow(clippy::too_many_arguments)]`
(`tree_view.rs:1061`), so one more parameter is in keeping; if a second marker
set ever follows, the marker arguments should be grouped into a struct rather
than extending the list again.

## 8. What could go wrong

| Risk | Mitigation |
|---|---|
| Poll blocks the UI thread | It runs on the poller's own thread and reports via `TaskResult`, per the repo's non-negotiable rule |
| Non-gateway servers produce error spam | Discovery means the endpoint is never requested unless advertised (§4); no speculative request is ever made |
| A gateway advertises the feed but serves an older shape | `queryParameters` is feature-tested for `level`, not version-tested (§4) |
| Every patient lights up on connect | `since: None` establishes the cursor and reports nothing |
| Marks survive into a tab showing a different connection | Cleared on the refresh path that already resets `folder_changed`; the poller is keyed by connection address, so a reconnect to a different archive gets a fresh cursor |
| A mark points at a patient that has since been deleted | Harmless — the mark is a `HashSet` of IDs, and a patient not in `patients` simply renders nothing |
| Silent staleness if the feed breaks after working | Three consecutive transport failures raise one `warn!`; the tab badge is not set, because "the poll failed" is not "data changed" |

## 9. Testing

**Automated** (machine-independent, per the repo rule):
- `ChangeBatch` JSON parsing, including an unknown `type` and a missing
  `patients` key.
- The `truncated` and not-in-tree branches of §6.1, driven directly against a
  `BrowserTab` fixture — no GUI.
- Discovery: a capabilities body with `changes` + `level` enables polling; one
  without `changes` disables it; one with `changes` but no `level` in
  `queryParameters` disables it. Feed these as JSON fixtures to the existing
  `CapabilitiesBody` deserializer — no HTTP.
- Backward compatibility both ways: today's gateway body (no `changes` key)
  still deserializes, and a body carrying unknown extra services still parses.
- The runtime failure table (§4.2): 404 after successful discovery disables
  permanently; a timeout does not.

**Manual** (the user, per `.claude/skills/verify`):
1. Connect to a gateway archive; confirm no marks appear on connect.
2. C-STORE a series for a patient visible in the tree → within the interval, the
   glyph appears on that patient row only.
3. ⟳ → glyph clears and the new series is present.
4. Send for a patient *not* in the tree → tab badge, no glyph.
5. Point the same connection at Orthanc or dcm4chee → no marks, no errors, no
   log noise above `debug!`, and **no request to `/changes` in that server's
   access log** — discovery should mean it is never asked.
6. Stop the gateway mid-session → no badge, one warning after three intervals.
7. Set `change_poll_secs = 0` → no polling at all.

## 10. Phase 2 — updating in place

Once the marker is trusted, the natural follow-on is to stop making the user
press ⟳: on a report, fetch the touched patients' studies through the ordinary
`query_studies`/`query_series` and hand them to
`tree_update::apply_study_refresh`, which already preserves expansion and
selection and already has `delta_matches_requery` pinning its correctness.

Two reasons it is not in v1. The tree update is the part of plan 35 that had to
get the positional side-arrays right, and pairing it with a brand-new event
source doubles the surface when something looks wrong. And a change feed is
*coarser* than a filesystem delta — it names a patient, not a series — so the
refresh would be broader than what `apply_study_refresh` was tuned for, which
deserves its own measurement rather than an assumption.

---

## Implementation notes

Where the code departs from the plan above, the plan is wrong and this section
is right.

**Discovery runs in the poller thread, not on connect.** §4.1 called for
`query_capabilities` on the connection-setup worker with the result stored on
the tab. It is instead lazy, inside `DicomwebBackend::poll_changes`, guarded by
a three-state `feed_state: AtomicU8`. The requirement behind §4.1 was "not on
the UI thread", which the poller thread satisfies just as well — and this way
the capability question never leaves the backend that knows what to do with the
answer. It keeps `navigation.rs`, `BrowserTab` and the workspace-restore paths
out of it entirely; the poller's first action is the cursor-establishing call,
so discovery happens exactly once, immediately, off the UI thread.

**`PollOutcome` instead of an empty batch.** The trait returns
`Batch | Unsupported` rather than `Result<ChangeBatch, _>`, because "nothing
changed" and "there is nothing to ask" must not look alike — an empty batch
would leave the poller issuing requests forever against a server that has no
feed. `Unsupported` makes the polling thread exit.

**The tab badge and the patient marker are set by one function.**
`apply_change_report` in `task_handler/browser.rs` holds §6.1's branch table and
takes a bare `&mut BrowserTab`, so the decisions are testable without standing
up an app. `on_changes_polled` is then just the loop over tabs plus the status
line.

**Per-patient clearing has no hook, because the operation does not exist.**
§6.2's first bullet assumed studies can be re-queried for one patient. They
cannot: `query_studies` returns patients *with* their studies, and expanding a
patient row only toggles `patients_open` — the sole refresh is the whole tab.
So marks clear in `refresh_tab_from_backend` and on connect, which is exactly
what the marker's hover text tells the user to do. Nothing was lost; the plan
described a granularity the app does not have.

**The poll interval is stored as text in the settings dialog**, mirroring
`watch_poll_secs`, so a half-typed value does not collapse to a default
mid-edit. Unparseable text falls back to 30 rather than to 0 — a typo must not
silently switch the feature off — while a deliberate `0` is preserved, since
that is how the user disables polling.

**`done: false` drives an immediate re-poll** rather than a slept interval, so a
backlog does not drain one page per 30 s. `pump` collapses however many polls
landed between two frames into one report.

**The polling thread requests a repaint** after every report. The folder watcher
relies on frames already happening; a poller firing into an idle app would
otherwise leave a marker unshown until the user moved the mouse.

**`RecordedBackend` gained a `changes` field** alongside `watch` — every browser
tab's backend goes through `build_recording_backend`, so the capability has to
survive that wrapper.

**Tests** (all machine-independent, 793 passing):
`src/backend/dicomweb/mod.rs` covers the discovery predicate against
capabilities fixtures — including today's pre-plan-16 gateway document, which
must still deserialize and must not enable polling — plus `ChangesResponse`
defaulting (`done` defaults to **true**, or a server omitting it would be polled
in a tight loop). `src/app/task_handler/browser.rs` covers §6.1's branches:
marked vs. badge, repeat reports not re-announcing, `truncated` clearing marks,
and marks surviving a reordered tree — the property that justifies keying by
patient ID rather than by index.

**Not implemented, as planned:** phase 2 (§10), the in-place tree update.

## Manual test checklist

Build is clean (`cargo build`, `cargo clippy --all-targets`, `cargo test`), but
the GUI half needs a person:

1. Connect to a gateway archive with the feed on → **no marks appear on
   connect**, and the gateway logs one `OPTIONS` and one `GET /changes` with no
   `since`.
2. C-STORE a series for a patient visible in the tree → within ~30 s an amber
   `✚` appears on that patient row only, with the hover text.
3. Press ⟳ → the `✚` clears and the new series is in the tree.
4. Send for a patient *not* in the tree → header badge (`●`), no `✚`.
5. Point the same connection at Orthanc or dcm4chee → no marks, no errors, and
   **no `/changes` in that server's access log**.
6. Stop the gateway mid-session → no badge appears; one warning after three
   intervals.
7. Set the interval to `0` in connection settings → no polling at all.
8. Two tabs on the same archive → one poller, both tabs marked.

---

## Addendum — series-level annotation (implemented)

Marking the patient said *that* something arrived but not *where*. Gateway plan
16 gained `level=series` (its own addendum); this side consumes it.

**The lazy-load caveat, which shapes the whole design.** Series are loaded per
study on demand, so the series that *just arrived* has no row in the tree to
mark. What actually happens:

| What happened | Deepest mark the tree can carry |
|---|---|
| New series arrives | the **study** |
| Existing series gains instances | the **series** |
| New study arrives | the **patient**, plus the tab badge |
| New patient | tab badge only |

So series-level marking mostly buys *study*-level precision, which is still far
better than patient-level. True series marking needs phase 2 (§10) to make the
series appear first.

**The ancestor chain is marked, not just the deepest node.** `changed_studies`
and `changed_series` join `changed_patients`, and a series mark also marks its
study and patient. Marking only the deepest node would hide the signal the
moment the user collapsed the patient; marking the chain traces the path down to
what moved, the way a file tree propagates a modified marker to parent folders.
Each feed entry carries its own ancestors, so no lookup is needed to build the
chain.

**`ChangeBatch.patients: Vec<String>` became `scopes: Vec<ChangedScope>`**, with
`Option` study and series UIDs. A patient-level feed yields `None` for both, so
one code path serves both levels and the marking logic never asks which level
produced a scope — it marks the deepest coordinate it has a row for.

**Level selection is feature-tested at discovery.** `queryParameters` could only
say the `level` parameter exists, so the gateway now also advertises `levels`,
and `feed_level` picks the finest usable one. A server advertising `level` with
no `levels` (one from before the field existed) gets `patient`, which has always
been accepted; one advertising *only* `instance` is treated as having no usable
feed, since paging the raw log is the cost the collapse exists to avoid. The
chosen level lives in a second `AtomicU8` beside `feed_state`.

**`show_tree` takes a `ChangeMarks<'_>` struct, not three more arguments.** The
argument list was already at the `too_many_arguments` threshold, and the three
sets are always read together — this is the grouping the original §7 said to do
"if a second marker set ever follows".

**Series lookup is scoped to the study the feed named**, not searched
tree-wide. Series Instance UIDs are globally unique in principle, but trusting
that to skip the scoping would make a malformed or colliding feed entry mark a
row under the wrong study. `an_unloaded_study_does_not_get_a_series_mark_from_another_study`
pins it.

**Tests:** the escalation ladder gets one test per rung — loaded series marks
the chain; unloaded series marks the study without claiming the series;
unloaded study marks the patient and raises the badge; `truncated` clears all
three sets. Discovery gains level-selection coverage including the
no-`levels` fallback and the instance-only rejection.
