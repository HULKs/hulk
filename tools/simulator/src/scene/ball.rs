use bevy::prelude::*;
use mujoco_rs::prelude::{MjSpec, MjtGeomBase, MjtJoint, SpecItem};

use crate::{bevy_mujoco::MjcfObject, parameters::BallParameters};

#[derive(Component)]
pub struct Ball;

pub(crate) fn mjcf_object(radius: f64, parameters: BallParameters) -> MjcfObject {
    MjcfObject::from_factory(move || ball_spec(radius, &parameters), "ball")
        .with_free_joint("ball_free_joint")
        .grounded()
}

pub(crate) fn ball_spec(radius: f64, parameters: &BallParameters) -> Result<MjSpec, String> {
    let mut spec = MjSpec::new();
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
        .with_conaffinity(1 | super::goal::NET_COLLISION);

    Ok(spec)
}
