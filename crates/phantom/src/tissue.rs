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
}

impl Tissue {
    pub const ALL: [Tissue; 18] = [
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
    ];

    pub const COUNT: usize = Self::ALL.len();

    pub fn index(self) -> usize {
        self as usize
    }
}
