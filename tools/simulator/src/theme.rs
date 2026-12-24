//! Colors of the two teams.
use bevy_egui::egui::Color32;

use crate::TeamId;

/// Jersey colors from the embedded controller's team parameters: HULKs blue, opponents red.
pub fn team_color(team: TeamId) -> Color32 {
    match team {
        TeamId::Hulks => Color32::from_rgb(30, 98, 210),
        TeamId::Opponents => Color32::from_rgb(202, 48, 44),
    }
}

/// Use the received jersey assignment for both teams, including the designated goalkeeper.
pub(crate) fn jersey_color(member: &crate::team::Member) -> Color32 {
    use hsl_network_messages::TeamColor;
    match member.io.jersey_color(member.id.number) {
        Some(TeamColor::Blue) => Color32::from_rgb(30, 98, 210),
        Some(TeamColor::Red) => Color32::from_rgb(202, 48, 44),
        Some(TeamColor::Yellow) => Color32::from_rgb(245, 210, 35),
        Some(TeamColor::Black) => Color32::from_rgb(25, 25, 25),
        Some(TeamColor::White) => Color32::from_rgb(240, 240, 240),
        Some(TeamColor::Green) => Color32::from_rgb(35, 170, 75),
        Some(TeamColor::Orange) => Color32::from_rgb(240, 135, 35),
        Some(TeamColor::Purple) => Color32::from_rgb(145, 70, 190),
        Some(TeamColor::Brown) => Color32::from_rgb(130, 85, 50),
        Some(TeamColor::Gray) => Color32::from_gray(145),
        None => team_color(member.id.team),
    }
}
