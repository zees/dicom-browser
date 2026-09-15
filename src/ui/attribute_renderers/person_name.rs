use dicom_core::Tag;

use super::{AttributeRenderer, label_row};

// ---------------------------------------------------------------------------
// PN – Person Name  (VR = "PN")
// ---------------------------------------------------------------------------
// DICOM PN component order:  FamilyName ^ GivenName ^ MiddleName ^ Prefix ^ Suffix
// Name groups separated by  '='  (alphabetic / ideographic / phonetic).
// Multiple person values (VM > 1) separated by '\'.

const PN_COMPONENT_LABELS: [&str; 5] = [
    "Family Name",
    "Given Name",
    "Middle Name",
    "Prefix",
    "Suffix",
];
const PN_GROUP_LABELS: [&str; 3] = ["Alphabetic", "Ideographic", "Phonetic"];

pub(super) struct PnRenderer;

impl AttributeRenderer for PnRenderer {
    fn name(&self) -> &str {
        "Person Name"
    }
    fn priority(&self) -> u32 {
        10
    }
    fn matches(&self, _tag: &Tag, _keyword: &str, vr: &str) -> bool {
        vr == "PN"
    }

    fn render(
        &self,
        ui: &mut egui::Ui,
        value: &str,
        _multiplicity: u32,
        _ctx: &super::RenderContext,
    ) {
        let persons: Vec<&str> = value.split('\\').collect();
        for (person_idx, person_raw) in persons.iter().enumerate() {
            if persons.len() > 1 {
                ui.label(egui::RichText::new(format!("Person {}", person_idx + 1)).strong());
                ui.separator();
            }
            let groups: Vec<&str> = person_raw.split('=').collect();
            for (group_idx, group) in groups.iter().enumerate() {
                if groups.len() > 1 {
                    let glabel = PN_GROUP_LABELS.get(group_idx).copied().unwrap_or("Other");
                    ui.label(egui::RichText::new(glabel).italics().small());
                }
                let components: Vec<&str> = group.split('^').collect();
                egui::Grid::new(format!("pn_grid_{person_idx}_{group_idx}"))
                    .num_columns(2)
                    .spacing([16.0, 4.0])
                    .show(ui, |ui| {
                        for (i, &label) in PN_COMPONENT_LABELS.iter().enumerate() {
                            let component = components.get(i).copied().unwrap_or("");
                            label_row(ui, label, component);
                        }
                    });
                if group_idx + 1 < groups.len() {
                    ui.add_space(4.0);
                }
            }
            if person_idx + 1 < persons.len() {
                ui.separator();
            }
        }
    }
}
