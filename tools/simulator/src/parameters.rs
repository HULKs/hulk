use serde::{Deserialize, Serialize};
use types::field_dimensions::FieldDimensions;

#[derive(Debug, Clone, Serialize, Deserialize, ros_z::Message)]
#[message(name = "simulator::SimulatorParameters")]
#[serde(deny_unknown_fields)]
pub struct SimulatorParameters {
    pub ball: BallParameters,
    pub goal_height: f32,
    #[serde(default)]
    pub observations: crate::observations::ObservationParameters,
}

pub use simulator_physics::ball::BallParameters;

#[cfg(test)]
pub(crate) fn default_ball_parameters() -> BallParameters {
    json5::from_str::<SimulatorParameters>(include_str!("../parameters/simulator.json5"))
        .unwrap()
        .ball
}

impl SimulatorParameters {
    pub fn validate(parameters: &Self) -> Result<(), String> {
        parameters.ball.validate()?;
        if !parameters.goal_height.is_finite() || parameters.goal_height <= 0.0 {
            return Err("goal_height must be finite and positive".into());
        }
        parameters.observations.validate()?;

        Ok(())
    }
}

pub fn validate_field_dimensions(dimensions: &FieldDimensions) -> Result<(), String> {
    let positive = [
        ("ball_radius", dimensions.ball_radius),
        ("length", dimensions.length),
        ("width", dimensions.width),
        ("line_width", dimensions.line_width),
        ("penalty_marker_size", dimensions.penalty_marker_size),
        ("goal_box_area_length", dimensions.goal_box_area_length),
        ("goal_box_area_width", dimensions.goal_box_area_width),
        ("penalty_area_length", dimensions.penalty_area_length),
        ("penalty_area_width", dimensions.penalty_area_width),
        (
            "penalty_marker_distance",
            dimensions.penalty_marker_distance,
        ),
        ("center_circle_diameter", dimensions.center_circle_diameter),
        ("goal_inner_width", dimensions.goal_inner_width),
        ("goal_post_diameter", dimensions.goal_post_diameter),
        ("goal_depth", dimensions.goal_depth),
    ];
    for (name, value) in positive {
        if !value.is_finite() || value <= 0.0 {
            return Err(format!(
                "field_dimensions.{name} must be finite and positive"
            ));
        }
    }
    for (name, value) in [
        ("border_strip_width", dimensions.border_strip_width),
        ("corner_arc_radius", dimensions.corner_arc_radius),
    ] {
        if !value.is_finite() || value < 0.0 {
            return Err(format!(
                "field_dimensions.{name} must be finite and non-negative"
            ));
        }
    }

    let half_length = dimensions.length / 2.0;
    if dimensions.goal_box_area_length > half_length
        || dimensions.penalty_area_length > half_length
        || dimensions.penalty_marker_distance > half_length
    {
        return Err("field lengthwise markings must fit inside one field half".to_string());
    }
    if dimensions.goal_box_area_width > dimensions.width
        || dimensions.penalty_area_width > dimensions.width
        || dimensions.goal_inner_width + 2.0 * dimensions.goal_post_diameter > dimensions.width
    {
        return Err("field widthwise markings and goal must fit inside the field".to_string());
    }
    if dimensions.goal_box_area_length > dimensions.penalty_area_length
        || dimensions.goal_box_area_width > dimensions.penalty_area_width
    {
        return Err("goal box must fit inside the penalty area".to_string());
    }
    if dimensions.center_circle_diameter > dimensions.length.min(dimensions.width)
        || dimensions.corner_arc_radius > dimensions.length.min(dimensions.width) / 2.0
    {
        return Err("circular field markings must fit inside the field".to_string());
    }

    Ok(())
}
