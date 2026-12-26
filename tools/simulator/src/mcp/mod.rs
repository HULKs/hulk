//! Local stdio server. Each match has one child process, including its ROS-Z observations.
mod inspection;
mod scene;
mod server;
mod worker;

use clap::Parser;
use color_eyre::Result;
use rmcp::{handler::server::common::schema_for_type, model::Tool};
use schemars::JsonSchema;
use serde::Deserialize;
use tokio::runtime::Runtime;

#[derive(Parser)]
struct Arguments {
    /// HULK checkout. Defaults to the nearest hulk.toml or HULK_DEFAULT_ROOT.
    #[arg(long, overrides_with = "repository_root")]
    repository_root: Option<std::path::PathBuf>,
    #[arg(long, hide = true)]
    worker: bool,
}

pub fn run() -> Result<()> {
    let args = Arguments::parse();
    let runtime = Runtime::new()?;
    if args.worker {
        worker::run(&runtime, args.repository_root)
    } else {
        runtime.block_on(server::run())
    }
}

#[derive(Deserialize, JsonSchema)]
struct Scoped<T> {
    session_id: String,
    #[serde(flatten)]
    args: T,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Change<T> {
    /// Unique per mutation. Reuse only to retry the same request.
    request_id: String,
    action: T,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Start {
    request_id: String,
    #[schemars(range(min = 1, max = 5))]
    robots: Option<u8>,
    #[serde(default)]
    #[schemars(range(max = 5))]
    opponents: u8,
    location: Option<String>,
    #[serde(default)]
    profile: crate::Profile,
    #[serde(default)]
    competition: crate::Competition,
    #[serde(default)]
    ball: crate::BallSize,
    #[serde(default)]
    record: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Control {
    Pause,
    Resume,
    /// Supported factors are 0.25, 0.5, 1, 2, 4, 8 and 16.
    SetSpeed {
        factor: f64,
    },
    /// Run exactly this many physics ticks from pause, then pause again.
    Advance {
        #[schemars(range(min = 1, max = 1000000))]
        steps: u64,
        /// Wall time limit in milliseconds, default 30000 and maximum 60000.
        #[schemars(range(min = 1, max = 60000))]
        timeout_ms: Option<u64>,
    },
    Stop,
}

// Keep the advertised schemas, deserializer and child protocol in one place.
macro_rules! session_tools {
    ($($variant:ident($input:ty) -> $output:ty => $name:literal, $description:literal;)*) => {
        #[derive(Deserialize)]
        enum Command {
            #[serde(rename = "simulator_start")]
            Start(Start),
            $(#[serde(rename=$name)] $variant(Scoped<$input>),)*
        }
        impl Command {
            fn session_id(&self) -> Option<&str> {
                match self {
                    Self::Start(_) => None,
                    $(Self::$variant(c) => Some(&c.session_id),)*
                }
            }
        }
        fn tools() -> Vec<Tool> {
            vec![
                Tool::new("simulator_start", "Start one paused local match with automatic referee. Uses the simulator setup defaults. Returns session_id and robot names.", schema_for_type::<Start>())
                    .with_output_schema::<Scoped<worker::Status>>(),
                $(Tool::new($name, $description, schema_for_type::<Scoped<$input>>())
                    .with_output_schema::<Scoped<$output>>(),)*
            ]
        }
    };
}

session_tools! {
    Status(Empty) -> worker::Status => "simulator_status",
        "Read clock, match state, playback speed, robot names and recording status.";
    Control(Change<Control>) -> worker::Status => "simulator_control",
        "Pause, resume, set speed, advance from pause or stop and finish all recordings.";
    Scene(Empty) -> scene::Scene => "scene_read",
        "Read revision and ground truth in metres, Z up. Robot yaw is in radians.";
    Edit(Change<scene::Edit>) -> scene::Scene => "scene_edit",
        "Make one revision-checked edit while paused. Advance after resetting a robot to finish startup.";
    Input(Change<scene::Input>) -> worker::Status => "simulator_input",
        "Apply a referee call, whistle, body button or bounded controller input.";
    Graph(inspection::Graph) -> inspection::Catalog => "rosz_graph",
        "List robot nodes and published topics, optionally filtered by substring.";
    Schema(inspection::Schema) -> inspection::TypeInfo => "rosz_schema",
        "Inspect a topic schema or a node's parameter type.";
    Observe(inspection::Topic) -> inspection::Subscription => "rosz_observe",
        "Arm a bounded live topic subscription before advancing. Idempotent per robot and topic.";
    Read(inspection::Read) -> inspection::Samples => "rosz_read",
        "Read latest or a source-time window from an armed observation. Physics completion does not guarantee fresh output.";
    Unobserve(inspection::Topic) -> inspection::Subscription => "rosz_unobserve",
        "Release a subscription and discard its retained samples.";
    ParameterRead(inspection::Parameter) -> inspection::ParameterValue => "rosz_parameter_read",
        "Read effective parameters and their revision. Omit path for the full node.";
    ParameterWrite(Change<inspection::Write>) -> inspection::Commit => "rosz_parameter_write",
        "Set or reset a value only in this robot's temporary parameter layer.";
}
