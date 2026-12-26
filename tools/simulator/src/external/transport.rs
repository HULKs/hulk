//! One socket and process per player lifetime. Deadlines cover entire frames,
//! including peers that send a valid prefix and then trickle individual bytes.
use std::time::Duration;

use color_eyre::eyre::{Result, WrapErr, bail, ensure};
use prost::Message;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    process::{Child, Command},
    time::timeout,
};

use super::wire::{self, reply, request};

const MAX_FRAME: usize = 1 << 20;
const STARTUP: Duration = Duration::from_secs(10);
const SHUTDOWN: Duration = Duration::from_secs(1);

pub(super) struct Session {
    pub(super) child: Child,
    // Native modules may load their configuration lazily, after Ready.
    _directory: tempfile::TempDir,
    stream: UnixStream,
    sequence: u64,
}

impl Session {
    pub async fn launch(
        player: &super::ExternalPlayer,
        setup: &wire::Setup,
    ) -> Result<(Self, wire::Ready)> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("robot.sock");
        let listener = UnixListener::bind(&path)?;
        let mut command = Command::new(&player.executable);
        if player.packaged {
            command.env_remove("LD_LIBRARY_PATH");
        }
        let mut child = command
            .current_dir(&player.directory)
            .env("SIMULATOR_SOCKET", path.canonicalize()?)
            .env("SIMULATOR_CONFIG_DIR", temp.path().canonicalize()?)
            .kill_on_drop(true)
            .spawn()
            .wrap_err_with(|| format!("Launching {}", player.executable.display()))?;
        let accepted = tokio::select! {
            result = timeout(STARTUP, listener.accept()) => result.wrap_err("connection timeout").and_then(|r| Ok(r?.0)),
            status = child.wait() => bail!("client exited before connecting: {}",status?),
        };
        let stream = match accepted {
            Ok(stream) => stream,
            Err(error) => {
                let _ = child.kill().await;
                return Err(error);
            }
        };
        let mut session = Self {
            child,
            _directory: temp,
            stream,
            sequence: 0,
        };
        let ready = session
            .exchange(request::Payload::Setup(setup.clone()), STARTUP)
            .await
            .and_then(|payload| {
                let reply::Payload::Ready(mut ready) = payload else {
                    bail!("expected compatible Ready");
                };
                ensure!(ready.version == setup.version, "expected compatible Ready");
                ensure!(
                    ready.world_every_n_steps == 0 || setup.world_available,
                    "world access disabled"
                );
                ensure!(
                    ready.camera_every_n_steps == 0 || setup.camera_available,
                    "camera unavailable"
                );
                let features = ready
                    .camera_features
                    .get_or_insert(player.default_camera_features.into());
                wire::CameraFeatures::try_from(*features).wrap_err("unknown camera features")?;
                Ok(ready)
            });
        match ready {
            Ok(subscription) => Ok((session, subscription)),
            Err(error) => {
                let _ = session.child.kill().await;
                Err(error)
            }
        }
    }

    async fn exchange(
        &mut self,
        payload: request::Payload,
        limit: Duration,
    ) -> Result<reply::Payload> {
        let request = wire::Request {
            sequence: self.sequence,
            payload: Some(payload),
        };
        let reply = timeout(limit, transact(&mut self.stream, request))
            .await
            .wrap_err_with(|| format!("timeout at sequence {}", self.sequence))??;
        ensure!(
            reply.sequence == self.sequence,
            "expected sequence {}, received {}",
            self.sequence,
            reply.sequence
        );
        self.sequence += 1;
        match reply.payload {
            Some(reply::Payload::Error(message)) => bail!("client error: {message}"),
            Some(payload) => Ok(payload),
            None => bail!("empty reply"),
        }
    }

    pub async fn step(
        &mut self,
        sensors: wire::Sensors,
        limit: Duration,
    ) -> Result<wire::Actuators> {
        let reply = self
            .exchange(request::Payload::Sensors(sensors), limit)
            .await?;
        let reply::Payload::Actuators(commands) = reply else {
            bail!("expected Actuators")
        };
        Ok(commands)
    }

    pub async fn stop(&mut self) -> Result<()> {
        let result = async {
            let response = self
                .exchange(request::Payload::Stop(wire::Stop {}), SHUTDOWN)
                .await?;
            ensure!(
                matches!(response, reply::Payload::Stopped(_)),
                "expected Stopped"
            );
            let status = timeout(SHUTDOWN, self.child.wait())
                .await
                .wrap_err("client did not exit")??;
            ensure!(status.success(), "client exited with {status}");
            Ok(())
        }
        .await;
        if result.is_err() {
            self.abort().await;
        }
        result
    }

    // A user reset can replace a hung client, but never start two owners.
    // Keep protocol errors and nonzero exits visible even during reset.
    pub async fn stop_for_reset(&mut self) -> Result<()> {
        if let Err(error) = self.stop().await {
            if error
                .downcast_ref::<tokio::time::error::Elapsed>()
                .is_none()
                || self.child.try_wait()?.is_none()
            {
                return Err(error);
            }
            log::warn!("Reaped unresponsive external player during reset: {error:#}");
        }
        Ok(())
    }

    pub async fn abort(&mut self) {
        let _ = self.child.kill().await;
    }
}

async fn transact(stream: &mut UnixStream, request: wire::Request) -> Result<wire::Reply> {
    let len = request.encoded_len();
    ensure!((1..=MAX_FRAME).contains(&len), "invalid request size");
    let mut buffer = Vec::with_capacity(len + 4);
    buffer.extend_from_slice(&(len as u32).to_be_bytes());
    request.encode(&mut buffer)?;
    stream.write_all(&buffer).await?;
    let len = stream
        .read_u32()
        .await
        .wrap_err("failed to read client reply length")? as usize;
    ensure!((1..=MAX_FRAME).contains(&len), "invalid reply size {len}");
    buffer.resize(len, 0);
    stream
        .read_exact(&mut buffer)
        .await
        .wrap_err("incomplete client reply")?;
    Ok(wire::Reply::decode(&*buffer)?)
}
