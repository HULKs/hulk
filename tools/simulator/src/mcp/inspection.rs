//! Queries run against the selected player's existing isolated node and logical clock.
use super::{Command, scene::member};
use crate::{RobotId, headless::Session, team::Member};
use color_eyre::{
    Result,
    eyre::{bail, ensure, eyre},
};
use ros_z::{
    dynamic::{DynamicCdrCodec, ValuePath},
    parameter::remote::RemoteParameterClient,
};
use ros_z_debug::query::{
    Backend, Cursor, CursorHandle, Live, LiveRetention, PlanObservation, TimeProjection,
    plan::{self, Selection, Source, State, TopicSource},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, num::NonZeroUsize, time::Duration};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Graph {
    robot: String,
    #[serde(default)]
    filter: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Topic {
    robot: String,
    topic: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Schema {
    Topic { robot: String, topic: String },
    Parameters { robot: String, node: String },
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Read {
    robot: String,
    topic: String,
    /// Optional ROS-Z field path, for example .dropped_records on motion_inference/trace.
    #[serde(default)]
    path: String,
    /// Inclusive source-time interval in nanoseconds relative to match start. Omit for latest.
    window_ns: Option<[u64; 2]>,
    /// Latest reads can wait for an arrival newer than the returned sample ID.
    after_id: Option<u64>,
    #[serde(default)]
    #[schemars(range(max = 5000))]
    wait_ms: u64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Parameter {
    robot: String,
    node: String,
    path: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Write {
    robot: String,
    node: String,
    path: String,
    expected_revision: u64,
    change: ParameterChange,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ParameterChange {
    Set { value: Value },
    Reset,
}

fn absolute(robot: &Member, name: &str) -> Result<String> {
    let namespace = format!("/{}/", robot.id);
    let relative = name.strip_prefix(&namespace).unwrap_or(name);
    ensure!(
        relative
            .split('/')
            .all(|part| !part.is_empty()
                && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')),
        "Expected a name in {namespace}"
    );
    Ok(format!("{namespace}{relative}"))
}

fn parameters(robot: &Member, node: &str) -> Result<RemoteParameterClient> {
    Ok(RemoteParameterClient::new(
        robot.io.node().clone(),
        absolute(robot, node)?,
    )?)
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Catalog {
    nodes: Vec<String>,
    topics: BTreeMap<String, String>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct TypeInfo {
    #[serde(rename = "type")]
    name: String,
    schema_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    schema: Option<Value>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Subscription {
    topic: String,
    armed: bool,
    max_samples: usize,
    max_bytes: usize,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Samples {
    samples: Vec<Sample>,
    #[schemars(with = "Value")]
    coverage: Option<ros_z_debug::query::Coverage>,
    truncated: bool,
    diagnostics: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
struct Sample {
    id: u64,
    source_time_ns: String,
    since_start_ns: String,
    value: Value,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct ParameterValue {
    revision: u64,
    value: Value,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Commit {
    revision: u64,
    changed: Vec<String>,
}

const MAX_TOPICS: usize = 32;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_SAMPLES: usize = 1024;
const MAX_REPLY: usize = 512 * 1024;

#[derive(Default)]
pub(super) struct Observations {
    // Live watches graph revisions. Share one watcher across each player's topics.
    players: BTreeMap<RobotId, Live>,
    feeds: BTreeMap<String, Feed>,
}

struct Feed {
    live: Live,
    source: Source,
    latest: PlanObservation,
    schema: ros_z::dynamic::Schema,
}

impl Feed {
    async fn arm(live: Live, robot: &Member, topic: &str) -> Result<Self> {
        let node = robot.io.node();
        let discovered = node
            .discover_topic_schema(topic, Duration::from_secs(2))
            .await?;
        let mut topic = TopicSource::new(topic, TimeProjection::SourceTime);
        topic.expected_type = Some(discovered.type_info());
        let source = Source::from(topic);
        let latest = live.observe(
            CursorHandle::new(Cursor::Live),
            source.latest(plan::cursor()).plan(),
        )?;
        // A paused publisher may need a subscriber before it produces its first sample.
        let mut updates = latest.subscribe_updates();
        loop {
            let view = latest.snapshot();
            if let State::Failed(error) = &view.evaluation.state {
                bail!("{error}");
            }
            if view
                .evaluation
                .dependencies
                .iter()
                .any(|d| d.coverage.is_some())
            {
                break;
            }
            updates.changed().await?;
        }
        Ok(Self {
            live,
            source,
            latest,
            schema: discovered.schema,
        })
    }

    async fn read(&self, s: &Session, args: Read) -> Result<Value> {
        ensure!(args.wait_ms <= 5000, "Wait at most 5000 ms");
        let path: ValuePath = args.path.parse()?;
        path.resolve_type(&self.schema)?;
        let query = if let Some([start, end]) = args.window_ns {
            ensure!(
                start <= end && args.after_id.is_none() && args.wait_ms == 0,
                "Windows need ordered endpoints and no fresh-sample wait"
            );
            let selection = Selection::Window {
                before: Duration::ZERO,
                after: Duration::from_nanos(end - start),
            };
            let at = s.origin + Duration::from_nanos(start);
            self.live.observe(
                CursorHandle::new(Cursor::At(at)),
                self.source
                    .select(selection, plan::cursor())
                    .plan()
                    .with_max_rows(NonZeroUsize::new(256).unwrap()),
            )?
        } else {
            self.latest.clone()
        };
        let mut updates = query.subscribe_updates();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(args.wait_ms);
        loop {
            let view = query.snapshot();
            let evaluation = &view.evaluation;
            let records = match &evaluation.state {
                State::Ready(plan::Value::Records(records)) => records,
                State::Failed(error) => bail!("{error}"),
                _ => bail!("Topic is not ready"),
            };
            let mut rows = Vec::new();
            let mut bytes = 0;
            let dep = evaluation
                .dependencies
                .first()
                .ok_or_else(|| eyre!("Topic unavailable"))?;
            let mut truncated = dep.coverage.is_some_and(|c| c.truncated);
            for sample in records {
                let record = &sample.record;
                if args.after_id.is_some_and(|id| record.id <= id) {
                    continue;
                }
                let payload = DynamicCdrCodec::decode(&record.data, &self.schema)?;
                let value = match path.select(&payload) {
                    Ok(value) => value.to_json(Default::default()),
                    Err(error) if error.is_unavailable() => Value::Null,
                    Err(error) => return Err(error.into()),
                };
                let source = record.source_time.as_nanos();
                let row = Sample {
                    id: record.id,
                    source_time_ns: source.to_string(),
                    since_start_ns: (source - s.origin.as_nanos()).to_string(),
                    value,
                };
                bytes += serde_json::to_vec(&row)?.len() + 1;
                if bytes > MAX_REPLY - 1024 {
                    ensure!(
                        !rows.is_empty(),
                        "Sample too large. Select a smaller field path"
                    );
                    truncated = true;
                    break;
                }
                rows.push(row);
            }
            if !rows.is_empty() || tokio::time::Instant::now() >= deadline {
                return Ok(json!(Samples {
                    samples: rows,
                    coverage: dep.coverage,
                    truncated,
                    diagnostics: dep.diagnostics.clone()
                }));
            }
            if let Ok(result) = tokio::time::timeout_at(deadline, updates.changed()).await {
                result?;
            }
        }
    }
}

impl Observations {
    async fn observe(&mut self, player: &Member, topic: &str) -> Result<()> {
        if self.feeds.contains_key(topic) {
            return Ok(());
        }
        ensure!(
            self.feeds.len() < MAX_TOPICS,
            "Release an observation before arming another"
        );
        let live = self.players.entry(player.id).or_insert_with(|| {
            Live::new(
                player.io.node().clone(),
                LiveRetention {
                    samples: NonZeroUsize::new(MAX_SAMPLES).unwrap(),
                    bytes: NonZeroUsize::new(MAX_BYTES).unwrap(),
                },
            )
        });
        let feed = Feed::arm(live.clone(), player, topic).await?;
        self.feeds.insert(topic.to_owned(), feed);
        Ok(())
    }

    pub async fn execute(&mut self, s: &Session, command: Command) -> Result<Value> {
        let robot = |name: &str| member(&s.team, name);
        let value = match command {
            Command::Graph(c) => {
                let args = c.args;
                let player = robot(&args.robot)?;
                let graph = player.io.node().graph().lock();
                let prefix = format!("/{}/", player.id);
                let matches = |name: &str| name.starts_with(&prefix) && name.contains(&args.filter);
                let mut nodes = graph
                    .nodes()
                    .map(|n| n.fully_qualified_name())
                    .filter(|n| matches(n))
                    .collect::<Vec<_>>();
                nodes.sort();
                nodes.dedup();
                let topics = graph
                    .publishers()
                    .filter(|p| matches(&p.topic))
                    .map(|p| (p.topic.clone(), p.type_info.name.to_string()))
                    .collect::<BTreeMap<_, _>>();
                json!(Catalog { nodes, topics })
            }
            Command::Schema(c) => match c.args {
                Schema::Topic { robot: name, topic } => {
                    let player = robot(&name)?;
                    let discovered = player
                        .io
                        .node()
                        .discover_topic_schema(&absolute(&player, &topic)?, Duration::from_secs(2))
                        .await?;
                    json!(TypeInfo {
                        name: discovered.type_info().name.to_string(),
                        schema_hash: discovered.schema_hash.to_hash_string(),
                        schema: Some(json!(discovered.schema)),
                    })
                }
                Schema::Parameters { robot: name, node } => {
                    let info = parameters(&robot(&name)?, &node)?.get_type_info().await?;
                    ensure!(info.success, "{}", info.message);
                    json!(TypeInfo {
                        name: info.type_name,
                        schema_hash: info.schema_hash,
                        schema: None
                    })
                }
            },
            Command::Observe(c) => {
                let player = robot(&c.args.robot)?;
                let topic = absolute(&player, &c.args.topic)?;
                self.observe(&player, &topic).await?;
                json!(Subscription {
                    topic,
                    armed: true,
                    max_samples: MAX_SAMPLES,
                    max_bytes: MAX_BYTES
                })
            }
            Command::Unobserve(c) => {
                let topic = absolute(&robot(&c.args.robot)?, &c.args.topic)?;
                self.feeds.remove(&topic);
                json!(Subscription {
                    topic,
                    armed: false,
                    max_samples: 0,
                    max_bytes: 0
                })
            }
            Command::Read(c) => {
                let topic = absolute(&robot(&c.args.robot)?, &c.args.topic)?;
                self.feeds
                    .get(&topic)
                    .ok_or_else(|| eyre!("Call rosz_observe before reading {topic}"))?
                    .read(s, c.args)
                    .await?
            }
            Command::ParameterRead(c) => {
                let client = parameters(&robot(&c.args.robot)?, &c.args.node)?;
                let (revision, raw) = if let Some(path) = c.args.path {
                    let result = client.get_value(path).await?;
                    ensure!(result.success, "{}", result.message);
                    (result.revision, result.value_json)
                } else {
                    let result = client.get_snapshot().await?;
                    ensure!(result.success, "{}", result.message);
                    (result.revision, result.value_json)
                };
                json!(ParameterValue {
                    revision,
                    value: serde_json::from_str(&raw)?
                })
            }
            Command::ParameterWrite(c) => {
                let args = c.args.action;
                let player = robot(&args.robot)?;
                let client = parameters(&player, &args.node)?;
                if client.target_node_fqn() == format!("/{}/simulator", player.id) {
                    ensure!(
                        args.path != "ball" && !args.path.starts_with("ball."),
                        "Ball physics is fixed for the headless match. Edit the parameters and restart."
                    );
                }
                let layer = player.io.live_layer();
                let revision = Some(args.expected_revision);
                match args.change {
                    ParameterChange::Set { value } => {
                        let result = client.set_json(args.path, &value, layer, revision).await?;
                        ensure!(result.success, "{}", result.message);
                        json!(Commit {
                            revision: result.committed_revision,
                            changed: result.changed_paths
                        })
                    }
                    ParameterChange::Reset => {
                        let result = client.reset(args.path, layer, revision).await?;
                        ensure!(result.success, "{}", result.message);
                        json!(Commit {
                            revision: result.committed_revision,
                            changed: result.changed_paths
                        })
                    }
                }
            }
            _ => unreachable!(),
        };
        ensure!(
            serde_json::to_vec(&value)?.len() <= MAX_REPLY,
            "Result exceeds 512 KiB. Narrow the request"
        );
        Ok(value)
    }
}
