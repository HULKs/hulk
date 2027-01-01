//! Unpaced release benchmarks. Run each in a separate process with no other matches.
use super::*;

#[cfg(unix)]
fn process_cpu(children: &[u32]) -> Duration {
    use rustix::time::{ClockId, clock_gettime};
    let host: Duration = clock_gettime(ClockId::ProcessCPUTime).try_into().unwrap();
    // The benchmark runs the same processes from warmup through the final tick.
    // Linux /proc/<pid>/stat fields 14 and 15 include all threads in that player.
    let ticks = children
        .iter()
        .map(|pid| {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
            let fields = stat.rsplit_once(')').unwrap().1.split_whitespace();
            fields
                .skip(11)
                .take(2)
                .map(|s| s.parse::<u64>().unwrap())
                .sum::<u64>()
        })
        .sum::<u64>();
    host + Duration::from_secs_f64(ticks as f64 / rustix::param::clock_ticks_per_second() as f64)
}

const WARMUP: usize = 1_000;
const TICKS: usize = 10_000;

#[derive(Default)]
pub(super) struct Measurements {
    warmup: usize,
    start: Option<Instant>,
    #[cfg(unix)]
    cpu: Duration,
    #[cfg(unix)]
    children: Vec<u32>,
    longest_wait: Duration,
    ticks: Vec<Duration>,
    waits: Vec<Duration>,
}

impl Measurements {
    pub(super) fn wait(&mut self, elapsed: Duration) {
        self.longest_wait = self.longest_wait.max(elapsed);
    }

    pub(super) fn tick(&mut self, started: Instant, period: Duration) -> bool {
        let wait = std::mem::take(&mut self.longest_wait);
        if self.warmup < WARMUP {
            self.warmup += 1;
            if self.warmup == WARMUP {
                self.ticks.reserve(TICKS);
                self.waits.reserve(TICKS);
                #[cfg(unix)]
                {
                    self.cpu = process_cpu(&self.children);
                }
                self.start = Some(Instant::now());
            }
            return false;
        }
        self.ticks.push(started.elapsed());
        self.waits.push(wait);
        if self.ticks.len() < TICKS {
            return false;
        }
        let wall = self.start.unwrap().elapsed().as_secs_f64();
        #[cfg(unix)]
        let cpu = Some((process_cpu(&self.children) - self.cpu).as_secs_f64());
        #[cfg(not(unix))]
        let cpu: Option<f64> = None;
        self.ticks.sort_unstable();
        self.waits.sort_unstable();
        let micros = |d: Duration| d.as_secs_f64() * 1e6;
        let simulated = period.as_secs_f64() * TICKS as f64;
        println!(
            "BENCH {}",
            serde_json::json!({
                "ticks": TICKS,
                "wall_s": wall,
                "cpu_s": cpu,
                "speed": simulated / wall,
                "tick_p50_us": micros(self.ticks[TICKS / 2]),
                "tick_p99_us": micros(self.ticks[TICKS * 99 / 100]),
                "max_player_wait_p99_us": micros(self.waits[TICKS * 99 / 100]),
            })
        );
        true
    }
}

fn measure(robot_count: u8, opponent_count: u8, roster: crate::Roster) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let paths = crate::Paths::test();
    let location = "hsl_middle";
    let config = crate::Configuration {
        referee: crate::RefereeMode::Automatic,
        competition: Default::default(),
        field: crate::FieldConfiguration::load(&paths, location).unwrap(),
        paths,
        router: None,
        location: location.into(),
        robot_count,
        opponent_count,
        profile: crate::Profile::MotionBehavior,
        mcap_enabled: Some(false),
    };
    let started = Instant::now();
    let team = Team::new(&runtime, config, roster).unwrap();
    let (_app, physics) = crate::headless::scene(&team, true);
    println!("Startup {:.3} s", started.elapsed().as_secs_f64());
    physics.lock().mode = SimulationMode::Running;
    let stats = Measurements::default();
    #[cfg(all(target_os = "linux", feature = "external"))]
    let stats = Measurements {
        children: team
            .members()
            .iter()
            .filter_map(|m| match &m.io {
                crate::team::Driver::External(d) => Some(d.pid()),
                crate::team::Driver::Hulk { .. } => None,
            })
            .collect(),
        ..stats
    };
    let mut worker = PhysicsWorker::start(physics, team.clone(), false, Some(stats));
    worker.thread.take().unwrap().join().unwrap().unwrap();
    #[cfg(all(target_os = "linux", feature = "external"))]
    team.stop_external(false).unwrap();
    drop(team);
    assert!(crate::finish_recordings().is_empty());
}

#[test]
#[ignore = "unpaced benchmark with motion models"]
fn single_player() {
    measure(1, 0, Default::default());
}

#[test]
#[ignore = "unpaced benchmark with motion models"]
fn five_vs_five() {
    measure(5, 5, Default::default());
}

#[cfg(all(target_os = "linux", feature = "external"))]
fn mixed(count: u8) {
    use crate::team_selection::{TeamChoice, TeamSelection};
    let away = match std::env::var("K1_MATCH_TEAM").as_deref() {
        Ok("bhuman") => TeamChoice::Bhuman,
        Ok("nubots") => TeamChoice::Nubots,
        Ok("roboeireann") => TeamChoice::RoboEireann,
        _ => panic!("set K1_MATCH_TEAM to bhuman, nubots or roboeireann"),
    };
    let root = crate::Paths::test().root;
    let roster = TeamSelection {
        home: TeamChoice::Hulks,
        away,
    }
    .plan([count; 2], Default::default())
    .unwrap()
    .prepare(&root, false, None, |_| {})
    .unwrap();
    measure(count, count, roster);
}

#[cfg(all(target_os = "linux", feature = "external"))]
#[test]
#[ignore = "unpaced benchmark with K1_MATCH_TEAM"]
fn mixed_1v1() {
    mixed(1);
}

#[cfg(all(target_os = "linux", feature = "external"))]
#[test]
#[ignore = "unpaced benchmark with K1_MATCH_TEAM"]
fn mixed_5v5() {
    mixed(5);
}
