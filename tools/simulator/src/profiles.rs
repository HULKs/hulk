use std::{future::Future, pin::Pin, sync::Arc};

use color_eyre::Result;
use ros_z::context::Context;
use serde::{Deserialize, Serialize};

/// Groups of estimators run by each robot. The simulator supplies the remaining values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "mcp", derive(schemars::JsonSchema))]
pub enum Profile {
    /// Use exact ball, obstacle, body and field position estimates.
    #[default]
    MotionBehavior,
    /// Estimate the ball and obstacles.
    Filtering,
    /// Add body state and odometry to filtering.
    BodyStateOdometry,
    /// Run all three estimator groups, including 3D localization.
    Localization,
    /// Estimate only body state and odometry.
    BodyOnly,
    /// Run only 3D localization.
    PositionOnly,
    /// Run filtering and 3D localization.
    FilteringAndPosition,
    /// Estimate body state, odometry and field position.
    BodyAndPosition,
}

impl Profile {
    #[cfg(test)]
    const PRESETS: [Self; 4] = [
        Self::MotionBehavior,
        Self::Filtering,
        Self::BodyStateOdometry,
        Self::Localization,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::MotionBehavior => "Motion & behavior",
            Self::Filtering => "Ball and obstacle filtering",
            Self::BodyStateOdometry => "Body state & odometry",
            Self::Localization => "Localization",
            Self::BodyOnly => "Body only",
            Self::PositionOnly => "Position only",
            Self::FilteringAndPosition => "Filtering and position",
            Self::BodyAndPosition => "Body and position",
        }
    }

    /// What the robots estimate themselves.
    pub fn summary(self) -> &'static str {
        match self {
            Self::MotionBehavior => "All exact",
            Self::Filtering => "Ball",
            Self::BodyOnly => "Body",
            Self::PositionOnly => "Position",
            Self::BodyStateOdometry => "Ball, body",
            Self::FilteringAndPosition => "Ball, position",
            Self::BodyAndPosition => "Body, position",
            Self::Localization => "All estimated",
        }
    }

    pub fn estimators(self) -> Estimators {
        let (filtering, body_state, localization) = match self {
            Self::MotionBehavior => (false, false, false),
            Self::Filtering => (true, false, false),
            Self::BodyOnly => (false, true, false),
            Self::PositionOnly => (false, false, true),
            Self::BodyStateOdometry => (true, true, false),
            Self::FilteringAndPosition => (true, false, true),
            Self::BodyAndPosition => (false, true, true),
            Self::Localization => (true, true, true),
        };
        Estimators {
            filtering,
            body_state,
            localization,
        }
    }

    pub fn from_estimators(estimators: Estimators) -> Self {
        use clap::ValueEnum;
        *Self::value_variants()
            .iter()
            .find(|profile| profile.estimators() == estimators)
            .expect("every estimator combination has a profile")
    }

    pub(crate) fn filtering(self) -> bool {
        self.estimators().filtering
    }
    pub(crate) fn body_state(self) -> bool {
        self.estimators().body_state
    }
    pub(crate) fn localization(self) -> bool {
        self.estimators().localization
    }
    pub(crate) fn detections(self) -> bool {
        self.filtering() || self.localization()
    }

    /// Real nodes launched for every robot, in launch order.
    pub(crate) fn nodes(self) -> impl Iterator<Item = &'static NodeSpec> {
        let estimators = self.estimators();
        [
            (true, COMMON),
            (true, NETWORK),
            (estimators.filtering, FILTERING),
            (estimators.body_state, BODY_STATE),
            (estimators.localization, LOCALIZATION),
        ]
        .into_iter()
        .filter(|(enabled, _)| *enabled)
        .flat_map(|(_, nodes)| nodes)
    }

    /// Whether the simulator owns a reference's production topic in this profile.
    pub(crate) fn publishes(self, topic: &str) -> bool {
        REFERENCES
            .iter()
            .find(|reference| reference.topic == topic)
            .unwrap_or_else(|| panic!("{topic} is not a simulator reference"))
            .production(self)
    }
}

/// Real estimation pipelines. Disabled pipelines are replaced at their output topics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Estimators {
    pub filtering: bool,
    pub body_state: bool,
    pub localization: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Estimator {
    Filtering,
    BodyState,
    Localization,
}
impl Estimator {
    pub fn enabled(self, estimators: Estimators) -> bool {
        match self {
            Self::Filtering => estimators.filtering,
            Self::BodyState => estimators.body_state,
            Self::Localization => estimators.localization,
        }
    }
}

/// A physical reference declared under `ground_truth/`, published when observed.
pub(crate) struct ReferenceSpec {
    pub topic: &'static str,
    production: Production,
}
#[derive(Clone, Copy)]
enum Production {
    /// Comparison only.
    Never,
    /// Ideal input while the corresponding real estimator is disabled.
    Unless(Estimator),
    /// Synthetic object observations needed by object filtering or localization.
    Detections,
    /// Synthetic camera motion needed by localization.
    VisualOdometry,
}
impl ReferenceSpec {
    /// Whether the simulator also publishes this reference to its production topic.
    pub fn production(&self, profile: Profile) -> bool {
        match self.production {
            Production::Never => false,
            Production::Unless(estimator) => !estimator.enabled(profile.estimators()),
            Production::Detections => profile.detections(),
            Production::VisualOdometry => profile.localization(),
        }
    }
}
macro_rules! references {
    ($($topic:literal: $production:expr;)*) => {
        &[$(ReferenceSpec { topic: $topic, production: $production }),*]
    };
}
pub(crate) const REFERENCES: &[ReferenceSpec] = {
    use {Estimator::*, Production::*};
    references! {
        "localization/estimate": Unless(Localization); // Exact 3D robot pose.
        "ground_to_field": Never; // Exact planar field pose.
        "ball_filter/ball_position": Unless(Filtering); // First scene ball, whether visible or not.
        "visual_kick/ball_position": Unless(Filtering); // First scene ball, for visual kicks.
        "obstacles": Unless(Filtering); // Goal posts and every other robot.
        "robot_to_ground": Unless(BodyState); // Physical body/ground geometry.
        "ground_to_robot": Unless(BodyState); // Physical ground/body geometry.
        "robot_kinematics": Unless(BodyState); // MuJoCo link transforms.
        "support_foot_state": Unless(BodyState); // Support foot from physical contacts.
        "head_to_left_camera_pixel": Unless(BodyState); // Physical head mount and camera intrinsics.
        "odometry/kinematic_delta": Unless(BodyState); // Planar motion between grounded samples.
        "inputs/odometry": Unless(BodyState); // Exact planar movement since the odometry origin.
        "detected_objects": Detections; // Visible objects as image boxes; the robot receives optional noise.
        "visual_odometry/current_left_camera_to_visual_odometer": VisualOdometry; // Accumulated camera motion, standing in for stereo VO.
        "balls": Never; // Every scene ball with a stable identity.
    }
};

type Runner = fn(Arc<Context>, &zenoh::Session) -> Pin<Box<dyn Future<Output = Result<()>> + Send>>;
pub(crate) struct NodeSpec {
    pub name: &'static str,
    pub run: Runner,
}
macro_rules! nodes {
    (@run $node:ident(sdk)) => { |ctx, sdk| $node::run_boxed(ctx, sdk.clone()) };
    (@run $node:ident) => { |ctx, _| $node::run_boxed(ctx) };
    ($($node:ident $(($session:ident))?),* $(,)?) => {
        &[$(NodeSpec {
            name: stringify!($node),
            run: nodes!(@run $node $(($session))?),
        }),*]
    };
}
pub(crate) const COMMON: &[NodeSpec] = nodes![
    led_handler,
    behavior_node,
    search_suggestor,
    ball_state_composer,
    rule_obstacle_composer,
    motion,
    motion_inference,
    hardware_interface(sdk),
    fall_detection,
    safe_pose_checker,
    button_event_bridge(sdk),
    button_event_handler,
    global_parameter_provider,
    low_state_bridge(sdk),
    whistle_filter,
    world_to_field_provider,
];
pub(crate) const NETWORK: &[NodeSpec] = nodes![
    message_handler,
    message_filter,
    game_controller_filter,
    game_controller_state_filter,
    primary_state_filter(sdk),
    player_states_receiver,
    team_ball_filter
];
pub(crate) const FILTERING: &[NodeSpec] =
    nodes![ball_filter, visual_kick_ball_selector, obstacle_filter];
pub(crate) const BODY_STATE: &[NodeSpec] = nodes![
    kinematics_provider,
    support_foot_estimator,
    ground_provider,
    camera_matrix_calculator,
    odometry
];
pub(crate) const LOCALIZATION: &[NodeSpec] = nodes![localization_3d];

#[cfg(test)]
pub(crate) fn test_profiles() -> [Profile; 8] {
    std::array::from_fn(|bits| {
        Profile::from_estimators(Estimators {
            filtering: bits & 1 != 0,
            body_state: bits & 2 != 0,
            localization: bits & 4 != 0,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn presets_are_cumulative_and_keep_all_common_nodes() {
        let mut previous = HashSet::new();
        for (profile, count) in Profile::PRESETS.into_iter().zip([23, 26, 31, 32]) {
            let names: HashSet<_> = profile.nodes().map(|node| node.name).collect();
            assert_eq!(names.len(), count);
            assert!(previous.is_subset(&names));
            for required in [
                "low_state_bridge",
                "led_handler",
                "whistle_filter",
                "world_to_field_provider",
                "message_handler",
                "button_event_handler",
                "search_suggestor",
            ] {
                assert!(names.contains(required));
            }
            previous = names;
        }
    }

    #[test]
    fn all_estimator_combinations_preserve_production_owners() {
        let names: HashSet<_> = REFERENCES.iter().map(|reference| reference.topic).collect();
        assert_eq!(names.len(), REFERENCES.len());
        for profile in test_profiles() {
            for (topics, perfect) in [
                (
                    &[
                        "ball_filter/ball_position",
                        "visual_kick/ball_position",
                        "obstacles",
                    ][..],
                    !profile.filtering(),
                ),
                (
                    &[
                        "robot_to_ground",
                        "ground_to_robot",
                        "robot_kinematics",
                        "support_foot_state",
                        "head_to_left_camera_pixel",
                        "inputs/odometry",
                        "odometry/kinematic_delta",
                    ],
                    !profile.body_state(),
                ),
                (&["localization/estimate"], !profile.localization()),
            ] {
                for topic in topics {
                    assert_eq!(profile.publishes(topic), perfect, "{profile:?}: {topic}");
                }
            }
            assert_eq!(
                profile.publishes("detected_objects"),
                profile.filtering() || profile.localization()
            );
            assert_eq!(
                profile.publishes("visual_odometry/current_left_camera_to_visual_odometer"),
                profile.localization()
            );
            assert!(!profile.publishes("balls"));
            assert!(!profile.publishes("ground_to_field"));
            let nodes: Vec<_> = profile.nodes().map(|node| node.name).collect();
            assert_eq!(nodes.iter().collect::<HashSet<_>>().len(), nodes.len());
            assert!(nodes.contains(&"search_suggestor"));
            for (node, expected) in [
                ("ball_filter", profile.filtering()),
                ("visual_kick_ball_selector", profile.filtering()),
                ("obstacle_filter", profile.filtering()),
                ("kinematics_provider", profile.body_state()),
                ("support_foot_estimator", profile.body_state()),
                ("ground_provider", profile.body_state()),
                ("camera_matrix_calculator", profile.body_state()),
                ("odometry", profile.body_state()),
                ("localization_3d", profile.localization()),
            ] {
                assert_eq!(nodes.contains(&node), expected, "{profile:?}: {node}");
            }
        }
    }
    #[test]
    fn headless_preset_names_and_custom_choices_round_trip() {
        for (profile, name) in Profile::PRESETS.into_iter().zip([
            "motion_behavior",
            "filtering",
            "body_state_odometry",
            "localization",
        ]) {
            let saved = serde_json::Value::String(name.into());
            assert_eq!(serde_json::to_value(profile).unwrap(), saved);
            assert_eq!(serde_json::from_value::<Profile>(saved).unwrap(), profile);
            assert_eq!(Profile::from_estimators(profile.estimators()), profile);
        }
        for profile in test_profiles() {
            assert_eq!(
                serde_json::from_value::<Profile>(serde_json::to_value(profile).unwrap()).unwrap(),
                profile
            );
        }
    }
}
