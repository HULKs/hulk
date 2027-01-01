use std::collections::BTreeMap;

use bevy_egui::egui::{ColorImage, TextureHandle, TextureOptions, Ui};

use crate::team_selection::TeamChoice;

#[derive(Default)]
pub(super) struct TeamLogos(BTreeMap<(TeamChoice, u32), Option<TextureHandle>>);

impl TeamLogos {
    pub(super) fn get(&mut self, ui: &Ui, team: TeamChoice, points: f32) -> Option<&TextureHandle> {
        let pixels = (points * ui.pixels_per_point()).round() as u32;
        self.0
            .entry((team, pixels))
            .or_insert_with(|| load(ui, team, pixels))
            .as_ref()
    }
}

fn load(ui: &Ui, team: TeamChoice, pixels: u32) -> Option<TextureHandle> {
    let bytes: &[u8] = match team {
        TeamChoice::Hulks => include_bytes!("../../assets/teams/hulks.png"),
        TeamChoice::Bhuman => include_bytes!("../../assets/teams/bhuman.png"),
        TeamChoice::Nubots => include_bytes!("../../assets/teams/nubots.jpg"),
        TeamChoice::RoboEireann => include_bytes!("../../assets/teams/roboeireann.png"),
    };
    // A build without Git LFS may have embedded a pointer. Keep the text selector usable.
    let image = image::load_from_memory(bytes).ok()?;
    // egui textures have no mipmaps. Filter once at the target display resolution.
    let image = image
        .resize_exact(pixels, pixels, image::imageops::FilterType::Lanczos3)
        .into_rgba8();
    Some(ui.ctx().load_texture(
        team.name(),
        ColorImage::from_rgba_unmultiplied([pixels as usize; 2], &image),
        TextureOptions::LINEAR,
    ))
}
