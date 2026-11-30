use coordinate_systems::Pixel;
use linear_algebra::{Point2, point};
use types::object_detection::{Object, RobocupObjectLabel};

use crate::{GlobalLocalizerParameters, map::LandmarkMap};

/// Field-feature detection used by global localization.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetectedVisualFeature {
    /// Image point used for projection and association.
    pub pixel: Point2<Pixel>,
    /// Detector confidence in `[0, 1]`; invalid or low-confidence detections are ignored later.
    pub confidence: f32,
}

/// Field-feature detections grouped by the landmark class used by global localization.
#[derive(Debug, Default, PartialEq)]
pub struct DetectedVisualFeatures {
    /// Goalpost detections, represented by bottom-center image points.
    pub goalposts: Vec<DetectedVisualFeature>,
    /// L-crossing spot detections, represented by bounding-box centers.
    pub l_spots: Vec<DetectedVisualFeature>,
    /// T-crossing spot detections, represented by bounding-box centers.
    pub t_spots: Vec<DetectedVisualFeature>,
    /// Penalty spot detections, represented by bounding-box centers.
    pub penalty_spots: Vec<DetectedVisualFeature>,
    /// x-spot detections, represented by bounding-box centers.
    pub x_spots: Vec<DetectedVisualFeature>,
}

impl DetectedVisualFeatures {
    /// Counts detections from classes supported by global localization.
    pub fn supported_feature_count(&self) -> usize {
        self.groups().map(|(_, features)| features.len()).sum()
    }

    fn groups(&self) -> impl Iterator<Item = (RobocupObjectLabel, &[DetectedVisualFeature])> {
        [
            (RobocupObjectLabel::GoalPost, self.goalposts.as_slice()),
            (RobocupObjectLabel::LSpot, self.l_spots.as_slice()),
            (RobocupObjectLabel::TSpot, self.t_spots.as_slice()),
            (RobocupObjectLabel::XSpot, self.x_spots.as_slice()),
            (
                RobocupObjectLabel::PenaltySpot,
                self.penalty_spots.as_slice(),
            ),
        ]
        .into_iter()
    }
}

/// Yield detections grouped by class, in the order the matcher expects.
pub fn raw_detections(
    features: &DetectedVisualFeatures,
) -> impl Iterator<Item = (RobocupObjectLabel, DetectedVisualFeature)> + '_ {
    features
        .groups()
        .flat_map(|(class, features)| features.iter().map(move |f| (class, *f)))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FilteredDetection {
    pub id: usize,
    pub class: RobocupObjectLabel,
    pub pixel: Point2<Pixel>,
    pub confidence: f32,
}

/// Count distinct detections before discarding uncertain rays so pruning cannot lower the
/// required number of inliers.
pub(crate) fn filter_detections(
    features: &DetectedVisualFeatures,
    map: &LandmarkMap,
    config: GlobalLocalizerParameters,
    detections: &mut Vec<FilteredDetection>,
) -> Option<()> {
    let count = features.supported_feature_count();
    if count > config.max_input_detections {
        return None;
    }
    detections.clear();
    detections.reserve(count);
    for (id, (class, feature)) in raw_detections(features).enumerate() {
        if (config.confidence_threshold..=1.0).contains(&feature.confidence)
            && feature.pixel.coords().inner.iter().all(|x| x.is_finite())
        {
            detections.push(FilteredDetection {
                id,
                class,
                pixel: feature.pixel,
                confidence: feature.confidence,
            });
        }
    }

    let score = |d: &FilteredDetection| d.confidence * map.rarity_weight(d.class);
    detections.sort_unstable_by(|a, b| score(b).total_cmp(&score(a)).then_with(|| a.id.cmp(&b.id)));

    let mut retained = 0;
    for index in 0..detections.len() {
        let detection = detections[index];
        if detections[..retained].iter().any(|other| {
            other.class == detection.class
                && (other.pixel - detection.pixel).inner.norm() <= config.duplicate_pixel_distance
        }) {
            continue;
        }
        if retained == config.max_retained_detections {
            return None;
        }
        detections[retained] = detection;
        retained += 1;
    }
    detections.truncate(retained);
    Some(())
}

/// Extracts all field-feature detections supported by global localization.
pub fn find_detected_visual_features(
    detections: &[Object<RobocupObjectLabel>],
) -> DetectedVisualFeatures {
    let mut features = DetectedVisualFeatures::default();
    for object in detections {
        let confidence = object.bounding_box.confidence;
        let destination = match object.label {
            RobocupObjectLabel::GoalPost => &mut features.goalposts,
            RobocupObjectLabel::LSpot => &mut features.l_spots,
            RobocupObjectLabel::TSpot => &mut features.t_spots,
            RobocupObjectLabel::PenaltySpot => &mut features.penalty_spots,
            RobocupObjectLabel::XSpot => &mut features.x_spots,
            _ => continue,
        };
        let pixel = if object.label == RobocupObjectLabel::GoalPost {
            pixel_bottom_center(object)
        } else {
            object.bounding_box.area.center()
        };
        destination.push(DetectedVisualFeature { pixel, confidence });
    }
    features
}

fn pixel_bottom_center(object: &Object<RobocupObjectLabel>) -> Point2<Pixel> {
    let area = object.bounding_box.area;
    point![(area.min.x() + area.max.x()) * 0.5, area.max.y()]
}

#[cfg(test)]
mod tests {
    use geometry::rectangle::Rectangle;
    use types::bounding_box::BoundingBox;

    use super::*;

    #[test]
    fn goalpost_detection_uses_pixel_bottom_center() {
        let detections = vec![Object {
            label: RobocupObjectLabel::GoalPost,
            bounding_box: BoundingBox {
                area: Rectangle {
                    min: point![10.0, 20.0],
                    max: point![30.0, 50.0],
                },
                confidence: 1.0,
            },
        }];

        let goalposts = find_detected_visual_features(&detections).goalposts;

        assert_eq!(goalposts.len(), 1);
        assert_eq!(goalposts[0].pixel, point![20.0, 50.0]);
    }

    #[test]
    fn spot_detections_use_pixel_center() {
        let detections = [
            (
                RobocupObjectLabel::LSpot,
                point![10.0, 20.0],
                point![30.0, 50.0],
            ),
            (
                RobocupObjectLabel::TSpot,
                point![40.0, 60.0],
                point![60.0, 80.0],
            ),
            (
                RobocupObjectLabel::PenaltySpot,
                point![70.0, 90.0],
                point![90.0, 110.0],
            ),
        ]
        .map(|(label, min, max)| Object {
            label,
            bounding_box: BoundingBox {
                area: Rectangle { min, max },
                confidence: 1.0,
            },
        });

        let features = find_detected_visual_features(&detections);

        assert_eq!(feature_pixels(&features.l_spots), vec![point![20.0, 35.0]]);
        assert_eq!(feature_pixels(&features.t_spots), vec![point![50.0, 70.0]]);
        assert_eq!(
            feature_pixels(&features.penalty_spots),
            vec![point![80.0, 100.0]]
        );
        assert_eq!(
            features.l_spots.first().map(|feature| feature.confidence),
            Some(1.0)
        );
    }

    fn feature_pixels(features: &[DetectedVisualFeature]) -> Vec<Point2<Pixel>> {
        features.iter().map(|feature| feature.pixel).collect()
    }
}
