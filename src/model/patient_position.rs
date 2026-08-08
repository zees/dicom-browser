//! Patient Position (0018,5100) and the rotation it stands for.
//!
//! Treatment geometry is written in machine angles — gantry, collimator, table
//! — which live in the IEC 61217 room, not in the patient. Turning them into
//! patient LPS needs one more fact: **how the patient lies on the couch**. That
//! fact is Patient Position, and without it every beam frame silently assumes
//! head-first supine.
//!
//! The room axes are named here by what they mean, not by their IEC letters,
//! because only the meaning is used:
//!
//! - **lateral** — the side the source stands on at gantry 90,
//! - **longitudinal** — the couch's own long axis,
//! - **vertical** — floor to ceiling.
//!
//! For head-first supine those are patient-left, patient-superior and
//! patient-anterior, which is exactly the mapping the beam frame used to bake
//! in. Every other position is that mapping composed with a rotation of the
//! patient on the couch, and [`PatientPosition::to_patient`] is that rotation:
//! feed it a vector computed as if the patient were HFS and it comes back in
//! the patient's real frame. [`PatientPosition::to_room`] is the inverse, for
//! code that draws a patient-frame object (the room badge's mannequin) into a
//! room-frame scene.
//!
//! All eight rotations are proper (determinant +1), so handedness — which the
//! beam's-eye view depends on for left/right — is never flipped.

/// DICOM Patient Position (0018,5100): how the patient is oriented on the
/// couch. `Hfs` is the default *and* the fallback for anything unparseable,
/// which matches the assumption the geometry code carried before this existed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PatientPosition {
    /// Head first, supine — the default.
    #[default]
    Hfs,
    /// Feet first, supine.
    Ffs,
    /// Head first, prone.
    Hfp,
    /// Feet first, prone.
    Ffp,
    /// Head first, decubitus right (lying on the right side).
    Hfdr,
    /// Head first, decubitus left.
    Hfdl,
    /// Feet first, decubitus right.
    Ffdr,
    /// Feet first, decubitus left.
    Ffdl,
}

impl PatientPosition {
    /// Parse the DICOM string form. Case- and whitespace-insensitive; `None`
    /// for anything not one of the eight defined values (including the empty
    /// string), so callers can tell "absent" from "supine".
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_uppercase().as_str() {
            "HFS" => Some(Self::Hfs),
            "FFS" => Some(Self::Ffs),
            "HFP" => Some(Self::Hfp),
            "FFP" => Some(Self::Ffp),
            "HFDR" => Some(Self::Hfdr),
            "HFDL" => Some(Self::Hfdl),
            "FFDR" => Some(Self::Ffdr),
            "FFDL" => Some(Self::Ffdl),
            _ => None,
        }
    }

    /// The DICOM string form, for logs and labels.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hfs => "HFS",
            Self::Ffs => "FFS",
            Self::Hfp => "HFP",
            Self::Ffp => "FFP",
            Self::Hfdr => "HFDR",
            Self::Hfdl => "HFDL",
            Self::Ffdr => "FFDR",
            Self::Ffdl => "FFDL",
        }
    }

    /// Room → patient LPS, as a row-major 3×3.
    ///
    /// Derived, position by position, from two statements and one constraint:
    /// the **longitudinal** axis points toward the head (head first) or the
    /// feet (feet first); the **vertical** axis points to whatever anatomy
    /// faces up (anterior when supine, posterior when prone, the patient's
    /// left when lying on their right side, and vice versa); and the
    /// **lateral** axis is then fixed by handedness, `lateral = longitudinal ×
    /// vertical`. Composing the two flips by matrix multiplication instead is
    /// the trap here — feet-first turns the patient *in the room*, so it acts
    /// on the input side, and multiplying on the output side quietly swaps the
    /// two feet-first decubitus positions.
    ///
    /// It works out as: feet first reverses lateral and longitudinal
    /// (`diag(−1, 1, −1)`), prone reverses lateral and vertical
    /// (`diag(−1, −1, 1)`), and decubitus swaps the patient's left–right with
    /// their anterior–posterior.
    fn matrix(self) -> [[f32; 3]; 3] {
        match self {
            Self::Hfs => [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            Self::Ffs => [[-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]],
            Self::Hfp => [[-1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0]],
            Self::Ffp => [[1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, -1.0]],
            // Right side down: the room's lateral axis now points posteriorly.
            Self::Hfdr => [[0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]],
            Self::Hfdl => [[0.0, 1.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 0.0, 1.0]],
            Self::Ffdr => [[0.0, -1.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 0.0, -1.0]],
            Self::Ffdl => [[0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0]],
        }
    }

    /// Rotate a vector computed in the room frame (equivalently: computed as if
    /// the patient were head-first supine) into patient LPS.
    pub fn to_patient(self, v: [f32; 3]) -> [f32; 3] {
        let m = self.matrix();
        [
            m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
            m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
            m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
        ]
    }

    /// Rotate a patient-LPS vector into the room frame — the inverse of
    /// [`to_patient`](Self::to_patient), i.e. the transposed matrix.
    pub fn to_room(self, v: [f32; 3]) -> [f32; 3] {
        let m = self.matrix();
        [
            m[0][0] * v[0] + m[1][0] * v[1] + m[2][0] * v[2],
            m[0][1] * v[0] + m[1][1] * v[1] + m[2][1] * v[2],
            m[0][2] * v[0] + m[1][2] * v[1] + m[2][2] * v[2],
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::PatientPosition as P;

    const ALL: [P; 8] = [
        P::Hfs,
        P::Ffs,
        P::Hfp,
        P::Ffp,
        P::Hfdr,
        P::Hfdl,
        P::Ffdr,
        P::Ffdl,
    ];

    /// The room axes, by what they mean — see the module docs.
    const LATERAL: [f32; 3] = [1.0, 0.0, 0.0];
    const LONGITUDINAL: [f32; 3] = [0.0, 0.0, 1.0];
    const VERTICAL: [f32; 3] = [0.0, -1.0, 0.0];

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() <= 1e-5)
    }

    fn neg(v: [f32; 3]) -> [f32; 3] {
        [-v[0], -v[1], -v[2]]
    }

    #[test]
    fn parses_every_defined_value_and_nothing_else() {
        for p in ALL {
            assert_eq!(P::parse(p.as_str()), Some(p));
            assert_eq!(
                P::parse(&format!(" {} ", p.as_str().to_lowercase())),
                Some(p)
            );
        }
        assert_eq!(P::parse(""), None);
        assert_eq!(P::parse("SUPINE"), None);
    }

    #[test]
    fn head_first_supine_is_the_identity() {
        for v in [LATERAL, LONGITUDINAL, VERTICAL, [0.3, -0.5, 0.81]] {
            assert!(close(P::Hfs.to_patient(v), v));
            assert!(close(P::Hfs.to_room(v), v));
        }
    }

    /// Every position must be a *proper* rotation: orthonormal, determinant
    /// +1. A determinant of −1 would mirror the beam's-eye view, i.e. put the
    /// patient's left where their right belongs — the exact class of bug this
    /// type exists to fix.
    #[test]
    fn every_position_is_a_proper_rotation() {
        for p in ALL {
            let (x, y, z) = (
                p.to_patient([1.0, 0.0, 0.0]),
                p.to_patient([0.0, 1.0, 0.0]),
                p.to_patient([0.0, 0.0, 1.0]),
            );
            let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
            for v in [x, y, z] {
                assert!((dot(v, v) - 1.0).abs() <= 1e-5, "{} not unit", p.as_str());
            }
            for (a, b) in [(x, y), (y, z), (x, z)] {
                assert!(dot(a, b).abs() <= 1e-5, "{} not orthogonal", p.as_str());
            }
            // det = x · (y × z)
            let cross = [
                y[1] * z[2] - y[2] * z[1],
                y[2] * z[0] - y[0] * z[2],
                y[0] * z[1] - y[1] * z[0],
            ];
            assert!(
                (dot(x, cross) - 1.0).abs() <= 1e-5,
                "{} is a reflection, not a rotation",
                p.as_str()
            );
        }
    }

    #[test]
    fn to_room_undoes_to_patient() {
        let v = [0.3, -0.5, 0.81];
        for p in ALL {
            assert!(close(p.to_room(p.to_patient(v)), v), "{}", p.as_str());
        }
    }

    /// The anatomical statement each position makes, spelled out: where does
    /// the couch's long axis point in the patient, and where does "up" go?
    #[test]
    fn the_room_axes_land_where_the_anatomy_says() {
        const SUPERIOR: [f32; 3] = [0.0, 0.0, 1.0];
        const ANTERIOR: [f32; 3] = [0.0, -1.0, 0.0];
        const LEFT: [f32; 3] = [1.0, 0.0, 0.0];

        // Head first: the couch axis runs toward the head. Feet first: away.
        for p in [P::Hfs, P::Hfp, P::Hfdr, P::Hfdl] {
            assert!(
                close(p.to_patient(LONGITUDINAL), SUPERIOR),
                "{}",
                p.as_str()
            );
        }
        for p in [P::Ffs, P::Ffp, P::Ffdr, P::Ffdl] {
            assert!(
                close(p.to_patient(LONGITUDINAL), neg(SUPERIOR)),
                "{}",
                p.as_str()
            );
        }
        // Supine: up is anterior. Prone: up is posterior.
        for p in [P::Hfs, P::Ffs] {
            assert!(close(p.to_patient(VERTICAL), ANTERIOR), "{}", p.as_str());
        }
        for p in [P::Hfp, P::Ffp] {
            assert!(
                close(p.to_patient(VERTICAL), neg(ANTERIOR)),
                "{}",
                p.as_str()
            );
        }
        // Decubitus right: the right side is down, so up is the patient's left.
        for p in [P::Hfdr, P::Ffdr] {
            assert!(close(p.to_patient(VERTICAL), LEFT), "{}", p.as_str());
        }
        for p in [P::Hfdl, P::Ffdl] {
            assert!(close(p.to_patient(VERTICAL), neg(LEFT)), "{}", p.as_str());
        }
    }

    /// The reported bug, as an assertion: for FFS the gantry-90 source stands
    /// on the patient's *right*, not their left.
    #[test]
    fn feet_first_supine_mirrors_the_lateral_axis() {
        assert!(close(P::Hfs.to_patient(LATERAL), [1.0, 0.0, 0.0]));
        assert!(close(P::Ffs.to_patient(LATERAL), [-1.0, 0.0, 0.0]));
    }
}
