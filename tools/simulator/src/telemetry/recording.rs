//! One bounded queue and one MCAP writer per recorded robot.
use color_eyre::{
    Result,
    eyre::{ensure, eyre},
};
use ros_z::{attachment::Attachment, dynamic::schema_service::LocalSchemas, prelude::*};
use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    io::{BufWriter, Write},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use zenoh::sample::Sample;

struct SampleEnvelope {
    sample: Sample,
    simulation_time: u64,
}

struct Channel {
    topic: String,
    name: String,
    schema: Vec<u8>,
    metadata: BTreeMap<String, String>,
}

pub struct Recording {
    subscriber: zenoh::pubsub::Subscriber<()>,
    task: tokio::task::JoinHandle<Result<()>>,
    pub dropped: Arc<AtomicU64>,
}

impl Recording {
    pub async fn start(
        context: &mut Context,
        node: Arc<Node>,
        namespace: &str,
        directory: &std::path::Path,
        parameters: &super::Parameters,
        health: super::Health,
        runtime: Arc<super::RobotRuntime>,
    ) -> Result<Self> {
        let local_schemas = context.retain_local_schemas();
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(directory.join("recording.mcap"))?;
        let (sender, receiver) = mpsc::channel(parameters.queue_capacity);
        let dropped = Arc::new(AtomicU64::new(0));
        let drops = dropped.clone();
        let clock = context.clock().clone();
        let prefix = format!("rt/{}/", namespace.trim_matches('/'));
        let patterns = parameters
            .topics
            .iter()
            .map(|p| zenoh::key_expr::OwnedKeyExpr::try_from(p.clone()).map_err(|e| eyre!("{e}")))
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            !patterns.is_empty(),
            "Recording topic patterns must not be empty"
        );
        let topic_prefix = prefix.clone();
        let subscriber = context
            .session()
            .declare_subscriber(format!("{prefix}**"))
            .callback(move |sample| {
                // ROS-Z data keys end in type name and hash; SDK traffic is outside this namespace.
                let Some(topic) = sample
                    .key_expr()
                    .as_str()
                    .strip_prefix(&topic_prefix)
                    .and_then(|key| key.rsplit_once('/'))
                    .and_then(|(key, _)| key.rsplit_once('/'))
                    .map(|(topic, _)| topic)
                else {
                    return;
                };
                let Ok(topic) = zenoh::key_expr::KeyExpr::try_from(topic) else {
                    return;
                };
                if !patterns.iter().any(|pattern| pattern.includes(&topic)) {
                    return;
                }
                let envelope = SampleEnvelope {
                    sample,
                    simulation_time: clock.now().as_nanos() as u64,
                };
                if sender.try_send(envelope).is_err() {
                    drops.fetch_add(1, Ordering::Relaxed);
                }
            })
            .await
            .map_err(|e| eyre!("Cannot capture robot topics: {e}"))?;
        // Never block the robot's single async worker on compression or disk I/O.
        let lost = dropped.clone();
        let task = runtime.handle().clone().spawn_blocking(move || {
            runtime.handle().block_on(write(
                file,
                receiver,
                &node,
                &prefix,
                &local_schemas,
                &lost,
                &health,
            ))
        });
        Ok(Self {
            subscriber,
            task,
            dropped,
        })
    }

    pub async fn finish(self) -> Result<()> {
        // The subscriber owns the only sender. Its removal closes the queue after
        // all callbacks finish, allowing the writer to drain and finalize the file.
        let stopped = self.subscriber.undeclare().await;
        self.task.await??;
        stopped.map_err(|e| eyre!("{e}"))
    }

    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }
}

async fn resolve_channel(
    node: &Node,
    key: &str,
    prefix: &str,
    local_schemas: &LocalSchemas,
) -> Result<Channel> {
    let (without_hash, hash) = key
        .rsplit_once('/')
        .ok_or_else(|| eyre!("Missing schema hash"))?;
    let (qualified_topic, name) = without_hash
        .rsplit_once('/')
        .ok_or_else(|| eyre!("Missing type name"))?;
    let topic = qualified_topic
        .strip_prefix(prefix)
        .ok_or_else(|| eyre!("Topic outside robot namespace"))?;
    let hash = ros_z::entity::SchemaHash::from_hash_string(hash).map_err(|e| eyre!("{e}"))?;
    let schema = match local_schemas.get(name, &hash)? {
        Some(registered) => registered.schema,
        None => {
            let discovered = node
                .discover_topic_schema(topic, Duration::from_millis(250))
                .await?;
            ensure!(
                discovered.schema_hash == hash && discovered.root_name == name,
                "Schema changed during discovery"
            );
            discovered.schema
        }
    };
    Ok(Channel {
        topic: topic.to_owned(),
        name: name.to_owned(),
        schema: serde_json::to_vec(schema.as_ref())?,
        metadata: BTreeMap::from([
            ("ros_z.type_name".into(), name.to_owned()),
            ("ros_z.schema_hash".into(), hash.to_hash_string()),
            (
                "simulator.clock".into(),
                "simulation time at receipt; publish_time preserves source clock".into(),
            ),
        ]),
    })
}

async fn write(
    file: File,
    mut receiver: mpsc::Receiver<SampleEnvelope>,
    node: &Node,
    prefix: &str,
    local_schemas: &LocalSchemas,
    dropped: &AtomicU64,
    health: &super::Health,
) -> Result<()> {
    let mut file = BufWriter::new(file);
    let mut writer = mcap::WriteOptions::new()
        .compression(Some(mcap::Compression::Lz4))
        .create(&mut file)?;
    let mut channels = HashMap::new();
    let mut retry_after = HashMap::new();
    while let Some(envelope) = receiver.recv().await {
        let key = envelope.sample.key_expr().as_str();
        let channel_id = if let Some(&id) = channels.get(key) {
            id
        } else {
            // A remote publisher can briefly disappear during discovery. Limit
            // retries without permanently blacklisting its channel.
            if retry_after
                .get(key)
                .is_some_and(|deadline| Instant::now() < *deadline)
            {
                dropped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let channel = match resolve_channel(node, key, prefix, local_schemas).await {
                Ok(channel) => channel,
                Err(error) => {
                    health.error(format!("Cannot record {key}: {error:#}"));
                    retry_after.insert(key.to_owned(), Instant::now() + Duration::from_secs(1));
                    dropped.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
            };
            retry_after.remove(key);
            let schema = writer.add_schema(&channel.name, "ros-z-schema-json", &channel.schema)?;
            let id = writer.add_channel(schema, &channel.topic, "ros-z-cdr", &channel.metadata)?;
            channels.insert(key.to_owned(), id);
            id
        };
        let attachment = envelope
            .sample
            .attachment()
            .ok_or_else(|| eyre!("Missing ROS-Z attachment on {}", key))?;
        let attachment = Attachment::try_from(attachment).map_err(|e| eyre!("{e}"))?;
        let sequence = u32::try_from(attachment.sequence_number).unwrap_or(u32::MAX);
        writer.write_to_known_channel(
            &mcap::records::MessageHeader {
                channel_id,
                sequence,
                log_time: envelope.simulation_time,
                publish_time: attachment.source_time().as_nanos() as u64,
            },
            envelope.sample.payload().to_bytes().as_ref(),
        )?;
    }
    writer.finish()?;
    drop(writer);
    file.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ros_z::message::{SerdeCdrCodec, WireDecoder};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn queued_sample_is_decodable_after_publisher_and_node_teardown() {
        let mut context = ContextBuilder::isolated_for_test()
            .with_namespace("/robot")
            .build()
            .await
            .unwrap();
        let schemas = context.retain_local_schemas();
        let reader = context.create_node("reader").build().await.unwrap();
        let subscriber = context
            .session()
            .declare_subscriber("rt/robot/**")
            .await
            .unwrap();
        let producer = context.create_node("producer").build().await.unwrap();
        let publisher = producer
            .publisher::<Option<u32>>("late")
            .build()
            .await
            .unwrap();
        publisher
            .publish(ros_z::time::Time::from_nanos(42), &Some(17))
            .await
            .unwrap();
        let sample = tokio::time::timeout(Duration::from_secs(2), subscriber.recv_async())
            .await
            .unwrap()
            .unwrap();
        let (tx, rx) = mpsc::channel(1);
        tx.send(SampleEnvelope {
            sample,
            simulation_time: 100,
        })
        .await
        .unwrap();
        drop((publisher, producer, tx, subscriber));
        context.shutdown().unwrap();

        let file = tempfile::NamedTempFile::new().unwrap();
        let dropped = AtomicU64::new(0);
        write(
            file.reopen().unwrap(),
            rx,
            &reader,
            "rt/robot/",
            &schemas,
            &dropped,
            &Default::default(),
        )
        .await
        .unwrap();
        assert_eq!(dropped.load(Ordering::Relaxed), 0);
        let bytes = std::fs::read(file.path()).unwrap();
        let message = mcap::MessageStream::new(&bytes)
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(message.channel.topic, "late");
        assert_eq!(
            message.channel.schema.as_ref().unwrap().data.as_ref(),
            serde_json::to_vec(&Option::<u32>::schema()).unwrap()
        );
        assert_eq!((message.publish_time, message.log_time), (42, 100));
        assert_eq!(
            SerdeCdrCodec::<Option<u32>>::deserialize(&message.data).unwrap(),
            Some(17)
        );
    }
}
