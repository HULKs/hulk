//! Typed queries over live ROS-Z topics and indexed MCAP recordings.

mod builder;
mod error;
mod observation;
mod policy;
pub mod query;
mod sample;
mod topic;

pub use error::{Error, Result};
pub use policy::ObservationPolicy;
pub use ros_z::dynamic::{
    ByteRenderPolicy, DynamicJsonRenderPolicy as JsonRenderPolicy, NonFiniteFloatRenderPolicy,
    dynamic_payload_to_json, dynamic_value_to_json,
};
pub use sample::{SampleMetadata, SampleRecord};
pub use topic::{
    ProjectedTopic, ProjectedTopicScope, TargetIdentity, TopicProjection, TopicReference,
};
