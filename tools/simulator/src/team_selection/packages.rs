//! Host compatibility, Nix invocation and process lifetime for a selected team.
use std::{
    io::{self, BufRead, BufReader, Read},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use color_eyre::{
    Result,
    eyre::{Context, ensure, eyre},
};
use rustix::fs::{OFlags, fcntl_setfl};
use rustix::process::{Pid, Signal, kill_process_group};

use super::{
    TeamChoice,
    progress::{Build, BuildProgress},
};

pub(super) fn prepare(
    root: &Path,
    team: TeamChoice,
    queue: &[TeamChoice],
    build_log: bool,
    cancelled: Option<&AtomicBool>,
    report: &mut impl FnMut(&BuildProgress),
) -> Result<(PathBuf, PathBuf)> {
    check_cpu(team, supports_x86_64_v3())?;
    let mut build = Build::new(team, queue, build_log);
    report(&build.progress);
    let result = build_package(root, &mut build, cancelled, Path::new("nix"), report);
    build.finish(result.is_ok());
    result
}

fn check_cpu(team: TeamChoice, supports_v3: bool) -> Result<()> {
    ensure!(
        !matches!(team, TeamChoice::Bhuman | TeamChoice::RoboEireann) || supports_v3,
        "The {} package requires x86-64-v3 (including AVX2). Select another team or supply a compatible build with --external-player.",
        team.name()
    );
    Ok(())
}

#[cfg(not(target_arch = "x86_64"))]
fn supports_x86_64_v3() -> bool {
    false
}

#[cfg(target_arch = "x86_64")]
fn supports_x86_64_v3() -> bool {
    use std::arch::{is_x86_feature_detected as has, x86_64::__cpuid};

    // The psABI levels are cumulative. Rust checks OS support for AVX, but
    // has no feature name for LAHF/SAHF in long mode (extended leaf 1, bit 0).
    __cpuid(0x8000_0001).ecx & 1 != 0
        && has!("cmpxchg16b")
        && has!("popcnt")
        && has!("sse3")
        && has!("ssse3")
        && has!("sse4.1")
        && has!("sse4.2")
        && has!("avx")
        && has!("avx2")
        && has!("bmi1")
        && has!("bmi2")
        && has!("f16c")
        && has!("fma")
        && has!("lzcnt")
        && has!("movbe")
}

fn build_package(
    root: &Path,
    build: &mut Build,
    cancelled: Option<&AtomicBool>,
    nix: &Path,
    report: &mut impl FnMut(&BuildProgress),
) -> Result<(PathBuf, PathBuf)> {
    let team = build.progress.team;
    ensure!(
        !cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)),
        "Team preparation cancelled"
    );
    let (package, binary) = match team {
        TeamChoice::Bhuman => ("simulator-bhuman", "k1-soccer"),
        TeamChoice::Nubots => ("simulator-nubots", "k1-nubots"),
        TeamChoice::RoboEireann => ("simulator-roboeireann", "k1-roboeireann"),
        TeamChoice::Hulks => return Err(eyre!("HULKs runs in process")),
    };
    let name = team.name();
    // One GC root per worktree and team. Nix shares the actual builds across worktrees.
    let links = Path::new("target/simulator-teams");
    std::fs::create_dir_all(root.join(links))?;
    let link = links.join(package);
    let mut command = Command::new(nix);
    command
        .current_dir(root)
        .env_remove("LD_LIBRARY_PATH")
        .args([
            "--extra-experimental-features",
            "nix-command flakes",
            "build",
            "--log-format",
            "internal-json",
            "--print-build-logs",
            "--no-update-lock-file",
            "--accept-flake-config",
            "--out-link",
        ])
        .arg(&link)
        .arg(format!(".#{package}"));
    // Poll diagnostics alongside cancellation, including when a builder goes quiet.
    let (reader, writer) = io::pipe()?;
    fcntl_setfl(&reader, OFlags::NONBLOCK)?;
    command.stderr(writer);
    if cancelled.is_some() {
        command.process_group(0);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                eyre!("Preparing {name} requires Nix. Install Nix and put nix on PATH.")
            } else {
                eyre!("Could not start Nix for {name}: {error}")
            }
        })?;
    drop(command);
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let status = loop {
        // Drain once after exit, even for an instant cache hit or an early error.
        let status = child.try_wait()?;
        // Bound each pass so even a continuous writer cannot starve cancellation.
        let mut batch = reader.by_ref().take(256 * 1024);
        let mut changed = false;
        while batch.limit() > 0 {
            match batch.read_until(b'\n', &mut line) {
                Ok(0) if line.is_empty() => break,
                // read_until also stops at the byte limit, potentially inside JSON.
                Ok(_) if batch.limit() == 0 && !line.ends_with(b"\n") => break,
                Ok(_) => {
                    build.line(&String::from_utf8_lossy(&line), package);
                    changed = true;
                    line.clear();
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e.into());
                }
            }
        }
        if changed {
            report(&build.progress);
        }
        build.terminal();
        if let Some(status) = status {
            if batch.limit() == 0 {
                continue;
            }
            break status;
        }
        if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            // Let Nix cancel its build request before forcing the client to exit.
            let group = Pid::from_child(&child);
            let _ = kill_process_group(group, Signal::INT);
            std::thread::sleep(Duration::from_secs(1));
            let _ = kill_process_group(group, Signal::KILL);
            child.wait()?;
            return Err(eyre!("Team preparation cancelled"));
        }
        // Drain bursts promptly without spinning during long compiler invocations.
        if !changed && batch.limit() > 0 {
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    if !status.success() {
        return Err(eyre!(
            "Failed to prepare {name} ({status})\n{}",
            build.diagnostics()
        ));
    }
    // Resolve the link once so all slots and restarts use the same immutable output.
    let output = root
        .join(link)
        .canonicalize()
        .wrap_err_with(|| format!("Nix did not create an output link for {name}"))?;
    let player = output.join("bin").join(binary);
    let directory = output.join("share/simulator");
    ensure!(
        player.is_file() && directory.is_dir(),
        "Incomplete {name} package at {}",
        output.display()
    );
    Ok((player, directory))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn packaged_bhuman_and_roboeireann_require_v3() {
        let error = check_cpu(TeamChoice::Bhuman, false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("x86-64-v3") && error.contains("--external-player"));
        check_cpu(TeamChoice::Bhuman, true).unwrap();
        assert!(check_cpu(TeamChoice::RoboEireann, false).is_err());
        check_cpu(TeamChoice::RoboEireann, true).unwrap();
        check_cpu(TeamChoice::Nubots, false).unwrap();
    }

    fn helper(script: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("nix");
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        root
    }

    fn prepare(
        root: &Path,
        team: TeamChoice,
        cancelled: Option<&AtomicBool>,
    ) -> Result<(PathBuf, PathBuf)> {
        build_package(
            root,
            &mut Build::new(team, &[team], false),
            cancelled,
            &root.join("nix"),
            &mut |_| {},
        )
    }

    #[test]
    fn resolves_the_active_package_and_its_read_only_assets() {
        let root = helper(
            r#"
            test -z "${LD_LIBRARY_PATH-}"
            while [ "$1" != --out-link ]; do shift; done
            test "$3" = ".#simulator-nubots"
            mkdir -p store/bin store/share/simulator
            touch store/bin/k1-nubots
            ln -s "$PWD/store" "$2"
        "#,
        );
        let (binary, assets) = prepare(root.path(), TeamChoice::Nubots, None).unwrap();
        assert_eq!(binary, root.path().join("store/bin/k1-nubots"));
        assert_eq!(assets, root.path().join("store/share/simulator"));
    }

    #[test]
    fn reports_progress_before_exit_and_reassembles_partial_lines() {
        let root = helper(
            r#"
            while [ "$1" != --out-link ]; do shift; done
            echo '@nix {"action":"start","type":105,"id":5,"fields":["/nix/store/hash-simulator-bhuman-abc.drv"]}' >&2
            echo '@nix {"action":"result","type":104,"id":5,"fields":["buildPhase"]}' >&2
            printf '%s' '@nix {"action":"result","type":101,"id":5,"fields":["[7/42] ' >&2
            wait_for() {
                for n in $(seq 1 200); do
                    if test -f "$1"; then return; fi
                    sleep 0.01
                done
                exit 1
            }
            wait_for phase
            echo 'Building file.cpp"]}' >&2
            wait_for step
            mkdir -p store/bin store/share/simulator
            touch store/bin/k1-soccer
            ln -s "$PWD/store" "$2"
        "#,
        );
        let mut build = Build::new(TeamChoice::Bhuman, &[TeamChoice::Bhuman], false);
        build_package(
            root.path(),
            &mut build,
            None,
            &root.path().join("nix"),
            &mut |p| {
                if p.phase == "Compiling" {
                    fs::write(root.path().join("phase"), "").unwrap();
                }
                if p.steps == Some((7, 42)) {
                    fs::write(root.path().join("step"), "").unwrap();
                }
            },
        )
        .unwrap();
        assert!(!build.progress.output.contains("@nix"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cancellation_stops_the_build_process_group() {
        let root = helper(
            r#"
            exec 9>lock
            flock 9
            (trap '' INT; touch ready; exec sleep 10) &
            wait
        "#,
        );
        let dir = root.path();
        let cancelled = AtomicBool::new(false);
        std::thread::scope(|s| {
            let task = s.spawn(|| prepare(root.path(), TeamChoice::Bhuman, Some(&cancelled)));
            let start = std::time::Instant::now();
            while !dir.join("ready").exists() {
                assert!(start.elapsed() < Duration::from_secs(3));
                std::thread::sleep(Duration::from_millis(10));
            }
            cancelled.store(true, Ordering::Release);
            assert!(
                task.join()
                    .unwrap()
                    .unwrap_err()
                    .to_string()
                    .contains("cancelled")
            );
            let lock = fs::File::open(dir.join("lock")).unwrap();
            while lock.try_lock().is_err() {
                assert!(
                    start.elapsed() < Duration::from_secs(4),
                    "build lock still held"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        });
    }

    #[test]
    fn missing_nix_and_failed_builds_do_not_fall_back_to_system_tools() {
        let root = tempfile::tempdir().unwrap();
        let err = prepare(root.path(), TeamChoice::Bhuman, None).unwrap_err();
        assert!(err.to_string().contains("requires Nix"));
        let root = helper("exit 0");
        let err = prepare(root.path(), TeamChoice::Bhuman, None).unwrap_err();
        assert!(err.to_string().contains("output link"));
        let root = helper("printf '%05000d\nfailed to compile\n' 0 >&2; exit 42");
        let err = prepare(
            root.path(),
            TeamChoice::Nubots,
            Some(&AtomicBool::new(false)),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("42")
                && err.contains("--build-log")
                && err.ends_with("failed to compile\n")
        );
        assert!(err.len() < 4300);
    }
}
