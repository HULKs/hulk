//! Match configuration and command-line overrides.
use color_eyre::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::{
    BallSize, Competition, Configuration, FieldConfiguration, Graphics, Profile, RefereeMode,
};

#[derive(clap::Args, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// HULKs players (1 to 5).
    #[arg(
        long = "robots", value_name = "N", default_value_t = Self::default().robot_count,
        value_parser = clap::value_parser!(u8).range(1..=5)
    )]
    pub(crate) robot_count: u8,
    /// Opposing players (0 to 5).
    #[arg(
        long = "opponents", value_name = "N", default_value_t = Self::default().opponent_count,
        value_parser = clap::value_parser!(u8).range(0..=5)
    )]
    pub(crate) opponent_count: u8,
    /// Field location in the parameter tree.
    #[arg(long, default_value_t = Self::default().location)]
    pub(crate) location: String,
    /// Ball size. Use location for the field default.
    #[arg(long, value_enum, default_value_t)]
    pub(crate) ball: BallSize,
    /// Use the built-in referee or connect to a GameController.
    #[arg(long, value_enum, default_value_t)]
    pub(crate) referee: RefereeMode,
    #[command(flatten)]
    pub(crate) competition: Competition,
    /// Choose which estimators run on the robots.
    #[arg(long, value_enum, default_value_t)]
    pub(crate) profile: Profile,
    /// Record each robot to MCAP.
    #[arg(
        long = "record", value_name = "BOOL", action = clap::ArgAction::Set,
        num_args = 0..=1, default_missing_value = "true", default_value_t = Self::default().mcap_enabled
    )]
    pub(crate) mcap_enabled: bool,
    #[command(flatten)]
    pub(crate) graphics: Graphics,
    /// Root of the robot parameter tree.
    #[arg(long, default_value_os_t = Self::default().parameter_root)]
    pub(crate) parameter_root: PathBuf,
    /// Directory containing the neural network models.
    #[arg(long, default_value_os_t = Self::default().model_directory)]
    pub(crate) model_directory: PathBuf,
}
impl Default for Settings {
    fn default() -> Self {
        let etc = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join("etc");
        Self {
            parameter_root: etc.join("parameters"),
            model_directory: etc.join("neural_networks"),
            robot_count: 1,
            opponent_count: 0,
            location: "incheon_small".into(),
            profile: Profile::default(),
            referee: RefereeMode::default(),
            competition: Competition::default(),
            ball: BallSize::default(),
            mcap_enabled: false,
            graphics: Graphics::default(),
        }
    }
}
impl Settings {
    pub fn configuration(&self, router: Option<String>) -> Result<Configuration> {
        let field =
            FieldConfiguration::load(&self.parameter_root, &self.location)?.with_ball(self.ball);
        Ok(Configuration {
            parameter_root: self.parameter_root.clone(),
            model_directory: self.model_directory.clone(),
            robot_count: self.robot_count,
            opponent_count: self.opponent_count,
            location: self.location.clone(),
            field,
            router,
            profile: self.profile,
            referee: self.referee,
            competition: self.competition,
            mcap_enabled: Some(self.mcap_enabled),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Division, scene::Quality};
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        settings: Settings,
    }

    #[test]
    fn cli_and_setup_have_the_same_defaults() {
        let settings = Cli::parse_from(["simulator"]).settings;
        assert_eq!(
            serde_json::to_value(&settings).unwrap(),
            serde_json::to_value(Settings::default()).unwrap()
        );
        assert_eq!(settings.referee, RefereeMode::Automatic);
        assert_eq!(settings.profile, Profile::MotionBehavior);
        assert_eq!(settings.graphics.quality, Quality::Full);
        assert!(settings.graphics.stadium);
        assert!(!settings.mcap_enabled);
    }

    #[test]
    fn cli_overrides_each_setup_field() {
        let settings = Cli::parse_from([
            "simulator",
            "--robots",
            "4",
            "--opponents",
            "2",
            "--location",
            "hsl_middle",
            "--referee",
            "external",
            "--division",
            "small",
            "--advanced",
            "false",
            "--ball",
            "size4",
            "--record",
            "--graphics",
            "reduced",
            "--stadium",
            "false",
            "--parameter-root",
            "parameters",
            "--model-directory",
            "models",
            "--profile",
            "body-only",
        ])
        .settings;
        assert_eq!((settings.robot_count, settings.opponent_count), (4, 2));
        assert_eq!(settings.location, "hsl_middle");
        assert_eq!(settings.referee, RefereeMode::External);
        assert_eq!(
            settings.competition,
            Competition {
                division: Division::Small,
                advanced: false
            }
        );
        assert_eq!(settings.ball, BallSize::Size4);
        assert!(settings.mcap_enabled);
        assert_eq!(settings.graphics.quality, Quality::Reduced);
        assert!(!settings.graphics.stadium);
        assert_eq!(settings.parameter_root, PathBuf::from("parameters"));
        assert_eq!(settings.model_directory, PathBuf::from("models"));
        assert_eq!(settings.profile, Profile::BodyOnly);
    }

    #[test]
    fn settings_survive_serialization() {
        for bits in 0..8 {
            let settings = Settings {
                profile: Profile::from_estimators(crate::Estimators {
                    filtering: bits & 1 != 0,
                    body_state: bits & 2 != 0,
                    localization: bits & 4 != 0,
                }),
                competition: Competition {
                    division: Division::Middle,
                    advanced: false,
                },
                ball: BallSize::Size4,
                mcap_enabled: bits & 1 != 0,
                graphics: Graphics {
                    quality: [Quality::Full, Quality::Reduced][bits % 2],
                    stadium: bits & 2 != 0,
                },
                ..Settings::default()
            };
            let value = serde_json::to_value(&settings).unwrap();
            let saved: Settings = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(serde_json::to_value(saved).unwrap(), value);
        }
    }
}
