#[derive(Debug, Clone)]
pub struct RtPlan {
    pub label: String,
    pub beams: Vec<RtPlanBeam>,
}

#[derive(Debug, Clone)]
pub struct RtPlanBeam {
    pub number: i32,
    pub name: String,
    pub description: String,
    pub treatment_machine_name: String,
    pub source_axis_distance_mm: Option<f32>,
    pub treatment_delivery_type: String,
    pub mlc: Option<RtMlcDefinition>,
    pub control_points: Vec<RtControlPoint>,
}

#[derive(Debug, Clone)]
pub struct RtControlPoint {
    pub index: usize,
    pub gantry_angle_deg: f32,
    pub gantry_rotation_direction: String,
    pub collimator_angle_deg: f32,
    pub patient_support_angle_deg: f32,
    pub isocenter_mm: Option<[f32; 3]>,
    pub jaws_x_mm: Option<[f32; 2]>,
    pub jaws_y_mm: Option<[f32; 2]>,
    pub mlc_leaf_positions_mm: Option<Vec<f32>>,
}

#[derive(Debug, Clone)]
pub struct RtMlcDefinition {
    pub device_type: String,
    pub leaf_boundaries_mm: Vec<f32>,
}
