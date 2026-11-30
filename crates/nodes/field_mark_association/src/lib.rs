mod api;
pub mod assignment;
pub mod features;
pub mod global_association;
pub mod ground_alignment;
pub mod map;
mod parameters;
#[cfg(test)]
#[path = "../tests/support/parameters.rs"]
mod test_support;
#[allow(dead_code, unused_imports)]
mod tracking;

pub use global_association::GlobalAssociationConfig as GlobalLocalizerParameters;
pub use parameters::{FieldMarkAssociationParameters, TrackingAssociationParameters};

pub use api::{
    AssociationResult, GlobalAssociationInput, HeadingConstraint, associate_global_visual_features,
};
pub use features::{DetectedVisualFeature, DetectedVisualFeatures, find_detected_visual_features};
