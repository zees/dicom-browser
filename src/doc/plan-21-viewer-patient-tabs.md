
---

## As built

Implemented on the `workspaces` branch. Deviations from the plan above, and why:

- **`TabGroup::Patient` holds an `Arc<PatientTag>`** (built with `TabGroup::of`).
  Inlining the four `String`s grew every `TabContent` variant that embeds a
  `DiffSource` and tripped clippy's `large_enum_variant`; the `Arc` also makes
  the group cheap to clone, which it is at every tab and diff-source
  construction.
- **Workspaces persist the patient.** The branch already saves/restores viewer
  tabs, and a restored tab has no object to derive demographics from, so
  `TabRecipe` gained `patient: Option<PatientRecipe>` (`#[serde(default)]`;
  older files load unchanged and their tabs start `Unresolved`). Restoring also
  seeds the MPR viewer's patient pane, which previously came back empty.
- **`last_active_in_group` is keyed by patient identity and stores the tab's
  *ordinal within its group***, not a raw `instance_tabs` index — an index would
  silently shift when a tab elsewhere closes. The ordinal is clamped on use, so
  it always resolves to a tab of that group.
- **Ctrl+Tab / Ctrl+Shift+Tab cycle within the visible patient group.** Stepping
  into another patient's tabs would look like the strip jumped.
- **Delete tabs** take the group instead of `patient_name` + `patient_id`; the
  two strings are derived from it, so there is one source of truth.
- `MlcLeaves`, `DoseReference` and FHIR `ImagingStudy` tabs take an explicit
  `group` parameter — they are opened both from the tree (patient known via
  `pi`) and from another tab's menu (patient known via that tab's group).
- **Bug found next to this work** (`navigation.rs`, deep-link open): a `let
  tab_idx = self.instance_tabs.len()` shadowed the enclosing *browser* tab index
  and was then used to index `browser_tabs`, so a deep link picked the wrong
  backend (or panicked) once more viewer tabs than browser tabs were open. The
  inner binding is now `new_tab_idx`.
