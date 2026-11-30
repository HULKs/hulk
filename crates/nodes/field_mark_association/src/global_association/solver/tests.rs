use super::super::recordings::RecordedStartup;
use super::*;
use crate::test_support::global_config;
use crate::{
    DetectedVisualFeature, DetectedVisualFeatures, associate_global_visual_features as associate,
};

#[test]
fn geometric_numerical_guards_are_applied() -> Result<(), &'static str> {
    let frame = RecordedStartup::load();
    let features = frame.features();
    let config = global_config();
    let input = frame.input(&features, &config);
    assert!(associate(input).is_some());
    let (mut map, mut detections, _) = preprocess(input).ok_or("valid frame must preprocess")?;
    let config = GlobalAssociationConfig {
        min_detection_baseline: 1.0e-10,
        min_seed_quality: 0.35,
        ..config
    };
    let mut pairs = [(0, 0), (1, 1), (2, 2)];
    for (edge, accepted) in [(1.0e-7, false), (1.0e-5, true)] {
        let points = [
            Vector2::zeros(),
            Vector2::new(edge, 0.0),
            Vector2::new(0.0, edge),
        ];
        for (index, point) in points.into_iter().enumerate() {
            detections[index].xy = point;
            map.landmarks[index].xy = Point2::wrap(nalgebra::Point2::from(point));
        }
        for _ in 0..3 {
            assert_eq!(spread(&pairs, &detections, &map, 1.0, &config), accepted);
            pairs.rotate_left(1);
        }
    }
    let minimum_distance = f64::from(MIN_PAIR_DISTANCE);
    for (distance, accepted) in [
        (minimum_distance * 0.5, false),
        (minimum_distance, false),
        (minimum_distance * 2.0, true),
    ] {
        let short_pair = [Vector2::zeros(), Vector2::new(distance, 0.0)];
        let long_pair = [Vector2::zeros(), Vector2::new(1.0, 0.0)];
        for (ground, field) in [(short_pair, long_pair), (long_pair, short_pair)] {
            assert_eq!(
                GroundPose::from_pair(ground, field, minimum_distance).is_some(),
                accepted
            );
        }
    }
    Ok(())
}

#[test]
fn recorded_epoch4_partial_rival_prevents_premature_bootstrap() {
    let frame = RecordedStartup::epoch4();
    let features = frame.features();
    let config = global_config();
    let input = frame.input(&features, &config);
    let (map, detections, count) = preprocess(input).unwrap();
    let mut search = search(input, &map, &detections, count);
    let full = search
        .score(GroundPose {
            position: Vector2::new(-4.601895614567558, -7.938509619684166),
            yaw: -4.632751174974506,
            height: 1.3267912878609447,
        })
        .unwrap();
    let partial = search
        .score(GroundPose {
            position: Vector2::new(-13.915020687608415, 7.0236171418658335),
            yaw: -1.5705612536087687,
            height: 0.6476457036716181,
        })
        .unwrap();
    assert_eq!((count, full.pairs.len(), partial.pairs.len()), (5, 4, 3));
    assert!(search.consensus(&full));
    assert!(!search.consensus(&partial));
    assert!(!same_arrangement(&full, &partial));
    assert!(partial.score > full.score * f64::from(config.score_ratio));
    assert!(partial.rms < full.rms);
    let certified = search.certify(full).unwrap();
    search.remaining_work = 5; // Four matches require six pairwise comparisons.
    let result = build_result(&mut search, certified);
    assert_eq!(result.associations.len(), 4);
    assert!(result.debug.is_none());
    assert_eq!(search.remaining_work, 5);
    assert!(associate(input).is_none());
}

fn search<'a>(
    input: GlobalAssociationInput<'a>,
    map: &'a LandmarkMap,
    detections: &'a [Detection],
    observation_count: usize,
) -> Search<'a> {
    let rotation = camera_to_level(input).unwrap();
    Search::new(input, rotation, map, detections, observation_count).unwrap()
}

#[test]
fn exact_rematching_lifts_a_rival_above_the_ambiguity_cutoff() {
    let frame = RecordedStartup::load();
    let features = frame.features();
    let config = GlobalAssociationConfig {
        mahalanobis_gate: 10.0,
        score_ratio: 1.2,
        ..global_config()
    };
    let input = frame.input(&features, &config);
    let map = LandmarkMap::new(input.field_dimensions);
    let pixels = [1.0, -1.5, 10.0, 20.0];
    let detections: [Detection; 4] = std::array::from_fn(|id| Detection {
        id,
        class: RobocupObjectLabel::GoalPost,
        pixel: Point2::wrap(nalgebra::Point2::new(pixels[id], 0.0)),
        confidence: 1.0,
        xy: map.landmarks[id].xy.inner.coords,
    });
    let mut search = search(input, &map, &detections, detections.len());
    let pose = GroundPose {
        position: Vector2::zeros(),
        yaw: 0.0,
        height: 1.0,
    };
    let mut score = |xs: [f64; 4], precision: f64| {
        for (slot, x) in search.predictions.iter_mut().zip(xs) {
            *slot = Some(Prediction {
                pixel: Vector2::new(x, 0.0),
                information: Matrix2::identity() * precision,
            });
        }
        search.score_predictions(pose, None).unwrap()
    };
    let winner = score(pixels.map(f64::from), 4.0);
    let rival = score([0.0, 3.0, 10.0, 20.0], 1.0);
    // Greedy takes 9 and strands detection 1. Rematching earns 6 + 7.75 instead.
    let weight = f64::from(map.rarity_weight(RobocupObjectLabel::GoalPost));
    let cutoff = winner.score / f64::from(config.score_ratio);
    assert!(29.0 * weight < cutoff && cutoff < rival.score);
    assert!(search.consensus(&winner) && search.admissible_rival(&rival));
    assert!(select_winner(&search, vec![winner, rival]).is_none());
}

#[test]
fn sparse_false_goalpost_rival_is_eligible_but_ambiguity_rejects() {
    // Simulate crossings at one alternative pose from the recording. Keep the recorded
    // goalpost as a false detection.
    let frame = RecordedStartup::load();
    let mut features = frame.features();
    let config = global_config();
    let input = frame.input(&features, &config);
    let (map, detections, count) = preprocess(input).unwrap();
    let search = search(input, &map, &detections, count);
    let camera = search.camera;
    let genuine = GroundPose {
        position: Vector2::new(-7.67597453935008, -12.394319462659013),
        yaw: 1.8384661871553563,
        height: 1.5556739711951002,
    };
    for (feature, id) in features.l_spots.iter_mut().zip([13, 15, 12]) {
        feature.pixel = Point2::wrap(nalgebra::Point2::from(
            camera
                .project(genuine, map.landmarks[id].xy.inner.coords.cast())
                .unwrap()
                .pixel
                .cast::<f32>(),
        ));
        feature.confidence = 0.95;
    }
    features.l_spots.truncate(3);
    features.t_spots[0].pixel = Point2::wrap(nalgebra::Point2::from(
        camera
            .project(genuine, map.landmarks[23].xy.inner.coords.cast())
            .unwrap()
            .pixel
            .cast::<f32>(),
    ));
    features.t_spots[0].confidence = 1.0;
    features.t_spots.truncate(1);
    features.goalposts.truncate(1);
    let input = frame.input(&features, &config);
    let (map, detections, count) = preprocess(input).unwrap();
    let mut search = self::search(input, &map, &detections, count);
    let truth = search.score(genuine).unwrap();
    let rival = search
        .score(GroundPose {
            position: Vector2::new(-8.000824211352004, 7.273020272621388),
            yaw: -1.3174329555743935,
            height: 0.9091956199452956,
        })
        .unwrap();
    let rival = search.refine(rival).unwrap();
    assert_eq!((count, detections.len()), (5, 5));
    assert_eq!(truth.pairs.len(), 4);
    assert_eq!(rival.pairs.len(), 4);
    assert!(search.consensus(&truth) && search.consensus(&rival));
    assert!(
        truth
            .pairs
            .iter()
            .all(|&(d, _)| detections[d].class != RobocupObjectLabel::GoalPost)
    );
    assert!(
        rival
            .pairs
            .iter()
            .any(|&(d, _)| detections[d].class == RobocupObjectLabel::GoalPost)
    );
    let mut alternative = truth.clone();
    alternative.pairs.pop();
    assert!(same_arrangement(&truth, &alternative));
    for (d, _) in &mut alternative.pairs {
        *d += count;
    }
    assert!(!same_arrangement(&truth, &alternative));
    assert_ne!(truth.pairs, rival.pairs);
    assert!(!same_arrangement(&truth, &rival));
    // The false goalpost gives the wrong pose a higher score than the four real crossings.
    assert!(rival.score > truth.score);
    assert!(rival.score < truth.score * f64::from(config.score_ratio));
    assert!(associate(input).is_none());
    let relaxed = GlobalAssociationConfig {
        score_ratio: 1.001,
        ..config
    };
    assert!(
        associate(GlobalAssociationInput {
            parameters: &relaxed,
            ..input
        })
        .is_some()
    );
}

#[test]
fn unweighted_refinement_preserves_higher_scoring_eligible_seed() {
    let frame = RecordedStartup::load();
    let mut features = frame.features();
    let config = GlobalAssociationConfig {
        imu_tilt_sigma: 0.001,
        ..global_config()
    };
    let input = frame.input(&features, &config);
    let (map, detections, count) = preprocess(input).unwrap();
    let search = search(input, &map, &detections, count);
    let pose = GroundPose {
        position: Vector2::new(-8.0, 7.27),
        yaw: -1.3174,
        height: 0.91,
    };
    let feature = |id: usize, noise: Vector2<f64>, confidence| DetectedVisualFeature {
        pixel: Point2::wrap(nalgebra::Point2::from(
            (search
                .camera
                .project(pose, map.landmarks[id].xy.inner.coords.cast())
                .unwrap()
                .pixel
                + noise)
                .cast::<f32>(),
        )),
        confidence,
    };
    let goal = feature(2, Vector2::zeros(), 1.0);
    let penalty = feature(30, Vector2::zeros(), 1.0);
    let crossing = feature(4, Vector2::new(0.0, 4.0), 0.35);
    features.goalposts = vec![goal];
    features.penalty_spots = vec![penalty];
    features.l_spots = vec![crossing];
    features.t_spots.clear();
    let input = frame.input(&features, &config);
    let (map, detections, count) = preprocess(input).unwrap();
    let mut search = self::search(input, &map, &detections, count);
    let pose = GroundPose::from_pair(
        [detections[0].xy.cast(), detections[1].xy.cast()],
        [
            map.landmarks[30].xy.inner.coords.cast(),
            map.landmarks[2].xy.inner.coords.cast(),
        ],
        f64::from(MIN_PAIR_DISTANCE),
    )
    .unwrap();
    let before = search.score(pose).unwrap();
    assert!(search.valid_pose(before.pose) && search.consensus(&before));
    let observations = before
        .pairs
        .iter()
        .map(|&(d, m)| {
            (
                map.landmarks[m].xy.inner.coords.cast(),
                detections[d].pixel.inner.coords.cast(),
            )
        })
        .collect::<Vec<_>>();
    let trial_pose = search
        .camera
        .refine(before.pose, &observations, |pose| search.valid_pose(pose))
        .unwrap();
    let trial = search.score(trial_pose).unwrap();
    assert!(search.consensus(&trial));
    assert!(trial.rms < before.rms);
    assert!(trial.score < before.score - 0.2);
    let after = search.refine(before.clone()).unwrap();
    assert_eq!(after.score, before.score);
    assert_eq!(after.pose.position, before.pose.position);
    assert_eq!(after.pairs, before.pairs);
}

#[test]
fn partial_rival_survives_refinement_and_blocks_a_conflicting_full_consensus() {
    let frame = RecordedStartup::load();
    let original = frame.features();
    let config = GlobalAssociationConfig {
        imu_tilt_sigma: 0.001,
        ..global_config()
    };
    let input = frame.input(&original, &config);
    let (map, detections, count) = preprocess(input).unwrap();
    let camera = search(input, &map, &detections, count).camera;
    let rival_pose = GroundPose {
        position: Vector2::new(-8.0, 7.27),
        yaw: -1.3174,
        height: 0.91,
    };
    let feature = |pose, id: usize, noise: Vector2<f64>, confidence| {
        camera
            .project(pose, map.landmarks[id].xy.inner.coords.cast())
            .map(|p| DetectedVisualFeature {
                pixel: Point2::wrap(nalgebra::Point2::from((p.pixel + noise).cast::<f32>())),
                confidence,
            })
    };
    let goal = feature(rival_pose, 2, Vector2::zeros(), 1.0).unwrap();
    let penalty = feature(rival_pose, 30, Vector2::zeros(), 1.0).unwrap();
    let noisy = feature(rival_pose, 4, Vector2::new(0.0, 4.0), 0.35).unwrap();
    let mut features = DetectedVisualFeatures {
        goalposts: vec![goal],
        penalty_spots: vec![penalty],
        l_spots: vec![noisy],
        ..Default::default()
    };
    let input = frame.input(&features, &config);
    let (_, d, _) = preprocess(input).unwrap();
    let full_pose = GroundPose::from_pair(
        [d[0].xy.cast(), d[1].xy.cast()],
        [
            map.landmarks[30].xy.inner.coords.cast(),
            map.landmarks[3].xy.inner.coords.cast(),
        ],
        f64::from(MIN_PAIR_DISTANCE),
    )
    .unwrap();
    let left = feature(full_pose, 4, Vector2::new(0.0, 2.0), 0.35).unwrap();
    let right = feature(full_pose, 5, Vector2::new(0.0, 2.0), 0.35).unwrap();
    features.l_spots = vec![noisy, left, right];
    let input = frame.input(&features, &config);
    let (map, d, count) = preprocess(input).unwrap();
    let mut search = search(input, &map, &d, count);
    let rival = search.score(rival_pose).unwrap();
    let observations = rival
        .pairs
        .iter()
        .map(|&(d, m)| {
            (
                map.landmarks[m].xy.inner.coords.cast(),
                search.detections[d].pixel.inner.coords.cast(),
            )
        })
        .collect::<Vec<_>>();
    let trial_pose = search
        .camera
        .refine(rival.pose, &observations, |pose| search.valid_pose(pose))
        .unwrap();
    let trial = search.score(trial_pose).unwrap();
    let full = search.score(full_pose).unwrap();
    assert_eq!(
        (count, d.len(), rival.pairs.len(), full.pairs.len()),
        (5, 5, 3, 4)
    );
    assert!(search.admissible_rival(&rival) && search.admissible_rival(&trial));
    assert!(!search.consensus(&rival) && search.consensus(&full));
    assert!(!same_arrangement(&full, &rival));
    let cutoff = full.score / f64::from(config.score_ratio);
    // Refinement alone would push the competing score below the ambiguity cutoff.
    assert!(rival.score >= cutoff && trial.score < cutoff);
    assert!(search.certify(full).is_some());
    let retained = search.refine(rival.clone()).unwrap();
    assert_eq!(retained.score, rival.score);
    assert!(!search.consensus(&retained));
    assert!(associate(input).is_none());

    let mut inadmissible = rival.clone();
    inadmissible.rms = f64::from(config.max_rms_px) + 1.0;
    assert!(!search.admissible_rival(&inadmissible));
    inadmissible = rival.clone();
    inadmissible.pose.height = f64::from(config.min_camera_height) * 0.5;
    assert!(!search.admissible_rival(&inadmissible));
    inadmissible = rival;
    inadmissible.pairs.truncate(2);
    assert!(!search.admissible_rival(&inadmissible));
}

#[test]
fn only_headed_recovery_can_substitute_crossing_classes() {
    let config = global_config();
    let crossings = [
        RobocupObjectLabel::LSpot,
        RobocupObjectLabel::TSpot,
        RobocupObjectLabel::XSpot,
    ];
    for observed in crossings {
        for landmark in crossings {
            assert_eq!(
                class_penalty(observed, landmark, &config, false).is_some(),
                observed == landmark
            );
            assert!(class_penalty(observed, landmark, &config, true).is_some());
        }
    }
    assert!(
        class_penalty(
            RobocupObjectLabel::LSpot,
            RobocupObjectLabel::PenaltySpot,
            &config,
            true
        )
        .is_none()
    );
}
