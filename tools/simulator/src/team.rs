use bevy::prelude::*;

/// A team keeps its wire identity separate from its readable transport namespace.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TeamId {
    #[default]
    Hulks,
    Opponents,
}
impl TeamId {
    pub const ALL: [Self; 2] = [Self::Hulks, Self::Opponents];
    pub fn name(self) -> &'static str {
        match self {
            Self::Hulks => "hulks",
            Self::Opponents => "opponents",
        }
    }
    pub fn wire_number(self) -> u8 {
        match self {
            Self::Hulks => 24,
            Self::Opponents => 5,
        }
    }
    pub fn default_away(self) -> bool {
        self == Self::Opponents
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RobotId {
    pub team: TeamId,
    pub number: u8,
}
impl RobotId {
    pub const FIRST: Self = Self {
        team: TeamId::Hulks,
        number: 1,
    };
}
impl std::fmt::Display for RobotId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.team.name(), self.number)
    }
}
pub fn robot_namespace(id: RobotId) -> String {
    format!("/{id}")
}
pub fn robot_id(namespace: &str) -> Option<RobotId> {
    let (team, number) = namespace.trim_start_matches('/').split_once('/')?;
    let team = TeamId::ALL
        .into_iter()
        .find(|candidate| candidate.name() == team)?;
    let number = number
        .parse::<u8>()
        .ok()
        .filter(|number| (1..=5).contains(number))?;
    Some(RobotId { team, number })
}
pub(crate) fn spawn_pose(field: &types::field_dimensions::FieldDimensions, index: u8) -> Transform {
    let side = if index.is_multiple_of(2) { 1.0 } else { -1.0 };
    Transform::from_xyz(
        -field.length / 2.0 + 0.5 + f32::from(index / 2) * 0.9,
        0.0,
        side * field.width / 2.0,
    )
    .with_rotation(Quat::from_rotation_y(side * std::f32::consts::FRAC_PI_2))
}
pub(crate) fn on_field_side(mut pose: Transform, away: bool) -> Transform {
    if away {
        pose.translation.x = -pose.translation.x;
        pose.translation.z = -pose.translation.z;
        pose.rotation = Quat::from_rotation_y(std::f32::consts::PI) * pose.rotation;
    }
    pose
}
pub(crate) fn vacant_spawn(
    field: &types::field_dimensions::FieldDimensions,
    occupied: &[Transform],
    away: bool,
) -> Option<Transform> {
    for side in 0..2 {
        for slot in 0..((field.length / 2.0 - 0.5) / 0.9).ceil() as u8 {
            let pose = on_field_side(spawn_pose(field, slot * 2 + side), away);
            if occupied.iter().all(|other| {
                let delta = pose.translation - other.translation;
                Vec2::new(delta.x, delta.z).length() >= 0.8
            }) {
                return Some(pose);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn initial_and_dynamic_slots_stay_in_own_half_and_avoid_occupied_positions() {
        let field = crate::FieldConfiguration::load(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../etc/parameters")
                .as_path(),
            "hsl_small",
        )
        .unwrap()
        .dimensions;
        let occupied: Vec<_> = (0..5).map(|i| spawn_pose(&field, i)).collect();
        assert_eq!(occupied.iter().filter(|p| p.translation.z > 0.0).count(), 3);
        assert!(occupied.iter().all(|p| p.translation.x < 0.0));
        let next = vacant_spawn(&field, &occupied, false).unwrap();
        assert!(next.translation.x < 0.0);
        assert!(
            occupied
                .iter()
                .all(|p| p.translation.distance(next.translation) >= 0.8)
        );
        assert!(vacant_spawn(&field, &[], true).unwrap().translation.x > 0.0);
    }
}
