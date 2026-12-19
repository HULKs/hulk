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
    assignment::best_assignment, features::FilteredDetection, map::LandmarkMap,
};

const HYPOTHESES: usize = 128;
const PROPOSALS: usize = HYPOTHESES * 16;
const CANDIDATES: usize = 8;
const MIN_PAIR_PIXELS: f32 = 20.0;
const MIN_PAIR_DISTANCE: f32 = 1.0e-6;
const MIN_TRIANGLE_DENOMINATOR: f32 = 1.0e-12;

#[derive(Clone, Debug)]
pub(crate) struct Detection {
    pub id: usize,
    pub class: RobocupObjectLabel,
    pub pixel: Point2<Pixel>,
    pub confidence: f32,
    pub xy: Vector2<f32>,
}

#[cfg(test)]
pub(crate) fn preprocess(
    input: GlobalAssociationInput<'_>,
) -> Option<(LandmarkMap, Vec<Detection>, usize)> {
    input.parameters.validate().ok()?;
    let prepared = PreparedAssociation::new(
        input.visual_features,
        input.field_dimensions,
        *input.parameters,
    )?;
    let detections = project_detections(input, camera_to_level(input)?, &prepared);
    Some((prepared.map, detections, prepared.detections.len()))
}

/// Use the tilt at exposure. The fit needs no prior position or standing height.
fn camera_to_level(input: GlobalAssociationInput<'_>) -> Option<UnitQuaternion<f32>> {
    let camera = input.robot_to_camera_pixel;
    if !camera.intrinsic.is_valid()
        || !camera
            .extrinsic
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
    Some((input.robot_to_ground * camera.extrinsic.rotation().inverse()).inner)
}

fn project_detections(
    input: GlobalAssociationInput<'_>,
    rotation: UnitQuaternion<f32>,
    prepared: &PreparedAssociation,
) -> Vec<Detection> {
    let config = input.parameters;
    let camera = input.robot_to_camera_pixel;
    let pixel_rays = [
        (rotation * Vector3::x()) / camera.intrinsic.focals.x,
        (rotation * Vector3::y()) / camera.intrinsic.focals.y,
    ];
    let pixel_z_sigma = config.detection_pixel_sigma * pixel_rays[0].z.hypot(pixel_rays[1].z);
    let gate_sigma = config.mahalanobis_gate.sqrt();
    let project_detection = |feature: &FilteredDetection| {
        let ray = rotation * camera.bearing(feature.pixel).inner;
        let ray_z_sigma = pixel_z_sigma + config.imu_tilt_sigma * ray.xy().norm();
        if !ray.iter().all(|x| x.is_finite())
            || -ray.z
                <= (gate_sigma * ray_z_sigma).max(config.min_downward_ray_fraction * ray.norm())
        {
            return None;
        }
        let detection = Detection {
            id: feature.id,
            class: feature.class,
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
    had_conflicts: bool,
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
    assignment_rows: Vec<usize>,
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
        let camera = input.robot_to_camera_pixel;
        let body_offset_z = (input.robot_to_ground.inner.cast::<f64>()
            * camera
                .extrinsic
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
                camera.intrinsic.focals.cast(),
                camera.intrinsic.optical_center.inner.coords.cast(),
                f64::from(config.min_reprojection_depth),
            )?,
            body_offset_z,
            remaining_work: config.max_work,
            predictions: (0..map.landmarks.len()).map(|_| None).collect(),
            edges: Vec::with_capacity(detections.len()),
            assignment_rows: vec![0; detections.len()],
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
                * f64::from(observation.confidence)
                * f64::from(self.map.rarity_weight(observation.class)),
            squared_error: error.norm_squared(),
        })
    }

    fn score(&mut self, pose: GroundPose) -> Option<Candidate> {
        self.predict(pose)?;
        self.score_predictions(pose, None)
    }

    fn score_predictions(
        &mut self,
        pose: GroundPose,
        score_ratio: Option<f32>,
    ) -> Option<Candidate> {
        // Charge one full map scan per row. A separate limit bounds the number of iterations.
        self.spend(self.detections.len())?;
        self.edges.clear();
        self.used_landmarks.fill(false);
        let mut rows = 0;
        let mut conflict = false;
        for detection in 0..self.detections.len() {
            let start = self.edges.len();
            for landmark in 0..self.map.landmarks.len() {
                if let Some(edge) = self.edge(detection, landmark) {
                    if edge.benefit <= 0.0 {
                        continue;
                    }
                    conflict |= self.used_landmarks[landmark] || self.edges.len() != start;
                    self.used_landmarks[landmark] = true;
                    self.edges.push(edge);
                }
            }
            if self.edges.len() != start {
                self.assignment_rows[detection] = rows;
                rows += 1;
            }
        }

        // Disjoint positive edges already form the unique optimum.
        if conflict {
            self.resolve_conflicts(rows, score_ratio)?;
        }
        Some(self.finish_candidate(pose, conflict))
    }

    fn resolve_conflicts(&mut self, rows: usize, score_ratio: Option<f32>) -> Option<()> {
        let landmarks = self.map.landmarks.len();
        // Only detections with gated edges need rows. Certification excludes one match per solve.
        let solves = if score_ratio.is_some() {
            1 + rows.min(landmarks)
        } else {
            1
        };
        self.spend(rows.checked_mul(rows)?.checked_mul(solves)?)?;
        let mut benefits = Array2::zeros((rows, landmarks + rows));
        for edge in &self.edges {
            benefits[(self.assignment_rows[edge.detection], edge.landmark)] = edge.benefit;
        }
        let pairs = best_assignment(&mut benefits, landmarks, score_ratio)?;
        self.edges.retain(|edge| {
            pairs
                .binary_search(&(self.assignment_rows[edge.detection], edge.landmark))
                .is_ok()
        });
        Some(())
    }

    fn finish_candidate(&self, pose: GroundPose, had_conflicts: bool) -> Candidate {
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
            had_conflicts,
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

    fn certify(&mut self, winner: Candidate) -> Option<Candidate> {
        if !winner.had_conflicts {
            return Some(winner);
        }
        self.predict(winner.pose)?;
        let certified = self.score_predictions(winner.pose, Some(self.config.score_ratio))?;
        (certified.pairs == winner.pairs).then_some(winner)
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

fn same_arrangement(candidate: &Candidate, other: &Candidate) -> bool {
    const MAX_POSITION_DELTA_M: f64 = 0.4;
    const MAX_YAW_DELTA_RAD: f64 = 0.12;
    const MAX_HEIGHT_DELTA_M: f64 = 0.12;

    if candidate.pairs == other.pairs {
        return true;
    }
    let yaw = candidate.pose.yaw - other.pose.yaw;
    (candidate.pose.position - other.pose.position).norm() <= MAX_POSITION_DELTA_M
        && (candidate.pose.height - other.pose.height).abs() <= MAX_HEIGHT_DELTA_M
        && yaw.sin().atan2(yaw.cos()).abs() <= MAX_YAW_DELTA_RAD
        // The union must still be one-to-one, even for disjoint detection sets.
        && candidate.pairs.iter().all(|&(d, m)| {
            other.pairs.iter().all(|&(e, n)| (d == e) == (m == n))
        })
}

fn strongest_first(a: &Candidate, b: &Candidate) -> std::cmp::Ordering {
    b.score
        .total_cmp(&a.score)
        .then_with(|| a.pairs.cmp(&b.pairs))
}

fn keep(candidates: &mut Vec<Candidate>, candidate: Candidate) {
    if candidate.pairs.len() < 3 {
        return;
    }
    if let Some(index) = candidates
        .iter()
        .position(|other| same_arrangement(&candidate, other))
    {
        if candidates[index].score >= candidate.score {
            return;
        }
        candidates.remove(index);
    }
    candidates.push(candidate);
    candidates.sort_unstable_by(strongest_first);
    candidates.truncate(CANDIDATES);
}

/// Sample deterministically within each frame, without shared RNG state or parallel workers.
fn draw(state: &mut u64, limit: usize) -> usize {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state as usize % limit
}

pub(crate) fn associate(
    input: GlobalAssociationInput<'_>,
    prepared: &PreparedAssociation,
) -> Option<AssociationResult> {
    if input.heading.is_some_and(|heading| !heading.is_valid()) {
        return None;
    }
    let map = &prepared.map;
    let observation_count = prepared.detections.len();
    let rotation = camera_to_level(input)?;
    let detections = project_detections(input, rotation, prepared);
    let minimum = minimum_inliers(observation_count, input.parameters);
    if detections.len() < minimum || map.landmarks.len() < minimum {
        return None;
    }
    let mut search = Search::new(input, rotation, map, &detections, observation_count)?;
    let candidates = generate_candidates(&mut search)?;
    let winner = refine_and_select(&mut search, candidates)?;
    // The uniqueness check covers only the winning pose. RANSAC may have missed other poses.
    let winner = search.certify(winner)?;
    Some(build_result(&mut search, winner))
}

fn weighted_pair_pool(search: &mut Search<'_>) -> Option<Vec<(f64, usize, usize)>> {
    let map = search.map;
    let detections = search.detections;
    let mut pool = Vec::new();
    let mut weight = 0.0;
    for a in 0..detections.len() {
        for b in a + 1..detections.len() {
            search.spend(1)?;
            let distance = (detections[a].pixel - detections[b].pixel).inner.norm();
            if distance < MIN_PAIR_PIXELS {
                continue;
            }
            weight += f64::from(
                distance.min(200.0)
                    * detections[a].confidence
                    * detections[b].confidence
                    * map.rarity_weight(detections[a].class)
                    * map.rarity_weight(detections[b].class),
            );
            pool.push((weight, a, b));
        }
    }
    (weight > 0.0).then_some(pool)
}

fn sample_hypothesis(
    search: &Search<'_>,
    pool: &[(f64, usize, usize)],
    random: &mut u64,
    visited: &mut HashSet<(usize, usize, usize, usize)>,
) -> Option<GroundPose> {
    let map = search.map;
    let detections = search.detections;
    let weight = pool.last()?.0;
    let target = draw(random, 1_000_000) as f64 / 1_000_000.0 * weight;
    let &(_, a, b) = &pool[pool
        .partition_point(|&(w, _, _)| w < target)
        .min(pool.len() - 1)];
    let left = map.landmarks_for_class(detections[a].class);
    let right = map.landmarks_for_class(detections[b].class);
    if left.is_empty() || right.is_empty() {
        return None;
    }
    let m = left[draw(random, left.len())];
    let n = right[draw(random, right.len())];
    if m == n || !visited.insert((a, b, m, n)) {
        return None;
    }
    let field = [
        map.landmarks[m].xy.inner.coords.cast::<f64>(),
        map.landmarks[n].xy.inner.coords.cast::<f64>(),
    ];
    if (field[0] - field[1]).norm() < f64::from(search.config.min_detection_baseline) {
        return None;
    }
    let pose = GroundPose::from_pair(
        [detections[a].xy.cast(), detections[b].xy.cast()],
        field,
        f64::from(MIN_PAIR_DISTANCE),
    )?;
    search.valid_pose(pose).then_some(pose)
}

fn generate_candidates(search: &mut Search<'_>) -> Option<Vec<Candidate>> {
    let pool = weighted_pair_pool(search)?;
    let detections = search.detections;
    let mut random = detections.iter().fold(0x9e3779b97f4a7c15_u64, |state, d| {
        state.rotate_left(7)
            ^ u64::from(d.pixel.x().to_bits())
            ^ (u64::from(d.pixel.y().to_bits()) << 32)
    }) | 1;
    let mut visited = HashSet::with_capacity(PROPOSALS);
    let mut candidates = Vec::with_capacity(CANDIDATES + 1);
    let mut hypotheses = 0;
    for _ in 0..PROPOSALS {
        if hypotheses == HYPOTHESES {
            break;
        }
        search.spend(1)?;
        let Some(pose) = sample_hypothesis(search, &pool, &mut random, &mut visited) else {
            continue;
        };
        hypotheses += 1;
        keep(&mut candidates, search.score(pose)?);
    }
    Some(candidates)
}

fn refine_and_select(search: &mut Search<'_>, candidates: Vec<Candidate>) -> Option<Candidate> {
    let mut refined = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let candidate = search.refine(candidate)?;
        if search.admissible_rival(&candidate) {
            refined.push(candidate);
        }
    }
    select_winner(search, refined)
}

fn select_winner(search: &Search<'_>, mut refined: Vec<Candidate>) -> Option<Candidate> {
    // Even a pose with too few inliers to win can make the winner ambiguous.
    refined.sort_unstable_by(strongest_first);
    let index = refined
        .iter()
        .position(|candidate| search.consensus(candidate))?;
    let winner = refined.swap_remove(index);
    if refined.iter().any(|rival| {
        !same_arrangement(&winner, rival)
            && winner.score <= rival.score * f64::from(search.config.score_ratio)
    }) {
        return None;
    }
    Some(winner)
}

fn pairwise_debug(search: &mut Search<'_>, winner: &Candidate) -> Option<GlobalLocalizationDebug> {
    let association_count = winner.pairs.len();
    let count = association_count.checked_mul(association_count.checked_sub(1)?)? / 2;
    search.spend(count)?;
    let map = search.map;
    let detections = search.detections;
    let mut squared = 0.0;
    for (i, &(d, m)) in winner.pairs.iter().enumerate() {
        for &(e, n) in &winner.pairs[..i] {
            let distance =
                f64::from((detections[d].xy - detections[e].xy).norm()) * winner.pose.height;
            let metric = f64::from((map.landmarks[m].xy - map.landmarks[n].xy).inner.norm());
            squared += (distance - metric).powi(2);
        }
    }
    Some(GlobalLocalizationDebug {
        association_count,
        pairwise_distance_rms: (squared / count as f64).sqrt() as f32,
    })
}

fn build_result(search: &mut Search<'_>, mut winner: Candidate) -> AssociationResult {
    let map = search.map;
    let detections = search.detections;
    winner.pairs.sort_by_key(|&(d, _)| detections[d].id);
    AssociationResult {
        associations: winner
            .pairs
            .iter()
            .map(|&(d, m)| FieldMarkAssociation {
                detection: detections[d].pixel,
                field_point: map.landmarks[m].xy.extend(0.0),
            })
            .collect(),
        source: VisualAssociationSource::Global,
        debug: pairwise_debug(search, &winner),
    }
}

#[cfg(test)]
mod tests;
