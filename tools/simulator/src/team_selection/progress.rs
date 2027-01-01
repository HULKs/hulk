//! Translate Nix activities into per-package progress for both front ends.
use std::{collections::BTreeMap, time::Instant};

use indicatif::{ProgressBar, ProgressStyle};
use serde_json::Value;

use super::TeamChoice;

const COMPILING: &str = "Compiling";

/// Latest state of the active package. Earlier entries in the sorted queue are ready.
#[derive(Clone)]
pub struct BuildProgress {
    pub team: TeamChoice,
    pub queue: Vec<TeamChoice>,
    pub started: Instant,
    pub phase: &'static str,
    pub steps: Option<(u64, u64)>,
    pub detail: String,
    pub output: String,
}

pub(super) struct Build {
    pub progress: BuildProgress,
    activity: Option<u64>,
    dependencies: BTreeMap<u64, String>,
    verbose: bool,
    truncated: bool,
    bar: ProgressBar,
    last: (String, u64),
}

impl Build {
    pub fn new(team: TeamChoice, queue: &[TeamChoice], verbose: bool) -> Self {
        let bar = if verbose {
            ProgressBar::hidden()
        } else {
            ProgressBar::new_spinner()
        }
        .with_prefix(team.name());
        let mut build = Self {
            progress: BuildProgress {
                team,
                queue: queue.to_vec(),
                started: Instant::now(),
                phase: "Checking package",
                steps: None,
                detail: String::new(),
                output: String::new(),
            },
            activity: None,
            dependencies: BTreeMap::new(),
            verbose,
            truncated: false,
            bar,
            last: Default::default(),
        };
        build.terminal();
        build
    }

    fn phase(&mut self, phase: &'static str) {
        self.progress.phase = phase;
        self.progress.steps = None;
        self.progress.detail.clear();
    }

    fn show_dependencies(&mut self) {
        if self.dependencies.is_empty() {
            self.phase("Preparing package");
        } else {
            self.phase("Building dependencies");
            self.progress.detail = self
                .dependencies
                .values()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
        }
    }

    // Activity and result IDs from Nix's logging.hh. Unknown events are optional:
    // only the exit status and the validated output link determine success.
    pub fn line(&mut self, line: &str, package: &str) {
        let Some(event) = line
            .strip_prefix("@nix ")
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
        else {
            self.log(line);
            return;
        };
        let id = event["id"].as_u64();
        let field = event["fields"][0].as_str().unwrap_or_default();
        match (event["action"].as_str(), event["type"].as_u64()) {
            (Some("msg"), _) => self.log(event["msg"].as_str().unwrap_or_default()),
            // actBuild. Dependencies may overlap, and each has its own Ninja counter.
            (Some("start"), Some(105)) if self.activity.is_none() => {
                self.log(event["text"].as_str().unwrap_or_default());
                let Some(id) = id else { return };
                let name = field.rsplit('/').next().unwrap_or(field);
                let name = name
                    .split_once('-')
                    .map_or(name, |(_, name)| name)
                    .trim_end_matches(".drv");
                if name
                    .strip_prefix(package)
                    .is_some_and(|v| v.starts_with('-'))
                {
                    self.activity = Some(id);
                    self.phase("Preparing sources");
                } else {
                    self.dependencies.insert(id, name.to_owned());
                    self.show_dependencies();
                }
            }
            (Some("stop"), _) if self.activity.is_none() => {
                if id.is_some_and(|id| self.dependencies.remove(&id).is_some()) {
                    self.show_dependencies();
                }
            }
            (Some("start"), Some(kind))
                if self.activity.is_none() && self.dependencies.is_empty() =>
            {
                self.phase(match kind {
                    // actCopyPath, actFileTransfer, actSubstitute and actFetchTree.
                    100 | 101 | 108 | 112 => "Downloading",
                    111 => "Waiting for builder",
                    _ => return,
                });
                self.log(event["text"].as_str().unwrap_or_default());
            }
            // resSetPhase
            (Some("result"), Some(104)) if id.is_some() && id == self.activity => {
                self.phase(match field {
                    "configurePhase" => "Configuring",
                    "buildPhase" => COMPILING,
                    "checkPhase" | "installCheckPhase" => "Testing",
                    "installPhase" | "fixupPhase" => "Installing",
                    _ => return,
                });
            }
            // resPostBuildLogLine
            (Some("result"), Some(107)) => self.log(field),
            // resBuildLogLine
            (Some("result"), Some(101)) => {
                self.log(field);
                if id.is_some()
                    && id == self.activity
                    && self.progress.phase == COMPILING
                    && let Some((done, total, detail)) = ninja_step(field)
                {
                    self.progress.steps = Some((done, total));
                    self.progress.detail = detail.to_owned();
                }
            }
            _ => {}
        }
    }

    fn log(&mut self, line: &str) {
        let line = console::strip_ansi_codes(line.trim_end());
        if self.verbose {
            eprintln!("{line}");
        }
        let output = &mut self.progress.output;
        output.push_str(&line);
        output.push('\n');
        if output.len() > 4096 {
            self.truncated = true;
            output.drain(..output.ceil_char_boundary(output.len() - 4096));
        }
    }

    pub fn diagnostics(&self) -> String {
        let hint = if self.truncated && !self.verbose {
            "Run with --build-log for the complete output.\n… "
        } else {
            ""
        };
        format!("{hint}{}", self.progress.output)
    }

    pub fn terminal(&mut self) {
        let p = &self.progress;
        let (done, total) = p.steps.unwrap_or((0, 0));
        let milestone = done.saturating_mul(10) / total.max(1);
        let message = if p.steps.is_none() && !p.detail.is_empty() {
            format!("{}  {}", p.phase, p.detail)
        } else {
            p.phase.to_owned()
        };
        let changed = self.last.0 != message;
        if self.bar.is_hidden() {
            // Keep redirected output sparse even for hundreds of compiler commands.
            if (changed || self.last.1 != milestone) && (!self.verbose || self.last.0.is_empty()) {
                let count = p
                    .steps
                    .map(|(n, t)| format!(" {n}/{t}"))
                    .unwrap_or_default();
                eprintln!("{}  {message}{count}", p.team.name());
            }
        } else {
            if changed || self.bar.length().is_some() != p.steps.is_some() {
                let template = if p.steps.is_some() {
                    "{prefix:8} {msg} [{bar:20.cyan/dim}] {pos}/{len} {percent}%  {elapsed_precise}"
                } else {
                    "{prefix:8} {spinner} {msg}  {elapsed_precise}"
                };
                self.bar
                    .set_style(ProgressStyle::with_template(template).unwrap());
                self.bar.set_message(message.clone());
            }
            if self.bar.length() != p.steps.map(|(_, total)| total) {
                if total > 0 {
                    self.bar.set_length(total);
                } else {
                    self.bar.unset_length();
                }
            }
            self.bar.set_position(done);
        }
        self.last = (message, milestone);
    }

    pub fn finish(self, success: bool) {
        self.bar.finish_and_clear();
        if success {
            eprintln!(
                "{}  Ready in {:.1}s",
                self.progress.team.name(),
                self.progress.started.elapsed().as_secs_f32()
            );
        }
    }
}

fn ninja_step(line: &str) -> Option<(u64, u64, &str)> {
    let (counts, task) = line.strip_prefix('[')?.split_once("] ")?;
    let (done, total) = counts.split_once('/')?;
    let (done, total) = (done.parse().ok()?, total.parse().ok()?);
    if total == 0 || done > total || task.starts_with("Re-checking globbed directories") {
        return None;
    }
    let detail = task
        .rsplit_once('/')
        .map_or(task, |(_, file)| file.trim_end_matches(".o"));
    Some((done, total, detail))
}

#[cfg(test)]
mod tests {
    use super::*;
    use TeamChoice::{Bhuman, Nubots};

    #[test]
    fn only_the_player_build_drives_the_counter() {
        let mut build = Build::new(Nubots, &[Bhuman, Nubots], false);
        let mut event = |json: &str| {
            build.line(&format!("@nix {json}"), "simulator-nubots");
            build.progress.clone()
        };
        let download = event(r#"{"action":"start","type":108,"id":1,"text":"copying package"}"#);
        assert_eq!(download.phase, "Downloading");
        let dependency =
            event(r#"{"action":"start","type":105,"id":2,"fields":["/nix/store/hash-fmt-1.drv"]}"#);
        assert_eq!(dependency.phase, "Building dependencies");
        assert_eq!(dependency.detail, "fmt-1");
        event(
            r#"{"action":"start","type":105,"id":4,"fields":["/nix/store/hash-onnxruntime-1.27.1.drv"]}"#,
        );
        let remaining = event(r#"{"action":"stop","id":2}"#);
        assert_eq!(remaining.detail, "onnxruntime-1.27.1");
        event(
            r#"{"action":"start","type":105,"id":3,"fields":["/nix/store/hash-simulator-nubots-abc.drv"]}"#,
        );
        event(r#"{"action":"result","type":104,"id":3,"fields":["buildPhase"]}"#);
        let compile = event(
            r#"{"action":"result","type":101,"id":3,"fields":["[42/227] Building CXX object foo/Soccer.cpp.o"]}"#,
        );
        assert_eq!(compile.steps, Some((42, 227)));
        assert_eq!(compile.detail, "Soccer.cpp");
        event(r#"{"action":"result","type":104,"id":2,"fields":["installPhase"]}"#);
        let unrelated =
            event(r#"{"action":"result","type":101,"id":2,"fields":["[4/5] Linking"]}"#);
        assert_eq!(unrelated.steps, compile.steps);
        event(r#"{"action":"result","type":104,"id":3,"fields":["checkPhase"]}"#);
        let tests =
            event(r#"{"action":"result","type":101,"id":3,"fields":["[0/1] Running tests..."]}"#);
        assert_eq!(tests.phase, "Testing");
        assert!(tests.steps.is_none() && tests.detail.is_empty());
    }

    #[test]
    fn diagnostics_are_readable_bounded_and_tolerate_unknown_events() {
        let mut build = Build::new(Bhuman, &[Bhuman], false);
        for line in [
            &"é".repeat(3000),
            "@nix not JSON",
            r#"@nix {"action":"result","type":9999}"#,
            r#"@nix {"action":"msg","msg":"\u001b[31mfailed\u001b[0m"}"#,
            "nix: error loading library",
        ] {
            build.line(line, "simulator-bhuman");
        }
        assert!(build.progress.output.len() <= 4096);
        assert!(
            build
                .diagnostics()
                .ends_with("@nix not JSON\nfailed\nnix: error loading library\n")
        );
        assert!(ninja_step("[9/0] broken").is_none());
        assert!(ninja_step("[0/2] Re-checking globbed directories...").is_none());
    }
}
