// Serial order: head, left arm, right arm, left leg, right leg. Arm targets match
// fall detection's Prepare readiness pose; ankle targets keep the simulated feet level.
// The floating base is never pinned or teleported.
pub(crate) const PREPARE_POSE: [f32; 22] = [
    0.0, 0.0, 0.2, -1.45, 0.0, -0.5, 0.2, 1.45, 0.0, 0.5, -0.2, 0.0, 0.0, 0.4, -0.2, 0.0, -0.2,
    0.0, 0.0, 0.4, -0.2, 0.0,
];
