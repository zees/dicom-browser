//! `InstanceRef` from the model types that name an instance (plan-77 phase 1).
//!
//! These impls live outside both `model` and `backend` on purpose: neither
//! imports the other today, and a conversion is no reason to start.

use crate::backend::InstanceRef;
use crate::model::{BundleRtImage, KosInfo, KosRefInfo, RtDoseInfo, RtPlanInfo, RtStructInfo};

macro_rules! instance_ref_from {
    ($($ty:ty),+ $(,)?) => {$(
        impl From<&$ty> for InstanceRef {
            fn from(info: &$ty) -> Self {
                InstanceRef::new(
                    &info.study_uid,
                    &info.series_uid,
                    &info.sop_uid,
                    &info.sop_class_uid,
                )
            }
        }
    )+};
}

instance_ref_from!(
    RtPlanInfo,
    RtStructInfo,
    RtDoseInfo,
    KosInfo,
    KosRefInfo,
    BundleRtImage
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_uid_lands_in_its_own_field() {
        // KosRefInfo declares its fields in a different order than the others;
        // the conversion goes by name, not by position.
        let r = KosRefInfo {
            sop_uid: "SOP".to_owned(),
            sop_class_uid: "CLASS".to_owned(),
            study_uid: "STUDY".to_owned(),
            series_uid: "SERIES".to_owned(),
        };
        assert_eq!(
            InstanceRef::from(&r),
            InstanceRef::new("STUDY", "SERIES", "SOP", "CLASS")
        );
    }
}
