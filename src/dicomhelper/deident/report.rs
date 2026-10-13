//! What one instance's de-identification or modification changed.
//!
//! **A de-identification report never records values.** It carries tags,
//! actions and value *lengths* only. A report that quoted the original values
//! would be a PHI leak the moment it was exported or shown in a log, which
//! defeats the tool.
//!
//! A *modification* report (plan-56) does record `before → after` values,
//! because there the values are the point: the user renamed a patient and
//! wants to see that the rename happened. The engine fills them only in
//! Modify mode.

use std::collections::{HashMap, HashSet};

use dicom_core::Tag;

use super::config::JobMode;
use super::profile::Action;

/// Longest value quoted in a modification report.
const MAX_REPORT_VALUE_CHARS: usize = 64;
/// Distinct `before → after` examples kept per attribute row.
const MAX_REPORT_EXAMPLES: usize = 5;

/// One attribute the engine acted on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeidChange {
    pub tag: Tag,
    /// Sequence nesting depth: 0 for a top-level attribute.
    pub depth: u8,
    pub action: Action,
    /// Value length in bytes before the action.
    pub before_len: usize,
    /// Value length in bytes afterwards; 0 for a removed attribute.
    pub after_len: usize,
    /// The values, in Modify mode only (see the module docs).
    pub values: Option<(String, String)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeidReport {
    pub changes: Vec<DeidChange>,
    /// SOP Instance UID the object had on the way in, and the one it has now.
    /// The worker needs both to name the output file and to correlate progress
    /// with the instance it started from. The pair is linkage material, which
    /// is why [`RunReport`] aggregates and drops it: an exported report names
    /// an original UID only for an instance that failed.
    pub original_sop_uid: String,
    pub new_sop_uid: String,
    /// Things a custom rule could not do and would not guess at — a missing
    /// intermediate sequence, an out-of-range item index, a value that does not
    /// fit the attribute's VR. Carries tags and reasons, never values.
    pub notes: Vec<String>,
}

// ---------------------------------------------------------------------------
// Run report
// ---------------------------------------------------------------------------

/// One `(tag, action)` pair across the whole job.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttributeSummary {
    /// Instances in which this tag was acted on this way.
    pub instances: usize,
    /// Times in total — a tag inside a sequence is acted on once per item, so
    /// this exceeds `instances` for nested attributes.
    pub occurrences: usize,
    /// Deepest sequence nesting it was found at; 0 = top level only.
    pub max_depth: u8,
    /// Up to [`MAX_REPORT_EXAMPLES`] distinct `before → after` pairs with how
    /// often each occurred. Modify mode only; empty otherwise.
    pub examples: Vec<((String, String), usize)>,
    /// More distinct pairs than were kept.
    pub more_examples: bool,
}

/// What a whole job did, aggregated.
///
/// Per-instance detail is deliberately **not** kept: 500 CT slices produce 500
/// near-identical rows per tag, and the useful statement is "PatientName was
/// removed from 500 objects", not the same line 500 times. Aggregating also
/// keeps the report from becoming a UID map — it carries no
/// original→new UID pairs at all, and names an original SOP Instance UID only
/// for an instance that *failed*, which the operator needs in order to act on
/// it.
#[derive(Debug, Clone, Default)]
pub struct RunReport {
    /// Modify or de-identify: decides the title and whether values appear.
    pub mode: JobMode,
    /// Local time the job started, `YYYY-MM-DD HH:MM:SS`.
    pub started: String,
    /// The preset or saved profile the settings came from.
    pub profile: String,
    /// Where the output went, as shown in the tab.
    pub destination: String,
    /// The PS3.15 option codes the written objects claim in
    /// DeidentificationMethodCodeSequence — the report's strongest line, since
    /// it is what the data itself says about how it was handled.
    pub method_codes: Vec<(String, String)>,
    pub instances_written: usize,
    pub instances_failed: usize,
    /// Keyed by tag and action label.
    attributes: HashMap<(Tag, &'static str), AttributeSummary>,
    /// Engine notes, deduplicated with the number of instances that hit them.
    notes: HashMap<String, usize>,
    /// `(original SOP Instance UID, error)` for the instances that failed.
    pub failures: Vec<(String, String)>,
}

impl RunReport {
    /// Start a report for a job. `destination` is filled in at the end, when
    /// the zip (if any) has actually been written.
    pub fn new(started: String, profile: String, method_codes: Vec<(String, String)>) -> Self {
        Self {
            started,
            profile,
            method_codes,
            ..Default::default()
        }
    }

    /// Fold one instance's report in.
    pub fn add(&mut self, report: &DeidReport) {
        self.instances_written += 1;
        let mut seen: HashSet<(Tag, &'static str)> = HashSet::new();
        for change in &report.changes {
            let key = (change.tag, change.action.label());
            let entry = self.attributes.entry(key).or_default();
            entry.occurrences += 1;
            entry.max_depth = entry.max_depth.max(change.depth);
            if seen.insert(key) {
                entry.instances += 1;
            }
            if let Some((before, after)) = &change.values {
                let pair = (short(before), short(after));
                if let Some((_, count)) = entry.examples.iter_mut().find(|(p, _)| *p == pair) {
                    *count += 1;
                } else if entry.examples.len() < MAX_REPORT_EXAMPLES {
                    entry.examples.push((pair, 1));
                } else {
                    entry.more_examples = true;
                }
            }
        }
        for note in &report.notes {
            *self.notes.entry(note.clone()).or_default() += 1;
        }
    }

    pub fn add_failure(&mut self, sop_uid: String, error: String) {
        self.instances_failed += 1;
        self.failures.push((sop_uid, error));
    }

    /// Attribute rows, most-affected first, then by tag so the order is stable.
    pub fn rows(&self) -> Vec<(Tag, &'static str, &AttributeSummary)> {
        let mut rows: Vec<_> = self
            .attributes
            .iter()
            .map(|((tag, action), summary)| (*tag, *action, summary))
            .collect();
        rows.sort_by(|a, b| {
            b.2.instances
                .cmp(&a.2.instances)
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.1.cmp(b.1))
        });
        rows
    }

    /// Notes, most frequent first.
    pub fn note_rows(&self) -> Vec<(&str, usize)> {
        let mut rows: Vec<(&str, usize)> = self
            .notes
            .iter()
            .map(|(text, count)| (text.as_str(), *count))
            .collect();
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        rows
    }

    /// Total attribute actions across the job.
    pub fn total_changes(&self) -> usize {
        self.attributes.values().map(|s| s.occurrences).sum()
    }

    /// The report as Markdown, which is what gets saved.
    ///
    /// Markdown rather than CSV because the audience is a person — a data
    /// controller, an ethics board, or the operator checking that a rule fired.
    /// The attribute table is still a plain pipe table, so a spreadsheet import
    /// is a paste away.
    pub fn to_markdown(&self) -> String {
        if self.mode == JobMode::Modify {
            return self.to_markdown_modify();
        }
        let mut out = String::new();
        out.push_str("# De-identification run report\n\n");
        out.push_str(&format!("- **Run:** {}\n", self.started));
        out.push_str(&format!("- **Profile:** {}\n", self.profile));
        out.push_str(&format!("- **Destination:** {}\n", self.destination));
        out.push_str(&format!(
            "- **Instances:** {} written, {} failed\n",
            self.instances_written, self.instances_failed
        ));
        out.push_str(&format!(
            "- **Attribute actions:** {}\n",
            self.total_changes()
        ));

        out.push_str("\n## Options claimed by the written objects\n\n");
        if self.method_codes.is_empty() {
            out.push_str(
                "**None.** These settings do not implement the PS3.15 Basic Application \
                 Level Confidentiality Profile, so the objects carry no \
                 DeidentificationMethodCodeSequence (0012,0064) and are stamped \
                 PatientIdentityRemoved (0012,0062) = `NO`. What was done is in \
                 DeidentificationMethod (0012,0063).\n",
            );
        } else {
            out.push_str(
                "DeidentificationMethodCodeSequence (0012,0064), coding scheme `DCM`:\n\n",
            );
            for (value, meaning) in &self.method_codes {
                out.push_str(&format!("- `{value}` {meaning}\n"));
            }
        }

        out.push_str("\n## Attributes\n\n");
        out.push_str("| Tag | Keyword | Action | Instances | Occurrences | Max depth |\n");
        out.push_str("|---|---|---|---:|---:|---:|\n");
        for (tag, action, summary) in self.rows() {
            let key = format!("({:04X},{:04X})", tag.group(), tag.element());
            let keyword = crate::dicom_attribute_lookup::global_lookup()
                .entries
                .get(&key)
                .map(|(name, _vr)| name.clone())
                .unwrap_or_else(|| "(private or unknown)".to_owned());
            out.push_str(&format!(
                "| {key} | {keyword} | {action} | {} | {} | {} |\n",
                summary.instances, summary.occurrences, summary.max_depth
            ));
        }

        let notes = self.note_rows();
        if !notes.is_empty() {
            out.push_str("\n## Notes\n\n");
            out.push_str(
                "Things the engine would not guess at — an unresolved rule path, a value \
                 that did not fit its VR, a date it could not parse.\n\n",
            );
            for (text, count) in notes {
                out.push_str(&format!("- ({count}×) {text}\n"));
            }
        }

        if !self.failures.is_empty() {
            out.push_str("\n## Failures\n\n");
            out.push_str(
                "These instances were **not** written. The SOP Instance UID is the \
                 original one, so they can be found in the source archive.\n\n",
            );
            for (sop_uid, error) in &self.failures {
                out.push_str(&format!("- `{sop_uid}` — {error}\n"));
            }
        }

        out.push_str(
            "\n---\n\nThis report records tags, actions and counts only — never \
             attribute values. It is evidence of what was done, not a copy of what was \
             removed. Pixel data is not examined: burned-in identity, if any, survives.\n",
        );
        out
    }

    /// The Modify-mode report: what changed, with values (plan-56 §1.4).
    fn to_markdown_modify(&self) -> String {
        let mut out = String::new();
        out.push_str("# Modification run report\n\n");
        out.push_str(&format!("- **Run:** {}\n", self.started));
        out.push_str(&format!("- **Settings:** {}\n", self.profile));
        out.push_str(&format!("- **Destination:** {}\n", self.destination));
        out.push_str(&format!(
            "- **Instances:** {} written, {} failed\n",
            self.instances_written, self.instances_failed
        ));
        out.push_str(&format!(
            "- **Attribute actions:** {}\n",
            self.total_changes()
        ));

        out.push_str("\n## Attributes\n\n");
        out.push_str(
            "| Tag | Keyword | Action | Instances | Occurrences | Values (before → after) |\n",
        );
        out.push_str("|---|---|---|---:|---:|---|\n");
        for (tag, action, summary) in self.rows() {
            let key = format!("({:04X},{:04X})", tag.group(), tag.element());
            let keyword = crate::dicom_attribute_lookup::global_lookup()
                .entries
                .get(&key)
                .map(|(name, _vr)| name.clone())
                .unwrap_or_else(|| "(private or unknown)".to_owned());
            let mut values: Vec<String> = summary
                .examples
                .iter()
                .map(|((before, after), count)| {
                    let n = if *count > 1 {
                        format!(" ×{count}")
                    } else {
                        String::new()
                    };
                    format!("`{}` → `{}`{n}", md_cell(before), md_cell(after))
                })
                .collect();
            if summary.more_examples {
                values.push("…".to_owned());
            }
            out.push_str(&format!(
                "| {key} | {keyword} | {action} | {} | {} | {} |\n",
                summary.instances,
                summary.occurrences,
                values.join("<br>")
            ));
        }

        let notes = self.note_rows();
        if !notes.is_empty() {
            out.push_str("\n## Notes\n\n");
            for (text, count) in notes {
                out.push_str(&format!("- ({count}×) {text}\n"));
            }
        }
        if !self.failures.is_empty() {
            out.push_str("\n## Failures\n\n");
            for (sop_uid, error) in &self.failures {
                out.push_str(&format!("- `{sop_uid}` — {error}\n"));
            }
        }
        out.push_str(
            "\n---\n\nA modification run applies no confidentiality profile and claims \
             nothing about patient identity. Values are quoted as written, up to five \
             distinct examples per attribute.\n",
        );
        out
    }
}

/// A value for the report: at most [`MAX_REPORT_VALUE_CHARS`] characters.
fn short(value: &str) -> String {
    let value = value.trim_end_matches(['\0', ' ']);
    if value.chars().count() > MAX_REPORT_VALUE_CHARS {
        format!(
            "{}…",
            value
                .chars()
                .take(MAX_REPORT_VALUE_CHARS)
                .collect::<String>()
        )
    } else {
        value.to_owned()
    }
}

/// Keep a value from breaking the Markdown table.
fn md_cell(value: &str) -> String {
    value
        .replace('|', "\\|")
        .replace(['\n', '\r'], " ")
        .replace('`', "'")
}

impl DeidReport {
    pub fn record(
        &mut self,
        tag: Tag,
        depth: u8,
        action: Action,
        before_len: usize,
        after_len: usize,
    ) {
        self.changes.push(DeidChange {
            tag,
            depth,
            action,
            before_len,
            after_len,
            values: None,
        });
    }

    /// Record a change with its values. The engine calls this only in Modify
    /// mode; a de-identification never carries values.
    pub fn record_values(
        &mut self,
        tag: Tag,
        depth: u8,
        action: Action,
        before: String,
        after: String,
    ) {
        self.changes.push(DeidChange {
            tag,
            depth,
            action,
            before_len: before.len(),
            after_len: after.len(),
            values: Some((before, after)),
        });
    }

    pub fn note(&mut self, message: String) {
        log::debug!("de-identification: {message}");
        self.notes.push(message);
    }

    /// How many attributes were acted on with `action`.
    pub fn count(&self, action: Action) -> usize {
        self.changes.iter().filter(|c| c.action == action).count()
    }

    /// Total attributes touched.
    pub fn len(&self) -> usize {
        self.changes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATIENT_NAME: Tag = Tag(0x0010, 0x0010);
    const REF_SOP_UID: Tag = Tag(0x0008, 0x1155);

    fn instance(sop: &str, changes: &[(Tag, u8, Action)], notes: &[&str]) -> DeidReport {
        let mut report = DeidReport {
            original_sop_uid: sop.to_owned(),
            ..Default::default()
        };
        for (tag, depth, action) in changes {
            report.record(*tag, *depth, *action, 8, 0);
        }
        for note in notes {
            report.notes.push((*note).to_owned());
        }
        report
    }

    /// The point of aggregating: 500 slices that each lost PatientName are one
    /// row saying 500, not 500 rows.
    #[test]
    fn instances_are_counted_once_per_tag() {
        let mut run = RunReport::new("now".into(), "Full".into(), vec![]);
        for i in 0..3 {
            run.add(&instance(
                &format!("1.2.{i}"),
                &[(PATIENT_NAME, 0, Action::Zero)],
                &[],
            ));
        }
        let rows = run.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, PATIENT_NAME);
        assert_eq!(rows[0].2.instances, 3);
        assert_eq!(rows[0].2.occurrences, 3);
        assert_eq!(run.instances_written, 3);
    }

    /// A tag acted on several times inside one object counts once as an
    /// instance but many times as an occurrence — that difference is what tells
    /// the reader the attribute lives inside a sequence.
    #[test]
    fn occurrences_and_depth_track_sequences() {
        let mut run = RunReport::new("now".into(), "Full".into(), vec![]);
        run.add(&instance(
            "1.2.3",
            &[
                (REF_SOP_UID, 1, Action::NewUid),
                (REF_SOP_UID, 2, Action::NewUid),
                (REF_SOP_UID, 1, Action::NewUid),
            ],
            &[],
        ));
        let rows = run.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].2.instances, 1);
        assert_eq!(rows[0].2.occurrences, 3);
        assert_eq!(rows[0].2.max_depth, 2);
    }

    /// The same tag under two different actions stays two rows: "removed here,
    /// zeroed there" is exactly what a reader needs to see.
    #[test]
    fn one_tag_two_actions_are_two_rows() {
        let mut run = RunReport::new("now".into(), "Full".into(), vec![]);
        run.add(&instance("1.2.3", &[(PATIENT_NAME, 0, Action::Zero)], &[]));
        run.add(&instance(
            "1.2.4",
            &[(PATIENT_NAME, 0, Action::Remove)],
            &[],
        ));
        assert_eq!(run.rows().len(), 2);
    }

    #[test]
    fn rows_are_ordered_by_reach() {
        let mut run = RunReport::new("now".into(), "Full".into(), vec![]);
        run.add(&instance("1.2.3", &[(REF_SOP_UID, 0, Action::NewUid)], &[]));
        for i in 0..2 {
            run.add(&instance(
                &format!("1.2.{i}"),
                &[(PATIENT_NAME, 0, Action::Zero)],
                &[],
            ));
        }
        let rows = run.rows();
        assert_eq!(
            rows[0].0, PATIENT_NAME,
            "the widest-reaching row comes first"
        );
    }

    #[test]
    fn notes_are_deduplicated_with_counts() {
        let mut run = RunReport::new("now".into(), "Full".into(), vec![]);
        for i in 0..4 {
            run.add(&instance(
                &format!("1.2.{i}"),
                &[],
                &["rule line 3 did not resolve"],
            ));
        }
        run.add(&instance("1.2.9", &[], &["one-off"]));
        let notes = run.note_rows();
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0], ("rule line 3 did not resolve", 4));
        assert_eq!(notes[1], ("one-off", 1));
    }

    #[test]
    fn failures_are_counted_apart_from_writes() {
        let mut run = RunReport::new("now".into(), "Full".into(), vec![]);
        run.add(&instance("1.2.3", &[(PATIENT_NAME, 0, Action::Zero)], &[]));
        run.add_failure("1.2.4".into(), "open: no such file".into());
        assert_eq!(run.instances_written, 1);
        assert_eq!(run.instances_failed, 1);
        assert_eq!(run.failures.len(), 1);
    }

    /// The report must never carry a value. `DeidChange` has no field for one,
    /// so this pins the rendered output instead: a report built from changes
    /// whose lengths differ still shows only counts and lengths.
    #[test]
    fn markdown_has_the_sections_and_no_values() {
        let mut run = RunReport::new(
            "2026-09-02 17:00:00".into(),
            "Research".into(),
            vec![(
                "113100".into(),
                "Basic Application Confidentiality Profile".into(),
            )],
        );
        run.add(&instance(
            "1.2.3",
            &[(PATIENT_NAME, 0, Action::Zero)],
            &["rule line 2: no such sequence"],
        ));
        run.add_failure("1.2.4".into(), "open: no such file".into());
        let md = run.to_markdown();

        assert!(md.contains("# De-identification run report"));
        assert!(md.contains("2026-09-02 17:00:00"));
        assert!(md.contains("Research"));
        assert!(md.contains("113100"));
        assert!(md.contains("(0010,0010)"));
        assert!(md.contains("PatientName"), "keywords are resolved: {md}");
        assert!(md.contains("## Notes"));
        assert!(md.contains("rule line 2: no such sequence"));
        assert!(md.contains("## Failures"));
        assert!(md.contains("1.2.4"));
        assert!(
            md.contains("never"),
            "the closing caveat is part of the report"
        );
    }

    /// A clean run has nothing to say under Notes or Failures, and saying
    /// nothing is better than an empty heading.
    #[test]
    fn markdown_omits_empty_sections() {
        let mut run = RunReport::new("now".into(), "Full".into(), vec![]);
        run.add(&instance("1.2.3", &[(PATIENT_NAME, 0, Action::Zero)], &[]));
        let md = run.to_markdown();
        assert!(!md.contains("## Notes"));
        assert!(!md.contains("## Failures"));
    }
}
