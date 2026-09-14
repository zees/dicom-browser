# Plan 43 — Refresh the Patient Overview from the change feed

> **Status: implemented** (phases 1–4). See "Implementation notes" at the end.

> *When the change feed reports that a study moved, bring the open Patient
> Overview tab up to date incrementally — merging the changed studies only,
> without discarding thumbnails, scroll position or sort.*

Builds on [plan 41](plan-41-archive-change-feed.md) (the feed and the tree
markers) and touches [plan 39](plan-39-patient-overview-tab.md) (the combined
tab) and [plan 37](plan-37-rt-bundle-cache.md) (the RT bundle cache).

---

## 1. Problem

Plan 41 marks the tree when the archive changes. The Patient Overview tab —
`TabContent::PatientOverview` (`app/types.rs:704`), the combined Series
Overview / RT Bundles view — does not move at all:

- Its state (`SeriesOverviewState`, `RtBundleState`) is a snapshot taken by
  `start_patient_overview` (`app/tree_actions/patient_overview_open.rs:90`).
- The RT half has a manual ↻ (`PatientOverviewAction::RescanRtBundles`); the
  Series half has no refresh affordance at all.
- Nothing in `app/tabs/` or `app/app_ui/viewer_area.rs` reads the change marks.

The folder watcher (plan 35) never updated it either, so this is a standing gap
rather than one plan 41 introduced. But the feed now names *which studies*
changed, which is exactly what a targeted update needs.

## 2. The refresh is incremental, not a re-run

The obvious implementation — call `run_series_overview_for_tab` again — is the
wrong one. That is the **full-scope rebuild**: it cancels the in-flight run,
closes the thumbnail queue, calls `viewer.series_textures.clear()`
(`tree_actions/series_overview.rs:54`) and allocates a fresh generation. Every
thumbnail is re-fetched and re-uploaded to re-learn what the tab already knew.

Nothing about a change report justifies that, because most of the incremental
path already exists:

**`SeriesOverviewRows` already merges.** Its `replace: false` branch
(`task_handler/series_overview.rs:68-85`) merges one study's rows in by series
UID — existing rows update in place, new ones append — and it already preserves
a resolved thumbnail when the incoming row is `Pending`. This is precisely the
"live metadata wins, keep what we have" behaviour a refresh wants, written for
the initial query's cache-then-live sequence.

**Textures are keyed by identity.** `ThumbTextureCache` is a
`HashMap<String, (TextureHandle, u64)>` keyed by series UID
(`ui/series_overview.rs:104`), not by row position or generation. Merging rows
cannot invalidate a texture; only the explicit `clear()` can.

**The RT half is already incremental inside the worker.** Phase A
(`app/rt_bundle_worker/mod.rs:328`) is a "freshness sweep" — a cheap
`query_series` per study — and the expensive retrieval phases act only on what
the diff says is new. Re-running it over the stored scope costs N series
queries, not N bundle extractions.

**And the RT half already survives a re-run visually.** `run_rt_bundles_for_tab`
keeps the current rows on screen when the scope is unchanged (`same_scope`,
`tree_actions/rt_bundles.rs:50-59`); it bumps the generation and resets the
phase in place rather than starting from an empty list.

So the work splits unevenly: the RT half mostly needs a *trigger*, and the
Series half needs a *partial* run.

## 3. Scope

**In:**
- A per-study refresh of the Series Overview half, merging through the existing
  `replace: false` path.
- Re-running the RT half over its stored scope when one of its studies changed.
- A marker and a manual control on the tab, for the cases §6 cannot cover
  automatically.

**Out:**
- Any change to the initial-open path. `start_patient_overview` and the full
  rebuild stay exactly as they are; this adds a second, narrower entry point.
- Refreshing a *closed* overview tab, or pre-warming caches for one. If the tab
  is not open, the next open queries anyway.
- New studies (see §6) — those need the tree refreshed first, which stays the
  user's ⟳.

## 4. The trigger

`on_changes_polled` (`app/task_handler/browser.rs`) already resolves each
`ChangedScope` against the tab's patients and marks the chain. It gains a second
step: for each changed *study*, find an open `PatientOverview` whose patient
matches and whose scope contains that study, and dispatch the refresh.

The lookup already exists in both directions — `find_patient_overview_tab(pi)`
(`tree_actions/patient_overview_open.rs:19`) and `origin_browser_id(tab_idx)` —
so this is a filter, not new plumbing.

Two guards:

- **Only when `truncated` is false.** A truncated feed cannot name what changed,
  so there is nothing to target; the tab shows the marker and the user reloads.
- **Only for studies already in the tab's scope.** A study the overview was not
  opened over is not silently added — see §6.

## 5. Series half: `refresh_series_overview_studies`

A new entry point beside `run_series_overview_for_tab`, taking the tab index and
the changed study UIDs. What it must and must not do:

| | |
|---|---|
| **Keep the generation** | `series_overview_for(tab_idx, generation)` filters messages by it (`task_handler/series_overview.rs:36`). A partial run that bumped it would have its own merges dropped. |
| **Do not touch `series_textures`** | The whole point. Unchanged series keep their uploaded textures. |
| **Do not cancel the in-flight run** | A refresh landing during the initial query must not kill it. If `series_cancel` is `Some`, the initial run is still enumerating this scope and will pick the change up itself — skip the refresh entirely. |
| **Query only the named studies** | One `SeriesOverviewRows { replace: false, study_uid, … }` per study, exactly as the initial run emits per study. |
| **Send no `SeriesOverviewQueryDone`** | §7. |
| **Queue thumbnails only for unresolved rows** | §7. |

`fill_tree_series` (`task_handler/series_overview.rs:90`) runs off the merge as
it does today, so the refresh also repairs the browser tree's lazily-loaded
series list for the changed study — which is the same data plan 41 §4's series
marker was missing. A series that arrives while the overview is open therefore
becomes markable at series level on the *next* poll, without a tree refresh.

## 6. What this cannot do, and what shows the marker

The escalation ladder from plan 41's addendum applies again, one level up:

| Change | Refresh covers it? |
|---|---|
| Series added/changed in a study **in the tab's scope** | **Yes** — merged. |
| Study added to the patient | **No.** `start_patient_overview` built the scope from `patient.studies` in the tree, and a new study is not in the tree until the browser tab is refreshed. Widening the scope from a feed entry would mean constructing a `StudyScope` (uid, description, date) out of data the feed does not carry. |
| Anything, when the feed reported `truncated` | **No** — nothing is named. |

For the two "no" rows the tab shows a `✚` in its tab strip entry and a one-line
banner — *"New data on the server — reload"* — whose action refreshes the origin
browser tab and then re-runs `start_patient_overview` over the new scope. That
is the existing full path, used deliberately because the scope genuinely
changed.

This keeps the same honesty rule as the tree markers: the fine-grained signal is
used where it is complete, and the coarse one where it is not.

## 7. The traps

**`SeriesOverviewQueryDone` must not be sent.** Its `live_uids` is authoritative
— "cached rows the archive no longer reports are dropped" (`app/types.rs:402`).
On a partial run it covers only the refreshed studies, so applying it would
delete every row belonging to the studies that were *not* refreshed. The message
means "the full scope has been enumerated", which a partial run has not done.
This is the one failure that silently destroys data the user is looking at, and
it gets a test first (§10).

**The thumbnail pool may have drained.** `series_queue` is `None` once the pool
finishes (`SeriesOverviewThumbsDone`). A refresh that finds new rows then has
nowhere to push them: `ThumbQueue::extend` needs a live queue. So the refresh
either extends the existing queue, or — when it has drained — starts a small
pool for just the new rows, taking a fresh `series_pool_id`. The `pool_id`
mechanism exists for exactly this ("Stop then Resume can leave an old pool
draining while a new one runs on the same generation", `app/types.rs:718`);
this is a third way to reach that state.

**Rows already resolved must not be re-queued.** Merging sets an incoming row to
`Pending` only where the worker queued it; the refresh must queue only rows that
are new or whose thumb is unresolved, or an unchanged series in a changed study
re-fetches for nothing.

**A refresh during a refresh.** Two polls 30 s apart can both name the same
study. Since everything merges by UID and the generation is stable, the second
is idempotent — but it should still be skipped while one is outstanding for that
study, to avoid stacking queries. A small `HashSet<String>` of in-flight study
UIDs on the tab content covers it.

## 8. RT half

Re-run `run_rt_bundles_for_tab(tab_idx, <the stored scope>, false, ctx)` when any
study in that scope is named.

**Pass the stored scope, not the changed subset.** `same_scope` compares the
whole list (`tree_actions/rt_bundles.rs:50`); passing one study would make it
false, and the `else` branch replaces the state with a fresh one — blanking every
other study's bundles. The narrowing happens inside the worker's diff, not at the
call.

**`ignore_cache: false`.** Phase A re-queries the archive and corrects the cache
on every run; `ignore_cache: true` is the user's "I don't trust this" hammer
(`forget_studies` over the whole scope) and re-extracts everything. A change
report is a *reason to look*, not a reason to distrust what is stored.

## 9. Files touched

| File | Change |
|---|---|
| `src/app/tree_actions/series_overview.rs` | `refresh_series_overview_studies` beside the full run |
| `src/app/series_overview/worker.rs` | A per-study entry point that emits merge batches and no `QueryDone` |
| `src/app/types.rs` | In-flight study set on `TabContent::PatientOverview`; a `stale: bool` for the banner |
| `src/app/task_handler/browser.rs` | Dispatch from `on_changes_polled` |
| `src/app/task_handler/series_overview.rs` | Clear the in-flight entry when a study's batch lands |
| `src/app/tree_actions/rt_bundles.rs` | Nothing structural — called with the stored scope |
| `src/ui/patient_overview.rs` | Banner + a `ReloadFromServer` action |
| `src/app/tree_actions/patient_overview_open.rs` | Handle that action: refresh tree, then re-run |
| `src/app/tabs/patient_tab_strip.rs` | `✚` on the tab entry |

## 10. Phases

| Phase | Content |
|---|---|
| 1 | Per-study worker entry point + `refresh_series_overview_studies`, no trigger. Exercised by a test that calls it directly. |
| 2 | Dispatch from `on_changes_polled`, series half only |
| 3 | RT half trigger (one call, given phase 2's lookup) |
| 4 | Banner, tab-strip marker, `ReloadFromServer` |

## 11. Testing

Automated, against `SeriesOverviewState` directly — no GUI, no HTTP:

- **A partial merge leaves other studies' rows alone.** Two studies' rows in
  state, merge a batch for one, assert the other's rows are untouched and its
  thumbnails still resolved. This is the `QueryDone` trap's regression test.
- **A resolved thumbnail survives a merge** that carries `Pending` for the same
  series (the existing rule, pinned from the refresh path).
- **A new series appends** rather than replacing.
- **A stale generation is dropped** — a batch from a superseded generation must
  not merge.
- **Dispatch selects the right tabs**: a changed study dispatches only to an
  overview whose scope contains it; `truncated` dispatches to none.

Manual (the GUI half, per `.claude/skills/verify`):

1. Open a Patient Overview, let thumbnails finish. C-STORE a new series into a
   study in scope. → within one poll the new card appears, **every existing
   thumbnail stays rendered**, scroll position and sort are unchanged.
2. Same, while the initial query is still running → no interference, no
   duplicate cards.
3. C-STORE a new *study* → banner, no silent partial update.
4. Scroll away, trigger a change, scroll back → no re-fetch of what was there.
5. RT: add an RTDOSE to a study in scope → the bundle card updates; the other
   studies' bundles stay on screen throughout.

## 12. Risks

| Risk | Mitigation |
|---|---|
| Partial `live_uids` deletes untouched rows | Do not send `QueryDone` from the partial path (§7), plus the first test in §11 |
| Refresh fights the initial query | Skipped entirely while `series_cancel` is `Some` (§5) |
| Thumbnail re-fetch storm on a busy archive | Queue only unresolved rows; in-flight study set prevents stacking (§7) |
| Generation drift makes merges vanish silently | The partial path never allocates a generation; a stale-generation test pins the filter |
| A changed study quietly widens the tab's scope | Refresh is restricted to studies already in scope; anything else raises the banner (§6) |

---

## Implementation notes

Where the code departs from the plan above, the plan is wrong and this section
is right. (This plan was written as 42 and renumbered to 43 when
`plan-42-download-to-folder.md` took that slot; §-references in the code point
at 43.)

**`query_study` was extracted first.** The full run's per-study loop and the
refresh build rows identically — same cached-thumbnail rule, same queue
decision — so both now call one function (`app/series_overview/worker.rs`).
Duplicating ~60 lines would have let the two drift on the rule that matters
most: a cached thumbnail is trusted only while `matches_live_count` holds, which
is also exactly what makes a refresh re-fetch the series that *grew* and leave
the rest alone.

**`refresh_studies` reports what it queried and stops.** It sends no
`SeriesOverviewQueryDone` and starts no thumbnail pool. The plan said the pool
decision belongs to the caller; in the code that is
`on_series_overview_refresh_done` → `pick_up_new_thumbnails`, which extends the
live queue when one is running and falls through to the existing
`resume_series_overview` only when it has drained. It also returns early when
`state.paused` — a refresh is not a reason to override a user's Stop.

**The refresh carries its own `QueryCancel`,** not the tab's. Sharing the tab's
handle would let a Stop on the thumbnail pool kill a metadata refresh, or the
refresh's completion clear a cancel the pool still needs.

**`series_scope` lives on `TabContent`, not on `SeriesOverviewState`.**
`StudyScope` is `pub(in crate::app)` and the state is in `src/model/`, which is
UI- and app-independent. Storing the UIDs next to the other worker plumbing
(`series_queue`, `series_cancel`, `series_pool_id`) matches where that plumbing
already lives, and mirrors `RtBundleState::study_uids` in purpose.

**The stale marker is written into `ViewerTab::label`.** The instance strip
paints the label verbatim and sizes the tab from it, so there is no separate
hook to decorate; `OVERVIEW_LABEL` / `OVERVIEW_LABEL_STALE` are the two values
and `flag_overview_stale` swaps them. The tab has to carry the signal while it
is *not* active, which the in-tab banner cannot do.

**Reload needs the tree first, so it is two steps.**
`PatientOverviewAction::ReloadFromServer` sets `pending_overview_reload` on the
origin browser tab and calls `refresh_tab_from_backend`;
`try_finish_overview_reload` runs from `on_patients_loaded`, which is the first
moment a scope derived from `patient.studies` can be correct. It sets
`active_browser` to that tab before calling `start_patient_overview`, because
that function resolves its patient against the active tab — the same assumption
every overview card action already makes.

**The RT guard covers both in-progress phases**, not just Phase 1 as the plan
implied: a Phase 2 sweep is still retrieving, and a second run would re-fetch
what it is already fetching.

**A patient-granularity feed flags stale rather than refreshing.** If the
gateway only offers `level=patient`, a report carries no study UID, so there is
nothing to target and the banner is the honest answer. Fine-grained refresh
requires `level=series` (plan 41's addendum).

**Tests** (807 passing). `merge_study_rows` was extracted from
`on_series_overview_rows` so the merge is testable without an app, and carries
the §7 regression: a partial merge leaves other studies' rows *and their
resolved thumbnails* intact — the failure that sending `QueryDone` from a
partial run would cause. Also pinned: a resolved thumbnail survives a `Pending`
merge, a new series appends, and a `Loading` row does **not** keep its thumbnail
(the grown-series case, where the cached picture is of the wrong slice). The
scope-splitting decision is tested directly for the inside / outside / mixed
cases.

## Manual test checklist

Build, clippy and tests are clean; the GUI half needs a person.

1. Open a Patient Overview, let thumbnails finish. C-STORE a **new series** into
   a study in scope → within one poll the new card appears, **every existing
   thumbnail stays rendered**, scroll position and sort unchanged.
2. Same, while the initial query is still running → no duplicate cards, no
   interference (the refresh is skipped while `series_cancel` is set).
3. Add instances to an **existing** series → that card's thumbnail re-fetches
   (its count moved); no other card does.
4. C-STORE a **new study** for the patient → banner appears and the tab strip
   reads "Overview ✚"; no silent partial update. Press Reload → tree re-queries,
   both halves rebuild over the new scope, marker clears.
5. Stop thumbnails, then trigger a change → rows merge, no pool starts.
6. RT: add an RTDOSE to a study in scope → the bundle card updates; other
   studies' bundles stay on screen throughout.
7. Against a gateway offering only `level=patient` → banner, never a partial
   merge.

---

## Post-implementation fixes

Found by manual test: a new series was pushed to a patient; the patient and
study were marked, but the series never appeared and the Patient Overview did
not update.

**The refresh guard used the wrong signal.** §5 said to skip a refresh while the
initial run is in flight and named `series_cancel` as the test. That handle is
set when a run starts and taken *only* when the next full run starts — nothing
clears it on completion — so it stays `Some` for the life of the tab and skipped
every refresh, always. The in-flight signal for the metadata sweep is
`SeriesOverviewPhase::QueryingSeries`, which `SeriesOverviewQueryDone` moves to
`Ready`. This was the whole of the "overview does not update" report.

**A mark may now precede its row.** Plan 41's addendum had the escalation ladder
mark the study and *not* the series when the series had no row yet, on the
grounds that marking a row that does not exist claims something untrue. That was
backwards: marks are keyed by UID and rendering just tests membership, so a mark
with no row is invisible and costs nothing — while refusing it means the series
that *just arrived*, the one case the feature exists for, can never be marked.
The series UID is now recorded whenever the feed names it under a study the tree
has, and the row renders marked as soon as it appears. The two tests pinning the
old rule were rewritten; the one asserting the series lookup is scoped to the
named study lost its premise entirely, since there is no longer a lookup.

**A loaded study's series list is now re-queried.** Marking a study whose series
are already on screen pointed at a node whose children were stale — and
`fill_tree_series` could not help, because it deliberately bails on a study that
is not `NotLoaded`. `refresh_loaded_series_for_changes` re-queries the named
studies that are `Loaded`, on a worker, and `TaskResult::TreeSeriesRefreshed`
applies them through `tree_update::apply_series_refresh` — the same call the
folder watcher uses. Unloaded studies are skipped: they fetch on expand, and the
mark on the study is what says there is something to expand.

Together these three mean a new series now appears under its study, marked, and
in the overview — without a tree refresh.

**New patients are added to the tree.** Reported after the fixes above: a
patient the archive gained never appeared, only the tab badge did.
`discover_new_patients` now queries each unknown patient the feed names through
the ordinary `query_studies`, and `TaskResult::TreePatientDiscovered` inserts
the result with `tree_update::apply_study_refresh` — which already inserts a
patient at its sorted position and shifts every positional side-array, so
nothing new had to learn that.

Two decisions inside it:

- **The query carries the tab's own filter.** A tree can be a filtered view (the
  active tab's query takes the address bar's search term), so adding an
  unmatched patient would show something a reload would not. The patient is
  fetched *with that filter applied* and the archive decides — testing the name
  locally would be a second implementation of the archive's matching, free to
  disagree with it.
- **The badge decision moved after the query.** `apply_change_report` used to
  raise `folder_changed` the moment it failed to find a patient. That now flags
  a patient who is about to appear, so it raises nothing; the discovery result
  carries a `missing` list — patients the archive would not place in this view,
  or whose query failed — and only those raise the badge. The test pinning the
  old timing was rewritten.
