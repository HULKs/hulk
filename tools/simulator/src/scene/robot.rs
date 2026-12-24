use crate::bevy_mujoco::MjcfObject;

const ROBOT_MJCF: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/k1_robot.xml");

pub(crate) fn mjcf_object() -> MjcfObject {
    MjcfObject::from_shared_file(ROBOT_MJCF, "Trunk")
        .with_free_joint("world_joint")
        .grounded()
}
