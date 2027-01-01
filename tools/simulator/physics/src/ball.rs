use mujoco_rs::prelude::{MjSpec, MjtGeomBase, MjtJoint, SpecItem};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ros_z::Message)]
#[message(name = "simulator::BallParameters")]
#[serde(deny_unknown_fields)]
pub struct BallParameters {
    pub mass: f32,
    pub joint_damping: f32,
    pub joint_friction_loss: f32,
    /// MuJoCo geom friction: sliding, torsional, rolling.
    pub friction: [f32; 3],
    /// MuJoCo contact solver reference parameters.
    pub solref: [f32; 2],
    /// MuJoCo contact solver impedance parameters.
    pub solimp: [f32; 5],
}
impl BallParameters {
    pub fn validate(&self) -> Result<(), String> {
        if !self.mass.is_finite() || self.mass <= 0.0 {
            return Err("ball.mass must be finite and positive".to_string());
        }
        for (name, value) in [
            ("joint_damping", self.joint_damping),
            ("joint_friction_loss", self.joint_friction_loss),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Err(format!("ball.{name} must be finite and non-negative"));
            }
        }
        if self
            .friction
            .iter()
            .any(|value| !value.is_finite() || *value < 0.0)
        {
            return Err("ball.friction values must be finite and non-negative".to_string());
        }

        let [reference, damping] = self.solref;
        if !reference.is_finite()
            || !damping.is_finite()
            || !((reference > 0.0 && damping > 0.0) || (reference < 0.0 && damping <= 0.0))
        {
            return Err(
                "ball.solref must use either positive standard format or negative direct format"
                    .to_string(),
            );
        }

        let [initial, final_, width, midpoint, power] = self.solimp;
        if !self.solimp.iter().all(|value| value.is_finite())
            || !(0.0..1.0).contains(&initial)
            || !(0.0..1.0).contains(&final_)
            || width <= 0.0
            || !(0.0..=1.0).contains(&midpoint)
            || power < 1.0
        {
            return Err(
                "ball.solimp must contain valid impedance, width, midpoint, and power values"
                    .to_string(),
            );
        }

        Ok(())
    }
}

pub fn add_ball(
    spec: &mut MjSpec,
    radius: f64,
    parameters: &BallParameters,
    affinity: i32,
) -> Result<(), String> {
    let body = spec.world_body_mut().add_body();
    body.set_name("ball").map_err(|error| error.to_string())?;

    let joint = body.add_joint();
    joint
        .set_name("ball_free_joint")
        .map_err(|error| error.to_string())?;
    joint
        .with_type(MjtJoint::mjJNT_FREE)
        .with_damping([parameters.joint_damping as f64, 0.0, 0.0])
        .with_frictionloss(parameters.joint_friction_loss as f64);

    let geom = body.add_geom();
    geom.set_name("ball").map_err(|error| error.to_string())?;
    geom.with_type(MjtGeomBase::mjGEOM_SPHERE)
        .with_size([radius, 0.0, 0.0])
        .with_mass(parameters.mass as f64)
        .with_friction(parameters.friction.map(f64::from))
        .with_solref(parameters.solref.map(f64::from))
        .with_solimp(parameters.solimp.map(f64::from))
        .with_priority(1)
        .with_condim(6)
        .with_conaffinity(affinity);
    Ok(())
}
