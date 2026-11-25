# Plan 78 — Select with References (consistent subsets)

## Goal

Zip, Trans-Move, Download and Modify / Anonymize act on exactly what the user
picked. Picking "this RT Dose" or "this KOS" today means hunting down the
plan, structure set, images, REGs, … by hand, and a miss produces a set with
dangling references: an SCP that validates on ingest rejects it, a zip opens
without its images, an anonymized dose points at a plan UID that no longer
exists (the anonymizer remaps UIDs only inside its scope).

Add **Select with references…**: from one instance (or a Ctrl/Shift-picked
set), collect the transitive closure of its *outgoing* references and open the
existing selection tab (plan-67) with that closure checked. From there the
existing *Trans-Move… / Create Zip file… / Download… / Modify / Anonymize…*
buttons apply unchanged.

Examples:

- RT Dose → RT Plan → RT Structure Set → CT series (whole series, §3.2).
- KOS → every instance it lists, recursively (nested "3-D Scans" KOS,
  plan-73), plus whatever those reference.
- SEG → its source image series. REG → both registered series.

Out of scope: incoming references ("everything that depends on this CT"),
remote backends (§6, Phase 3), changing what *Delete tree* deletes (§7 O2).

## 1. What exists

| Piece | Where | Reusable? |
|---|---|---|
| Outgoing-reference BFS with cycle guard | `backend/filesystem/delete_impl.rs` `collect_reference_closure` | The walk, yes; it is welded to `DeleteCapable` and the `shared` flag |
| Reference index (per instance, per sequence) | `filesystem/parser/mod.rs` → `references` table | Yes, via `ReferenceQueryable::references_from` |
| SOP → (study, series) | `ReferenceQueryable::study_series_for_sop` | Yes |
| Selection tab over an arbitrary set | `ui/selection_tab.rs`, `SelectionTab::picked` | Yes, needs a constructor fed by UIDs, not tree positions |
| Seeding a `ScopeTree` from data | `ScopeTree::seed_study/series/instance`, `mark_series_listed`, `set_instance_checked`, `set_*_note` | Yes |
| RT send order | `backend/trans_move.rs` `order_rank_for_sop_class` | Already applied by trans-move |
| Incoming-reference warning | `anonymize_worker.rs` `run_ref_check` | Unchanged; complements this plan |

### What the index records (decides how consistent the closure can be)

From `parser/mod.rs`:

| Source | Indexed sequences | Granularity |
|---|---|---|
| RTSTRUCT | Contour Image Sequence (3006,0016) | **per image** — only contoured slices |
| RTPLAN | Referenced Structure Set, Planned Verification Image, Referenced Reference Image | per instance |
| RTDOSE | Referenced RT Plan, Referenced Structure Set, Referenced Image (common instance refs), Plan Overview | per instance |
| RTIMAGE | Referenced RT Plan | per instance |
| REG | Registration Seq › Referenced Image Sequence | per image |
| SR / KO | Content Sequence › Referenced SOP Sequence | per instance |
| anything else (SEG, PM, …) | Common Instance Reference (0008,1115 / 0008,1200), Referenced Image / Instance / Source Image Sequence | per instance |

Not indexed: KOS Current Requested Procedure Evidence Sequence (0040,A375)
(the content tree carries the same SOPs, so the closure is unaffected), SEG
per-frame Derivation Image Sequence (beyond the header stop tag; the top-level
Referenced Series Sequence covers it), Frame of Reference links (plan-73 dose
PMs reach their images only through the KOS — fine for a KOS seed, not for a
bare PM seed; see §7 O3).

## 2. The rule: what "consistent" means

A set **S** is consistent if every outgoing reference of every member that is
available locally is in **S**, *and* every image series that **S** touches is
complete.

The second half matters: an RTSTRUCT's Contour Image Sequence names only the
slices it contours, a REG only the images it was computed on. A CT that is
missing its uncontoured slices is useless for the receiver (and `ImageVolume`
would show gaps). So:

> When the walk reaches an instance of an **image storage** SOP class, the
> whole series it belongs to joins the set, and the walk continues from every
> member of that series.

"Image storage" = the SOP class is not one of the RT non-image classes, SR/KO,
REG/deformable REG, SEG, Raw Data, Encapsulated PDF/CDA, Parametric Map. (Put
the predicate next to `order_rank_for_sop_class`; `backend/modality.rs`
already classifies SOP classes for display.) SEG, PM and the RT objects stay
instance-granular: a dose series with three doses must not drag in the two the
user did not reference.

Series completion is on by default and switchable in the tab
(*Complete image series*). Off reproduces Delete tree's per-instance closure.

Edges whose target is not available locally (`InstanceReference::available ==
false`) are **not** silently dropped: they are collected as *missing* and
shown (§4), since a missing plan is exactly what the user needs to know before
sending.

## 3. Backend: a reusable closure

### 3.1 Pure walk — `src/backend/reference_closure.rs` (new)

```rust
pub struct ClosureEdge { pub from: String, pub to: String, pub via: String, pub available: bool }

pub struct ClosureOptions { pub complete_image_series: bool }

pub struct ReferenceClosure {
    /// Every member, seeds first, then BFS order. Each carries why it is here.
    pub members: Vec<ClosureMember>,
    /// References whose target is not in the local index.
    pub missing: Vec<ClosureEdge>,
}

pub struct ClosureMember {
    pub sop_uid: String,
    pub reason: MemberReason, // Seed | Referenced { by, via } | SeriesCompletion { series_uid }
}

pub fn outgoing_closure(
    seeds: &[String],
    opts: &ClosureOptions,
    edges_from: impl FnMut(&str) -> Result<Vec<ClosureEdge>, BackendError>,
    series_of_image: impl FnMut(&str) -> Result<Option<Vec<String>>, BackendError>,
) -> Result<ReferenceClosure, BackendError>
```

Pure over two lookups, so it is unit-tested without SQLite (cycles,
diamonds, missing targets, series completion, multiple seeds).
`series_of_image(sop)` returns the members of the sop's series when the sop is
an image, `None` otherwise.

`delete_impl.rs::collect_reference_closure` keeps its signature and its
`shared` fixpoint, but its step 1 calls `outgoing_closure` with
`complete_image_series: false` and its existing DB query as `edges_from`. Its
three tests (`closure_*`) must pass unchanged; this is the guard that Delete
tree's behaviour is unchanged.

### 3.2 Index queries — extend `ReferenceQueryable`

The tab needs study/series labels and the series member lists, which the trait
does not expose. Add, implemented in `backend/filesystem/references.rs` over
the existing `db/read.rs` helpers (`record_for_sop_in_root` and a series query
of the same shape):

```rust
/// Index summary of one instance under the active root, `None` if absent.
fn indexed_instance(&self, sop_uid: &str) -> Result<Option<IndexedInstance>, BackendError>;
/// Every indexed instance of a series under the active root.
fn series_members(&self, series_uid: &str) -> Result<Vec<IndexedInstance>, BackendError>;

/// Convenience wrapper over the two lookups above and `references_from`.
fn outgoing_closure(&self, seeds: &[String], opts: &ClosureOptions)
    -> Result<(ReferenceClosure, Vec<IndexedInstance>), BackendError>;
```

`IndexedInstance` = patient id/name, study uid/date/description, series
uid/modality/description, sop uid/class, instance number. (`DeleteTarget` is
nearly this plus `file_path`/`shared`; build `DeleteTarget` from it in
`delete_impl.rs` instead of keeping two record types.)

`recording_backend.rs` forwards the new methods like the existing ones.

### 3.3 Patients

`ScopeTree` is single-patient (plan-67 O3). Members whose patient id differs
from the seed's are removed from the set and reported as *other patient*
alongside the missing ones. That is a data-quality signal in itself, not
something to send along quietly.

## 4. UI

### 4.1 Entry points (`ui/tree_view.rs`)

- Instance context menu, next to *Select instances…* / Delete tree, gated on
  `has_ref_backend` like Delete tree: **Select with references…**
  → `TreeAction::SelectWithReferences { pi, si, ri, ii }`.
  Hover text: "Pick this instance and everything it references (plan,
  structure set, images, …), then send, zip or modify them together."
- Multi-pick menu (*Select instances (N)…*): a second entry **Select (N) with
  references…** → `TreeAction::SelectPickedWithReferences`. Seeds = the picks.
- The menu-bar *Actions* entry shows the same items (it reuses the context
  menu content).

Series / study rows get no entry in Phase 1: "a series with its references"
is the union of its instances' closures and works the same way, but on a large
MR series the per-instance walk is many queries. Phase 2.

### 4.2 Action → worker → tab (`app/tree_actions/selection_actions.rs`)

1. Resolve the seeds' SOP UIDs **now** (tree positions do not survive the
   frame). Push a `TabContent::Selection` tab built by
   `SelectionTab::references_pending(context_label)` — an empty, loading tree
   showing "Collecting references…". Remember its `TabId`.
2. Spawn `app/reference_selection_worker.rs`: calls
   `ReferenceQueryable::outgoing_closure`, sends
   `TaskResult::ReferenceClosureReady { tab: TabId, result }`, then
   `request_repaint()`.
3. `task_handler.rs`: `tab_mut(tab)`; `None` → the tab was closed, drop the
   result. Otherwise build the tree (§4.3) and hand it to the tab
   (`SelectionTab::set_reference_tree`).

The *Complete image series* toggle re-runs step 2 with the other option on the
same `TabId` (cheap; all index lookups) rather than re-deriving the set in the
UI.

### 4.3 Tree building — `app/search_results.rs` (next to `picked_tree`)

`reference_tree(seed_patient, members, missing, salt) -> ScopeTree`:

- `seed_study` / `seed_series` / `seed_instance` from the `IndexedInstance`s,
  everything checked, studies sorted by date like the browser.
- A series every one of whose index members is in the set →
  `mark_series_listed`, so the trans-move spec sends it as a whole series
  (`SeriesInstances::All`, which a DIMSE source can C-MOVE at SERIES level;
  plan-67 §3.3).
- Instance notes: the seed gets "selected"; others "referenced by
  <modality> #<n> via <sequence>" or "completes series". Uses
  `set_instance_note`.
- Patient note: "N references not available locally" / "M instances of
  another patient left out", hover listing the UIDs and sequences.

The user can still uncheck anything; the tab's existing counts and buttons
apply.

### 4.4 The tab header

`SelectionTab` title "Select with references", context label "<modality>
#<n> and its references (<k> instances in <s> series)". Missing references
are shown as a warning line above the tree, not just in a hover, because they
are the reason to look before sending.

## 5. Phases

**Phase 1** — filesystem connections, instance seeds.
§3.1, §3.2, §3.3, §4.1 (instance menu), §4.2–§4.4. Delete tree refactored
onto `outgoing_closure`.

**Phase 2** — more seeds.
Multi-pick entry; series and study rows (union of the instances' closures,
seed series counted as already complete so they are not re-walked).

**Phase 3** — remote connections (DIMSE / DICOMweb), optional.
No index there: the walk would retrieve each visited non-image instance's
header (as `kos_refs.rs` does for a KOS), parse its references with the same
extractors the filesystem parser uses (they would move from
`filesystem/parser/refs.rs` to a backend-neutral module), and resolve
study/series via the reference's own context or a C-FIND on SOP UID. Image
series are completed by a series-level query, never retrieved. Decide after
Phase 1 whether it is worth it (§7 O1).

## 6. Tests

Machine-independent (no fixture paths):

- `reference_closure.rs` unit tests over in-memory edge maps:
  dose→plan→struct→3 of 5 CT slices with completion on (5 CT) and off (3);
  cycle terminates; diamond (dose and plan both → struct) visits once;
  missing plan reported in `missing`, walk continues past available targets;
  two seeds share a dependency; a referenced SEG / dose is *not*
  series-completed.
- `delete_impl.rs`: existing `closure_*` tests unchanged.
- Filesystem backend test (same `backend(&root, &db)` harness as
  `delete_impl.rs`): `outgoing_closure` returns hydrated `IndexedInstance`s and
  drops other-patient members.
- `search_results.rs`: `reference_tree` checks all members, marks complete
  series listed (spec → `SeriesInstances::All`), notes the missing count;
  spec of a partial dose series is `Only([...])`.

### Manual checklist (user)

Datasets by alias from `.claude/skills/find-test-data/datasets.local.md`.

1. RT Dose of a full RT chain → *Select with references…* → tab shows dose,
   plan, structure set and the **whole** CT series, all checked; notes say why
   each is there.
2. Toggle *Complete image series* off → only the contoured slices remain.
3. KOS (ClinicalBaselines, plan-73) → dose PM, SEGs, REGs, nested KOS and
   their image series all present.
4. A dose whose plan is not in the folder → warning line "1 reference not
   available locally", hover names the plan UID and sequence.
5. From the tab: *Create Zip file…* → zip contains exactly the set; open it as
   a folder connection → the dose opens with plan, structures and CT.
6. From the tab: *Trans-Move…* to an SCP → RT objects arrive after images
   (existing ordering), nothing rejected for dangling references.
7. From the tab: *Modify / Anonymize…* with UID remapping → in the output the
   dose still references the (remapped) plan, plan → structure set, structure
   set → CT.
8. Close the tab while "Collecting references…" is showing → no panic, no
   tab reappears.
9. *Delete tree* on the same dose behaves exactly as before.

## Implementation notes (Phase 1 + Phase 2 multi-pick)

Done: §3.1–§3.3, §4.1 (instance entry **and** the multi-pick entry from
Phase 2), §4.2–§4.4. Not done: series/study rows (Phase 2), Phase 3.

Deviations from the sketch above:

- **Trait surface.** `ReferenceQueryable` gained only `outgoing_closure`,
  returning a `ResolvedClosure` (`members: Vec<(IndexedInstance,
  MemberReason)>`, `missing`, `other_patient`, `series_sizes`) instead of a
  tuple. `indexed_instance` / `series_members` are private memoized helpers
  (`ClosureIndex` in `filesystem/references.rs`) over **one** DB connection
  for the whole walk — opening a connection per lookup would dominate.
- `MemberReason::SeriesCompletion { of }` names the image whose series was
  completed, not the series UID; `series_of_image` returns plain member UIDs.
- Hydration and the other-patient filter are a pure function,
  `reference_closure::resolve_closure`, so they are unit-tested too.
- `DeleteTarget` is still built from `InstanceRecord` (`delete_impl.rs`);
  only the walk is shared.
- The image predicate is `backend::is_image_storage` in `modality.rs`
  (SOP class based; anything outside `1.2.840.10008.5.1.4.1.1.*` is not an
  image, so completion never over-collects on an unknown class).
- A stale result after a quick double toggle of *Complete image series* is
  dropped: `ReferenceClosureReady` carries the setting it was collected with.
- "Complete" series (sent as `SeriesInstances::All`) = the closure holds as
  many instances of it as the index has under the active root.

## 7. Open questions

- **O1** Phase 3 at all? For DIMSE it costs one C-GET/C-MOVE of every
  visited RT/KOS/REG header. Likely worth it for KOS (small, common in
  exchange) even if not for full RT chains.
- **O2** Should *Delete tree* also complete image series? Deleting the
  contoured CT slices but leaving the rest is arguably the same inconsistency
  this plan avoids, but deletion is destructive, so it stays as is here and is
  decided separately.
- **O3** Frame-of-Reference siblings: a dose PM (plan-73) or a SEG with no
  instance references to its images shares only a FoR UID with them. Offer
  "also include series in the same frame of reference" as an explicit,
  default-off option? Not reference-based, so it can over-collect.
- **O4** Incoming direction ("this CT and everything built on it") as a second
  mode. The anonymizer's `run_ref_check` already finds incoming references;
  the closure walk could take a direction parameter.
- **O5** Writing the resulting set as a KOS (plan-67 O4) would make a
  consistent subset portable: send the KOS, the receiver can re-derive it.
