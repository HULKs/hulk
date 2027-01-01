//! Adapt simulator observations and physical handling to the upstream referee.
use super::{
    Competition,
    calls::{self, Call},
    side, team,
};
use crate::{FieldConfiguration, RobotId, TeamId};
use enum_map::enum_map;
use game_controller_autoreferee::{
    Autoreferee, Command, Config, Features, FieldDimensions, PlayerPose, World,
};
use game_controller_core::{
    GameController,
    action::VAction,
    actions::*,
    log::{LogEntry, Logger, TimestampedLogEntry},
    types::*,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone, Debug)]
pub(crate) struct Ball {
    pub entity: u64,
    pub position: [f64; 3],
    pub epoch: u64,
}
#[derive(Clone, Debug)]
pub(crate) struct Robot {
    pub id: RobotId,
    pub position: [f64; 3],
    pub yaw: f64,
    pub penalized: bool,
}
#[derive(Clone, Debug, Default)]
pub(crate) struct Snapshot {
    pub ball: Option<Ball>,
    pub robots: Vec<Robot>,
    pub contacts: BTreeSet<RobotId>,
    pub second_half_initialized: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Effect {
    Ball([f64; 2]),
    Robot(RobotId, [f64; 2], f64),
    SwitchEnds,
    Whistle,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    Automatic,
    Operator,
}
#[derive(Clone, Debug)]
pub(crate) struct Event {
    pub time: Duration,
    pub origin: Origin,
    pub accepted: bool,
    pub text: String,
    pub logged: std::time::Instant,
}
// Observe actions through the core's logger, including actions applied inside Autoreferee.
#[derive(Clone, Default)]
struct Journal(Arc<Mutex<Vec<(Duration, VAction)>>>);
impl Logger for Journal {
    fn append(&mut self, entry: TimestampedLogEntry) {
        if let LogEntry::Action(action) = entry.entry
            && !matches!(action.action, VAction::TeamMessage(_))
        {
            self.0
                .lock()
                .unwrap()
                .push((entry.timestamp, action.action));
        }
    }
}
#[derive(Clone, Copy)]
enum Handling {
    Waiting(Duration),
    Placed(Duration),
    Gone,
}
struct Handler {
    target: ([f64; 2], f64),
    phase: Handling,
}

pub(crate) struct Engine {
    pub core: GameController,
    lineup: enum_map::EnumMap<Side, u8>,
    pub(super) names: crate::TeamNames,
    pub enabled: bool,
    pub events: VecDeque<Event>,
    pub returns: BTreeMap<(u8, u8), Duration>,
    pub(super) field: FieldConfiguration,
    referee: Autoreferee,
    was_enabled: bool,
    journal: Journal,
    snapshot: Snapshot,
    pending: Vec<Effect>,
    handlers: BTreeMap<RobotId, Handler>,
    // Only the restart that stopped play may resume it. An explicit stop has no owner here.
    restart_stop: Option<Origin>,
    manual_ball_outside: bool,
    next_half_at: Duration,
    mapping: SideMapping,
    whistles: VecDeque<Duration>,
}
impl Engine {
    pub fn new(
        competition: Competition,
        field: FieldConfiguration,
        [home, away]: [u8; 2],
        names: crate::TeamNames,
    ) -> color_eyre::Result<Self> {
        let params = Params {
            competition: competition.params()?,
            game: GameParams {
                teams: enum_map! {
                    Side::Home => TeamParams { number: 24, field_player_color: Color::Blue, goalkeeper_color: Color::Blue },
                    Side::Away => TeamParams { number: 5, field_player_color: Color::Red, goalkeeper_color: Color::Red },
                },
                kick_off_side: Side::Home,
                side_mapping: SideMapping::HomeDefendsLeftGoal,
                test: TestParams::default(),
            },
        };
        let journal = Journal::default();
        Ok(Self {
            names,
            lineup: enum_map! { Side::Home => home, Side::Away => away },
            core: GameController::new(params, Box::new(journal.clone())),
            referee: Autoreferee::new(Self::config(&field)),
            was_enabled: true,
            field,
            journal,
            enabled: true,
            events: VecDeque::new(),
            returns: BTreeMap::new(),
            snapshot: Snapshot::default(),
            pending: Vec::new(),
            handlers: BTreeMap::new(),
            restart_stop: None,
            manual_ball_outside: false,
            next_half_at: Duration::ZERO,
            mapping: SideMapping::HomeDefendsLeftGoal,
            whistles: VecDeque::new(),
        })
    }

    pub fn add_player(&mut self, id: RobotId) {
        let count = &mut self.lineup[side(id.team)];
        *count = (*count).max(id.number);
    }

    /// Keep the full division capacity in the referee so new players can join.
    /// Only advertise occupied slots to the robots assigning roles.
    pub fn control_packet(&self, sequence: u8) -> bytes::Bytes {
        let mut game = self.core.get_game(true).clone();
        let mut params = self.core.params.clone();
        let limit = params.competition.players_per_team;
        params.competition.players_per_team =
            limit.min(self.lineup[Side::Home].max(self.lineup[Side::Away]));
        for (side, count) in &self.lineup {
            let team = &mut game.teams[side];
            let active = limit.min(*count);
            for player in team.players.iter_mut().skip(usize::from(active)) {
                player.penalty = Penalty::Substitute;
            }
            team.goalkeeper = team.goalkeeper.filter(|&number| u8::from(number) <= active);
        }
        game_controller_msgs::ControlMessage::new(&game, &params, sequence, false).into()
    }

    // A shortened integration match still starts with a fresh controller,
    // including the initial primary timer and the normal side change.
    #[cfg(all(test, unix, feature = "external"))]
    pub(crate) fn set_test_timing(&mut self, half: Duration) {
        assert_eq!(self.core.get_time(), Duration::ZERO);
        let mut params = self.core.params.clone();
        params.competition.half_duration = half;
        params.competition.half_time_break_duration = Duration::from_secs(4);
        params.competition.set_plays[SetPlay::KickOff].ready_duration = Duration::from_secs(15);
        self.core = GameController::new(params, Box::new(self.journal.clone()));
    }

    fn config(field: &FieldConfiguration) -> Config {
        let f = field.dimensions;
        // Hulk measures between line centers, upstream measures outer line edges.
        Config {
            features: Features::empty(),
            field: FieldDimensions {
                length: f.length + f.line_width,
                width: f.width + f.line_width,
                goal_width: f.goal_inner_width,
                goal_height: field.goal_height,
                goal_area_length: f.goal_box_area_length + f.line_width,
                goal_area_width: f.goal_box_area_width + f.line_width,
                penalty_area_length: f.penalty_area_length + f.line_width,
                penalty_area_width: f.penalty_area_width + f.line_width,
                penalty_mark_distance: f.penalty_marker_distance + f.line_width / 2.0,
                center_circle_radius: (f.center_circle_diameter + f.line_width) / 2.0,
                border_strip_width: f.border_strip_width,
                mark_radius: f.penalty_marker_size / 2.0,
                line_width: f.line_width,
                ball_radius: f.ball_radius,
            },
            time_until_switch_to_set: Duration::from_secs(5),
            time_until_switch_to_playing: Duration::from_secs(2),
            time_until_resume: Duration::from_secs(1),
            // End the old set play before judging an immediate exit. Otherwise the core
            // rejects a follow-up restart awarded to the same team.
            time_until_ball_free: Duration::ZERO,
            penalty_placement_distance: 0.75,
        }
    }
    fn world(&self) -> World {
        let mut world = World {
            ball: self.snapshot.ball.as_ref().map_or([0.0; 3], |b| {
                [
                    -b.position[0] as f32,
                    -b.position[1] as f32,
                    b.position[2] as f32,
                ]
            }),
            players: Default::default(),
        };
        for robot in &self.snapshot.robots {
            // Upstream's left goal is +x; Hulk's is -x. Rotate the entire plane by pi.
            world.players[side(robot.id.team)][usize::from(robot.id.number - 1)] =
                Some(PlayerPose {
                    x: -robot.position[0] as f32,
                    y: -robot.position[1] as f32,
                    theta: (robot.yaw + std::f64::consts::PI) as f32,
                    // Standing K1 footprint. Upstream judges positions and motion from this pose.
                    radius: 0.20,
                });
        }
        world
    }
    fn log(&mut self, time: Duration, origin: Origin, accepted: bool, text: String) {
        self.events.push_back(Event {
            time,
            origin,
            accepted,
            text,
            logged: std::time::Instant::now(),
        });
        while self.events.len() > 128 {
            self.events.pop_front();
        }
    }
    fn collect_events(&mut self, origin: Origin) {
        let actions = std::mem::take(&mut *self.journal.0.lock().unwrap());
        for (time, action) in actions {
            if matches!(action, VAction::FinishHalf(_)) {
                self.finish_placement();
                self.next_half_at = time + self.core.params.competition.half_time_break_duration;
                for i in 0..if self.core.get_game(false).phase == Phase::FirstHalf {
                    2
                } else {
                    3
                } {
                    self.whistles.push_back(time + Duration::from_secs(i));
                }
            }
            self.log(
                time,
                origin,
                true,
                calls::describe(&action, self.core.get_game(false), self.names),
            );
        }
    }
    // A skipped halftime can otherwise move from Finished to Ready between
    // two UDP broadcasts. Keep sending Initial until both robot filters see it.
    pub(super) fn second_half_initial(&self) -> bool {
        let game = self.core.get_game(false);
        game.phase == Phase::SecondHalf && game.state == State::Initial
    }

    fn waiting_for_initial(&self) -> bool {
        self.second_half_initial() && !self.snapshot.second_half_initialized
    }

    pub fn allowed(&mut self, call: Call) -> bool {
        if call == Call::Kickoff && self.waiting_for_initial() {
            return false;
        }
        if matches!(call, Call::Restart(..)) && self.core.get_game(false).state == State::Playing {
            let mut game = self.core.get_game(false).clone();
            game.set_play = SetPlay::NoSetPlay;
            game.kicking_side = None;
            return call
                .action(&game)
                .is_legal(&game_controller_core::action::ActionContext::new(
                    &mut game,
                    &self.core.params,
                    None,
                    None,
                ));
        }
        call.action(self.core.get_game(false))
            .is_legal(&self.core.get_context(false))
    }
    pub fn call(&mut self, call: Call) -> Result<(), String> {
        self.collect_events(Origin::Automatic);
        if !self.allowed(call) {
            let reason = call.refusal(self.core.get_game(false), self.names);
            self.log(
                self.core.get_time(),
                Origin::Operator,
                false,
                format!("{}: {reason}", call.label()),
            );
            return Err(reason);
        }
        // Observe each intervention immediately, including several calls while paused.
        self.observe_placements();
        let finish = match call {
            Call::Restart(..) => {
                self.finish_placement();
                Some(Call::BallFree)
            }
            // Motion in Set is served in place. HSL requests placement only
            // when it sees the player go from unpenalized to penalized.
            Call::Penalize(id, PenaltyCall::Caution | PenaltyCall::SendOff)
                if self.penalty(id) == Penalty::MotionInSet =>
            {
                Some(Call::Release(id))
            }
            _ => None,
        };
        if let Some(finish) = finish {
            self.core.apply(
                finish.action(self.core.get_game(false)),
                ActionSource::Network,
            );
            self.observe_placements();
            self.collect_events(Origin::Operator);
        }
        let was_stopped = self.core.get_game(false).stopped;
        self.core.apply(
            call.action(self.core.get_game(false)),
            ActionSource::Network,
        );
        let mut features = self.features(false);
        match call {
            Call::Restart(..) if !was_stopped && self.core.get_game(false).stopped => {
                self.restart_stop = Some(Origin::Operator);
            }
            Call::Release(id) => {
                self.handlers.remove(&id);
            }
            Call::ResumePlay if self.core.get_game(false).state == State::Playing => {
                self.finish_placement();
                // Clear HSL's pending retry as well as the queued physics effect.
                features.remove(Features::PLACE_BALL);
            }
            Call::RefereeTimeout
            | Call::Timeout(_)
            | Call::Goal(_)
            | Call::DroppedBall
            | Call::SecondHalf => self.finish_placement(),
            _ => {}
        }
        let mut world = self.world();
        if let Call::Restart(team, kind @ (SetPlay::GoalKick | SetPlay::CornerKick)) = call {
            // An operator can award either team a restart with the ball anywhere.
            // Supply its half to upstream's placement policy instead of the old ball's half.
            let own = if self.away(team) { -1.0 } else { 1.0 };
            world.ball[0] =
                world.ball[0]
                    .abs()
                    .copysign(if kind == SetPlay::GoalKick { own } else { -own });
        }
        self.observe_features(features, &world);
        self.collect_events(Origin::Operator);
        if call == Call::SecondHalf {
            self.next_half_at = self.core.get_time();
        }
        Ok(())
    }
    fn observe_placements(&mut self) {
        self.observe_features(self.features(false), &self.world());
    }
    fn features(&self, automatic: bool) -> Features {
        let mut features = Features::PLACE_BALL | Features::PLACE_FOR_PENALTY;
        if automatic {
            features |= Features::SWITCH_TO_SET
                | Features::SWITCH_TO_PLAYING
                | Features::SWITCH_TO_FINISHED
                | Features::BALL_OUT
                | Features::INVALID_GOAL
                | Features::BALL_FREE
                | Features::DOUBLE_TOUCH
                | Features::GAME_STUCK
                | Features::CLEAR_BALL
                | Features::PENALIZE_LEAVING_THE_FIELD
                | Features::PENALIZE_ILLEGAL_POSITIONING
                | Features::PENALIZE_MOTION_IN_SET
                | Features::PENALIZE_MOTION_IN_STOP;
        }
        if self.snapshot.ball.is_none() || self.manual_ball_outside {
            features.remove(
                Features::BALL_OUT
                    | Features::BALL_FREE
                    | Features::DOUBLE_TOUCH
                    | Features::GAME_STUCK
                    | Features::CLEAR_BALL,
            );
        }
        features
    }
    fn observe_features(&mut self, features: Features, world: &World) {
        self.referee.set_features(features);
        let commands = self.referee.update(&mut self.core, world);
        for command in commands {
            match command {
                Command::PlaceBall {
                    position: [x, y, _],
                } => {
                    self.pending
                        .retain(|effect| !matches!(effect, Effect::Ball(_)));
                    self.pending
                        .push(Effect::Ball([-f64::from(x), -f64::from(y)]));
                }
                Command::PlaceForWalkIn { .. } | Command::WalkInComplete => {
                    unreachable!("walk-in placement is disabled")
                }
                Command::PlacePlayer {
                    side: s,
                    player,
                    x,
                    y,
                    theta,
                } => {
                    let id = RobotId {
                        team: team(s),
                        number: u8::from(player),
                    };
                    let target = (
                        [-f64::from(x), -f64::from(y)],
                        f64::from(theta) - std::f64::consts::PI,
                    );
                    if self.penalty(id) == Penalty::NoPenalty {
                        self.pending.push(Effect::Robot(id, target.0, target.1));
                    } else {
                        self.handlers.entry(id).or_insert(Handler {
                            target,
                            phase: Handling::Waiting(self.core.get_time()),
                        });
                    }
                }
                Command::Whistle => self.pending.push(Effect::Whistle),
            }
        }
    }
    fn penalty(&self, id: RobotId) -> Penalty {
        self.core.get_game(false).teams[side(id.team)][PlayerNumber::new(id.number)].penalty
    }

    /// Keep substitutes and sent-off players outside the carpet in distinct slots.
    pub(super) fn bench_pose(&self, id: RobotId) -> Option<([f64; 2], f64)> {
        if !matches!(self.penalty(id), Penalty::Substitute | Penalty::SentOff) {
            return None;
        }
        let field = self.field.dimensions;
        let side = if self.away(id.team) { -1.0 } else { 1.0 };
        let x = -0.5 - 0.9 * f64::from(id.number - 1);
        let y = f64::from(field.width / 2.0 + field.border_strip_width) + 0.6;
        Some(([side * x, side * y], -side * std::f64::consts::FRAC_PI_2))
    }

    pub(super) fn away(&self, team: TeamId) -> bool {
        (team == TeamId::Opponents)
            == (self.core.get_game(false).sides == SideMapping::HomeDefendsLeftGoal)
    }
    fn finish_placement(&mut self) {
        self.pending
            .retain(|effect| !matches!(effect, Effect::Ball(_)));
        if self.restart_stop.take().is_some() && self.core.get_game(false).stopped {
            self.core.apply(
                VAction::StopPlay(StopPlay { resume: true }),
                ActionSource::Network,
            );
        }
    }

    // Physics records the actual object revision after grounding the ball.
    // Even an operator edit very close to that position is a new scenario.
    pub(super) fn ball_placed(&mut self, epoch: u64) {
        if let Some(ball) = &mut self.snapshot.ball {
            ball.epoch = epoch;
        }
        // HSL schedules resumption for its own calls after observing the placement.
        if self.restart_stop == Some(Origin::Operator) {
            self.finish_placement();
        }
    }

    fn observe_edits(&mut self, snapshot: &Snapshot) {
        let edited = match (&self.snapshot.ball, &snapshot.ball) {
            (Some(old), Some(new)) => old.entity != new.entity || old.epoch != new.epoch,
            (None, None) => false,
            _ => true,
        };
        if edited {
            self.finish_placement();
            // A manual edit defines a new scenario, clearing previous touches/restart history.
            if self.core.get_game(false).state == State::Playing {
                self.core
                    .apply(VAction::FinishSetPlay(FinishSetPlay), ActionSource::Network);
            }
            self.referee = Autoreferee::new(Self::config(&self.field));

            self.manual_ball_outside = true;
        }
        self.snapshot = snapshot.clone();
        if let Some(ball) = &snapshot.ball {
            let f = self.field.dimensions;
            if ball.position[0].abs() < f.length as f64 / 2.0
                && ball.position[1].abs() < f.width as f64 / 2.0
            {
                self.manual_ball_outside = false;
            }
        }
    }

    fn start_kickoff(&mut self) {
        let now = self.core.get_time();
        // Establish the initial observation before applying the first kickoff.
        if self.core.get_game(false).state == State::Initial {
            self.observe_placements();
        }
        let game = self.core.get_game(false);
        if self.enabled
            && self.snapshot.ball.is_some()
            && !self.waiting_for_initial()
            && ((game.state == State::Initial && now >= self.next_half_at)
                || (game.state == State::Timeout
                    && game.secondary_timer.get_remaining()
                        <= game_controller_core::timer::SignedDuration::ZERO))
        {
            self.core.apply(
                VAction::StartSetPlay(StartSetPlay {
                    side: game.kicking_side,
                    set_play: SetPlay::KickOff,
                }),
                ActionSource::Network,
            );
        }
    }

    fn judge_play(&mut self, snapshot: &Snapshot) {
        let world = self.world();
        let features = self.features(self.enabled);
        // Feed the current ball pose before contacts, then judge exits with this frame's last touch.
        self.observe_features(
            if snapshot.contacts.is_empty() {
                features
            } else {
                features - Features::BALL_OUT
            },
            &world,
        );
        if self.enabled
            && !self.manual_ball_outside
            && snapshot.ball.is_some()
            && self.core.get_game(false).state == State::Playing
            && !self.core.get_game(false).stopped
        {
            for id in &snapshot.contacts {
                self.referee.ball_contact(
                    &mut self.core,
                    side(id.team),
                    PlayerNumber::new(id.number),
                );
            }
            if !snapshot.contacts.is_empty() {
                self.observe_features(
                    Features::PLACE_BALL
                        | Features::PLACE_FOR_PENALTY
                        | (features & Features::BALL_OUT),
                    &world,
                );
            }
        }
    }

    pub(super) fn update(&mut self, snapshot: &Snapshot, dt: Duration) -> Vec<Effect> {
        self.core.seek(dt);
        self.collect_events(Origin::Automatic);
        // Open play while automatic calls were disabled is not evidence of stuck play.
        let game = self.core.get_game(false);
        if self.enabled
            && !self.was_enabled
            && game.state == State::Playing
            && game.set_play == SetPlay::NoSetPlay
        {
            self.referee = Autoreferee::new(Self::config(&self.field));
        }
        self.was_enabled = self.enabled;
        self.observe_edits(snapshot);
        if self.core.get_game(false).sides != self.mapping {
            self.mapping = self.core.get_game(false).sides;
            self.handlers.clear();
            // The new Initial packet can arrive while paused, before robots move.
            self.snapshot.second_half_initialized = false;
            self.pending.push(Effect::SwitchEnds);
        }
        self.start_kickoff();
        let was_stopped = self.core.get_game(false).stopped;
        self.judge_play(snapshot);
        if !self.core.get_game(false).stopped {
            self.restart_stop = None;
        } else if !was_stopped {
            self.restart_stop = Some(Origin::Automatic);
        }
        self.collect_events(Origin::Automatic);
        self.handle_penalties();
        let now = self.core.get_time();
        while self.whistles.front().is_some_and(|time| now >= *time) {
            self.whistles.pop_front();
            self.pending.push(Effect::Whistle);
        }
        self.collect_events(Origin::Automatic);
        std::mem::take(&mut self.pending)
    }
    fn handle_penalties(&mut self) {
        let now = self.core.get_time();
        let ids: Vec<_> = self.handlers.keys().copied().collect();
        for id in ids {
            let player =
                &self.core.get_game(false).teams[side(id.team)][PlayerNumber::new(id.number)];
            if player.penalty == Penalty::NoPenalty {
                self.handlers.remove(&id);
                continue;
            }
            let Some(robot) = self.snapshot.robots.iter().find(|r| r.id == id) else {
                self.handlers.remove(&id);
                continue;
            };
            let bench = self.bench_pose(id);
            let handler = self.handlers.get_mut(&id).unwrap();
            let removed = bench.is_some();
            if removed && matches!(handler.phase, Handling::Placed(_)) {
                handler.phase = Handling::Waiting(now);
            }
            match handler.phase {
                Handling::Waiting(since)
                    if robot.penalized || now.saturating_sub(since) >= Duration::from_secs(1) =>
                {
                    let (p, yaw) = bench.unwrap_or(handler.target);
                    self.pending.push(Effect::Robot(id, p, yaw));
                    handler.phase = if removed {
                        Handling::Gone
                    } else {
                        Handling::Placed(now + Duration::from_millis(300))
                    };
                }
                // HSL's Unpenalize starts a stopped timer or releases an expired
                // penalty. A card during service can stop the timer again.
                Handling::Placed(after)
                    if now >= after && player.penalty_timer.get_remaining().is_zero() =>
                {
                    self.core.apply(
                        VAction::Unpenalize(Unpenalize {
                            side: side(id.team),
                            player: PlayerNumber::new(id.number),
                            force: false,
                        }),
                        ActionSource::Network,
                    );
                    if self.penalty(id) == Penalty::NoPenalty {
                        self.handlers.remove(&id);
                    }
                }
                _ => {}
            }
        }
    }
}
