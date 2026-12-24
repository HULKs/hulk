use std::{collections::HashMap, f32::consts::FRAC_PI_2, path::PathBuf, sync::Arc};

use crate::robot_io::Data;
use bevy::{platform::cell::SyncCell, prelude::*};
use mujoco_rs::prelude::{
    Attach, MjData, MjSpec, MjtGeomBase, MjtObjBase, SpecElement, SpecItem, SpecObject,
};

type MjcfFactory = Arc<dyn Fn() -> Result<MjSpec, String> + Send + Sync>;

#[derive(Clone, Component)]
pub struct MjcfObject {
    factory: MjcfFactory,
    mesh_source: Option<PathBuf>,
    root_body: String,
    pose_target: PoseTarget,
    grounded: bool,
}

impl std::fmt::Debug for MjcfObject {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MjcfObject")
            .field("root_body", &self.root_body)
            .field("pose_target", &self.pose_target)
            .field("grounded", &self.grounded)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
enum PoseTarget {
    Fixed,
    FreeJoint(String),
    MocapBody(String),
}

impl MjcfObject {
    pub fn new(path: impl Into<PathBuf>, root_body: impl Into<String>) -> Self {
        let path = path.into();
        Self {
            mesh_source: None,
            factory: Arc::new(move || MjSpec::from_xml(&path).map_err(|error| error.to_string())),
            root_body: root_body.into(),
            pose_target: PoseTarget::Fixed,
            grounded: false,
        }
    }

    /// Reuse immutable geometry meshes across instances of the same MJCF.
    /// Use only when meshes are referenced by geoms, as in the K1 model.
    pub fn from_shared_file(path: impl Into<PathBuf>, root_body: impl Into<String>) -> Self {
        let path = path.into();
        let mut object = Self::new(path.clone(), root_body);
        object.mesh_source = Some(path);
        object
    }

    /// Build a fresh, independent child without user values. See SceneSpec.
    pub fn from_factory<F>(factory: F, root_body: impl Into<String>) -> Self
    where
        F: Fn() -> Result<MjSpec, String> + Send + Sync + 'static,
    {
        Self {
            factory: Arc::new(factory),
            mesh_source: None,
            root_body: root_body.into(),
            pose_target: PoseTarget::Fixed,
            grounded: false,
        }
    }

    pub fn with_free_joint(mut self, name: impl Into<String>) -> Self {
        self.pose_target = PoseTarget::FreeJoint(name.into());
        self
    }

    pub fn with_mocap_body(mut self, name: impl Into<String>) -> Self {
        self.pose_target = PoseTarget::MocapBody(name.into());
        self
    }

    pub fn grounded(mut self) -> Self {
        self.grounded = true;
        self
    }
}

#[derive(Component, Debug)]
pub struct MujocoBody {
    name: String,
}

impl MujocoBody {
    pub fn new(object: Entity, name: &str) -> Self {
        Self {
            name: qualified_name(object, name),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Resource)]
pub enum SimulationMode {
    #[default]
    Running,
    Paused,
}

#[derive(Debug)]
struct ObjectBinding {
    root_body: String,
    pose_target: PoseTarget,
}

#[path = "shared_physics.rs"]
mod shared_physics;
pub use shared_physics::SharedPhysics;

struct SceneSpec(MjSpec);

// SAFETY: The world owns the only live spec. Attachments are deep copies of
// fresh children dropped before the world lock is released. No element handles
// escape an edit and the scene stores no user values. SyncCell enforces
// exclusive access even when the physics worker shares the compiled data.
unsafe impl Send for SceneSpec {}

pub struct MujocoWorld {
    pub mode: SimulationMode,
    pub remaining_steps: Option<u64>,
    pub robots: Vec<Entity>,
    pub balls: Vec<Entity>,
    spec: SyncCell<SceneSpec>,
    data: Data,
    objects: HashMap<Entity, ObjectBinding>,
    shared_meshes: HashMap<(PathBuf, String), String>,
    pub generation: u64,
    pub motion_epoch: u64,
    object_epochs: HashMap<Entity, u64>,
}

impl Default for MujocoWorld {
    fn default() -> Self {
        let mut spec = new_spec();
        let model = spec.compile().expect("empty MuJoCo model should compile");

        Self {
            mode: SimulationMode::Paused,
            remaining_steps: None,
            robots: Vec::new(),
            balls: Vec::new(),
            spec: SyncCell::new(SceneSpec(spec)),
            data: MjData::new(Box::new(model)),
            objects: HashMap::new(),
            shared_meshes: HashMap::new(),
            generation: 0,
            motion_epoch: 0,
            object_epochs: HashMap::new(),
        }
    }
}

impl MujocoWorld {
    pub fn data(&self) -> &Data {
        &self.data
    }

    pub fn data_mut(&mut self) -> &mut Data {
        &mut self.data
    }

    pub(crate) fn forward(&mut self) {
        self.data.forward();
    }

    /// Evaluate dynamics and sensors at the current physics time. Capture all
    /// observations before `integrate`, so no second forward pass is needed.
    pub(crate) fn prepare_step(
        &mut self,
        control: impl FnOnce(&mut Data) -> Result<(), String>,
    ) -> Result<(), String> {
        let data = &mut self.data;
        data.step1();
        control(data)?;
        // MuJoCo also clears acceleration-sensor caches in this entry point.
        data.forward_skip(mujoco_rs::prelude::MjtStage::mjSTAGE_VEL, false);
        data.check_acc();
        if data.model_opt().enableflags & mujoco_rs::mujoco_c::mjtEnableBit::mjENBL_FWDINV as i32
            != 0
        {
            data.compare_fwd_inv();
        }
        Ok(())
    }

    pub(crate) fn integrate(&mut self) {
        let data = &mut self.data;
        match data.model_opt().integrator {
            n if n == mujoco_rs::mujoco_c::mjtIntegrator::mjINT_EULER as i32 => data.euler(),
            n if n == mujoco_rs::mujoco_c::mjtIntegrator::mjINT_RK4 as i32 => data.runge_kutta(4),
            _ => data.implicit(),
        }
    }

    fn add_object(&mut self, entity: Entity, object: &MjcfObject) -> Result<(), String> {
        if self.objects.contains_key(&entity) {
            return Err(format!("physics object {entity:?} already exists"));
        }

        let child = (object.factory)()?;
        let meshes: Vec<_> = if object.mesh_source.is_some() {
            child
                .mesh_iter()
                .map(|mesh| mesh.name().to_owned())
                .collect()
        } else {
            Vec::new()
        };
        attach_mjcf(&mut self.spec.get().0, entity, child, &object.root_body)?;
        if let Some(source) = &object.mesh_source {
            self.share_meshes(entity, source, meshes)?;
        }
        if object.root_body == "Trunk" {
            self.robots.push(entity);
        }
        if object.root_body == "ball" {
            self.balls.push(entity);
        }
        self.objects.insert(
            entity,
            ObjectBinding {
                root_body: qualified_name(entity, &object.root_body),
                pose_target: match &object.pose_target {
                    PoseTarget::Fixed => PoseTarget::Fixed,
                    PoseTarget::FreeJoint(name) => {
                        PoseTarget::FreeJoint(qualified_name(entity, name))
                    }
                    PoseTarget::MocapBody(name) => {
                        PoseTarget::MocapBody(qualified_name(entity, name))
                    }
                },
            },
        );
        Ok(())
    }

    // Shared-file instances use identical, immutable mesh definitions. Keep
    // one asset per source/name, while bodies, geoms and state stay per object.
    // Otherwise MuJoCo duplicates the mesh BVHs and clears all of them in every
    // collision pass. Procedural factories retain independent assets.
    fn share_meshes(
        &mut self,
        entity: Entity,
        source: &std::path::Path,
        meshes: Vec<String>,
    ) -> Result<(), String> {
        let spec = &mut self.spec.get().0;
        let mut aliases = HashMap::new();
        let mut duplicates = Vec::new();
        for name in meshes {
            let attached = qualified_name(entity, &name);
            if spec.mesh(&attached).is_none() {
                continue;
            }
            let next = self.shared_meshes.len();
            let shared = self
                .shared_meshes
                .entry((source.to_owned(), name))
                .or_insert_with(|| format!("shared_mesh_{next}"))
                .clone();
            if spec.mesh(&shared).is_some() {
                duplicates.push(attached.clone());
            } else {
                spec.mesh_mut(&attached)
                    .unwrap()
                    .set_name(&shared)
                    .map_err(|e| e.to_string())?;
            }
            aliases.insert(attached, shared);
        }
        for geom in spec.geom_iter_mut() {
            if let Some(shared) = aliases.get(geom.meshname()) {
                geom.set_meshname(shared);
            }
        }
        for name in duplicates {
            // SAFETY: All references were replaced and each mesh is deleted once.
            unsafe { spec.mesh_mut(&name).unwrap().delete() }.map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn remove_object(&mut self, entity: Entity) -> Result<bool, String> {
        let Some(binding) = self.objects.get(&entity) else {
            return Ok(false);
        };
        let spec = &mut self.spec.get().0;
        let body = spec
            .body_mut(&binding.root_body)
            .ok_or_else(|| format!("MuJoCo body {:?} does not exist", binding.root_body))?;
        // SAFETY: This is the only handle to the body and its descendants.
        unsafe { body.delete() }.map_err(|error| error.to_string())?;
        self.objects.remove(&entity);
        self.object_epochs.remove(&entity);
        self.balls.retain(|ball| *ball != entity);
        self.robots.retain(|robot| *robot != entity);
        Ok(true)
    }

    pub fn object_epoch(&self, entity: Entity) -> u64 {
        self.object_epochs.get(&entity).copied().unwrap_or_default()
    }
    pub fn set_object_pose(&mut self, entity: Entity, transform: Transform) -> Result<(), String> {
        self.set_object_pose_with_velocity(entity, transform, true)
    }
    pub(crate) fn set_object_pose_with_velocity(
        &mut self,
        entity: Entity,
        transform: Transform,
        clear_velocity: bool,
    ) -> Result<(), String> {
        *self.object_epochs.entry(entity).or_default() += 1;
        if self.robots.contains(&entity) {
            self.motion_epoch += 1;
        }
        let binding = self
            .objects
            .get(&entity)
            .ok_or_else(|| format!("unknown physics object {entity:?}"))?;
        let target = binding.pose_target.clone();
        let data = &mut self.data;
        let (position, rotation) = to_mujoco(transform);

        match target {
            PoseTarget::Fixed => return Err(format!("physics object {entity:?} is fixed")),
            PoseTarget::FreeJoint(joint) => {
                let info = data
                    .joint(&joint)
                    .ok_or_else(|| format!("MuJoCo joint {joint:?} does not exist"))?;
                let mut view = info.view_mut(data);

                if view.qpos.len() != 7 || view.qvel.len() != 6 {
                    return Err(format!("MuJoCo joint {joint:?} is not free"));
                }

                view.qpos.copy_from_slice(&[
                    position[0],
                    position[1],
                    position[2],
                    rotation[0],
                    rotation[1],
                    rotation[2],
                    rotation[3],
                ]);
                if clear_velocity {
                    view.qvel.fill(0.0);
                }
            }
            PoseTarget::MocapBody(body) => {
                let body_id = data
                    .model()
                    .name_to_id(MjtObjBase::mjOBJ_BODY, &body)
                    .ok_or_else(|| format!("MuJoCo body {body:?} does not exist"))?;
                let mocap_id = usize::try_from(data.model().body_mocapid()[body_id])
                    .map_err(|_| format!("MuJoCo body {body:?} is not a mocap body"))?;
                data.mocap_pos_mut()[mocap_id] = position;
                data.mocap_quat_mut()[mocap_id] = rotation;
            }
        }

        data.forward();
        Ok(())
    }

    #[cfg(any(test, feature = "mcp"))]
    pub fn object_pose(&self, entity: Entity) -> Option<Transform> {
        let binding = self.objects.get(&entity)?;
        // Integration updates free joints immediately. The corresponding body
        // transforms are only recomputed at the start of the next tick.
        if let PoseTarget::FreeJoint(name) = &binding.pose_target {
            let joint = self.data.joint(name)?;
            let q = joint.view(&self.data).qpos;
            return Some(from_mujoco([q[0], q[1], q[2]], [q[3], q[4], q[5], q[6]]));
        }
        self.body_pose(&binding.root_body)
    }

    pub fn contains_object(&self, entity: Entity) -> bool {
        self.objects.contains_key(&entity)
    }

    pub fn ground_object(
        &mut self,
        entity: Entity,
        mut transform: Transform,
    ) -> Result<(), String> {
        self.set_object_pose(entity, transform)?;
        let minimum_z = self
            .minimum_object_z(entity)
            .ok_or_else(|| format!("physics object {entity:?} has no geometry"))?;
        transform.translation.y -= minimum_z as f32;
        self.set_object_pose(entity, transform)
    }

    fn minimum_object_z(&self, entity: Entity) -> Option<f64> {
        let binding = self.objects.get(&entity)?;
        let data = &self.data;
        let model = data.model();
        let root = model.name_to_id(MjtObjBase::mjOBJ_BODY, &binding.root_body)?;
        let parents = model.body_parentid();

        model
            .geom_bodyid()
            .iter()
            .enumerate()
            .filter_map(|(geom, &body)| {
                if model.geom_contype()[geom] == 0 && model.geom_conaffinity()[geom] == 0 {
                    return None;
                }
                let body = usize::try_from(body).ok()?;
                is_descendant(body, root, parents).then(|| {
                    let [cx, cy, cz, hx, hy, hz] = model.geom_aabb()[geom];
                    let [_, _, _, _, _, _, r20, r21, r22] = data.geom_xmat()[geom];
                    let center = data.geom_xpos()[geom][2] + r20 * cx + r21 * cy + r22 * cz;
                    center - r20.abs() * hx - r21.abs() * hy - r22.abs() * hz
                })
            })
            .filter(|height| height.is_finite())
            .reduce(f64::min)
    }

    #[cfg(any(test, feature = "mcp"))]
    fn body_pose(&self, name: &str) -> Option<Transform> {
        let data = &self.data;
        let body = data.body(name)?.view(data);
        Some(from_mujoco(
            [body.xpos[0], body.xpos[1], body.xpos[2]],
            [body.xquat[0], body.xquat[1], body.xquat[2], body.xquat[3]],
        ))
    }

    fn recompile(&mut self) -> Result<(), String> {
        // mj_recompile changes the C model in place, leaving mujoco-rs's cached
        // layout (used to validate joint and body views) out of date.
        let model = self.spec.get().0.compile().map_err(|error| {
            *self = Self::default();
            format!("MuJoCo model compilation failed: {error}. Restart the simulator.")
        })?;
        let mut data = MjData::new(Box::new(model));
        restore_state(&self.data, &mut data);
        data.forward();
        self.data = data;
        Ok(())
    }
}

// Entity-qualified names survive changes to the order and number of objects.
// K1 uses stateless motors, the goals use mocap and the ball has a free joint.
fn restore_state(old: &Data, new: &mut Data) {
    new.set_time(old.time());
    let model = old.model();
    for id in 0..model.jnt_type().len() {
        let Some(name) = model.id_to_name(MjtObjBase::mjOBJ_JOINT, id) else {
            continue;
        };
        let (Some(previous), Some(joint)) = (old.joint(name), new.joint(name)) else {
            continue;
        };
        let source = previous.view(old);
        let mut target = joint.view_mut(new);
        target.qpos.copy_from_slice(&source.qpos);
        target.qvel.copy_from_slice(&source.qvel);
        target
            .qacc_warmstart
            .copy_from_slice(&source.qacc_warmstart);
        target.qfrc_applied.copy_from_slice(&source.qfrc_applied);
    }
    for (id, &control) in old.ctrl().iter().enumerate() {
        if let Some(name) = model.id_to_name(MjtObjBase::mjOBJ_ACTUATOR, id)
            && let Some(index) = new.model().name_to_id(MjtObjBase::mjOBJ_ACTUATOR, name)
        {
            new.ctrl_mut()[index] = control;
        }
    }
    for (id, &mocap) in model.body_mocapid().iter().enumerate() {
        if let Ok(from) = usize::try_from(mocap)
            && let Some(name) = model.id_to_name(MjtObjBase::mjOBJ_BODY, id)
            && let Some(body) = new.model().name_to_id(MjtObjBase::mjOBJ_BODY, name)
            && let Ok(to) = usize::try_from(new.model().body_mocapid()[body])
        {
            new.mocap_pos_mut()[to] = old.mocap_pos()[from];
            new.mocap_quat_mut()[to] = old.mocap_quat()[from];
        }
    }
}

pub struct MujocoWorldPlugin;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, SystemSet)]
pub struct MujocoModelUpdateSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, SystemSet)]
pub struct MujocoPoseUpdateSet;

impl Plugin for MujocoWorldPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SharedPhysics>()
            .configure_sets(PreUpdate, MujocoModelUpdateSet)
            .add_systems(PreUpdate, update_objects.in_set(MujocoModelUpdateSet))
            .add_systems(Update, sync_bodies.in_set(MujocoPoseUpdateSet));
    }
}

fn update_objects(
    mut removed: RemovedComponents<MjcfObject>,
    objects: Query<(Entity, Ref<MjcfObject>, Option<&Transform>)>,
    physics: Res<SharedPhysics>,
) {
    let removed: Vec<_> = removed.read().collect();
    let changed: Vec<_> = objects
        .iter()
        .filter(|(_, object, _)| object.is_changed())
        .map(|(entity, object, transform)| {
            (
                entity,
                (*object).clone(),
                transform.copied().unwrap_or_default(),
                object.is_added(),
            )
        })
        .collect();
    if removed.is_empty() && changed.is_empty() {
        return;
    }
    physics.edit(move |world| {
        let mut modified = false;
        for entity in removed {
            modified |= world.remove_object(entity)?;
        }
        let mut poses_to_apply = Vec::new();
        for (entity, object, transform, added) in changed {
            if !added {
                world.remove_object(entity)?;
            }
            world.add_object(entity, &object)?;
            if added && !matches!(object.pose_target, PoseTarget::Fixed) {
                poses_to_apply.push((entity, transform, object.grounded));
            }
            modified = true;
        }
        if !modified {
            return Ok(());
        }
        world.recompile()?;
        world.generation += 1;
        for (entity, transform, grounded) in poses_to_apply {
            if grounded {
                world.ground_object(entity, transform)?;
            } else {
                world.set_object_pose(entity, transform)?;
            }
        }
        Ok(())
    });
}

fn sync_bodies(
    physics: Res<SharedPhysics>,
    mut bodies: Query<(&MujocoBody, &mut Transform, Option<&mut Visibility>)>,
) {
    let world = physics.view();
    for (body, mut transform, visibility) in &mut bodies {
        if let Some(pose) = world.body_pose(&body.name) {
            *transform = pose;
            if let Some(mut visibility) = visibility {
                *visibility = Visibility::Visible;
            }
        }
    }
}

fn new_spec() -> MjSpec {
    let mut spec = MjSpec::new();
    let world = spec.world_body_mut();
    world
        .add_geom()
        .with_name("ground")
        .with_type(MjtGeomBase::mjGEOM_PLANE)
        .with_size([0.0, 0.0, 0.01]);
    world
        .add_frame()
        .set_name("object_attachments")
        .expect("attachment frame name should be unique");
    spec
}

fn attach_mjcf(
    spec: &mut MjSpec,
    entity: Entity,
    mut child: MjSpec,
    root_body: &str,
) -> Result<(), String> {
    let body = child
        .body_mut(root_body)
        .ok_or_else(|| format!("MJCF root body {root_body:?} does not exist"))?;
    spec.frame_mut("object_attachments")
        .expect("attachment frame should exist")
        .attach_by_deep_copy(body, &qualified_name(entity, ""), "")
        .map_err(|error| error.to_string())
}

fn qualified_name(entity: Entity, name: &str) -> String {
    format!("object_{}_{name}", entity.to_bits())
}

fn is_descendant(mut body: usize, root: usize, parents: &[i32]) -> bool {
    for _ in 0..parents.len() {
        if body == root {
            return true;
        }
        let Ok(parent) = usize::try_from(parents[body]) else {
            return false;
        };
        if parent == body {
            return false;
        }
        body = parent;
    }
    false
}

pub(crate) fn from_mujoco(position: [f64; 3], rotation: [f64; 4]) -> Transform {
    let basis = Quat::from_rotation_x(-FRAC_PI_2);
    let rotation = Quat::from_xyzw(
        rotation[1] as f32,
        rotation[2] as f32,
        rotation[3] as f32,
        rotation[0] as f32,
    );

    Transform::from_translation(Vec3::new(
        position[0] as f32,
        position[2] as f32,
        -position[1] as f32,
    ))
    .with_rotation(basis * rotation * basis.inverse())
}

fn to_mujoco(transform: Transform) -> ([f64; 3], [f64; 4]) {
    let basis = Quat::from_rotation_x(-FRAC_PI_2);
    let rotation = (basis.inverse() * transform.rotation * basis).normalize();
    let position = transform.translation;

    (
        [position.x as f64, -position.z as f64, position.y as f64],
        [
            rotation.w as f64,
            rotation.x as f64,
            rotation.y as f64,
            rotation.z as f64,
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        parameters::default_ball_parameters,
        scene::{
            ball::ball_spec,
            goal::{GoalDimensions, goal_spec},
        },
    };
    use types::field_dimensions::FieldDimensions;

    const ROBOT_MJCF: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/k1_robot.xml");
    const BALL_RADIUS: f64 = 0.105;

    fn ball_object() -> MjcfObject {
        ball_with_radius(BALL_RADIUS)
    }

    fn ball_with_radius(radius: f64) -> MjcfObject {
        let parameters = default_ball_parameters();
        MjcfObject::from_factory(move || ball_spec(radius, &parameters), "ball")
            .with_free_joint("ball_free_joint")
    }

    #[test]
    fn k1_kick_limits_foot_penetration_and_transfers_speed() {
        let mut world = MujocoWorld::default();
        let mut entities = World::new();
        let ball = entities.spawn_empty().id();
        let robot = entities.spawn_empty().id();
        let k1 = MjcfObject::new(ROBOT_MJCF, "Trunk").with_free_joint("world_joint");
        world.add_object(ball, &ball_object()).unwrap();
        world.add_object(robot, &k1).unwrap();
        world.recompile().unwrap();

        // Start the right toe just behind the ball, clear of the turf. Swing the full
        // articulated leg using an initial hip velocity so the impact is reproducible.
        world
            .set_object_pose(robot, Transform::from_xyz(0.0, 0.6, 0.0))
            .unwrap();
        world
            .set_object_pose(ball, Transform::from_xyz(0.23, BALL_RADIUS as f32, 0.096))
            .unwrap();
        let data = world.data_mut();
        let hip = data
            .joint(&qualified_name(robot, "Right_Hip_Pitch"))
            .unwrap();
        hip.view_mut(data).qvel[0] = -6.0;
        let foot = qualified_name(robot, "right_foot_link");
        let foot = data
            .model()
            .name_to_id(MjtObjBase::mjOBJ_BODY, &foot)
            .unwrap() as i32;
        let sphere = data
            .model()
            .name_to_id(MjtObjBase::mjOBJ_BODY, &qualified_name(ball, "ball"))
            .unwrap() as i32;
        let mut depth = 0.0_f64;
        while data.time() < 0.1 {
            data.step();
            for contact in data.contact() {
                let bodies = contact
                    .geom
                    .map(|geom| data.model().geom_bodyid()[geom as usize]);
                if bodies.contains(&sphere) && bodies.contains(&foot) {
                    depth = depth.max(-contact.dist);
                }
            }
        }
        let joint = data
            .joint(&qualified_name(ball, "ball_free_joint"))
            .unwrap();
        let speed = joint.view(data).qvel[0];
        assert!(depth > 0.0 && depth < 0.015, "foot penetration {depth} m");
        assert!((2.5..3.5).contains(&speed), "ball speed {speed} m/s");
    }

    fn ball_on_pitch() -> MujocoWorld {
        let mut world = MujocoWorld::default();
        world
            .add_object(Entity::PLACEHOLDER, &ball_object())
            .unwrap();
        world.recompile().unwrap();
        world.data_mut().qpos_mut()[2] = BALL_RADIUS;
        world
    }

    #[test]
    fn object_pose_includes_the_last_integrated_tick() {
        let mut world = ball_on_pitch();
        world.data_mut().qvel_mut()[0] = 1.0;
        world.prepare_step(|_| Ok(())).unwrap();
        world.integrate();
        let x = world.data().qpos()[0] as f32;
        assert!(x > 0.0);
        let pose = world.object_pose(Entity::PLACEHOLDER).unwrap();
        assert_eq!(pose.translation.x, x);
    }

    #[test]
    fn ball_dropped_one_meter_rebounds_without_sinking_into_the_pitch() {
        let mut world = ball_on_pitch();
        let data = world.data_mut();
        data.qpos_mut()[2] += 1.0;
        let mut depth = 0.0_f64;
        let mut rebound = 0.0_f64;
        while data.time() < 1.0 {
            data.step();
            let clearance = data.qpos()[2] - BALL_RADIUS;
            depth = depth.max(-clearance);
            if depth > 0.0 {
                rebound = rebound.max(clearance);
            }
        }
        assert!(depth < 0.02, "ground penetration {depth} m");
        assert!((0.2..0.3).contains(&rebound), "rebound {rebound} m");
    }

    #[test]
    fn rolling_ball_slows_down_on_the_pitch() {
        let mut world = ball_on_pitch();
        let data = world.data_mut();
        // Pure rolling along +X, with matching angular velocity around +Y.
        data.qvel_mut()[0] = 3.0;
        data.qvel_mut()[4] = 3.0 / BALL_RADIUS;
        while data.time() < 2.0 {
            data.step();
        }
        let distance = data.qpos()[0];
        let speed = data.qvel()[0];
        assert!((4.3..4.8).contains(&distance), "rolled {distance} m in 2 s");
        assert!((1.5..1.9).contains(&speed), "speed {speed} m/s after 2 s");
    }

    #[test]
    fn invalid_model_pauses_the_scene_and_reports_the_compiler_error() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, MujocoWorldPlugin));
        app.world_mut().spawn(ball_with_radius(-1.0));
        app.update();
        let physics = app.world().resource::<SharedPhysics>();
        let error = physics.take_edit_error().unwrap();
        assert!(error.contains("MuJoCo model compilation failed"), "{error}");
        assert_eq!(physics.view().mode, SimulationMode::Paused);
        assert!(physics.lock().balls.is_empty());
    }

    fn goal_object() -> MjcfObject {
        let dimensions = GoalDimensions::from(&FieldDimensions::SPL_2025);
        MjcfObject::from_factory(move || goal_spec(dimensions), "goal").with_mocap_body("goal")
    }

    fn mesh_test_world(ids: &[Entity], shared: bool) -> MujocoWorld {
        let mut world = MujocoWorld::default();
        for &id in ids {
            let object = if shared {
                MjcfObject::from_shared_file(ROBOT_MJCF, "Trunk")
            } else {
                MjcfObject::from_factory(
                    || MjSpec::from_xml(ROBOT_MJCF).map_err(|e| e.to_string()),
                    "Trunk",
                )
            }
            .with_free_joint("world_joint");
            world.add_object(id, &object).unwrap();
        }
        world.recompile().unwrap();
        for (i, &id) in ids.iter().enumerate() {
            world
                .ground_object(id, Transform::from_xyz(i as f32, 0.0, 0.0))
                .unwrap();
        }
        world
    }

    #[test]
    fn shared_meshes_preserve_collision_dynamics_sensors_and_visibility() {
        use mujoco_rs::mujoco_c::mjtIntegrator;
        let mut entities = World::new();
        let ids: Vec<_> = (0..4).map(|_| entities.spawn_empty().id()).collect();
        let before = mesh_test_world(&ids, false);
        let after = mesh_test_world(&ids, true);
        let old = before.data().model().ffi();
        let new = after.data().model().ffi();
        assert_eq!(old.nbody, new.nbody);
        assert_eq!(old.ngeom, new.ngeom);
        assert_eq!(old.nmesh, new.nmesh * 4);
        assert!(new.nbvh < old.nbvh / 3);
        for integrator in [
            mjtIntegrator::mjINT_EULER,
            mjtIntegrator::mjINT_IMPLICIT,
            mjtIntegrator::mjINT_IMPLICITFAST,
            mjtIntegrator::mjINT_RK4,
        ] {
            let mut reference = before.data().clone();
            let mut candidate = after.data().clone();
            // These models are exclusively owned. The integrator changes no array sizes.
            unsafe {
                reference.model_mut().opt_mut().integrator = integrator as i32;
                candidate.model_mut().opt_mut().integrator = integrator as i32;
            }
            for tick in 0..100 {
                for (i, value) in reference.ctrl_mut().iter_mut().enumerate() {
                    *value = (tick as f64 * 0.05 + i as f64 * 0.1).sin() * 0.1;
                }
                candidate.ctrl_mut().copy_from_slice(reference.ctrl());
                reference.step();
                candidate.step();
                for (actual, expected) in candidate
                    .qpos()
                    .iter()
                    .chain(candidate.qvel())
                    .chain(candidate.sensordata())
                    .zip(
                        reference
                            .qpos()
                            .iter()
                            .chain(reference.qvel())
                            .chain(reference.sensordata()),
                    )
                {
                    assert!(
                        (actual - expected).abs() < 1e-10,
                        "{integrator:?} tick {tick}: {actual} != {expected}"
                    );
                }
            }
            for x in [-0.2, 0.0, 0.2, 1.0, 2.0, 3.0] {
                let query = |data: &mut Data| {
                    data.ray(&[x, -2.0, 0.5], &[0.0, 1.0, 0.0], None, true, None, None)
                };
                assert_eq!(query(&mut reference), query(&mut candidate));
            }
        }
    }

    #[test]
    fn shared_meshes_survive_owner_removal_and_reuse_on_addition() {
        let mut entities = World::new();
        let ids: Vec<_> = (0..4).map(|_| entities.spawn_empty().id()).collect();
        let mut world = mesh_test_world(&ids[..3], true);
        let meshes = world.data().model().ffi().nmesh;
        let pose = world.body_pose(&qualified_name(ids[1], "Trunk")).unwrap();
        world.remove_object(ids[0]).unwrap();
        world.recompile().unwrap();
        assert_eq!(world.data().model().ffi().nmesh, meshes);
        assert_eq!(
            world.body_pose(&qualified_name(ids[1], "Trunk")).unwrap(),
            pose
        );
        world
            .add_object(
                ids[3],
                &MjcfObject::from_shared_file(ROBOT_MJCF, "Trunk").with_free_joint("world_joint"),
            )
            .unwrap();
        world.recompile().unwrap();
        assert_eq!(world.data().model().ffi().nmesh, meshes);
        assert_eq!(
            world.body_pose(&qualified_name(ids[1], "Trunk")).unwrap(),
            pose
        );
    }

    #[test]
    fn sampled_step_matches_mujoco_integrators_and_capture_time() {
        use mujoco_rs::mujoco_c::mjtIntegrator;
        for integrator in [
            mjtIntegrator::mjINT_EULER,
            mjtIntegrator::mjINT_IMPLICIT,
            mjtIntegrator::mjINT_IMPLICITFAST,
            mjtIntegrator::mjINT_RK4,
        ] {
            let mut app = App::new();
            app.add_plugins((MinimalPlugins, MujocoWorldPlugin));
            app.world_mut().spawn((
                MjcfObject::new(ROBOT_MJCF, "Trunk")
                    .with_free_joint("world_joint")
                    .grounded(),
                Transform::default(),
            ));
            app.update();
            let mut world = app.world().resource::<SharedPhysics>().lock();
            // The model is exclusively owned; changing integrators does not resize data.
            unsafe {
                world.data_mut().model_mut().opt_mut().integrator = integrator as i32;
            }
            let mut reference = world.data().clone();
            for tick in 0..100 {
                let control = (tick as f64 * 0.05).sin() * 0.1;
                reference.ctrl_mut().fill(control);
                let capture_time = world.data().time();
                world
                    .prepare_step(|data| {
                        data.ctrl_mut().fill(control);
                        Ok(())
                    })
                    .unwrap();
                assert_eq!(world.data().time(), capture_time);
                let sensors = world.data().sensordata().to_vec();
                world.integrate();
                reference.step();
                assert_eq!(world.data().time(), reference.time());
                for (actual, expected) in world
                    .data()
                    .qpos()
                    .iter()
                    .chain(world.data().qvel())
                    .zip(reference.qpos().iter().chain(reference.qvel()))
                {
                    assert!(
                        (actual - expected).abs() < 1e-10,
                        "{integrator:?} tick {tick}: {actual} != {expected}"
                    );
                }
                // MuJoCo's ordinary step leaves sensors at its pre-integration state.
                // RK4 also evaluates intermediate sensors during its four stages.
                if integrator != mjtIntegrator::mjINT_RK4 {
                    for (index, (actual, expected)) in
                        sensors.iter().zip(reference.sensordata()).enumerate()
                    {
                        assert!(
                            (actual - expected).abs() < 1e-9,
                            "{integrator:?} tick {tick} sensor {index}: {actual} != {expected}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn coordinate_conversion_round_trips() {
        let input = Transform::from_xyz(1.0, 2.0, 3.0).with_rotation(Quat::from_euler(
            EulerRot::XYZ,
            0.2,
            -0.4,
            0.7,
        ));
        let (position, rotation) = to_mujoco(input);
        let output = from_mujoco(position, rotation);

        assert!(input.translation.abs_diff_eq(output.translation, 1e-6));
        assert!(input.rotation.abs_diff_eq(output.rotation, 1e-6));
    }

    #[test]
    fn objects_are_grounded_and_removed() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, MujocoWorldPlugin));

        let ball = app
            .world_mut()
            .spawn((ball_object().grounded(), Transform::from_xyz(1.0, 0.0, 2.0)))
            .id();
        let robot = app
            .world_mut()
            .spawn((
                MjcfObject::new(ROBOT_MJCF, "Trunk")
                    .with_free_joint("world_joint")
                    .grounded(),
                Transform::from_xyz(-1.0, 0.0, 0.0),
            ))
            .id();
        let goal = app
            .world_mut()
            .spawn((
                goal_object().grounded(),
                Transform::from_xyz(0.0, 0.0, -2.0),
            ))
            .id();
        app.update();

        let world = app.world().resource::<SharedPhysics>().lock();
        for object in [ball, robot, goal] {
            assert!(world.minimum_object_z(object).unwrap().abs() < 1e-6);
        }
        let ball_body = MujocoBody::new(ball, "ball");
        let ball_pose = world.body_pose(&ball_body.name).unwrap();
        assert!((ball_pose.translation.x - 1.0).abs() < 1e-6);
        assert!((ball_pose.translation.z - 2.0).abs() < 1e-6);

        drop(world);
        app.world_mut().despawn(ball);
        app.update();
        assert!(
            app.world()
                .resource::<SharedPhysics>()
                .lock()
                .body_pose(&ball_body.name)
                .is_none()
        );
    }

    #[test]
    fn nets_catch_shots_but_stay_invisible_to_rays() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, MujocoWorldPlugin));
        app.world_mut().spawn(goal_object().grounded());
        let start = Transform::from_xyz(1.0, 0.105, 0.0);
        let ball = app
            .world_mut()
            .spawn((ball_object().grounded(), start))
            .id();
        app.update();
        let mut world = app.world().resource::<SharedPhysics>().lock();
        let goal = GoalDimensions::from(&FieldDimensions::SPL_2025);
        let (depth, side) = (goal.depth as f32, goal.span() as f32 / 2.0);

        // Behind the goal, looking through the net between its supports.
        let (hit, _) =
            world
                .data_mut()
                .ray(&[-3.0, 0.35, 0.7], &[1.0, 0.0, 0.0], None, true, None, None);
        assert_eq!(hit, None);

        // A shot aimed at the inside edge of the post should deflect before the goal line.
        world.set_object_pose(ball, start).unwrap();
        world.data_mut().qvel_mut()[..3].copy_from_slice(&[-6.0, 4.5, 1.0]);
        for _ in 0..250 {
            world.data_mut().step();
            assert!(world.object_pose(ball).unwrap().translation.x > 0.0);
        }

        // Rolling, hard, lofted and diagonal shots, in MuJoCo coordinates.
        for velocity in [
            [-3.0, 0.0, 0.0],
            [-9.0, 0.0, 0.0],
            [-7.0, 0.0, 3.5],
            [-6.0, 3.0, 1.0],
            [-7.0, 1.0, 2.0],
            [-8.0, -1.0, 4.0],
            [-12.0, 0.5, 1.0],
        ] {
            world.set_object_pose(ball, start).unwrap();
            world.data_mut().qvel_mut()[..3].copy_from_slice(&velocity);
            for _ in 0..1500 {
                world.data_mut().step();
                let position = world.object_pose(ball).unwrap().translation;
                assert!(
                    position.x > -depth - 0.15 && position.z.abs() < side + 0.15,
                    "{velocity:?} went through the net at {position}"
                );
            }
            let position = world.object_pose(ball).unwrap().translation;
            assert!(
                position.x < 0.0,
                "{velocity:?} bounced back out to {position}"
            );
        }
    }

    fn update_while_physics_is_busy(app: &mut App) {
        let shared = app.world().resource::<SharedPhysics>().clone();
        let (locked, ready) = std::sync::mpsc::channel();
        let (updated, resume) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut world = shared.lock();
            locked.send(()).unwrap();
            // The timeout breaks a deadlock if the scene starts waiting for physics.
            resume
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("scene update blocked on physics");
            shared.apply_edits(&mut world);
            shared.publish_view_if_requested(&world);
        });
        ready.recv().unwrap();
        app.update();
        updated.send(()).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn scene_pose_update_does_not_wait_for_busy_physics() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, MujocoWorldPlugin));
        let ball = app.world_mut().spawn(ball_object()).id();
        let visual = app
            .world_mut()
            .spawn((MujocoBody::new(ball, "ball"), Transform::default()))
            .id();
        app.update();
        let previous = *app.world().get::<Transform>(visual).unwrap();
        update_while_physics_is_busy(&mut app);
        assert_eq!(*app.world().get::<Transform>(visual).unwrap(), previous);
    }

    #[test]
    fn pending_model_changes_survive_a_busy_frame() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, MujocoWorldPlugin));
        let old = app.world_mut().spawn(ball_object()).id();
        app.update();
        let shared = app.world().resource::<SharedPhysics>().clone();
        let previous = shared.view();
        let moved = Transform::from_xyz(1.0, 0.5, 2.0);
        let new = app.world_mut().spawn((ball_object(), moved)).id();
        app.world_mut().despawn(old);
        update_while_physics_is_busy(&mut app);
        let current = shared.view();
        assert!(current.object_pose(old).is_none());
        assert!(
            current
                .object_pose(new)
                .unwrap()
                .translation
                .distance(moved.translation)
                < 1e-6
        );
        assert!(previous.object_pose(old).is_some());
        assert!(previous.object_pose(new).is_none());
        assert!(shared.take_edit_error().is_none());
    }

    #[test]
    fn snapshot_motion_pose_matches_robot_observation() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, MujocoWorldPlugin));
        let robot = app
            .world_mut()
            .spawn((
                MjcfObject::from_shared_file(ROBOT_MJCF, "Trunk")
                    .with_free_joint("world_joint")
                    .grounded(),
                Transform::from_xyz(1.0, 0.0, 2.0).with_rotation(Quat::from_rotation_y(0.7)),
            ))
            .id();
        app.update();
        let physics = app.world().resource::<SharedPhysics>();
        let expected = {
            let mut world = physics.lock();
            let binding = crate::robot_io::RobotBinding::new(
                world.data(),
                &format!("object_{}_", robot.to_bits()),
            )
            .unwrap();
            binding.reset_joints(world.data_mut());
            world.forward();
            binding.observe(world.data())
        };
        let view = physics.view();
        let (ground, position) = view.motion_pose(robot).unwrap();
        assert_eq!(ground, expected.ground_to_world);
        assert_eq!(position.coords, expected.robot_to_world.translation.vector);
        assert_eq!(view.object_pose(robot), physics.lock().object_pose(robot));
    }

    #[test]
    fn structural_changes_preserve_existing_state() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, MujocoWorldPlugin));
        app.world().resource::<SharedPhysics>().lock().mode = SimulationMode::Paused;

        let ball = app.world_mut().spawn(ball_object()).id();
        let robot = app
            .world_mut()
            .spawn(MjcfObject::new(ROBOT_MJCF, "Trunk").with_free_joint("world_joint"))
            .id();
        let goal = app.world_mut().spawn(goal_object()).id();
        app.update();

        let ball_pose =
            Transform::from_xyz(1.2, 0.8, -2.3).with_rotation(Quat::from_rotation_y(0.4));
        let goal_pose =
            Transform::from_xyz(-1.5, 0.0, 2.0).with_rotation(Quat::from_rotation_y(-0.6));
        let ball_joint = qualified_name(ball, "ball_free_joint");
        let robot_joint = qualified_name(robot, "Left_Knee_Pitch");

        {
            let mut world = app.world().resource::<SharedPhysics>().lock();
            world.set_object_pose(ball, ball_pose).unwrap();
            world.set_object_pose(goal, goal_pose).unwrap();
            let data = world.data_mut();
            data.joint(&ball_joint)
                .unwrap()
                .view_mut(data)
                .qvel
                .copy_from_slice(&[0.1, -0.2, 0.3, -0.4, 0.5, -0.6]);
            let mut joint = data.joint(&robot_joint).unwrap().view_mut(data);
            joint.qpos[0] = 0.7;
            joint.qvel[0] = -0.8;
            let actuator = data
                .model()
                .name_to_id(MjtObjBase::mjOBJ_ACTUATOR, &robot_joint)
                .unwrap();
            data.ctrl_mut()[actuator] = 3.25;
            data.set_time(12.5);
            data.forward();
        }

        let expected = state(&app, ball, robot, goal);
        let added = app.world_mut().spawn(ball_object()).id();
        app.update();
        {
            let world = app.world().resource::<SharedPhysics>().lock();
            let model = world.data().model();
            assert!(
                **model.layout() == mujoco_rs::prelude::MjModelLayout::from(model),
                "stale layout after adding a ball"
            );
        }
        assert_state_eq(&expected, &state(&app, ball, robot, goal));

        app.world_mut().despawn(added);
        app.update();
        assert_state_eq(&expected, &state(&app, ball, robot, goal));
    }

    struct State {
        ball_qpos: Vec<f64>,
        ball_qvel: Vec<f64>,
        robot_qpos: Vec<f64>,
        robot_qvel: Vec<f64>,
        robot_ctrl: f64,
        goal_pose: Transform,
        time: f64,
    }

    fn state(app: &App, ball: Entity, robot: Entity, goal: Entity) -> State {
        let world = app.world().resource::<SharedPhysics>().lock();
        let data = world.data();
        let ball_joint = data
            .joint(&qualified_name(ball, "ball_free_joint"))
            .unwrap()
            .view(data);
        let robot_name = qualified_name(robot, "Left_Knee_Pitch");
        let robot_joint = data.joint(&robot_name).unwrap().view(data);
        let actuator = data
            .model()
            .name_to_id(MjtObjBase::mjOBJ_ACTUATOR, &robot_name)
            .unwrap();

        State {
            ball_qpos: ball_joint.qpos.to_vec(),
            ball_qvel: ball_joint.qvel.to_vec(),
            robot_qpos: robot_joint.qpos.to_vec(),
            robot_qvel: robot_joint.qvel.to_vec(),
            robot_ctrl: data.ctrl()[actuator],
            goal_pose: world.object_pose(goal).unwrap(),
            time: data.time(),
        }
    }

    fn assert_state_eq(expected: &State, actual: &State) {
        assert_eq!(expected.ball_qpos, actual.ball_qpos);
        assert_eq!(expected.ball_qvel, actual.ball_qvel);
        assert_eq!(expected.robot_qpos, actual.robot_qpos);
        assert_eq!(expected.robot_qvel, actual.robot_qvel);
        assert_eq!(expected.robot_ctrl, actual.robot_ctrl);
        assert!(
            expected
                .goal_pose
                .translation
                .abs_diff_eq(actual.goal_pose.translation, 1e-12)
        );
        assert!(
            expected
                .goal_pose
                .rotation
                .abs_diff_eq(actual.goal_pose.rotation, 1e-12)
        );
        assert_eq!(expected.time, actual.time);
    }
}
