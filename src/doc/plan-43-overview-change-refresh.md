# Plan 42 — Refresh the Patient Overview from the change feed

Status: **planned**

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
