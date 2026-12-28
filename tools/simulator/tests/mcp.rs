#![cfg(feature = "mcp")]
//! Exercise the public protocol through pipes, including process and recording lifetime.
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};
use tempfile::TempDir;

struct Client {
    child: Child,
    output: BufReader<ChildStdout>,
    id: u64,
    pending: BTreeMap<u64, Value>,
    directory: TempDir,
}

impl Client {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        // An editor can start the server outside the checkout. Its worker needs the same root.
        let checkout = repository::Repository::find_root(std::env::current_dir().unwrap()).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_simulator-mcp"))
            .current_dir(directory.path())
            .env_remove("HULK_DEFAULT_ROOT")
            .arg("--repository-root")
            .arg(checkout.root)
            .env("SIMULATOR_RECORDING_ROOT", directory.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut client = Self {
            child,
            output,
            id: 0,
            pending: BTreeMap::new(),
            directory,
        };
        client.rpc(
            "initialize",
            json!({
                "protocolVersion":"2025-11-25","capabilities":{},
                "clientInfo":{"name":"simulator-test","version":"1"}
            }),
        );
        client.send(json!({"method":"notifications/initialized"}));
        client
    }

    fn send(&mut self, mut message: Value) {
        message["jsonrpc"] = json!("2.0");
        writeln!(self.child.stdin.as_mut().unwrap(), "{message}").unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> u64 {
        self.id += 1;
        self.send(json!({"id":self.id,"method":method,"params":params}));
        self.id
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        let id = self.request(method, params);
        self.response(id)
    }

    fn response(&mut self, id: u64) -> Value {
        while !self.pending.contains_key(&id) {
            let mut line = String::new();
            assert_ne!(
                self.output.read_line(&mut line).unwrap(),
                0,
                "Server exited"
            );
            let response: Value = serde_json::from_str(&line).unwrap();
            if let Some(id) = response["id"].as_u64() {
                self.pending.insert(id, response);
            }
        }
        let mut response = self.pending.remove(&id).unwrap();
        assert!(response.get("result").is_some(), "{response}");
        response["result"].take()
    }

    fn wait_for_status(&mut self, session: &Value, predicate: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = self.call("simulator_status", json!({"session_id":session}));
            if predicate(&status) {
                return status;
            }
            assert!(Instant::now() < deadline, "{status}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn start_call(&mut self, name: &str, args: &Value) -> u64 {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let request = self.request("tools/call", json!({"name":name,"arguments":args}));
            loop {
                // Concurrent JSON-RPC requests can be dispatched in either order.
                std::thread::sleep(Duration::from_millis(10));
                let status =
                    self.call("simulator_status", json!({"session_id":args["session_id"]}));
                if busy(&status) {
                    return request;
                }
                assert!(Instant::now() < deadline, "{status}");
                if self.pending.contains_key(&request) {
                    let result = self.response(request);
                    assert!(busy(&result["structuredContent"]), "{result}");
                    break;
                }
            }
        }
    }

    fn call(&mut self, tool: &str, args: Value) -> Value {
        let response = self.rpc("tools/call", json!({"name":tool,"arguments":args}));
        let result = &response["structuredContent"];
        assert!(result.is_object(), "{response}");
        assert_eq!(
            response["isError"] == true,
            result.get("error").is_some(),
            "{response}"
        );
        result.clone()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.child.stdin.take();
        if std::thread::panicking() {
            let _ = self.child.kill();
        }
        let exit = self.child.wait().unwrap();
        if !std::thread::panicking() {
            assert!(exit.success());
        }
    }
}

#[test]
fn discovery_and_validation_do_not_start_a_match() {
    let mut client = Client::new();
    let result = client.rpc("tools/list", json!({}));
    let tools = result["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 13);
    for tool in tools {
        let schema = &tool["inputSchema"];
        assert_eq!(tool["outputSchema"]["type"], "object");
        assert!(
            tool["outputSchema"]["required"]
                .as_array()
                .unwrap()
                .contains(&json!("session_id"))
        );
        assert_eq!(schema["type"], "object");
        if tool["name"] != "simulator_start" {
            assert!(
                schema["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("session_id"))
            );
        }
    }
    let invalid = client.call(
        "rosz_parameter_write",
        json!({
            "session_id":"none","request_id":"unsafe",
            "action":{"robot":"hulks/1","node":"behavior_node","path":"ball",
            "layer":"base","change":{"kind":"reset"},"expected_revision":0}
        }),
    );
    assert!(
        invalid["error"].as_str().unwrap().contains("layer"),
        "{invalid}"
    );
    let oversized = client.call(
        "simulator_start",
        json!({"request_id":"large","location":"x".repeat(64 * 1024)}),
    );
    assert!(oversized["error"].as_str().unwrap().contains("64 KiB"));
    assert_eq!(client.directory.path().read_dir().unwrap().count(), 0);
}

fn busy(status: &Value) -> bool {
    status["error"].as_str().is_some_and(|e| e.contains("busy"))
}

#[test]
#[ignore = "uses the K1 models, MuJoCo, ONNX Runtime and loopback networking"]
fn live_match() {
    let mut client = Client::new();
    let start = json!({"request_id":"start","opponents":1,"record":true});
    let started = client.call("simulator_start", start.clone());
    assert_eq!(started["state"], "paused", "{started}");
    assert_eq!(started["steps"], 0);
    assert_eq!(client.call("simulator_start", start), started);
    let id = &started["session_id"];
    let mut call = |name: &str, mut args: Value| {
        args["session_id"] = id.clone();
        client.call(name, args)
    };
    let robot = "hulks/1";
    let topic = json!({"robot":robot,"topic":"motion_inference/trace"});
    let graph = call("rosz_graph", json!({"robot":robot}));
    assert!(graph["topics"]["/hulks/1/primary_state"].is_string());
    let schema = call(
        "rosz_schema",
        json!({"kind":"topic","robot":robot,"topic":"primary_state"}),
    );
    assert!(schema["schema_hash"].is_string(), "{schema}");
    let other = call(
        "rosz_observe",
        json!({"robot":robot,"topic":"/opponents/1/primary_state"}),
    );
    assert!(other["error"].is_string());
    assert_eq!(call("rosz_observe", topic.clone())["armed"], true);
    let speed = json!({"request_id":"speed","action":{"kind":"set_speed","factor":4}});
    assert_eq!(call("simulator_control", speed)["speed"], 4.0);
    let advance = json!({"request_id":"advance","action":{"kind":"advance","steps":100}});
    let done = call("simulator_control", advance.clone());
    assert_eq!(done["stop_reason"], "steps_reached", "{done}");
    assert_eq!(done["advanced_steps"], 100);
    assert_eq!(done["state"], "paused");
    assert_eq!(call("simulator_control", advance), done);
    assert_eq!(call("simulator_status", json!({}))["steps"], 100);
    let mut query = topic.clone();
    query["window_ns"] = json!([
        0,
        done["simulation_time_ns"]
            .as_str()
            .unwrap()
            .parse::<u64>()
            .unwrap()
    ]);
    let rows = call("rosz_read", query);
    assert!(!rows["samples"].as_array().unwrap().is_empty(), "{rows}");
    let latest = call(
        "rosz_read",
        json!({"robot":robot,"topic":"motion_inference/trace","path":".dropped_records","wait_ms":500}),
    );
    assert!(latest["samples"][0]["value"].is_number(), "{latest}");
    let mut next = topic.clone();
    next["after_id"] = latest["samples"][0]["id"].clone();
    assert!(next["after_id"].is_number());
    next["wait_ms"] = json!(1000);
    call(
        "simulator_control",
        json!({"request_id":"next","action":{"kind":"advance","steps":100}}),
    );
    let fresh = call("rosz_read", next.clone());
    assert!(fresh["samples"][0]["id"].as_u64().unwrap() > next["after_id"].as_u64().unwrap());
    // A narrow field hits the row limit before the byte limit.
    let end = call(
        "simulator_control",
        json!({"request_id":"history","action":{"kind":"advance","steps":1000}}),
    );
    let history = call(
        "rosz_read",
        json!({
            "robot":robot,"topic":"motion_inference/trace","path":".dropped_records",
            "window_ns":[0,end["simulation_time_ns"].as_str().unwrap().parse::<u64>().unwrap()]
        }),
    );
    assert_eq!(history["truncated"], true);
    assert_eq!(history["coverage"]["truncated"], true);
    assert_eq!(history["samples"].as_array().unwrap().len(), 256);
    assert_eq!(call("rosz_unobserve", topic.clone())["armed"], false);
    assert!(call("rosz_read", topic)["error"].is_string());

    let scene = call("scene_read", json!({}));
    let mut edit = json!({"request_id":"ball","action":{"expected_revision":scene["revision"],"edit":{"kind":"add_ball","xy":[1,1]}}});
    let edited = call("scene_edit", edit.clone());
    assert_eq!(edited["balls"].as_object().unwrap().len(), 2);
    edit["request_id"] = json!("stale");
    assert!(call("scene_edit", edit)["error"].is_string());
    let stopped = call(
        "simulator_input",
        json!({"request_id":"ref","action":{"kind":"referee","call":"stop_play"}}),
    );
    assert_eq!(stopped["match"]["stopped"], true, "{stopped}");

    let physics = call(
        "rosz_parameter_write",
        json!({"request_id":"ball_mass","action":{
            "robot":robot,"node":"/hulks/1/simulator","path":"ball.mass",
            "expected_revision":0,"change":{"kind":"set","value":0.5}
        }}),
    );
    assert!(physics["error"].as_str().unwrap().contains("Ball physics"));

    let mut parameter = json!({"robot":robot,"node":"behavior_node","path":"ball.interception.maximum_ball_distance"});
    let before = call("rosz_parameter_read", parameter.clone());
    let mut change = parameter.clone();
    change["expected_revision"] = before["revision"].clone();
    change["change"] = json!({"kind":"set","value":3.25});
    let set = call(
        "rosz_parameter_write",
        json!({"request_id":"set","action":change}),
    );
    assert_eq!(
        call("rosz_parameter_read", parameter.clone())["value"],
        3.25,
        "{set}"
    );
    let stale = call(
        "rosz_parameter_write",
        json!({"request_id":"stale_write","action":change}),
    );
    assert!(stale["error"].as_str().unwrap().contains("revision"));
    parameter["robot"] = json!("opponents/1");
    assert_eq!(
        call("rosz_parameter_read", parameter.clone())["value"],
        before["value"]
    );
    change["expected_revision"] = set["revision"].clone();
    change["change"] = json!({"kind":"reset"});
    call(
        "rosz_parameter_write",
        json!({"request_id":"reset","action":change}),
    );
    parameter["robot"] = json!(robot);
    assert_eq!(
        call("rosz_parameter_read", parameter)["value"],
        before["value"]
    );

    // Reserve the first attempt as a failed addition would. Stop must read
    // the active player's summary, not the abandoned directory.
    let directory = std::path::Path::new(started["directory"].as_str().unwrap());
    std::fs::create_dir(directory.join("hulks/2")).unwrap();
    let added = call(
        "scene_edit",
        json!({"request_id":"add_robot","action":{
            "expected_revision":edited["revision"],"edit":{"kind":"add_robot","team":"hulks"}
        }}),
    );
    assert!(added["robots"]["hulks/2"].is_object(), "{added}");
    let result = call(
        "simulator_control",
        json!({"request_id":"stop","action":{"kind":"stop"}}),
    );
    let summary = std::fs::read(directory.join("hulks/2-attempt-2/finished.json")).unwrap();
    assert_eq!(
        result["recordings"]["hulks/2"],
        serde_json::from_slice::<Value>(&summary).unwrap()
    );
    assert_eq!(result["state"], "stopped", "{result}");
    assert!(result.get("error").is_none(), "{result}");
    for robot in ["hulks/1", "opponents/1"] {
        assert_eq!(result["recordings"][robot]["mcap_enabled"], true);
        let path = std::path::Path::new(result["directory"].as_str().unwrap())
            .join(robot)
            .join("recording.mcap");
        let bytes = std::fs::read(path).unwrap();
        assert!(
            mcap::MessageStream::new(&bytes)
                .unwrap()
                .next()
                .unwrap()
                .is_ok()
        );
    }
}

#[test]
#[ignore = "uses the K1 models, MuJoCo, ONNX Runtime and loopback networking"]
fn interruption_restart_and_disconnect() {
    let mut client = Client::new();
    let start = json!({"request_id":"start"});
    let first = client.call("simulator_start", start.clone());
    assert_eq!(first["state"], "paused", "{first}");
    let id = &first["session_id"];
    let timeout = json!({
        "session_id":id, "request_id":"timeout",
        "action":{"kind":"advance","steps":25000,"timeout_ms":50}
    });
    let partial = client.call("simulator_control", timeout.clone());
    assert_eq!(partial["stop_reason"], "timeout", "{partial}");
    assert_eq!(partial["state"], "paused");
    assert!(partial["steps"].as_u64().unwrap() < 25000);

    let advance = json!({
        "session_id":id,"request_id":"advance",
        "action":{"kind":"advance","steps":25000}
    });
    let request = client.start_call("simulator_control", &advance);
    client.send(json!({"method":"notifications/cancelled","params":{"requestId":request}}));
    // A follow-up pause would mask a broken cancellation handler.
    let paused = client.wait_for_status(id, |status| status["state"] == "paused");
    let cancelled = client.call("simulator_control", advance);
    assert_eq!(cancelled["stop_reason"], "interrupted", "{cancelled}");
    assert_eq!(cancelled["steps"], paused["steps"]);

    // Neither an old pause nor a conflicting ID may interrupt an unrelated advance.
    let pause = json!({"session_id":id,"request_id":"pause","action":{"kind":"pause"}});
    let original = client.call("simulator_control", pause.clone());
    let long =
        json!({"session_id":id,"request_id":"long","action":{"kind":"advance","steps":25000}});
    client.start_call("simulator_control", &long);
    assert_eq!(client.call("simulator_control", pause.clone()), original);
    let mut invalid = pause.clone();
    invalid["request_id"] = json!("long");
    let conflict = client.call("simulator_control", invalid);
    assert!(
        conflict["error"].as_str().unwrap().contains("request_id"),
        "{conflict}"
    );
    assert!(busy(
        &client.call("simulator_status", json!({"session_id":id}))
    ));
    let interrupted = client.call(
        "simulator_control",
        json!({"session_id":id,"request_id":"interrupt","action":{"kind":"pause"}}),
    );
    assert_eq!(interrupted["state"], "paused");
    assert_eq!(
        client.call("simulator_control", long)["stop_reason"],
        "interrupted"
    );

    let stop = json!({"session_id":id,"request_id":"stop","action":{"kind":"stop"}});
    let stopped = client.call("simulator_control", stop.clone());
    assert_eq!(
        stopped["recordings"]["hulks/1"]["mcap_enabled"], false,
        "{stopped}"
    );
    assert_eq!(client.call("simulator_control", stop), stopped);
    let next = client.call("simulator_start", start);
    assert_ne!(id, &next["session_id"]);
    assert!(client.call("simulator_control", timeout)["error"].is_string());
    let resumed = client.call(
        "simulator_control",
        json!({
            "session_id":next["session_id"],"request_id":"resume","action":{"kind":"resume"}
        }),
    );
    assert_eq!(resumed["state"], "running", "{resumed}");
    client.child.stdin.take();
    assert!(client.child.wait().unwrap().success());
    let directory = std::path::Path::new(next["directory"].as_str().unwrap());
    assert!(directory.join("hulks/1/finished.json").is_file());
}

#[test]
#[ignore = "uses the K1 models, MuJoCo, ONNX Runtime and loopback networking"]
fn recording_failure_is_reported_and_wait_can_be_interrupted() {
    let mut client = Client::new();
    let start = client.call(
        "simulator_start",
        json!({"request_id":"start","record":true}),
    );
    assert_eq!(start["state"], "paused", "{start}");
    let id = &start["session_id"];
    let mut topic = json!({"session_id":id,"robot":"hulks/1","topic":"primary_state"});
    assert_eq!(client.call("rosz_observe", topic.clone())["armed"], true);
    topic["after_id"] = json!(u64::MAX);
    topic["wait_ms"] = json!(5001);
    assert!(client.call("rosz_read", topic.clone())["error"].is_string());
    topic["wait_ms"] = json!(5000);
    let read = client.start_call("rosz_read", &topic);
    let directory = std::path::Path::new(start["directory"].as_str().unwrap());
    // Refuse the final status file even when the test runs as root.
    std::fs::create_dir(directory.join("hulks/1/finished.json")).unwrap();
    let stopped = client.call(
        "simulator_control",
        json!({"session_id":id,"request_id":"stop","action":{"kind":"stop"}}),
    );
    let interrupted = client.response(read);
    assert!(
        interrupted["structuredContent"]["error"]
            .as_str()
            .unwrap()
            .contains("interrupted"),
        "{interrupted}"
    );
    assert_eq!(stopped["state"], "stopped", "{stopped}");
    assert!(stopped["error"].as_str().unwrap().contains("finished.json"));
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "uses Linux procfs, the K1 models, MuJoCo, ONNX Runtime and loopback networking"]
fn worker_crash_invalidates_cached_replies_and_allows_restart() {
    let mut client = Client::new();
    let start = json!({"request_id":"start"});
    let first = client.call("simulator_start", start.clone());
    assert_eq!(first["state"], "paused", "{first}");
    // Only the server's own match worker may be killed. Tokio can spawn it from any thread.
    let tasks = std::fs::read_dir(format!("/proc/{}/task", client.child.id())).unwrap();
    let pid = tasks
        .filter_map(|task| std::fs::read_to_string(task.ok()?.path().join("children")).ok())
        .find_map(|children| {
            children
                .split_whitespace()
                .find(|pid| {
                    std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|cmd| {
                        cmd.split(|&byte| byte == 0).nth(1) == Some(b"--worker".as_slice())
                    })
                })
                .map(str::to_owned)
        })
        .expect("match worker");
    assert!(
        Command::new("sh")
            .args(["-c", r#"kill -KILL "$1""#, "kill-worker", &pid])
            .status()
            .unwrap()
            .success()
    );
    let status = client.wait_for_status(&first["session_id"], |v| v["error"].is_string());
    assert!(!busy(&status));
    let next = client.call("simulator_start", start);
    assert_eq!(next["state"], "paused", "{next}");
    assert_ne!(next["session_id"], first["session_id"]);
}
