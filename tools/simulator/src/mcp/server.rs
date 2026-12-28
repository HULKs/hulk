use super::{Command, Control, tools};
use color_eyre::{
    Result,
    eyre::{ensure, eyre},
};
use rmcp::{
    ServerHandler, ServiceExt,
    model::*,
    service::{RequestContext, RoleServer},
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdout},
    sync::Notify,
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Server {
    state: Mutex<State>,
    idle: Notify,
}

struct Active {
    session: String,
    key: Option<String>,
    cancel: CancellationToken,
}

#[derive(Default)]
struct State {
    // A call takes exclusive ownership of the worker until it drains the reply.
    worker: Option<Worker>,
    active: Option<Active>,
    completed: VecDeque<(String, Value, Value)>,
    closed: bool,
}

impl State {
    fn retry(&mut self, key: Option<&str>, raw: &Value) -> Result<Option<Value>> {
        // A dead worker invalidates even the cached startup response.
        if let Some(worker) = &mut self.worker
            && worker.child.try_wait()?.is_some()
        {
            self.worker = None;
            self.completed.clear();
        }
        let Some(key) = key else { return Ok(None) };
        let Some((_, previous, reply)) = self.completed.iter().find(|(id, _, _)| id == key) else {
            return Ok(None);
        };
        ensure!(
            previous == raw,
            "request_id already used with different arguments"
        );
        Ok(Some(reply.clone()))
    }

    fn begin(
        &mut self,
        session: Option<&str>,
        key: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<Worker> {
        let worker = if let Some(session) = session {
            let worker = self
                .worker
                .as_ref()
                .ok_or_else(|| eyre!("No active match"))?;
            ensure!(session == worker.session, "Unknown session");
            self.worker.take().unwrap()
        } else {
            ensure!(self.worker.is_none(), "A match is already active");
            self.completed.clear();
            Worker::spawn()?
        };
        self.active = Some(Active {
            session: worker.session.clone(),
            key: key.map(str::to_owned),
            cancel,
        });
        Ok(worker)
    }

    fn finish(&mut self, worker: Option<Worker>, raw: Value, reply: &Result<Value>) {
        const LIMIT: usize = 64;
        self.worker = worker;
        if self.worker.is_none() {
            self.completed.clear();
        }
        let active = self.active.take().expect("call owns the worker");
        if let (Some(key), Ok(value)) = (active.key, reply) {
            if self.completed.len() == LIMIT {
                self.completed.pop_front();
            }
            self.completed.push_back((key, raw, value.clone()));
        }
    }
}

struct Worker {
    session: String,
    child: Child,
    replies: Lines<BufReader<ChildStdout>>,
}

impl Worker {
    fn spawn() -> Result<Self> {
        let mut child = tokio::process::Command::new(std::env::current_exe()?)
            .arg("--worker")
            .args(std::env::args_os().skip(1))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let replies = BufReader::new(child.stdout.take().unwrap()).lines();
        Ok(Self {
            session: format!("{:016x}", rand::random::<u64>()),
            child,
            replies,
        })
    }

    async fn exchange(&mut self, mut line: Vec<u8>, cancel: &CancellationToken) -> Result<Value> {
        line.push(b'\n');
        let input = self.child.stdin.as_mut().unwrap();
        input.write_all(&line).await?;
        // Never abandon a reply. Even after cancellation the next call must read its own result.
        let reply = tokio::select! {
            line = self.replies.next_line() => line?,
            _ = cancel.cancelled() => {
                input.write_all(b"\n").await?;
                self.replies.next_line().await?
            }
        };
        let mut result: Value =
            serde_json::from_str(&reply.ok_or_else(|| eyre!("Simulator worker exited"))?)?;
        ensure!(result.is_object(), "Invalid simulator reply");
        result["session_id"] = json!(self.session);
        Ok(result)
    }

    async fn close(mut self) -> Result<()> {
        self.child.stdin.take();
        let exit = tokio::time::timeout(Duration::from_secs(30), self.child.wait()).await??;
        ensure!(exit.success(), "Simulator worker exited with {exit}");
        Ok(())
    }
}

impl Server {
    async fn execute(
        &self,
        request: CallToolRequestParams,
        cancel: CancellationToken,
    ) -> Result<Value> {
        let args = Value::Object(request.arguments.unwrap_or_default());
        let key = args["request_id"].as_str();
        let raw = json!({ (request.name.as_ref()): args });
        let line = serde_json::to_vec(&raw)?;
        ensure!(line.len() <= 64 * 1024, "Tool arguments exceed 64 KiB");
        let command: Command = serde_json::from_slice(&line)?;
        if let Some(key) = key {
            ensure!(
                !key.is_empty() && key.len() <= 128,
                "Use a request_id of 1–128 bytes"
            );
        }
        let session = command.session_id();
        let start = session.is_none();
        let stop =
            matches!(&command, Command::Control(c) if matches!(c.args.action, Control::Stop));
        let pause =
            matches!(&command, Command::Control(c) if matches!(c.args.action, Control::Pause));

        let mut worker = loop {
            let idle = self.idle.notified();
            {
                let mut state = self.state.lock().unwrap();
                ensure!(!state.closed && !cancel.is_cancelled(), "Request cancelled");
                if let Some(reply) = state.retry(key, &raw)? {
                    return Ok(reply);
                }
                let Some(active) = &state.active else {
                    break state.begin(session, key, cancel.clone())?;
                };
                // Validate ownership and retries before interrupting an in-flight call.
                ensure!(pause || stop, "Simulator busy. Pause or stop to interrupt.");
                ensure!(session == Some(active.session.as_str()), "Unknown session");
                ensure!(key != active.key.as_deref(), "request_id is in use");
                active.cancel.cancel();
            }
            idle.await;
        };

        // Always release the slot, including on broken pipes, cancellation and timeout.
        let reply =
            tokio::time::timeout(Duration::from_secs(90), worker.exchange(line, &cancel)).await;
        let (worker, result) = match reply {
            Ok(Ok(reply))
                if stop || (start && (reply.get("error").is_some() || cancel.is_cancelled())) =>
            {
                let closed = worker.close().await.and_then(|()| {
                    ensure!(!start || !cancel.is_cancelled(), "Startup cancelled");
                    Ok(reply)
                });
                (None, closed)
            }
            Ok(Ok(reply)) => (Some(worker), Ok(reply)),
            failure => (
                None,
                Err(eyre!(
                    "Simulator session lost. The last command may have taken effect. {failure:?}"
                )),
            ),
        };
        self.state.lock().unwrap().finish(worker, raw, &result);
        self.idle.notify_waiters();
        result
    }

    async fn shutdown(&self) -> Result<()> {
        let worker = loop {
            let idle = self.idle.notified();
            {
                let mut state = self.state.lock().unwrap();
                state.closed = true;
                let Some(active) = &state.active else {
                    break state.worker.take();
                };
                active.cancel.cancel();
            }
            idle.await;
        };
        if let Some(worker) = worker {
            worker.close().await?;
        }
        Ok(())
    }
}

struct Handler(Arc<Server>);
impl ServerHandler for Handler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("hulk-simulator", env!("CARGO_PKG_VERSION")))
            .with_instructions("Start a local match. Use its session_id for all calls and unique request_ids for changes. Arm observations before advancing. Stop to finalize recordings.")
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, rmcp::ErrorData> {
        Ok(ListToolsResult {
            tools: tools(),
            ..Default::default()
        })
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, rmcp::ErrorData> {
        let cancel = context.ct.child_token();
        let _guard = cancel.clone().drop_guard();
        // Drain the worker reply even if the client drops its MCP request.
        let server = self.0.clone();
        let reply = tokio::spawn(async move { server.execute(request, cancel).await }).await;
        let value = match reply {
            Ok(Ok(value)) => value,
            Ok(Err(error)) => json!({"error":format!("{error:#}")}),
            Err(error) => json!({"error":error.to_string()}),
        };
        Ok(if value.get("error").is_some() {
            CallToolResult::structured_error(value)
        } else {
            CallToolResult::structured(value)
        }
        .into())
    }
}

pub(super) async fn run() -> Result<()> {
    let server = Arc::new(Server::default());
    let service = Handler(server.clone())
        .serve(rmcp::transport::stdio())
        .await?;
    let result = service.waiting().await;
    server.shutdown().await?;
    result?;
    Ok(())
}
