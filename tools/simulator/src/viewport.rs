//! The operator's view of the match: labels, camera and direct manipulation of the scene.
use bevy::{
    camera::primitives::Aabb,
    ecs::system::SystemState,
    input::mouse::AccumulatedMouseMotion,
    picking::mesh_picking::ray_cast::{MeshRayCast, MeshRayCastSettings},
    prelude::*,
    transform::helper::TransformHelper,
    window::{CursorGrabMode, CursorOptions, PrimaryWindow},
};
use bevy_egui::egui::{self, Color32, Key, Pos2, Rect, Stroke, Ui};

pub use crate::camera::View;
use crate::{
    RobotId, TeamId,
    bevy_mujoco::{SharedPhysics, SimulationMode},
    camera::Orbit,
    scene::{ball::Ball, goal::Goal, object::ObjectPart, robot::RobotHead},
    simulation::ControlledRobot,
    theme,
};

#[derive(Default)]
pub struct Viewport {
    /// The last frame in which the mouse was captured to fly.
    captured: Option<u64>,
    selected: Option<Entity>,
    warp_position: Option<Pos2>,
    drag: Option<Drag>,
    /// Where the camera is and where it is heading. None until the scene has a camera.
    orbit: Option<(Orbit, Orbit)>,
    /// The preset in use. It tracks the player and the panel's size until the operator moves
    /// the camera by hand.
    view: Option<View>,
    /// The pointer grabbed the view instead of an object.
    grabbed: bool,
    /// Player labels painted last frame; clicking one selects that robot.
    labels: Vec<(Rect, RobotId)>,
    clicked_robot: Option<RobotId>,
}
/// The window's cursor is hidden and grabbed for a flying viewport.
#[derive(Resource)]
pub(crate) struct CursorHold {
    /// [`Viewport::input`] ran since [`release_cursor`] last checked.
    renewed: bool,
}
// Winit cannot lock the cursor on X11 or Windows. Confine and recenter there;
// use native relative-pointer locking on Wayland and macOS.
fn needs_cursor_warp() -> bool {
    cfg!(target_os = "windows")
        || (cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_none())
}
fn grab_cursor(cursor: &mut CursorOptions, grab: bool) {
    cursor.visible = !grab;
    cursor.grab_mode = if !grab {
        CursorGrabMode::None
    } else if needs_cursor_warp() {
        CursorGrabMode::Confined
    } else {
        CursorGrabMode::Locked
    };
}
/// bevy_egui ignores egui's viewport commands, so change the window itself.
fn hold_cursor(world: &mut World, hold: bool) {
    let held = world.contains_resource::<CursorHold>();
    if hold {
        world.insert_resource(CursorHold { renewed: true });
    } else {
        world.remove_resource::<CursorHold>();
    }
    if held != hold
        && let Ok(mut cursor) = world
            .query_filtered::<&mut CursorOptions, With<PrimaryWindow>>()
            .single_mut(world)
    {
        grab_cursor(&mut cursor, hold);
    }
}
/// The viewport may disappear while the mouse is captured, for example after a failure or with
/// the match. Release the cursor once [`Viewport::input`] no longer runs. Belongs into [`Last`].
pub(crate) fn release_cursor(
    mut commands: Commands,
    hold: Option<ResMut<CursorHold>>,
    mut cursors: Query<&mut CursorOptions, With<PrimaryWindow>>,
) {
    if let Some(mut hold) = hold
        && !std::mem::take(&mut hold.renewed)
    {
        commands.remove_resource::<CursorHold>();
        if let Ok(mut cursor) = cursors.single_mut() {
            grab_cursor(&mut cursor, false);
        }
    }
}
struct Drag {
    entity: Entity,
    geometry: DragGeometry,
    resume: SimulationMode,
}
#[derive(Clone, Copy)]
enum Handle {
    Translate(Vec3),
    Rotate(Vec3),
    Ball,
}
struct DragGeometry {
    pose: Transform,
    handle: Handle,
    normal: Vec3,
    grab: Vec3,
}
impl DragGeometry {
    fn new(pose: Transform, handle: Handle, ray: Ray3d) -> Option<Self> {
        let normal = match handle {
            Handle::Translate(axis) => {
                (*ray.direction - axis * ray.direction.dot(axis)).try_normalize()?
            }
            Handle::Rotate(axis) => axis,
            Handle::Ball => Vec3::Y,
        };
        let grab = plane_hit(ray, pose.translation, normal)?;
        Some(Self {
            pose,
            handle,
            normal,
            grab,
        })
    }
    fn pose(&self, ray: Ray3d) -> Option<Transform> {
        let hit = plane_hit(ray, self.pose.translation, self.normal)?;
        let mut pose = self.pose;
        match self.handle {
            Handle::Translate(axis) => pose.translation += axis * (hit - self.grab).dot(axis),
            Handle::Ball => pose.translation += hit - self.grab,
            Handle::Rotate(axis) => {
                let from = (self.grab - pose.translation).try_normalize()?;
                let to = (hit - pose.translation).try_normalize()?;
                let angle = axis.dot(from.cross(to)).atan2(from.dot(to));
                pose.rotation = Quat::from_axis_angle(axis, angle) * pose.rotation;
            }
        }
        Some(pose)
    }
}
fn pointer_motion(events: &[egui::Event], warp: Option<Pos2>) -> egui::Vec2 {
    let Some(warp) = warp else {
        return egui::Vec2::ZERO;
    };
    let mut previous = warp;
    let mut delta = egui::Vec2::ZERO;
    for event in events {
        if let egui::Event::PointerMoved(position) = event {
            // Native windows round egui coordinates to pixels.
            if position.distance(warp) > 1.0 {
                delta += *position - previous;
            }
            previous = *position;
        }
    }
    delta
}

fn plane_hit(ray: Ray3d, point: Vec3, normal: Vec3) -> Option<Vec3> {
    let denominator = ray.direction.dot(normal);
    if denominator.abs() < 1e-5 {
        return None;
    }
    let distance = (point - ray.origin).dot(normal) / denominator;
    (distance >= 0.0).then(|| ray.get_point(distance))
}

impl Viewport {
    pub fn captured(&self) -> bool {
        self.captured.is_some()
    }
    /// Fly with the mouse. The next [`Self::input`] grabs or releases the cursor.
    pub fn capture(&mut self, context: &egui::Context, capture: bool) {
        self.warp_position = None;
        self.captured = capture.then(|| context.cumulative_frame_nr());
    }
    pub fn show(&mut self, view: View) {
        self.view = Some(view);
    }

    /// Orbit with a drag, move with Shift or the middle button, zoom with the wheel.
    fn drive_camera(&mut self, ui: &Ui, rect: Rect, world: &mut World, player: Option<RobotId>) {
        let hovered = ui.rect_contains_pointer(rect);
        let Ok((camera, projection)) = world
            .query_filtered::<(&Transform, &Projection), With<Camera3d>>()
            .single(world)
            .map(|(camera, projection)| (*camera, projection.clone()))
        else {
            return;
        };
        let Projection::Perspective(projection) = projection else {
            return;
        };
        let first = self.orbit.is_none();
        if first {
            self.view = Some(View::Broadcast);
        }
        let (mut current, mut goal) = self.orbit.unwrap_or_else(|| {
            let orbit = Orbit::looking_from(&camera);
            (orbit, orbit)
        });

        if let Some(view) = self.view {
            let team = world.resource::<crate::team::Team>();
            let id = player.unwrap_or(RobotId::FIRST);
            let side = if team.away(id.team) { 1.0 } else { -1.0 };
            let pose = team
                .members()
                .iter()
                .find(|member| member.id == id)
                .and_then(|member| member.entity)
                .and_then(|entity| world.resource::<SharedPhysics>().view().object_pose(entity));
            let field = &team.configuration().field;
            let aspect = rect.width() / rect.height();
            goal = Orbit::preset(view, field, projection.fov, aspect, pose, side);
        }

        let (drag, scroll, pinch, pan, pointer) = ui.input(|input| {
            let pointer = &input.pointer;
            let middle = pointer.middle_down();
            let held = pointer.primary_down() || pointer.secondary_down() || middle;
            if !held || self.drag.is_some() {
                self.grabbed = false;
            } else if hovered && pointer.any_pressed() {
                self.grabbed = true;
            }
            let drag = if self.grabbed {
                pointer.delta()
            } else {
                egui::Vec2::ZERO
            };
            (
                Vec2::new(drag.x, drag.y),
                if hovered {
                    input.smooth_scroll_delta().y
                } else {
                    0.0
                },
                if hovered { input.zoom_delta() } else { 1.0 },
                middle || input.modifiers.shift,
                pointer.hover_pos(),
            )
        });
        let zoom = (-scroll * 0.0022).exp() / pinch;
        if drag != Vec2::ZERO || (zoom - 1.0).abs() > 1e-4 {
            self.view = None;
            if drag == Vec2::ZERO {
                let view = CameraView::from_parts(goal.transform(), rect, projection.fov);
                let ground = pointer
                    .and_then(|pointer| {
                        plane_hit(view.ray(pointer), Vec3::Y * goal.target.y, Vec3::Y)
                    })
                    .filter(|hit| hit.distance(goal.target) < goal.distance);
                goal.zoom(zoom, ground);
            } else if pan {
                goal.pan(drag / rect.height(), projection.fov);
            } else {
                goal.rotate(drag);
            }
        }
        // Presets glide; the hand gets an immediate but still smooth response.
        let rate = if self.view.is_some() { 6.0 } else { 24.0 };
        let elapsed = ui.input(|input| input.stable_dt).min(0.05);
        current.approach(
            &goal,
            if first {
                1.0
            } else {
                1.0 - (-elapsed * rate).exp()
            },
        );
        self.orbit = Some((current, goal));
        if let Ok(mut camera) = world
            .query_filtered::<&mut Transform, With<Camera3d>>()
            .single_mut(world)
        {
            *camera = current.transform();
        }
    }

    pub fn input(&mut self, ui: &mut Ui, rect: Rect, world: &mut World, player: Option<RobotId>) {
        let frame = ui.ctx().cumulative_frame_nr();
        // Do not resume flying when the viewport was gone in between.
        self.captured = self
            .captured
            .filter(|last| last + 1 >= frame)
            .map(|_| frame);
        let hovered = ui.rect_contains_pointer(rect);
        let (toggle, escape, focused) =
            ui.input(|i| (i.key_pressed(Key::M), i.key_pressed(Key::Escape), i.focused));
        if self.captured.is_some() && (escape || !focused || toggle) {
            self.capture(ui.ctx(), false);
        } else if hovered && toggle && !ui.ctx().text_edit_focused() {
            self.capture(ui.ctx(), true);
        }
        hold_cursor(world, self.captured.is_some());
        if self.captured.is_some() {
            if needs_cursor_warp()
                && let Ok(mut window) = world
                    .query_filtered::<&mut Window, With<PrimaryWindow>>()
                    .single_mut(world)
            {
                let center = rect.center() * ui.ctx().zoom_factor();
                window.set_cursor_position(Some(Vec2::new(center.x, center.y)));
            }
            self.finish_drag(world);
            // bevy_egui does not forward relative motion. Like events, it only counts in the
            // first pass of a frame.
            let motion = if ui.ctx().current_pass_index() == 0 {
                world.resource::<AccumulatedMouseMotion>().delta
            } else {
                Vec2::ZERO
            };
            let mut cameras = world.query_filtered::<&mut Transform, With<Camera3d>>();
            if let Ok(mut camera) = cameras.single_mut(world) {
                ui.input(|i| {
                    let delta = if needs_cursor_warp() {
                        // X11 also reports cursor warps as motion. Use screen positions
                        // and discard our own recenter event, otherwise the camera spins.
                        pointer_motion(&i.events, self.warp_position)
                    } else {
                        egui::vec2(motion.x, motion.y)
                    };
                    let (yaw, pitch, _) = camera.rotation.to_euler(EulerRot::YXZ);
                    camera.rotation = Quat::from_euler(
                        EulerRot::YXZ,
                        yaw - delta.x * 0.003,
                        (pitch - delta.y * 0.003).clamp(-1.54, 1.54),
                        0.0,
                    );
                    let key = |key| f32::from(i.key_down(key));
                    let local =
                        Vec3::new(key(Key::D) - key(Key::A), 0.0, key(Key::S) - key(Key::W));
                    let direction = camera.rotation * local + Vec3::Y * (key(Key::E) - key(Key::Q));
                    camera.translation += direction.normalize_or_zero()
                        * i.stable_dt.min(0.05)
                        * if i.modifiers.shift { 10.0 } else { 3.0 };
                    camera.translation.y = camera.translation.y.max(0.1);
                });
                // Continue from here after landing.
                let orbit = Orbit::looking_from(&camera);
                self.orbit = Some((orbit, orbit));
                self.view = None;
            }
            self.warp_position = Some(rect.center());
            return;
        }
        if !ui.input(|i| i.pointer.primary_down()) || !focused {
            self.finish_drag(world);
        }
        self.edit(ui, rect, world, hovered);
        self.drive_camera(ui, rect, world, player);
    }

    /// Select, drag and delete objects.
    fn edit(&mut self, ui: &Ui, rect: Rect, world: &mut World, hovered: bool) {
        let Some(view) = CameraView::new(world, rect) else {
            return;
        };
        let Some(pointer) = ui.input(|i| i.pointer.interact_pos()) else {
            return;
        };
        let ray = view.ray(pointer);
        if hovered && ui.input(|i| i.pointer.primary_pressed()) {
            let label = self
                .labels
                .iter()
                .rev()
                .find(|(label, _)| label.contains(pointer))
                .map(|(_, id)| *id);
            let handle = self.selected.and_then(|entity| {
                world.get::<ControlledRobot>(entity)?;
                let pose = world
                    .resource::<SharedPhysics>()
                    .view()
                    .object_pose(entity)?;
                gizmo(&view, pose)
                    .into_iter()
                    .filter_map(|(handle, points, _)| {
                        let distance = points
                            .windows(2)
                            .map(|line| segment_distance(pointer, line[0], line[1]))
                            .fold(f32::INFINITY, f32::min);
                        (distance < 8.0).then_some((distance, handle))
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(_, handle)| handle)
            });
            if label.is_some() {
                self.clicked_robot = label;
            } else if let Some(handle) = handle {
                self.start_drag(world, self.selected.unwrap(), handle, ray);
            } else if let Some(entity) =
                pick(world, ray).or_else(|| ball_near(world, &view, pointer))
            {
                self.selected = Some(entity);
                if world.get::<Ball>(entity).is_some() {
                    self.start_drag(world, entity, Handle::Ball, ray);
                } else {
                    self.clicked_robot = world
                        .resource::<crate::team::Team>()
                        .members()
                        .iter()
                        .find(|member| member.entity == Some(entity))
                        .map(|member| member.id);
                }
            }
        } else if hovered && self.grabbed && ui.input(|i| i.pointer.primary_clicked()) {
            // A click that hit nothing, unlike a drag, clears the selection.
            if pick(world, ray).is_none() {
                self.selected = None;
            }
        }
        if let Some(drag) = &self.drag
            && let Some(pose) = drag.geometry.pose(ray)
        {
            let entity = drag.entity;
            world.resource::<SharedPhysics>().edit(move |physics| {
                if physics.contains_object(entity) {
                    physics.set_object_pose(entity, pose)?;
                }
                Ok(())
            });
        }
        if hovered
            && !ui.ctx().text_edit_focused()
            && ui.input(|i| i.key_pressed(Key::Delete))
            && let Some(entity) = self.selected
            && world.get::<Ball>(entity).is_some()
            && world.resource::<crate::team::Team>().referee().is_none()
        {
            self.finish_drag(world);
            world.despawn(entity);
            self.selected = None;
        }
    }
    fn start_drag(&mut self, world: &World, entity: Entity, handle: Handle, ray: Ray3d) {
        let physics = world.resource::<SharedPhysics>().view();
        if let Some(pose) = physics.object_pose(entity)
            && let Some(geometry) = DragGeometry::new(pose, handle, ray)
        {
            self.drag = Some(Drag {
                entity,
                geometry,
                resume: physics.mode,
            });
            world
                .resource::<SharedPhysics>()
                .set_mode(SimulationMode::Paused);
        }
    }
    fn finish_drag(&mut self, world: &World) {
        if let Some(drag) = self.drag.take() {
            world.resource::<SharedPhysics>().set_mode(drag.resume);
        }
    }
    /// A robot clicked in the scene.
    pub fn take_selection(&mut self) -> Option<RobotId> {
        self.clicked_robot.take()
    }
    pub fn paint(&mut self, ui: &Ui, rect: Rect, world: &mut World, selected: Option<RobotId>) {
        self.paint_scene(ui, rect, world, selected);
        if self.captured.is_some() {
            capture_legend(ui, rect);
        }
    }
    fn paint_scene(&mut self, ui: &Ui, rect: Rect, world: &mut World, selected: Option<RobotId>) {
        self.labels.clear();
        if let Some(view) = CameraView::new(world, rect) {
            let goals = current_transforms::<Goal>(world);
            let heads = current_transforms::<RobotHead>(world);
            let mut head_parts = world.query::<(&ObjectPart, &Aabb)>();
            let team = world.resource::<crate::team::Team>();
            let members = team.members();
            let hulks_away = team.away(TeamId::Hulks);
            let field = &team.configuration().field;
            let dimensions = field.dimensions;
            let post_radius = dimensions.goal_post_diameter / 2.0;
            let half_width = dimensions.goal_inner_width / 2.0 + dimensions.goal_post_diameter;
            let goal_bounds = Aabb::from_min_max(
                Vec3::new(-dimensions.goal_depth - post_radius, 0.0, -half_width),
                Vec3::new(post_radius, field.goal_height + post_radius, half_width),
            );
            let painter = ui.painter().with_clip_rect(view.rect);
            for (_, transform) in goals {
                let Some(goal) = view.project_bounds(&goal_bounds, &transform) else {
                    continue;
                };
                let defending = if (transform.translation().x > 0.0) == hulks_away {
                    TeamId::Hulks
                } else {
                    TeamId::Opponents
                };
                let color = members
                    .iter()
                    .find(|member| member.id.team == defending)
                    .map_or_else(|| theme::team_color(defending), theme::jersey_color);
                let name = crate::autoref::name(defending).to_uppercase();
                let font = theme::display(15.0);
                let width = painter
                    .layout_no_wrap(name.clone(), font.clone(), Color32::WHITE)
                    .size()
                    .x
                    + 14.0;
                let position = egui::pos2(goal.center().x, goal.top() - 16.0);
                let rect = Rect::from_center_size(position, egui::vec2(width, 20.0));
                painter.rect_filled(rect, 5.0, color.gamma_multiply(0.9));
                painter.text(
                    position,
                    egui::Align2::CENTER_CENTER,
                    name,
                    font,
                    theme::on_color(color),
                );
            }
            let label_size = egui::vec2(26.0, 24.0);
            for (head, transform) in heads {
                let Ok((part, bounds)) = head_parts.get(world, head) else {
                    continue;
                };
                let Some(member) = members.iter().find(|member| member.entity == Some(part.0))
                else {
                    continue;
                };
                if let Some(head) = view.project_bounds(bounds, &transform) {
                    // Keep a four-point gap below the selection rim, regardless of
                    // camera distance, viewing angle, or the robot's head pose.
                    let clearance = 4.0
                        + if Some(member.id) == selected {
                            5.0
                        } else {
                            0.0
                        };
                    let position =
                        egui::pos2(head.center().x, head.top() - clearance - label_size.y / 2.0);
                    let color = theme::jersey_color(member);
                    let rect = Rect::from_center_size(position, label_size);
                    let painter = ui
                        .painter()
                        .with_clip_rect(rect.intersect(view.rect).expand(5.0));
                    if Some(member.id) == selected {
                        painter.rect_stroke(
                            rect.expand(3.0),
                            7.0,
                            Stroke::new(2.0, theme::CHALK),
                            egui::StrokeKind::Outside,
                        );
                    }
                    let visible = rect.intersect(view.rect);
                    if visible.is_positive() && self.captured.is_none() {
                        self.labels.push((visible, member.id));
                        ui.interact(visible, ui.id().with(member.id), egui::Sense::hover())
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(format!("Select {}", crate::robot_namespace(member.id)));
                    }
                    theme::jersey_badge(&painter, rect, color, &member.id.number.to_string());
                    if let Some(led) = member.io.led_color() {
                        let bar = Rect::from_center_size(
                            egui::pos2(rect.center().x, rect.bottom()),
                            egui::vec2(rect.width() - 8.0, 4.0),
                        );
                        painter.rect_filled(bar.expand(1.0), 3.0, theme::INK);
                        painter.rect_filled(bar, 2.0, Color32::from_rgb(led.r, led.g, led.b));
                    }
                }
            }
        }
        let Some(entity) = self.selected else {
            return;
        };
        let Some(view) = CameraView::new(world, rect) else {
            return;
        };
        let Some(pose) = world.resource::<SharedPhysics>().view().object_pose(entity) else {
            return;
        };
        let painter = ui.painter().with_clip_rect(rect);
        if world.get::<ControlledRobot>(entity).is_some() {
            for (_, points, color) in gizmo(&view, pose) {
                painter.add(egui::Shape::line(points, Stroke::new(3.0, color)));
            }
        } else if let Some(center) = view.project(pose.translation) {
            let radius = world
                .resource::<crate::team::Team>()
                .configuration()
                .field
                .dimensions
                .ball_radius;
            let edge = view.project(pose.translation + view.pose.right() * radius);
            if let Some(edge) = edge {
                painter.circle_stroke(
                    center,
                    center.distance(edge) + 3.0,
                    Stroke::new(2.0, theme::AMBER),
                );
            }
        }
    }
}
/// Shortcut legend while the mouse is captured and the cursor is hidden.
fn capture_legend(ui: &Ui, rect: Rect) {
    egui::Area::new(ui.id().with("capture_legend"))
        .pivot(egui::Align2::CENTER_BOTTOM)
        .fixed_pos(rect.center_bottom() - egui::vec2(0.0, 12.0))
        .constrain_to(rect)
        .interactable(false)
        .show(ui.ctx(), |ui| {
            theme::glass().show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (index, (keys, action)) in [
                        (&["W", "A", "S", "D"][..], "move"),
                        (&["Q", "E"], "down and up"),
                        (&["Shift"], "faster"),
                        (&["M", "Esc"], "release"),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        if index > 0 {
                            ui.add_space(10.0);
                        }
                        ui.spacing_mut().item_spacing.x = 3.0;
                        for key in keys {
                            theme::keycap(ui, key);
                        }
                        ui.add_space(2.0);
                        ui.label(action);
                    }
                });
            });
        });
}
struct CameraView {
    pose: Transform,
    rect: Rect,
    scale: f32,
}
impl CameraView {
    fn new(world: &mut World, rect: Rect) -> Option<Self> {
        let (pose, projection) = world
            .query_filtered::<(&Transform, &Projection), With<Camera3d>>()
            .single(world)
            .ok()?;
        let Projection::Perspective(projection) = projection else {
            return None;
        };
        Some(Self::from_parts(*pose, rect, projection.fov))
    }
    fn from_parts(pose: Transform, rect: Rect, fov: f32) -> Self {
        Self {
            pose,
            rect,
            scale: (fov / 2.0).tan(),
        }
    }
    fn ray(&self, point: Pos2) -> Ray3d {
        let x = (point.x - self.rect.center().x) * 2.0 / self.rect.height() * self.scale;
        let y = (self.rect.center().y - point.y) * 2.0 / self.rect.height() * self.scale;
        Ray3d::new(
            self.pose.translation,
            Dir3::new(self.pose.rotation * Vec3::new(x, y, -1.0)).unwrap(),
        )
    }
    fn project_bounds(&self, bounds: &Aabb, transform: &GlobalTransform) -> Option<Rect> {
        let mut rect = Rect::NOTHING;
        let min = bounds.min();
        let max = bounds.max();
        for x in [min.x, max.x] {
            for y in [min.y, max.y] {
                for z in [min.z, max.z] {
                    let point = transform.transform_point(Vec3::new(x, y, z));
                    rect.extend_with(self.project(point)?);
                }
            }
        }
        Some(rect)
    }
    fn project(&self, point: Vec3) -> Option<Pos2> {
        let local = self.pose.rotation.inverse() * (point - self.pose.translation);
        if local.z >= -0.01 {
            return None;
        }
        let scale = self.rect.height() / (-2.0 * local.z * self.scale);
        Some(self.rect.center() + egui::vec2(local.x, -local.y) * scale)
    }
}
/// Where objects are in this frame. The interface runs before their [`GlobalTransform`] follows,
/// which would leave labels one frame behind.
fn current_transforms<T: Component>(world: &mut World) -> Vec<(Entity, GlobalTransform)> {
    let mut state = SystemState::<(Query<Entity, With<T>>, TransformHelper)>::new(world);
    let Ok((entities, helper)) = state.get(world) else {
        return Vec::new();
    };
    entities
        .iter()
        .filter_map(|entity| Some((entity, helper.compute_global_transform(entity).ok()?)))
        .collect()
}
fn pick(world: &mut World, ray: Ray3d) -> Option<Entity> {
    let owners: std::collections::HashMap<_, _> = world
        .query::<(Entity, Option<&ObjectPart>, Has<Ball>)>()
        .iter(world)
        .filter_map(|(entity, part, ball)| {
            part.filter(|part| world.get::<ControlledRobot>(part.0).is_some())
                .map(|part| (entity, part.0))
                .or_else(|| ball.then_some((entity, entity)))
        })
        .collect();
    let mut state = SystemState::<MeshRayCast>::new(world);
    let mut raycast = state.get_mut(world).ok()?;
    let filter = |entity| owners.contains_key(&entity);
    let settings = MeshRayCastSettings::default().with_filter(&filter);
    raycast
        .cast_ray(ray, &settings)
        .first()
        .and_then(|(entity, _)| owners.get(entity).copied())
}
/// Balls look tiny from afar, so grabbing one tolerates a near miss.
fn ball_near(world: &mut World, view: &CameraView, pointer: Pos2) -> Option<Entity> {
    world
        .query_filtered::<(Entity, &GlobalTransform), With<Ball>>()
        .iter(world)
        .filter_map(|(entity, ball)| {
            let distance = view.project(ball.translation())?.distance(pointer);
            (distance < 18.0).then_some((entity, distance))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(entity, _)| entity)
}
fn gizmo(view: &CameraView, pose: Transform) -> Vec<(Handle, Vec<Pos2>, Color32)> {
    let mut handles = Vec::new();
    for (axis, color) in [
        (Vec3::X, Color32::from_rgb(255, 104, 92)),
        (Vec3::Y, Color32::from_rgb(120, 224, 130)),
        (Vec3::Z, Color32::from_rgb(98, 168, 255)),
    ] {
        if let (Some(start), Some(end)) = (
            view.project(pose.translation),
            view.project(pose.translation + axis * 0.8),
        ) {
            let direction = (end - start).normalized();
            let side = egui::vec2(-direction.y, direction.x);
            handles.push((
                Handle::Translate(axis),
                vec![
                    start,
                    end,
                    end - direction * 10.0 + side * 5.0,
                    end,
                    end - direction * 10.0 - side * 5.0,
                ],
                color,
            ));
        }
        let tangent = if axis == Vec3::Y { Vec3::X } else { Vec3::Y };
        let bitangent = axis.cross(tangent);
        let points: Option<Vec<_>> = (0..=64)
            .map(|i| {
                let angle = i as f32 * std::f32::consts::TAU / 64.0;
                view.project(
                    pose.translation + (tangent * angle.cos() + bitangent * angle.sin()) * 0.58,
                )
            })
            .collect();
        if let Some(points) = points {
            handles.push((Handle::Rotate(axis), points, color));
        }
    }
    handles
}
fn segment_distance(point: Pos2, a: Pos2, b: Pos2) -> f32 {
    let line = b - a;
    let t = ((point - a).dot(line) / line.length_sq().max(1e-6)).clamp(0.0, 1.0);
    point.distance(a + t * line)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ray(origin: Vec3, target: Vec3) -> Ray3d {
        Ray3d::new(origin, Dir3::new(target - origin).unwrap())
    }
    #[test]
    fn cursor_recentering_does_not_rotate_the_camera() {
        let center = egui::pos2(400.03125, 300.03125);
        let rounded = egui::pos2(400.0, 300.0);
        assert_eq!(
            pointer_motion(
                &[
                    egui::Event::PointerMoved(rounded),
                    egui::Event::PointerMoved(egui::pos2(430.0, 301.0)),
                    egui::Event::PointerMoved(rounded),
                ],
                Some(center)
            ),
            egui::vec2(30.0, 1.0)
        );
        let center = rounded;
        let events = [
            egui::Event::PointerMoved(center),
            egui::Event::PointerMoved(center + egui::vec2(10.0, -5.0)),
            egui::Event::PointerMoved(center),
        ];
        assert_eq!(
            pointer_motion(&events, Some(center)),
            egui::vec2(10.0, -5.0)
        );
        assert_eq!(
            pointer_motion(&[egui::Event::PointerMoved(center)], Some(center)),
            egui::Vec2::ZERO
        );
    }
    #[test]
    fn cursor_is_held_only_while_flying() {
        let mut world = World::new();
        world.init_resource::<AccumulatedMouseMotion>();
        let window = world.spawn((Window::default(), PrimaryWindow)).id();
        let context = egui::Context::default();
        let mut viewport = Viewport::default();
        let frame = |viewport: &mut Viewport, world: &mut World, focused| {
            let input = egui::RawInput {
                focused,
                ..Default::default()
            };
            let _ = context.run_ui(input, |ui| {
                viewport.input(ui, ui.max_rect(), world, None);
            });
            world.run_system_cached(release_cursor).unwrap();
        };
        let held = |world: &World| {
            let cursor = world.get::<CursorOptions>(window).unwrap();
            assert_eq!(cursor.visible, cursor.grab_mode == CursorGrabMode::None);
            !cursor.visible
        };
        frame(&mut viewport, &mut world, true);
        assert!(!held(&world));

        viewport.capture(&context, true);
        for _ in 0..3 {
            frame(&mut viewport, &mut world, true);
            assert!(viewport.captured() && held(&world));
        }
        frame(&mut viewport, &mut world, false);
        assert!(!viewport.captured() && !held(&world), "focus was lost");

        viewport.capture(&context, true);
        frame(&mut viewport, &mut world, true);
        assert!(held(&world));
        // The viewport is no longer shown.
        for _ in 0..2 {
            let _ = context.run_ui(egui::RawInput::default(), |_| {});
        }
        world.run_system_cached(release_cursor).unwrap();
        assert!(!held(&world));
        frame(&mut viewport, &mut world, true);
        assert!(!viewport.captured() && !held(&world));
    }
    #[test]
    fn ball_drag_preserves_height_and_grab_offset() {
        let pose = Transform::from_xyz(1.0, 0.12, 2.0);
        let camera = Vec3::new(0.0, 4.0, 6.0);
        let grab = pose.translation + Vec3::X * 0.1;
        let drag = DragGeometry::new(pose, Handle::Ball, ray(camera, grab)).unwrap();
        let moved = drag
            .pose(ray(camera, grab + Vec3::new(2.0, 0.0, -1.0)))
            .unwrap();
        assert!(
            moved
                .translation
                .abs_diff_eq(Vec3::new(3.0, 0.12, 1.0), 1e-5)
        );
    }
    #[test]
    fn gizmo_translation_constrains_axis_and_rotation_preserves_position() {
        let pose = Transform::from_xyz(0.0, 1.0, 0.0);
        let camera = Vec3::new(0.0, 4.0, 6.0);
        let drag = DragGeometry::new(
            pose,
            Handle::Translate(Vec3::X),
            ray(camera, pose.translation),
        )
        .unwrap();
        let moved = drag
            .pose(ray(camera, pose.translation + Vec3::new(2.0, 0.0, 0.0)))
            .unwrap();
        assert!(
            moved
                .translation
                .abs_diff_eq(Vec3::new(2.0, 1.0, 0.0), 1e-5)
        );
        let drag = DragGeometry::new(
            pose,
            Handle::Rotate(Vec3::Y),
            ray(camera, pose.translation + Vec3::X),
        )
        .unwrap();
        let moved = drag.pose(ray(camera, pose.translation + Vec3::Z)).unwrap();
        assert_eq!(moved.translation, pose.translation);
        assert!((moved.rotation * Vec3::X).abs_diff_eq(Vec3::Z, 1e-5));
    }
    #[test]
    fn projection_and_picking_use_the_same_viewport_coordinates() {
        let view = CameraView {
            pose: Transform::from_xyz(0.0, 4.0, 11.0).looking_at(Vec3::ZERO, Vec3::Y),
            rect: Rect::from_min_size(egui::pos2(17.0, 123.0), egui::vec2(800.0, 600.0)),
            scale: (std::f32::consts::FRAC_PI_4 / 2.0).tan(),
        };
        for point in [Vec3::ZERO, Vec3::new(1.0, 0.0, 2.0)] {
            let ray = view.ray(view.project(point).unwrap());
            assert!((*ray.direction).abs_diff_eq((point - ray.origin).normalize(), 1e-5));
        }
        assert!(plane_hit(Ray3d::new(Vec3::Y, Dir3::X), Vec3::ZERO, Vec3::Y).is_none());
    }
}
