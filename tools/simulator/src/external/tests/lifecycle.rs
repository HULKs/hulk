use super::*;

#[test]
fn rejects_a_runtime_that_cannot_drive_player_io_during_startup() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let error = Team::new(&runtime, small_field(), Default::default())
        .err()
        .expect("a single-threaded runtime cannot drive player I/O");
    assert!(error.to_string().contains("multithreaded Tokio runtime"));
}

#[test]
fn mixed_startup_reports_the_failing_opponent() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut config = small_field();
    config.opponent_count = 1;
    let id = RobotId {
        team: crate::TeamId::Opponents,
        number: 1,
    };
    let player = ExternalPlayer::new("/bin/false", "/");
    let roster = crate::Roster {
        players: [(id, player)].into(),
        ..Default::default()
    };
    let error = Team::new(&runtime, config, roster)
        .err()
        .expect("client should fail before connecting");
    let message = format!("{error:#}");
    assert!(
        message.contains("opponents/1") && message.contains("before connecting"),
        "{message}"
    );
}

#[test]
#[ignore = "requires Python bindings and HULK models"]
fn twix_follows_only_native_players_with_an_external_home_team() {
    use tokio::time::timeout;

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("action"), "").unwrap();
    let mut config = small_field();
    config.opponent_count = 2;
    let player = ExternalPlayer::new(client("probe.py"), dir.path());
    let roster = crate::Roster {
        players: [(RobotId::FIRST, player)].into(),
        ..Default::default()
    };
    let team = Team::new(&runtime, config, roster).unwrap();
    let members = team.members();
    let _selection = team.publish_selection().unwrap();
    runtime.block_on(async {
        let selection = members[1]
            .hulk()
            .node()
            .subscriber::<String>("/simulator/selected_namespace")
            .qos(crate::observations::retained_qos())
            .build()
            .await
            .unwrap();
        let next = || timeout(Duration::from_secs(5), selection.recv());
        assert_eq!(next().await.unwrap().unwrap(), "/opponents/1");
        team.select(members[2].id);
        assert_eq!(next().await.unwrap().unwrap(), "/opponents/2");
        team.select(RobotId::FIRST);
        assert_eq!(team.selected().unwrap().id, RobotId::FIRST);
        assert!(
            timeout(Duration::from_millis(100), selection.recv())
                .await
                .is_err()
        );
        team.select(members[2].id);
        assert_eq!(next().await.unwrap().unwrap(), "/opponents/2");
    });
    team.stop_external(false).unwrap();
}

#[test]
#[ignore = "requires Python bindings, see external/README.md"]
fn shutdown_interrupts_slow_players_and_reports_failing_peers_in_either_order() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for actions in [
        &["timeout"][..],
        &["timeout", "disconnect"],
        &["disconnect", "timeout"],
        &["hang_exit"; 5],
    ] {
        let mut config = small_field();
        config.robot_count = actions.len() as u8;
        let dirs: Vec<_> = actions
            .iter()
            .map(|action| {
                let dir = tempfile::tempdir().unwrap();
                fs::write(dir.path().join("action"), action).unwrap();
                dir
            })
            .collect();
        let players = dirs
            .iter()
            .enumerate()
            .map(|(index, dir)| {
                let id = RobotId {
                    team: crate::TeamId::Hulks,
                    number: index as u8 + 1,
                };
                let player = ExternalPlayer {
                    reply_timeout: Some(Duration::from_secs(8)),
                    ..ExternalPlayer::new(client("probe.py"), dir.path())
                };
                (id, player)
            })
            .collect();
        let roster = crate::Roster {
            players,
            ..Default::default()
        };
        let team = Team::new(&runtime, config, roster).unwrap();
        assert!(team.publish_selection().is_none());
        let (_app, physics) = headless::scene(&team, true);
        let start = Instant::now();
        if actions.len() == 1 {
            physics.lock().mode = SimulationMode::Running;
            let mut worker = PhysicsWorker::start_team(physics, team.clone());
            while fs::read_to_string(dirs[0].path().join("trace"))
                .unwrap()
                .lines()
                .count()
                < 2
            {
                assert!(start.elapsed() < Duration::from_secs(3));
                thread::sleep(Duration::from_millis(5));
            }
            worker.stop();
            team.stop_external(false).unwrap();
        } else if actions.contains(&"hang_exit") {
            // Five serial exit timeouts would exceed the four-second bound below.
            let error = headless::run_for(physics, &team, Duration::from_millis(2)).unwrap_err();
            assert!(
                error.to_string().contains("client did not exit"),
                "{error:#}"
            );
        } else {
            let error = headless::run_for(physics, &team, Duration::from_millis(2)).unwrap_err();
            let failed = actions.iter().position(|a| *a == "disconnect").unwrap() + 1;
            assert!(
                error
                    .to_string()
                    .contains(&format!("hulks/{failed}: failed to read")),
                "{error}"
            );
        }
        assert!(start.elapsed() < Duration::from_secs(4), "{actions:?}");
        for member in team.members() {
            assert!(
                member
                    .into_external()
                    .session
                    .try_lock()
                    .unwrap()
                    .child
                    .id()
                    .is_none()
            );
        }
    }
}
