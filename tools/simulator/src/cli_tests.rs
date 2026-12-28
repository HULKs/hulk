use super::*;
use crate::Arguments;
use clap::{CommandFactory, FromArgMatches};
use simulator::{Division, TeamId};

fn parse(options: &str) -> Result<Arguments> {
    let matches = Arguments::command()
        .try_get_matches_from(std::iter::once("simulator").chain(options.split_whitespace()))?;
    let mut args = Arguments::from_arg_matches(&matches)?;
    args.resolve(&matches)?;
    Ok(args)
}

fn opponent(number: u8) -> RobotId {
    RobotId {
        team: TeamId::Opponents,
        number,
    }
}

fn fake_team(team: TeamChoice) -> Result<(PathBuf, PathBuf)> {
    Ok((format!("{}/player", team.name()).into(), team.name().into()))
}

#[test]
fn windowed_five_against_bhuman() {
    Arguments::command().debug_assert();
    let args = parse("--vs bhuman --players 5 --field middle").unwrap();
    assert!(args.start && !args.headless);
    assert_eq!(args.settings.location, "hsl_middle");
    assert_eq!(args.settings.competition.division, Division::Middle);
    assert_eq!(args.settings.robot_count, 5);
    let roster = args.settings.roster(fake_team).unwrap();
    assert_eq!(roster.names.0, ["HULKs", "B-Human"]);
    assert_eq!(roster.players.len(), 5);
    for (number, (id, player)) in (1..=5).zip(roster.players) {
        assert_eq!(id, opponent(number));
        assert!(!player.world);
        assert!(player.reply_timeout.is_none());
    }
}

#[test]
fn timed_match_uses_each_teams_working_directory_and_capabilities() {
    let args =
        parse("--home B-Human --away NUbots --players 3 --field small --seconds 120 --world")
            .unwrap();
    assert!(args.headless && !args.start);
    assert_eq!(args.settings.competition.division, Division::Small);
    let roster = args.settings.roster(fake_team).unwrap();
    assert_eq!(roster.players.len(), 6);
    for (id, player) in roster.players {
        let home = id.team == TeamId::Hulks;
        assert_eq!(player.world, home);
        assert_eq!(
            player.default_camera_features,
            if home {
                simulator::CameraFeatures::All
            } else {
                simulator::CameraFeatures::ObjectsOnly
            }
        );
        assert_eq!(
            player.directory,
            Path::new(if home { "B-Human" } else { "NUbots" })
        );
        assert_eq!(
            player.reply_timeout,
            (!home).then_some(Duration::from_secs(15))
        );
    }
}

#[test]
fn roboeireann_uses_detections_on_either_side() {
    for flags in [
        "--vs roboeireann --home bhuman",
        "--vs bhuman --home RoboÉireann",
    ] {
        let args = parse(&format!("{flags} --players 3 --field small --world")).unwrap();
        let roster = args.settings.roster(fake_team).unwrap();
        assert_eq!(roster.players.len(), 6);
        for (id, player) in roster.players {
            let is_re = roster.names.get(id.team) == "RoboÉireann";
            assert_eq!(is_re, player.directory == Path::new("RoboÉireann"));
            assert_eq!(player.world, !is_re);
            assert_eq!(
                player.default_camera_features,
                simulator::CameraFeatures::All
            );
        }
    }
}

#[test]
fn native_hulks_never_prepare_an_adapter() {
    let args = parse("--players 2 --field medium --division small").unwrap();
    assert_eq!(args.settings.location, "hsl_middle");
    assert_eq!(args.settings.competition.division, Division::Small);
    let roster = args.settings.roster(|_| panic!()).unwrap();
    assert!(roster.players.is_empty());
}

#[test]
fn restored_teams_are_only_prepared_for_active_slots_on_gui_start() {
    let mut args = parse("").unwrap();
    assert!(!args.start && !args.headless);
    let initial = args.settings.roster(|_| panic!()).unwrap();
    assert!(initial.players.is_empty());
    args.settings.teams = TeamSelection {
        home: TeamChoice::Hulks,
        away: TeamChoice::Bhuman,
    };
    args.settings.opponent_count = 0;
    let empty = args.settings.roster(|_| panic!()).unwrap();
    assert!(empty.players.is_empty());
    args.settings.opponent_count = 2;
    let active = args.settings.roster(fake_team).unwrap();
    assert_eq!(active.players.len(), 2);
    assert_eq!(active.names.0, ["HULKs", "B-Human"]);
}

#[test]
fn overrides_win_before_builds_and_have_their_own_directory() {
    let args = parse("--home nubots --vs bhuman --external-player hulks/1=/bin/sh --external-cwd /tmp --external-timeout-ms 42").unwrap();
    let roster = args
        .settings
        .roster(|team| {
            assert_eq!(team, TeamChoice::Bhuman);
            fake_team(team)
        })
        .unwrap();
    assert!(args.start && !args.headless);
    assert_eq!(roster.names.0, ["Custom", "B-Human"]);
    assert!(!roster.players[&RobotId::FIRST].packaged);
    assert!(roster.players[&opponent(1)].packaged);
    assert_eq!(roster.players[&RobotId::FIRST].directory, Path::new("/tmp"));
    assert_eq!(roster.players[&opponent(1)].directory, Path::new("B-Human"));
    assert!(
        roster
            .players
            .values()
            .all(|p| p.reply_timeout == Some(Duration::from_millis(42)))
    );
}

#[test]
fn retry_keeps_cli_options_and_checks_the_edited_lineup_before_building() {
    let mut args = parse("--vs bhuman --players 2 --external-player opponents/2=/bin/sh --external-cwd /tmp --world --external-timeout-ms 42").unwrap();
    let initial = args.settings.roster(fake_team).unwrap();
    let next = args.settings.roster(fake_team).unwrap();
    assert_eq!(next.players.len(), 2);
    for (id, a) in initial.players {
        let b = &next.players[&id];
        assert_eq!(a.executable, b.executable);
        assert_eq!(a.directory, b.directory);
        assert!(b.world);
        assert_eq!(b.reply_timeout, Some(Duration::from_millis(42)));
    }
    args.settings.opponent_count = 1;
    assert!(
        args.settings
            .roster(|_| panic!("unexpected build"))
            .is_err()
    );
    assert!(
        !serde_json::to_string(&args.settings)
            .unwrap()
            .contains("/bin/sh")
    );
}

#[test]
fn each_adapter_is_built_once_even_when_playing_itself() {
    let args = parse("--home bhuman --vs bhuman --robots 2 --opponents 3").unwrap();
    let mut builds = 0;
    let roster = args
        .settings
        .roster(|team| {
            builds += 1;
            fake_team(team)
        })
        .unwrap();
    assert_eq!(builds, 1);
    assert_eq!(roster.players.len(), 5);
    assert_eq!(roster.names.labels(true), ["B-H 24", "B-H 5"]);
    assert_eq!(roster.names.labels(false), ["B-HUMAN HOME", "B-HUMAN AWAY"]);
}

#[test]
fn original_match_and_motion_flags_remain_usable() {
    let args = parse("--headless --location hsl_middle --division middle --advanced true --robots 5 --opponents 5 --seconds 120 --external-cwd /tmp --external-player opponents/5=/bin/sh --external-world").unwrap();
    let roster = args.settings.roster(|_| panic!()).unwrap();
    assert_eq!(roster.players.len(), 1);
    assert!(roster.players[&opponent(5)].world);
    assert!(
        parse("--external /bin/sh --external-cwd /tmp")
            .unwrap()
            .headless
    );
}

#[test]
fn invalid_options_fail_before_provisioning() {
    for options in [
        "--start --seconds 10",
        "--seconds 0",
        "--players 0",
        "--players 6",
        "--players 1 --robots 3",
        "--vs bhuman --opponents 0",
        "--field large --location smd",
        "--external-player hulks/1=",
        "--external-player opponents/9=/bin/sh",
        "--vs nubots --external /bin/sh",
        "--vs nubots --world",
        "--vs roboeireann --world",
        "--home bhuman --external-player hulks/1=/bin/sh --external-player hulks/1=/bin/sh",
        "--vs bhuman --external-player opponents/2=/bin/sh",
        "--vs bhuman --external-cwd /tmp",
        "--headless --external-timeout-ms 3000",
    ] {
        let result = parse(options).and_then(|args| args.settings.roster(|_| panic!("{options}")));
        assert!(result.is_err(), "{options}");
    }
}

#[test]
fn recording_requires_a_native_slot_after_overrides() {
    for flags in [
        "--home bhuman --vs nubots --players 2",
        "--vs bhuman --players 1 --external-player hulks/1=/bin/sh",
    ] {
        assert!(
            parse(&format!("{flags} --record"))
                .err()
                .unwrap()
                .to_string()
                .contains("HULKs")
        );
        assert_eq!(
            parse(&format!("{flags} --record false"))
                .unwrap()
                .settings
                .hulk_players(),
            0
        );
    }
    let mixed =
        parse("--vs bhuman --players 2 --external-player hulks/1=/bin/sh --record true").unwrap();
    assert_eq!(mixed.settings.hulk_players(), 1);
}
