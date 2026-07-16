# Plan 16 — Unfold embedded JSON and YAML in the Attribute Viewer

## Context

The Attribute Viewer can already unfold XML embedded in attribute values:
[xml_decode.rs](../dicomhelper/xml_decode.rs) detects a well-formed XML document
in a text-VR value (or in OB/OW/UN bytes), converts it to synthetic
[`AttrNode`](../dicomhelper/dicom_file.rs)s carried by `NodeValue::Xml`, and
[dicom_file.rs](../dicomhelper/dicom_file.rs) `node_from_element` attaches them
as children of the attribute row so the tree expands them like a sequence. The
UI ([tree_view.rs](../ui/attribute_editor/tree_view.rs),
[helpers.rs](../ui/attribute_editor/helpers.rs)) blanks the Tag column, shows
"XML" in the VR column, and the diff view ([diff.rs](../dicomhelper/diff.rs))
matches XML nodes by keyword hash.

**Goal:** do the same for JSON and YAML documents embedded in attribute values.

## Design decisions

1. **Generalize the node variant instead of adding two more.** `NodeValue::Xml`
   is matched in ~15 places across 4 files; adding `Json` and `Yaml` variants
   would triple those arms. Instead:

   ```rust
   pub enum EmbeddedFormat { Xml, Json, Yaml }
   impl EmbeddedFormat { pub fn label(&self) -> &'static str /* "XML" | "JSON" | "YAML" */ }

   NodeValue::Embedded { format: EmbeddedFormat, value: String }
   ```

   The `is_attribute` flag on `NodeValue::Xml` is written by the decoder but
   never read outside it (the `@` keyword prefix already encodes the
   distinction in the UI) — drop it during the rename.

2. **Detection order: XML → JSON → YAML.** JSON is a subset of YAML and both
   are "almost anything parses" compared to XML, so try strictest first. Each
   format has a cheap pre-check before the real parse (first non-whitespace
   byte `<` for XML, `{`/`[` for JSON, line-structure heuristics for YAML).

3. **YAML detection must be deliberately conservative** — a plain scalar and
   even `Manufacturer: Varian` are valid YAML. Only unfold when *all* hold:
   - text VRs only (no OB/OW/UN sniffing — there is no reliable byte-level
     pre-check for YAML, unlike `<` / `{`);
   - the text spans multiple lines, or starts with `---`;
   - at least two lines look structural (`key:` or `- ` items);
   - the parsed root is a mapping or sequence with ≥ 2 entries, or contains a
     nested container.

   False negatives are fine (the raw text is still shown); false positives
   would mis-render ordinary free text, so err toward rejecting.

4. **JSON root must be an object or array.** Bare scalars (`123`, `"text"`,
   `true`) are valid JSON documents but must not unfold. Binary VRs keep the
   existing OB/OW/UN path with a `{`/`[` first-byte pre-check (pixel-data tag
   and the 8 MiB cap stay shared across all formats).

5. **No synthetic root node for JSON/YAML.** XML wraps everything in the single
   root element node; JSON/YAML top-level entries become direct children of the
   attribute row (an object with 5 keys → 5 child rows).

6. **YAML crate:** `serde_yaml` is archived. Recommend **`serde_yaml_ng`**
   (maintained fork, same `Value`/`from_str` API). Alternative if we want to
   avoid a serde-based crate: `saphyr` (actively maintained `yaml-rust`
   successor, own `Yaml` value type). Anchors/aliases are resolved by either
   library; multi-document streams (`---`-separated) are out of scope — the
   parse fails and the value stays plain text.

## Changes

### 1. Data model — [dicom_file.rs](../dicomhelper/dicom_file.rs)

- Add `EmbeddedFormat`; replace `NodeValue::Xml { value, is_attribute }` with
  `NodeValue::Embedded { format, value }`.
- `node_from_element` calls the new unified `decode_embedded(...)` (same call
  site, line ~121); on success the decoded preview replaces `display` exactly
  as today.

### 2. Decoder — rename [xml_decode.rs](../dicomhelper/xml_decode.rs) → `embedded_decode.rs`

- Public entry replaces `decode_embedded_xml`:

  ```rust
  pub struct EmbeddedDecode { pub format: EmbeddedFormat, pub nodes: Vec<AttrNode>, pub preview: String }
  pub fn decode_embedded(elem, vr, multiplicity, display) -> Option<EmbeddedDecode>
  ```

  Internally: shared guards (size cap, pixel-data exclusion, `decode_text`
  BOM handling) then `xml_nodes_from_str` → `json_nodes_from_str` →
  `yaml_nodes_from_str`, first hit wins. `preview` stays the original text,
  as for XML today.
- **JSON mapping** (`serde_json`, already a dependency): object entry →
  child node with keyword = key; array element → keyword `[i]`; scalar value →
  its string rendering; container value → children recursively, with a short
  summary in the Value column (`{3 keys}` / `[5 items]`).
  `serde_json::Map` is sorted by default — enable the `preserve_order` feature
  so keys keep document order. (This switches `serde_json::Map` to an IndexMap
  crate-wide; behavior-neutral for the DICOMweb/FHIR JSON paths, but note it in
  the commit message.)
- **YAML mapping**: same node shape as JSON. Non-string mapping keys are
  rendered via their scalar string form. Apply the conservative gate from
  design decision 3 *before* parsing.
- Keyword conventions so the three formats stay visually distinct from DICOM
  keywords: XML keeps `<name>` / `@attr`; JSON/YAML use the bare key and `[i]`
  for array/sequence elements.

### 3. Mechanical match-arm updates

- [helpers.rs](../ui/attribute_editor/helpers.rs): `node_matches_query`
  (skip-tag check, value match — also let the query match `format.label()`),
  `copy_attr_selection` VR column → `format.label()`.
- [tree_view.rs](../ui/attribute_editor/tree_view.rs): the
  `SequenceItem | Xml` guards (selection/edit exclusion, ~6 sites), blank Tag
  column, VM `—`, VR column → `format.label()`, value preview.
- [diff.rs](../dicomhelper/diff.rs): `NodeMatchKey::Xml(hash)` →
  `NodeMatchKey::Embedded(hash)` (keyword hash still identifies the node);
  `attr_value_from_node` reports `format.label()` as the VR.
- [dicom_file.rs](../dicomhelper/dicom_file.rs) test asserting
  `NodeValue::Xml { .. }` (~line 281).

## Out of scope

- Multi-document YAML streams; YAML sniffing in binary VRs.
- Editing decoded nodes (XML nodes are read-only today; JSON/YAML nodes are
  too).
- Pretty-printing/canonicalizing the preview text.

## Verification

- `cargo build`, `cargo clippy --all-targets`, `cargo test`.
- Unit tests in `embedded_decode.rs`, mirroring the existing XML tests:
  - JSON: object with nested array unfolds with expected keywords/values;
    array root; rejects bare scalar/string/number and trailing-garbage text;
    OB bytes with `{` pre-check; key order preserved.
  - YAML: multi-line mapping and list unfold; rejects single-line
    `key: value`, plain sentences, and single-entry trivia; nested containers
    get `{n keys}`/`[n items]` summaries.
  - Precedence: a JSON document decodes as `Json`, not `Yaml`; all existing
    XML tests pass unchanged after the refactor.
- Manual GUI checklist (craft a test file — e.g. copy a fixture and write a
  JSON string into an `UT`/`LT` attribute, YAML into another; `/find-test-data`
  for a base instance):
  1. Attribute with JSON payload shows a fold arrow; expanding shows keys,
     `[i]` array rows, blank Tag column, VR column "JSON".
  2. Same for a YAML payload (VR column "YAML").
  3. A free-text comment like `Manufacturer: Varian` does **not** unfold.
  4. Search finds JSON/YAML keys and values; copy-as-TSV emits the format
     label in the VR column.
  5. Diff two files differing inside an embedded JSON value → difference is
     reported on the decoded node, not just the whole attribute.
  6. XML regression: a known XML-carrying attribute still unfolds as before.
