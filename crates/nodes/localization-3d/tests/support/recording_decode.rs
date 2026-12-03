use std::{
    any::type_name,
    error::Error,
    fmt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use projection::camera_matrix::CameraMatrix;
use ros_z::{Message, SerdeCdrCodec, message::WireDecoder};
use serde::de::DeserializeOwned;
use types::time_wrapper::TimeWrapper;

pub fn decode_recorded_camera_matrix(
    message: &mcap::Message<'_>,
) -> Result<(SystemTime, CameraMatrix), Box<dyn Error>> {
    let schema = message
        .channel
        .schema
        .as_ref()
        .map(|schema| schema.name.as_str())
        .or_else(|| {
            message
                .channel
                .metadata
                .get("ros_z.type_name")
                .map(String::as_str)
        });
    if schema == Some(CameraMatrix::type_name().as_str()) {
        let time = UNIX_EPOCH + Duration::from_nanos(message.publish_time);
        return Ok((time, decode_recorded_message(message)?));
    }
    if let Some(name) = schema
        && name != TimeWrapper::<CameraMatrix>::type_name()
    {
        return Err(format!("unexpected camera_matrix schema {name}").into());
    }
    let wrapped: TimeWrapper<CameraMatrix> = decode_recorded_message(message)?;
    Ok((wrapped.time.to_wallclock(), wrapped.inner))
}

pub fn decode_recorded_message<T>(message: &mcap::Message<'_>) -> Result<T, Box<dyn Error>>
where
    T: DeserializeOwned,
{
    let decoded = SerdeCdrCodec::<T>::deserialize(message.data.as_ref()).map_err(|source| {
        RecordedMessageDecodeError {
            type_name: type_name::<T>(),
            topic: message.channel.topic.clone(),
            log_time: message.log_time,
            publish_time: message.publish_time,
            source,
        }
    })?;

    Ok(decoded)
}

#[derive(Debug)]
struct RecordedMessageDecodeError {
    type_name: &'static str,
    topic: String,
    log_time: u64,
    publish_time: u64,
    source: ros_z::message::CdrError,
}

impl fmt::Display for RecordedMessageDecodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "failed to decode {} from topic '{}' at log_time={} publish_time={}",
            self.type_name, self.topic, self.log_time, self.publish_time
        )
    }
}

impl Error for RecordedMessageDecodeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.source)
    }
}

#[test]
fn recorded_camera_source_time_follows_the_channel_schema() {
    use ros_z::{message::WireEncoder, time::Time};
    use std::sync::Arc;

    let camera = CameraMatrix::default();
    let wrapped = TimeWrapper {
        time: Time::from_nanos(31),
        inner: camera.clone(),
    };
    for (name, data, expected_time) in [
        (
            CameraMatrix::type_name(),
            SerdeCdrCodec::serialize(&camera).unwrap(),
            42,
        ),
        (
            TimeWrapper::<CameraMatrix>::type_name(),
            SerdeCdrCodec::serialize(&wrapped).unwrap(),
            31,
        ),
    ] {
        let message = mcap::Message {
            channel: Arc::new(mcap::Channel {
                id: 1,
                topic: "camera_matrix".into(),
                schema: Some(Arc::new(mcap::Schema {
                    id: 1,
                    name,
                    encoding: "json".into(),
                    data: Default::default(),
                })),
                message_encoding: "cdr".into(),
                metadata: Default::default(),
            }),
            sequence: 0,
            log_time: 53,
            publish_time: 42,
            data: data.into(),
        };
        let (time, decoded) = decode_recorded_camera_matrix(&message).unwrap();
        assert_eq!(time, UNIX_EPOCH + Duration::from_nanos(expected_time));
        assert_eq!(decoded, camera);
    }
}
