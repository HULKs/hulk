use super::worker::Game;
use crate::{
    TeamId,
    autoref::calls::{Call, RESTARTS},
    bevy_mujoco::SimulationMode,
    headless,
    team::{self, Member, Team},
};
use bevy::prelude::*;
use color_eyre::{
    Result,
    eyre::{ensure, eyre},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;
use types::controller_input::{Axis, Button, ControllerAxis, ControllerButton, ControllerInput};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Edit {
    expected_revision: u64,
    edit: EditKind,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum EditKind {
    AddRobot {
        team: TeamId,
    },
    ResetRobot {
        robot: String,
    },
    MoveRobot {
        robot: String,
        xy: [f32; 2],
        yaw: f32,
    },
    AddBall {
        xy: [f32; 2],
    },
    MoveBall {
        ball: String,
        xy: [f32; 2],
    },
    RemoveBall {
        ball: String,
    },
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum BodyButton {
    F1,
    Stand,
    Walk,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Input {
    Referee {
        call: Call,
    },
    Whistle {
        robot: Option<String>,
    },
    Button {
        robot: String,
        button: BodyButton,
        #[serde(default)]
        hold: bool,
    },
    /// Hold stick axes in [-1,1] and buttons such as Start or South for 1 to 5000 wall milliseconds while running.
    Controller {
        robot: String,
        #[schemars(range(min = 1, max = 5000))]
        duration_ms: u64,
        #[serde(default)]
        left: [f32; 2],
        #[serde(default)]
        right: [f32; 2],
        #[serde(default)]
        #[schemars(with = "Vec<String>")]
        buttons: Vec<Button>,
    },
}

pub(super) fn member(team: &Team, robot: &str) -> Result<Member> {
    let id = crate::robot_id(robot).ok_or_else(|| eyre!("Invalid robot name"))?;
    team.members()
        .into_iter()
        .find(|m| m.id == id)
        .ok_or_else(|| eyre!("Unknown robot {robot}"))
}

fn ground_pose([x, y]: [f32; 2], yaw: f32) -> Result<Transform> {
    ensure!(
        x.abs() <= 100.0 && y.abs() <= 100.0 && yaw.is_finite(),
        "Invalid placement in metres or radians"
    );
    Ok(Transform::from_xyz(x, 0., -y).with_rotation(Quat::from_rotation_y(yaw)))
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Scene {
    revision: u64,
    steps: u64,
    robots: BTreeMap<String, Pose>,
    balls: BTreeMap<String, Pose>,
    #[schemars(with = "Value")]
    field: crate::FieldConfiguration,
}

#[derive(Serialize, JsonSchema)]
struct Pose {
    position: [f32; 3],
    orientation_xyzw: [f32; 4],
    yaw: f32,
}

impl Game {
    pub fn scene(&self) -> Result<Value> {
        let s = &self.session;
        let world = s.physics().lock();
        let pose = |entity| -> Result<Pose> {
            let pose = world
                .object_pose(entity)
                .ok_or_else(|| eyre!("Missing object"))?;
            let p = pose.translation;
            let q = pose.rotation;
            Ok(Pose {
                position: [p.x, -p.z, p.y],
                orientation_xyzw: [q.x, -q.z, q.y, q.w],
                yaw: q.to_euler(EulerRot::YXZ).0,
            })
        };
        let mut robots = BTreeMap::new();
        for m in s.team.members() {
            robots.insert(m.id.to_string(), pose(m.entity.unwrap())?);
        }
        let mut balls = BTreeMap::new();
        for &ball in &world.balls {
            balls.insert(ball.to_bits().to_string(), pose(ball)?);
        }
        Ok(json!(Scene {
            steps: s.steps(),
            revision: self.revision,
            robots,
            balls,
            field: s.team.configuration().field.clone()
        }))
    }

    pub fn edit(&mut self, change: Edit) -> Result<Value> {
        let s = &mut self.session;
        ensure!(
            change.expected_revision == self.revision,
            "Scene revision conflict"
        );
        ensure!(
            s.physics().lock().mode == SimulationMode::Paused,
            "Pause before editing"
        );
        let ball_entity = |id: String| -> Result<Entity> {
            let bits = id.parse::<u64>()?;
            s.physics()
                .lock()
                .balls
                .iter()
                .find(|e| e.to_bits() == bits)
                .copied()
                .ok_or_else(|| eyre!("Unknown ball"))
        };
        match change.edit {
            EditKind::AddRobot { team: side } => {
                let occupied = {
                    let world = s.physics().lock();
                    world
                        .robots
                        .iter()
                        .filter_map(|&e| world.object_pose(e))
                        .collect::<Vec<_>>()
                };
                let pose = team::vacant_spawn(
                    &s.team.configuration().field.dimensions,
                    &occupied,
                    s.team.away(side),
                )
                .ok_or_else(|| eyre!("No vacant player slot"))?;
                s.team.runtime().block_on(s.team.add(side, pose))?;
                headless::bind_scene(&mut s.app, &s.team);
            }
            EditKind::ResetRobot { robot } => s.worker.reset_robot(member(&s.team, &robot)?.id),
            EditKind::MoveRobot { robot, xy, yaw } => {
                let entity = member(&s.team, &robot)?.entity.unwrap();
                s.physics()
                    .lock()
                    .ground_object(entity, ground_pose(xy, yaw)?)
                    .map_err(|e| eyre!(e))?;
            }
            EditKind::AddBall { xy } => {
                ensure!(s.physics().lock().balls.len() < 16, "Ball limit reached");
                headless::add_ball(&mut s.app, &s.team, ground_pose(xy, 0.)?);
                s.app.update();
            }
            EditKind::MoveBall { ball, xy } => {
                let entity = ball_entity(ball)?;
                s.physics()
                    .lock()
                    .ground_object(entity, ground_pose(xy, 0.)?)
                    .map_err(|e| eyre!(e))?;
            }
            EditKind::RemoveBall { ball } => {
                let entity = ball_entity(ball)?;
                s.app.world_mut().despawn(entity);
                s.app.update();
            }
        }
        self.revision += 1;
        s.physics().finish_edits().map_err(|e| eyre!(e))?;
        s.worker.synchronize()?;
        self.scene()
    }

    pub fn input(&self, input: Input, cancel: &CancellationToken) -> Result<Value> {
        let team = &self.session.team;
        match input {
            Input::Referee { call } => {
                match call {
                    Call::Restart(_, play) => {
                        ensure!(RESTARTS.contains(&play), "Use kickoff for kick-off")
                    }
                    Call::Penalize(id, _) | Call::Release(id) => {
                        ensure!(team.members().iter().any(|m| m.id == id), "Unknown player")
                    }
                    _ => {}
                }
                team.referee()
                    .unwrap()
                    .engine
                    .lock()
                    .unwrap()
                    .call(call)
                    .map_err(|e| eyre!(e))?;
            }
            Input::Whistle { robot: Some(robot) } => member(team, &robot)?.io.whistle(),
            Input::Whistle { robot: None } => {
                for m in team.members() {
                    m.io.whistle();
                }
            }
            Input::Button {
                robot,
                button,
                hold,
            } => crate::buttons::press(&member(team, &robot)?.io, button as i32, hold)?,
            Input::Controller {
                robot,
                duration_ms,
                left,
                right,
                buttons,
            } => {
                ensure!(
                    self.session.physics().lock().mode == SimulationMode::Running,
                    "Resume before holding a controller input"
                );
                ensure!(
                    (1..=5000).contains(&duration_ms),
                    "Controller duration must be 1–5000 ms"
                );
                let axes = [
                    Axis::LeftStickX,
                    Axis::LeftStickY,
                    Axis::RightStickX,
                    Axis::RightStickY,
                ]
                .into_iter()
                .zip(left.into_iter().chain(right))
                .map(|(name, value)| ControllerAxis { name, value })
                .collect::<Vec<_>>();
                ensure!(
                    axes.iter().all(|axis| axis.value.abs() <= 1.),
                    "Axis outside [-1,1]"
                );
                let input = ControllerInput {
                    connected: true,
                    device_name: "simulator-mcp".into(),
                    axes,
                    buttons: buttons
                        .into_iter()
                        .map(|name| ControllerButton {
                            name,
                            value: 1.,
                            pressed: true,
                        })
                        .collect(),
                };
                let robot = member(team, &robot)?;
                let node = robot.io.node();
                team.runtime().block_on(async {
                    let publisher = node
                        .publisher::<ControllerInput>("inputs/controller_input")
                        .build()
                        .await?;
                    let end = Instant::now() + Duration::from_millis(duration_ms);
                    while !cancel.is_cancelled() && Instant::now() < end {
                        publisher.publish(node.clock().now(), &input).await?;
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    publisher
                        .publish(node.clock().now(), &ControllerInput::default())
                        .await
                })?;
            }
        }
        Ok(json!(self.status()))
    }
}
