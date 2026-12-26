//! External match lifecycle and conversion from native simulator observations.
use super::*;
use crate::{network::external::Endpoint, observations::WorldSnapshot};
use std::sync::atomic::Ordering::Relaxed;

#[derive(Clone, Debug)]
pub struct ExternalPlayer {
    pub executable: PathBuf,
    pub directory: PathBuf,
    /// Use the package’s own runtime libraries. Custom executables inherit the caller’s.
    pub packaged: bool,
    pub world: bool,
    pub default_camera_features: CameraFeatures,
    pub reply_timeout: Option<Duration>,
}

pub(super) struct Match {
    #[cfg(test)]
    pub reports: Mutex<Vec<tests::Report>>,
    pub endpoint: Arc<Endpoint>,
    pub away: AtomicBool,
    team: crate::TeamId,
    external_referee: bool,
    pub penalized: AtomicBool,
    pub initialized: AtomicBool,
    pub(super) subscription: Mutex<wire::Ready>,
    pub whistles: Mutex<Vec<u64>>,
    pub clock: ros_z::time::Clock,
}

impl Match {
    pub(super) fn new(
        team: crate::TeamId,
        referee: crate::RefereeMode,
        endpoint: Arc<Endpoint>,
        clock: ros_z::time::Clock,
    ) -> Self {
        Self {
            #[cfg(test)]
            reports: Default::default(),
            endpoint,
            team,
            clock,
            away: AtomicBool::new(team.default_away()),
            external_referee: referee == crate::RefereeMode::External,
            penalized: Default::default(),
            initialized: Default::default(),
            whistles: Default::default(),
            subscription: Default::default(),
        }
    }

    pub(super) fn subscription(&self) -> wire::Ready {
        *self.subscription.lock().unwrap()
    }

    pub fn reset(&self, away: bool) {
        self.away.store(away, Relaxed);
        self.penalized.store(false, Relaxed);
        self.initialized.store(false, Relaxed);
        self.whistles.lock().unwrap().clear();
        *self.endpoint.inbox.lock().unwrap() = Default::default();
    }
    pub fn input(&self) -> wire::MatchInput {
        let mut inbox = self.endpoint.inbox.lock().unwrap();
        let game_controller = inbox.state.take();
        // The automatic referee changes ends in reset(). With an external
        // controller, use the latest side assignment delivered on this tick.
        if self.external_referee
            && let Some(home) = game_controller.iter().rev().find_map(|p| {
                let home = crate::network::home_team(p)?;
                hsl_network_messages::GameControllerStateMessage::try_from(p.as_slice()).ok()?;
                Some(home)
            })
        {
            self.away.store(self.team != home, Relaxed);
        }
        wire::MatchInput {
            game_controller,
            team_packets: inbox.team.take(),
            whistle_times_ns: std::mem::take(&mut *self.whistles.lock().unwrap()),
        }
    }
    pub fn output(&self, runtime: &Handle, output: wire::MatchOutput) -> Result<()> {
        if !output.game_controller_return.is_empty() || !output.team_packets.is_empty() {
            runtime.block_on(
                self.endpoint
                    .send(&output.game_controller_return, &output.team_packets),
            )?;
        }
        self.penalized.store(output.penalized, Relaxed);
        self.initialized
            .store(output.second_half_initialized, Relaxed);
        Ok(())
    }
}

pub(super) fn world(snapshot: &WorldSnapshot, id: RobotId, away: bool) -> wire::World {
    let sign = if away { -1.0 } else { 1.0 };
    let vector = |[x, y, z]: [f64; 3]| wire::Vector3 {
        x: x as f32 * sign,
        y: y as f32 * sign,
        z: z as f32,
    };
    let mut result = wire::World {
        ball: snapshot.ball.as_ref().map(|b| wire::Ball {
            position: Some(vector(b.position)),
            velocity: Some(vector(b.velocity)),
        }),
        ..Default::default()
    };
    for player in &snapshot.players {
        let other = player.id;
        let p = player.ground_position;
        let front = player.trunk_rotation * nalgebra::Vector3::x();
        let pose = wire::Pose2 {
            x: p.x * sign,
            y: p.y * sign,
            yaw: (front.y * sign).atan2(front.x * sign),
        };
        if other == id {
            result.self_pose = Some(pose);
        } else {
            result.others.push(wire::Player {
                team: other.team.wire_number().into(),
                player: other.number.into(),
                pose: Some(pose),
                upright: (player.trunk_rotation * nalgebra::Vector3::z()).z
                    > std::f32::consts::FRAC_1_SQRT_2,
            });
        }
    }
    result
}

impl ExternalDriver {
    pub(crate) async fn join(
        config: &Configuration,
        id: RobotId,
        player: ExternalPlayer,
        endpoint: Arc<Endpoint>,
        clock: ros_z::time::Clock,
    ) -> Result<Arc<Self>> {
        let game = Match::new(id.team, config.referee, endpoint, clock);
        Self::launch(config, id, player, Some(game)).await
    }

    pub(crate) async fn shutdown(&self, failed: bool) -> Result<()> {
        let mut session = self.session.lock().await;
        if failed || self.interrupted.load(Relaxed) {
            session.abort().await;
            Ok(())
        } else {
            session.stop().await
        }
    }
}
