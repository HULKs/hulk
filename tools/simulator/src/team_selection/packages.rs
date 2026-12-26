//! Host compatibility, Nix invocation and process lifetime for a selected team.
use std::{
    io::{Read, Seek, SeekFrom},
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
use rustix::process::{Pid, Signal, kill_process_group};

use super::TeamChoice;

pub fn prepare_team(
    root: &Path,
    team: TeamChoice,
    build_log: bool,
    cancelled: Option<&AtomicBool>,
) -> Result<(PathBuf, PathBuf)> {
    check_cpu(team, supports_x86_64_v3())?;
    build_package(root, team, build_log, cancelled, Path::new("nix"))
}

fn check_cpu(team: TeamChoice, supports_v3: bool) -> Result<()> {
    ensure!(
        team != TeamChoice::Bhuman || supports_v3,
        "The B-Human package requires x86-64-v3 (including AVX2). Select another team or supply a compatible build with --external-player."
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
    team: TeamChoice,
    build_log: bool,
    cancelled: Option<&AtomicBool>,
    nix: &Path,
) -> Result<(PathBuf, PathBuf)> {
    ensure!(
        !cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)),
        "Team preparation cancelled"
    );
    let (package, binary) = match team {
        TeamChoice::Bhuman => ("simulator-bhuman", "k1-soccer"),
        TeamChoice::Nubots => ("simulator-nubots", "k1-nubots"),
        TeamChoice::Hulks => return Err(eyre!("HULKs runs in process")),
    };
    let name = team.name();
    eprintln!("Preparing {name}. The first build can take several minutes.");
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
            "--no-update-lock-file",
            "--accept-flake-config",
            "--out-link",
        ])
        .arg(&link)
        .arg(format!(".#{package}"));
    // Avoid filling a pipe while the GUI polls for cancellation.
    let mut log = tempfile::tempfile()?;
    if build_log {
        command.arg("--print-build-logs");
    } else {
        command.stderr(log.try_clone()?);
    }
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
    if let Some(cancelled) = cancelled {
        while child.try_wait()?.is_none() {
            if cancelled.load(Ordering::Acquire) {
                // Let Nix cancel its build request before forcing the client to exit.
                let group = Pid::from_child(&child);
                let _ = kill_process_group(group, Signal::INT);
                std::thread::sleep(Duration::from_secs(1));
                let _ = kill_process_group(group, Signal::KILL);
                child.wait()?;
                return Err(eyre!("Team preparation cancelled"));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let status = child.wait()?;
    if !status.success() {
        // Keep a failed build's diagnostics short enough to display in setup.
        let skip = if cancelled.is_some() {
            log.metadata()?.len().saturating_sub(4096)
        } else {
            0
        };
        log.seek(SeekFrom::Start(skip))?;
        let mut errors = Vec::new();
        log.read_to_end(&mut errors)?;
        let hint = if skip > 0 {
            "Run with --build-log for the complete output.\n… "
        } else {
            ""
        };
        return Err(eyre!(
            "Failed to prepare {name} ({status})\n{hint}{}",
            String::from_utf8_lossy(&errors)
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
    fn only_packaged_bhuman_requires_v3() {
        let error = check_cpu(TeamChoice::Bhuman, false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("x86-64-v3") && error.contains("--external-player"));
        check_cpu(TeamChoice::Bhuman, true).unwrap();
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
        build_package(root, team, false, cancelled, &root.join("nix"))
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
