//! Materials. A modality turns a tissue into image intensity; the anatomy only
//! says which tissue a structure is made of.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum Tissue {
    Air,
    Fat,
    Csf,
    WhiteMatter,
    GrayMatter,
    DeepGrayMatter,
    /// Non-contrast blood.
    Blood,
    Muscle,
    Skin,
    /// Dense fibrous tissue: dura, sclera, tendon.
    Fibrous,
    Vitreous,
    Lens,
    Cartilage,
    Disc,
    CancellousBone,
    CorticalBone,
    Enamel,
    /// Glands and other parenchyma without a more specific value.
    SoftTissue,
    // New tissues go at the end: saved HU tables are indexed by position.
    /// Salivary gland with fat in it (parotid): below muscle.
    FattyGland,
    /// Thyroid: bright even without contrast, from its iodine.
    Thyroid,
    /// Metastasis, non-contrast: about isodense with grey matter.
    Tumor,
    /// The necrotic core of a large metastasis.
    Necrosis,
    /// A haemorrhagic metastasis: fresh blood in the tumour.
    Hemorrhage,
    /// Vasogenic oedema: water in the white matter, below its density.
    Edema,
}

impl Tissue {
    pub const ALL: [Tissue; 24] = [
        Tissue::Air,
        Tissue::Fat,
        Tissue::Csf,
        Tissue::WhiteMatter,
        Tissue::GrayMatter,
        Tissue::DeepGrayMatter,
        Tissue::Blood,
        Tissue::Muscle,
        Tissue::Skin,
        Tissue::Fibrous,
        Tissue::Vitreous,
        Tissue::Lens,
        Tissue::Cartilage,
        Tissue::Disc,
        Tissue::CancellousBone,
        Tissue::CorticalBone,
        Tissue::Enamel,
        Tissue::SoftTissue,
        Tissue::FattyGland,
        Tissue::Thyroid,
        Tissue::Tumor,
        Tissue::Necrosis,
        Tissue::Hemorrhage,
        Tissue::Edema,
    ];

    pub const COUNT: usize = Self::ALL.len();

    pub fn index(self) -> usize {
        self as usize
    }

    /// The tissue's name for a form: "Cancellous bone".
    pub fn label(self) -> &'static str {
        match self {
            Tissue::Air => "Air",
            Tissue::Fat => "Fat",
            Tissue::Csf => "CSF",
            Tissue::WhiteMatter => "White matter",
            Tissue::GrayMatter => "Grey matter",
            Tissue::DeepGrayMatter => "Deep grey matter",
            Tissue::Blood => "Blood",
            Tissue::Muscle => "Muscle",
            Tissue::Skin => "Skin",
            Tissue::Fibrous => "Fibrous tissue",
            Tissue::Vitreous => "Vitreous",
            Tissue::Lens => "Lens",
            Tissue::Cartilage => "Cartilage",
            Tissue::Disc => "Intervertebral disc",
            Tissue::CancellousBone => "Cancellous bone",
            Tissue::CorticalBone => "Cortical bone",
            Tissue::Enamel => "Enamel",
            Tissue::SoftTissue => "Soft tissue",
            Tissue::FattyGland => "Fatty gland",
            Tissue::Thyroid => "Thyroid",
            Tissue::Tumor => "Tumour",
            Tissue::Necrosis => "Necrosis",
            Tissue::Hemorrhage => "Haemorrhage",
            Tissue::Edema => "Oedema",
        }
    }
}
