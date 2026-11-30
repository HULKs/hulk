use std::collections::HashSet;

use crate::ground_alignment::{GravityCamera, GroundPose};
use coordinate_systems::{Field, Pixel};
use linear_algebra::{Orientation2, Point2};
use nalgebra::{Matrix2, UnitQuaternion, Vector2, Vector3};
use ndarray::Array2;
use types::{
    object_detection::RobocupObjectLabel,
    visual_localization::{FieldMarkAssociation, GlobalLocalizationDebug, VisualAssociationSource},
};

use super::GlobalAssociationConfig;
use crate::{
    AssociationResult, GlobalAssociationInput, HeadingConstraint, api::PreparedAssociation,
    assignment::unique_assignment, features::FilteredDetection, map::LandmarkMap,
};

const MIN_TRIANGLE_DENOMINATOR: f32 = 1.0e-12;

#[derive(Clone, Debug)]
pub(crate) struct Detection {
    pub id: usize,
    pub class: RobocupObjectLabel,
    pub pixel: Point2<Pixel>,
    pub confidence: f32,
    pub xy: Vector2<f32>,
}

/// Use the tilt at exposure. The fit needs no prior position or standing height.
fn camera_to_level(input: GlobalAssociationInput<'_>) -> Option<UnitQuaternion<f32>> {
    if !input.camera_intrinsic.is_valid()
        || !input
            .robot_to_camera
            .inner
            .to_homogeneous()
            .iter()
            .all(|x| x.is_finite())
        || !input
            .robot_to_ground
            .inner
            .coords
            .iter()
            .all(|x| x.is_finite())
    {
        return None;
    }
    Some((input.robot_to_ground * input.robot_to_camera.rotation().inverse()).inner)
}

fn project_detections(
    input: GlobalAssociationInput<'_>,
    rotation: UnitQuaternion<f32>,
    prepared: &PreparedAssociation,
) -> Vec<Detection> {
    let config = input.parameters;
    let pixel_rays = [
        (rotation * Vector3::x()) / input.camera_intrinsic.focals.x,
        (rotation * Vector3::y()) / input.camera_intrinsic.focals.y,
    ];
    let pixel_z_sigma = config.detection_pixel_sigma * pixel_rays[0].z.hypot(pixel_rays[1].z);
    let gate_sigma = config.mahalanobis_gate.sqrt();
    let project_detection = |&(id, class, feature): &FilteredDetection| {
        let ray = rotation * input.camera_intrinsic.bearing(feature.pixel).inner;
        let ray_z_sigma = pixel_z_sigma + config.imu_tilt_sigma * ray.xy().norm();
        if !ray.iter().all(|x| x.is_finite())
            || -ray.z
                <= (gate_sigma * ray_z_sigma).max(config.min_downward_ray_fraction * ray.norm())
        {
            return None;
        }
        let detection = Detection {
            id,
            class,
            pixel: feature.pixel,
            confidence: feature.confidence,
            xy: -ray.xy() / ray.z,
        };
        detection
            .xy
            .iter()
            .all(|x| x.is_finite())
            .then_some(detection)
    };
    prepared
        .detections
        .iter()
        .filter_map(project_detection)
        .collect()
}

#[derive(Clone)]
struct Candidate {
    pose: GroundPose,
    pairs: Vec<(usize, usize)>,
    score: f64,
    rms: f64,
}

struct Prediction {
    pixel: Vector2<f64>,
    information: Matrix2<f64>,
}

#[derive(Clone, Copy)]
struct Edge {
    detection: usize,
    landmark: usize,
    benefit: f64,
    squared_error: f64,
}

struct Search<'a> {
    config: &'a GlobalAssociationConfig,
    heading: Option<HeadingConstraint>,
    pixel_covariance: Matrix2<f64>,
    tilt_variance: f64,
    map: &'a LandmarkMap,
    detections: &'a [Detection],
    observation_count: usize,
    camera: GravityCamera,
    body_offset_z: f64,
    remaining_work: usize,
    predictions: Vec<Option<Prediction>>,
    edges: Vec<Edge>,
    used_detections: Vec<bool>,
    used_landmarks: Vec<bool>,
}

impl<'a> Search<'a> {
    fn new(
        input: GlobalAssociationInput<'a>,
        rotation: UnitQuaternion<f32>,
        map: &'a LandmarkMap,
        detections: &'a [Detection],
        observation_count: usize,
    ) -> Option<Self> {
        let config = input.parameters;
        let body_offset_z = (input.robot_to_ground.inner.cast::<f64>()
            * input
                .robot_to_camera
                .inner
                .inverse()
                .translation
                .vector
                .cast::<f64>())
        .z;
        Some(Self {
            config,
            heading: input.heading,
            pixel_covariance: Matrix2::identity() * f64::from(config.detection_pixel_sigma).powi(2),
            tilt_variance: f64::from(config.imu_tilt_sigma).powi(2),
            map,
            detections,
            observation_count,
            camera: GravityCamera::new(
                rotation.cast::<f64>().to_rotation_matrix().into_inner(),
                input.camera_intrinsic.focals.cast(),
                input.camera_intrinsic.optical_center.inner.coords.cast(),
                f64::from(config.min_reprojection_depth),
            )?,
            body_offset_z,
            remaining_work: config.max_work,
            predictions: (0..map.landmarks.len()).map(|_| None).collect(),
            edges: Vec::with_capacity(detections.len() * map.landmarks.len()),
            used_detections: vec![false; detections.len()],
            used_landmarks: vec![false; map.landmarks.len()],
        })
    }

    fn spend(&mut self, work: usize) -> Option<()> {
        self.remaining_work = self.remaining_work.checked_sub(work)?;
        Some(())
    }

    fn valid_pose(&self, pose: GroundPose) -> bool {
        let config = self.config;
        pose.height > self.body_offset_z
            && (f64::from(config.min_camera_height)..=f64::from(config.max_camera_height))
                .contains(&pose.height)
            && self.heading.is_none_or(|heading| {
                heading.angular_error(Orientation2::<Field, f64>::new(pose.yaw))
                    <= heading.max_error
            })
    }

    fn predict(&mut self, pose: GroundPose) -> Option<()> {
        self.spend(self.map.landmarks.len())?;
        for (slot, landmark) in self.predictions.iter_mut().zip(&self.map.landmarks) {
            *slot = self
                .camera
                .project(pose, landmark.xy.inner.coords.cast())
                .and_then(|projection| {
                    let covariance = self.pixel_covariance
                        + projection.tilt_jacobian
                            * projection.tilt_jacobian.transpose()
                            * self.tilt_variance;
                    Some(Prediction {
                        pixel: projection.pixel,
                        information: covariance.try_inverse()?,
                    })
                });
        }
        Some(())
    }

    fn edge(&self, detection: usize, landmark: usize) -> Option<Edge> {
        let observation = &self.detections[detection];
        let prediction = self.predictions[landmark].as_ref()?;
        let config = self.config;
        let penalty = class_penalty(
            observation.class,
            self.map.landmarks[landmark].class,
            config,
            self.heading.is_some(),
        )?;
        let error = prediction.pixel - observation.pixel.inner.coords.cast::<f64>();
        let distance = error.dot(&(prediction.information * error)) + penalty;
        let gate = f64::from(config.mahalanobis_gate);
        if !(0.0..gate).contains(&distance) {
            return None;
        }
        Some(Edge {
            detection,
            landmark,
            // Favor rare classes as the seed sampler does. Unmatched detections contribute zero.
            benefit: (gate - distance)
                * f64::from(observation.confidence * self.map.rarity_weight(observation.class)),
            squared_error: error.norm_squared(),
        })
    }

    fn score(&mut self, pose: GroundPose) -> Option<Candidate> {
        self.predict(pose)?;
        // Each assignment row scans the fixed field map; iteration counts are bounded separately.
        // Charge one full map scan per row. A separate limit bounds the number of iterations.
        self.spend(self.detections.len())?;
        self.edges.clear();
        for detection in 0..self.detections.len() {
            for landmark in 0..self.map.landmarks.len() {
                if let Some(edge) = self.edge(detection, landmark) {
                    self.edges.push(edge);
                }
            }
        }
        self.edges.sort_unstable_by(|a, b| {
            b.benefit
                .total_cmp(&a.benefit)
                .then_with(|| (a.detection, a.landmark).cmp(&(b.detection, b.landmark)))
        });
        self.used_detections.fill(false);
        self.used_landmarks.fill(false);
        // Match greedily; only the winner needs an exact assignment.
        self.edges.retain(|edge| {
            if self.used_detections[edge.detection] || self.used_landmarks[edge.landmark] {
                return false;
            }
            self.used_detections[edge.detection] = true;
            self.used_landmarks[edge.landmark] = true;
            true
        });
        Some(self.finish_candidate(pose))
    }

    fn finish_candidate(&mut self, pose: GroundPose) -> Candidate {
        // Accumulate in detection order regardless of the assignment algorithm.
        self.edges.sort_unstable_by_key(|edge| edge.detection);
        let mut pairs = Vec::with_capacity(self.edges.len());
        let mut score = 0.0;
        let mut squared = 0.0;
        for edge in &self.edges {
            pairs.push((edge.detection, edge.landmark));
            score += edge.benefit;
            squared += edge.squared_error;
        }
        let rms = if pairs.is_empty() {
            f64::INFINITY
        } else {
            (squared / pairs.len() as f64).sqrt()
        };
        let mut candidate = Candidate {
            pose,
            pairs,
            score,
            rms,
        };
        self.canonicalize(&mut candidate);
        candidate
    }

    fn canonicalize(&self, candidate: &mut Candidate) {
        if self.heading.is_some() {
            return;
        }
        let flip = candidate
            .pairs
            .iter()
            .filter_map(|&(d, m)| {
                let point = self.map.landmarks[m].xy;
                (point.x() != 0.0 || point.y() != 0.0).then_some((self.detections[d].id, point))
            })
            .min_by_key(|&(id, _)| id)
            .is_some_and(|(_, p)| {
                if p.x() != 0.0 {
                    p.x() > 0.0
                } else {
                    p.y() > 0.0
                }
            });
        if flip {
            candidate.pose.position = -candidate.pose.position;
            candidate.pose.yaw += std::f64::consts::PI;
            for (_, m) in &mut candidate.pairs {
                *m = self.map.symmetric_id(*m);
            }
        }
    }

    fn refine(&mut self, mut candidate: Candidate) -> Option<Candidate> {
        for _ in 0..2 {
            self.spend(GravityCamera::REFINEMENT_WORK_PER_OBSERVATION * candidate.pairs.len())?;
            let observations = candidate
                .pairs
                .iter()
                .map(|&(d, m)| {
                    (
                        self.map.landmarks[m].xy.inner.coords.cast::<f64>(),
                        self.detections[d].pixel.inner.coords.cast::<f64>(),
                    )
                })
                .collect::<Vec<_>>();
            let Some(pose) = self
                .camera
                .refine(candidate.pose, &observations, |pose| self.valid_pose(pose))
            else {
                break;
            };
            let next = self.score(pose)?;
            if self.refinement_weakens_evidence(&candidate, &next) {
                break;
            }
            let unchanged = next.pairs == candidate.pairs;
            candidate = next;
            if unchanged {
                break;
            }
        }
        Some(candidate)
    }

    // Keep the stronger score if refinement weakens a plausible partial match.
    fn refinement_weakens_evidence(&self, current: &Candidate, next: &Candidate) -> bool {
        self.admissible_rival(current)
            && (!self.admissible_rival(next)
                || next.score < current.score
                || (self.consensus(current) && !self.consensus(next)))
    }

    fn consensus(&self, candidate: &Candidate) -> bool {
        let config = self.config;
        let minimum = minimum_inliers(self.observation_count, config);
        candidate.pairs.len() >= minimum
            && candidate.rms <= f64::from(config.max_rms_px)
            && spread(
                &candidate.pairs,
                self.detections,
                self.map,
                candidate.pose.height,
                config,
            )
    }

    fn admissible_rival(&self, candidate: &Candidate) -> bool {
        self.valid_pose(candidate.pose)
            && candidate.pairs.len() >= 3
            && candidate.rms <= f64::from(self.config.max_rms_px)
    }

    fn certify(&mut self, pose: GroundPose) -> Option<Candidate> {
        self.predict(pose)?;
        let n = self.detections.len();
        let m = self.map.landmarks.len();
        self.spend(n.checked_mul(n)?.checked_mul(n + 1)?)?;
        let mut benefits = Array2::zeros((n, m + n));
        for d in 0..n {
            for l in 0..m {
                if let Some(edge) = self.edge(d, l) {
                    benefits[(d, l)] = edge.benefit as f32;
                }
            }
        }
        let pairs = unique_assignment(&mut benefits, m, self.config.score_ratio)?;
        self.edges.clear();
        for (d, m) in pairs {
            self.edges.push(self.edge(d, m)?);
        }
        let winner = self.finish_candidate(pose);
        self.consensus(&winner).then_some(winner)
    }
}

fn class_penalty(
    observed: RobocupObjectLabel,
    landmark: RobocupObjectLabel,
    config: &GlobalAssociationConfig,
    allow_substitution: bool,
) -> Option<f64> {
    use RobocupObjectLabel::{LSpot, TSpot, XSpot};
    if observed == landmark {
        Some(0.0)
    } else if allow_substitution
        && matches!(observed, LSpot | TSpot | XSpot)
        && matches!(landmark, LSpot | TSpot | XSpot)
    {
        Some(f64::from(config.class_mismatch_penalty))
    } else {
        None
    }
}

fn minimum_inliers(observations: usize, config: &GlobalAssociationConfig) -> usize {
    if observations == 3 {
        config.min_inliers
    } else {
        config
            .min_inliers
            .max(4)
            .max((observations as f32 * config.min_inlier_fraction).ceil() as usize)
    }
}

fn triangle_quality(mut points: [Vector2<f32>; 3]) -> f32 {
    // Fix the subtraction order too, so rounding cannot depend on the pair order.
    points.sort_unstable_by(|a, b| a.x.total_cmp(&b.x).then_with(|| a.y.total_cmp(&b.y)));
    let [a, b, c] = points;
    let u = b - a;
    let v = c - a;
    // Average the two-edge denominator over all three choices of origin.
    let scale = (u.norm_squared() + v.norm_squared() + (c - b).norm_squared()) * (2.0 / 3.0);
    u.perp(&v).abs() / scale.max(MIN_TRIANGLE_DENOMINATOR)
}

fn spread(
    pairs: &[(usize, usize)],
    detections: &[Detection],
    map: &LandmarkMap,
    height: f64,
    config: &GlobalAssociationConfig,
) -> bool {
    let n = pairs.len().min(config.seed_pool_size);
    let long_enough = |edge: Vector2<f32>| {
        f64::from(edge.norm()) * height >= f64::from(config.min_detection_baseline)
    };
    for a in 0..n {
        for b in a + 1..n {
            for c in b + 1..n {
                let triple = [pairs[a], pairs[b], pairs[c]];
                let [x, y, z] = triple.map(|(d, _)| detections[d].xy);
                if [x - y, y - z, z - x].into_iter().all(long_enough)
                    && triangle_quality([x, y, z]) > config.min_seed_quality
                    && triangle_quality(triple.map(|(_, m)| map.landmarks[m].xy.inner.coords))
                        > config.min_seed_quality
                {
                    return true;
                }
            }
        }
    }
    false
}
