//! Broadcast graphics for the standalone simulator window.
use bevy_egui::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontFamily, FontId, InnerResponse, Margin, Rect,
    Response, RichText, Sense, Shadow, Stroke, StrokeKind, TextStyle, Ui, Vec2, WidgetInfo,
    WidgetType,
};
use egui_material_icons::icons;
use std::sync::Arc;

use crate::TeamId;

pub const INK: Color32 = Color32::from_rgb(12, 16, 21);
pub const CHALK: Color32 = Color32::from_rgb(241, 243, 236);
pub const MUTED: Color32 = Color32::from_rgb(157, 168, 176);
pub const GREEN: Color32 = Color32::from_rgb(104, 212, 142);
pub const AMBER: Color32 = Color32::from_rgb(246, 188, 88);
pub const RED: Color32 = Color32::from_rgb(255, 112, 100);
/// Distance of floating elements from the edge of the panel.
pub const MARGIN: f32 = 14.0;
/// Below this width controls drop their labels.
pub const COMPACT: f32 = 780.0;

/// Buttons in the selected player's card form a grid.
pub const CARD_BUTTON: Vec2 = Vec2::new(78.0, 32.0);

const TEXT_FONT: &str = "simulator";
const DISPLAY_FONT: &str = "simulator_display";
const ICON_FONT: &str = "simulator_icons";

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
    match member.jerseys.color(member.id) {
        TeamColor::Blue => Color32::from_rgb(30, 98, 210),
        TeamColor::Red => Color32::from_rgb(202, 48, 44),
        TeamColor::Yellow => Color32::from_rgb(245, 210, 35),
        TeamColor::Black => Color32::from_rgb(25, 25, 25),
        TeamColor::White => Color32::from_rgb(240, 240, 240),
        TeamColor::Green => Color32::from_rgb(35, 170, 75),
        TeamColor::Orange => Color32::from_rgb(240, 135, 35),
        TeamColor::Purple => Color32::from_rgb(145, 70, 190),
        TeamColor::Brown => Color32::from_rgb(130, 85, 50),
        TeamColor::Gray => Color32::from_gray(145),
    }
}

/// Text that stays readable on a jersey.
pub fn on_color(color: Color32) -> Color32 {
    let [r, g, b, _] = color.to_array().map(u32::from);
    if r * 3 + g * 6 + b > 1500 { INK } else { CHALK }
}

/// Condensed type for names, numbers and headings.
pub fn display(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(DISPLAY_FONT.into()))
}

pub fn heading(text: &str) -> RichText {
    RichText::new(text.to_uppercase())
        .font(display(15.0))
        .color(MUTED)
}

fn white(alpha: u8) -> Color32 {
    Color32::from_white_alpha(alpha)
}

pub fn install(context: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    // Icons, larger next to this theme's text.
    let mut icons = egui_material_icons::font_insert().data;
    icons.tweak.scale = 1.3;
    fonts.font_data.insert(ICON_FONT.into(), Arc::new(icons));
    for (name, bytes) in [
        (
            TEXT_FONT,
            include_bytes!("../assets/fonts/Barlow-Medium.ttf").as_slice(),
        ),
        (
            DISPLAY_FONT,
            include_bytes!("../assets/fonts/BarlowCondensed-SemiBold.ttf"),
        ),
    ] {
        fonts
            .font_data
            .insert(name.into(), Arc::new(FontData::from_static(bytes)));
        // Fall back to egui's fonts for rare characters.
        let mut family = vec![name.to_owned(), ICON_FONT.to_owned()];
        family.extend(fonts.families[&FontFamily::Proportional].iter().cloned());
        fonts.families.insert(FontFamily::Name(name.into()), family);
    }
    context.set_fonts(fonts);
    context.global_style_mut(style);
}

fn style(style: &mut egui::Style) {
    let text = |size| FontId::new(size, FontFamily::Name(TEXT_FONT.into()));
    style.text_styles.extend([
        (TextStyle::Small, text(12.0)),
        (TextStyle::Body, text(14.5)),
        (TextStyle::Button, text(14.5)),
        (TextStyle::Heading, display(22.0)),
    ]);
    style.spacing.item_spacing = egui::vec2(6.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.spacing.interact_size.y = 30.0;
    style.spacing.menu_margin = Margin::same(8);
    style.interaction.selectable_labels = false;

    let mut visuals = egui::Visuals::dark();
    for (widget, fill, foreground) in [
        (&mut visuals.widgets.noninteractive, 0, CHALK),
        (&mut visuals.widgets.inactive, 18, CHALK),
        (&mut visuals.widgets.hovered, 40, Color32::WHITE),
        (&mut visuals.widgets.active, 64, Color32::WHITE),
        (&mut visuals.widgets.open, 48, Color32::WHITE),
    ] {
        widget.bg_fill = white(fill);
        widget.weak_bg_fill = white(fill);
        widget.bg_stroke = Stroke::NONE;
        widget.fg_stroke = Stroke::new(1.0, foreground);
        widget.corner_radius = CornerRadius::same(8);
        widget.expansion = 0.0;
    }
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, white(26));
    visuals.weak_text_color = Some(MUTED);
    // Selected options read as painted chalk.
    visuals.selection.bg_fill = CHALK;
    visuals.selection.stroke = Stroke::new(1.0, INK);
    visuals.warn_fg_color = AMBER;
    visuals.error_fg_color = RED;
    visuals.extreme_bg_color = Color32::from_black_alpha(110);
    visuals.window_fill = INK;
    visuals.window_stroke = Stroke::new(1.0, white(30));
    visuals.menu_corner_radius = CornerRadius::same(16);
    visuals.popup_shadow = Shadow {
        offset: [0, 8],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(130),
    };
    style.visuals = visuals;
}

/// Dark translucent surface for everything that floats over the scene. Its corners follow
/// those of the buttons inside.
pub fn glass() -> egui::Frame {
    egui::Frame::new()
        .fill(INK.gamma_multiply(0.86))
        .stroke(Stroke::new(1.0, white(24)))
        .corner_radius(16)
        .inner_margin(Margin::same(8))
        .shadow(Shadow {
            offset: [0, 6],
            blur: 22,
            spread: 0,
            color: Color32::from_black_alpha(90),
        })
}

/// Float content at an anchor inside the panel.
pub fn floating<R>(
    ui: &Ui,
    id: &str,
    bounds: Rect,
    anchor: Align2,
    content: impl FnOnce(&mut Ui) -> R,
) -> InnerResponse<R> {
    floating_inset(ui, id, bounds, anchor, Vec2::ZERO, content)
}

/// Float content at an anchor inside the panel, moved inwards by `inset`.
pub fn floating_inset<R>(
    ui: &Ui,
    id: &str,
    bounds: Rect,
    anchor: Align2,
    inset: Vec2,
    content: impl FnOnce(&mut Ui) -> R,
) -> InnerResponse<R> {
    let position = anchor.pos_in_rect(&bounds.shrink(MARGIN)) - inset * anchor.to_sign();
    egui::Area::new(ui.id().with(id))
        .order(egui::Order::Middle)
        .pivot(anchor)
        .fixed_pos(position)
        .constrain_to(bounds)
        .show(ui.ctx(), |ui| {
            ui.set_clip_rect(bounds);
            content(ui)
        })
}

/// Lay out text, and the space it takes with any other digits, so that numbers move nothing.
fn layout(ui: &Ui, text: &str, font: &FontId, color: Color32) -> (Arc<egui::Galley>, Vec2) {
    let layout = |text| ui.painter().layout_no_wrap(text, font.clone(), color);
    let space = layout(text.replace(|c: char| c.is_ascii_digit(), "0")).size();
    (layout(text.to_owned()), space)
}

/// The width of a button that fits any of these labels, so that changing between them moves
/// nothing.
pub fn button_width(ui: &Ui, font: &FontId, labels: &[String]) -> f32 {
    let widths = labels
        .iter()
        .map(|label| layout(ui, label, font, CHALK).0.size().x);
    (widths.fold(0.0, f32::max) + 2.0 * ui.spacing().button_padding.x).ceil()
}

/// Text whose numbers change often, in a space that stays the same for every digit.
pub fn digits(ui: &mut Ui, text: &str, size: f32, color: Color32) -> Response {
    let (galley, space) = layout(ui, text, &display(size), color);
    let (rect, response) = ui.allocate_exact_size(space, Sense::hover());
    let position = rect.center() - galley.size() / 2.0;
    ui.painter().galley(position, galley, color);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, text));
    response
}

/// One line of text at `position`, cut off after `width`.
pub fn line(ui: &Ui, position: egui::Pos2, text: &str, font: FontId, color: Color32, width: f32) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    ui.painter().galley(position, galley, color);
}

/// An icon and, with enough room, its label.
pub fn icon_label(icon: &str, label: &str, compact: bool) -> String {
    if compact {
        icon.to_owned()
    } else {
        format!("{icon}  {label}")
    }
}

/// A button showing an icon and, with enough room, its label. The label stays accessible.
pub fn action(ui: &mut Ui, icon: &str, label: &str, compact: bool) -> Response {
    let button = egui::Button::new(icon_label(icon, label, compact));
    let mut response = ui.add(button.min_size(egui::vec2(36.0, 36.0)));
    if compact {
        response = response.on_hover_text(label);
    }
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), label));
    response
}

/// The one emphasized action of a view.
pub fn primary(
    ui: &mut Ui,
    text: impl Into<RichText>,
    label: &str,
    size: Vec2,
    corner_radius: u8,
) -> Response {
    let button = egui::Button::new(text.into().color(INK))
        .fill(if ui.is_enabled() { CHALK } else { MUTED })
        .corner_radius(corner_radius)
        .min_size(size);
    let response = ui
        .add(button)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), label));
    response
}

/// One choice of a segmented control.
pub fn segment(ui: &mut Ui, selected: bool, label: &str) -> Response {
    ui.add(
        egui::Button::selectable(selected, label)
            .frame_when_inactive(true)
            .min_size(egui::vec2(38.0, 30.0)),
    )
}

/// Exclusive options side by side, sharing the full width equally.
pub fn segments<T: Copy + PartialEq>(
    ui: &mut Ui,
    current: &mut T,
    options: impl IntoIterator<Item = (T, String)>,
) {
    let options: Vec<_> = options.into_iter().collect();
    ui.columns(options.len(), |columns| {
        for (ui, (option, label)) in columns.iter_mut().zip(options) {
            let button =
                egui::Button::selectable(*current == option, label).frame_when_inactive(true);
            let size = egui::vec2(ui.available_width(), 32.0);
            if ui.add_sized(size, button).clicked() {
                *current = option;
            }
        }
    });
}

/// A full-width row that highlights below the pointer.
fn row(ui: &mut Ui, fill: Option<Color32>) -> (Rect, Response) {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 34.0), Sense::click());
    let visuals = ui.style().interact(&response);
    let hover = if response.hovered() || response.has_focus() {
        visuals.weak_bg_fill
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 8.0, fill.unwrap_or(hover));
    (
        rect,
        response.on_hover_cursor(egui::CursorIcon::PointingHand),
    )
}

/// A title and a short detail at the ends of a row.
fn row_text(ui: &Ui, rect: Rect, [title, detail]: [&str; 2], [color, muted]: [Color32; 2]) {
    for (anchor, text, style, color) in [
        (Align2::LEFT_CENTER, title, TextStyle::Body, color),
        (Align2::RIGHT_CENTER, detail, TextStyle::Small, muted),
    ] {
        let position = anchor.pos_in_rect(&rect.shrink2(egui::vec2(10.0, 0.0)));
        ui.painter()
            .text(position, anchor, text, style.resolve(ui.style()), color);
    }
}

/// A full-width choice with a short detail at its right end.
pub fn choice(ui: &mut Ui, selected: bool, title: &str, detail: &str) -> Response {
    choice_with_logo(ui, selected, title, detail, None)
}

pub fn logo(ui: &Ui, texture: &egui::TextureHandle, rect: Rect) {
    egui::Image::from_texture(texture)
        .corner_radius(5)
        .paint_at(ui, rect);
}

pub fn choice_with_logo(
    ui: &mut Ui,
    selected: bool,
    title: &str,
    detail: &str,
    texture: Option<&egui::TextureHandle>,
) -> Response {
    let (mut rect, response) = row(ui, selected.then_some(CHALK));
    if let Some(texture) = texture {
        let badge = Rect::from_center_size(
            rect.left_center() + egui::vec2(20.0, 0.0),
            Vec2::splat(24.0),
        );
        logo(ui, texture, badge);
        rect.min.x = badge.right();
    }
    let colors = if selected { [INK; 2] } else { [CHALK, MUTED] };
    row_text(ui, rect, [title, detail], colors);
    response.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, true, selected, title));
    response
}

/// A row like a choice that only informs.
pub fn fact(ui: &mut Ui, title: &str, detail: &str) -> Response {
    let size = egui::vec2(ui.available_width(), 34.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    row_text(ui, rect, [title, detail], [CHALK, MUTED]);
    response
        .widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, format!("{title}: {detail}")));
    response
}

/// A full-width switch.
pub fn toggle(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let (rect, mut response) = row(ui, None);
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    row_text(ui, rect, [label, ""], [CHALK, MUTED]);
    let slide = ui.ctx().animate_bool(response.id, *on);
    let track = Rect::from_center_size(
        rect.right_center() - egui::vec2(28.0, 0.0),
        egui::vec2(36.0, 20.0),
    );
    let fill = white(40).lerp_to_gamma(GREEN, slide);
    ui.painter().rect_filled(track, 10.0, fill);
    let knob = egui::lerp(track.left() + 10.0..=track.right() - 10.0, slide);
    ui.painter()
        .circle_filled(egui::pos2(knob, track.center().y), 7.5, CHALK);
    response
        .widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, ui.is_enabled(), *on, label));
    response
}

pub fn keycap(ui: &mut Ui, key: &str) {
    egui::Frame::new()
        .fill(white(26))
        .corner_radius(4)
        .inner_margin(Margin::symmetric(6, 1))
        .show(ui, |ui| ui.label(RichText::new(key).small().strong()));
}

pub fn close(ui: &mut Ui, hint: &str) -> bool {
    let button = egui::Button::new(icons::ICON_CLOSE.codepoint).frame(false);
    ui.add(button).on_hover_text(hint).clicked()
}

/// Returns whether the message was dismissed.
pub fn error(ui: &mut Ui, message: &str) -> bool {
    glass()
        .fill(Color32::from_rgb(74, 22, 20))
        .stroke(Stroke::new(1.0, RED.gamma_multiply(0.6)))
        .show(ui, |ui| {
            ui.set_max_width(440.0);
            ui.horizontal_top(|ui| {
                let dismissed = close(ui, "Dismiss");
                egui::ScrollArea::vertical()
                    .max_height(ui.ctx().content_rect().height() * 0.5)
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(message).wrap().selectable(true));
                    });
                dismissed
            })
            .inner
        })
        .inner
}

/// Player number on the jersey, as in the scene and the line-ups.
pub fn jersey_badge(painter: &egui::Painter, rect: Rect, color: Color32, label: &str) {
    painter.rect_filled(rect, 6.0, color);
    painter.rect_stroke(rect, 6.0, Stroke::new(1.0, white(60)), StrokeKind::Inside);
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        display(rect.height() * 0.76),
        on_color(color),
    );
}

/// A robot's LED in its current color.
pub fn led(painter: &egui::Painter, center: egui::Pos2, radius: f32, member: &crate::team::Member) {
    let color = member.io.led_color();
    let color = color.map_or(Color32::TRANSPARENT, |led| {
        Color32::from_rgb(led.r, led.g, led.b)
    });
    painter.circle(center, radius, color, Stroke::new(1.0, MUTED));
}

/// The fixture as a TV graphic: team names in their colors around a bright center block.
/// The ball marks the side that kicks off or takes the restart.
pub fn fixture(ui: &mut Ui, center: &str, kicking: Option<TeamId>, names: [String; 2]) -> Response {
    const HEIGHT: f32 = 44.0;
    let (score, space) = layout(ui, center, &display(32.0), INK);
    let names = names.map(|name| layout(ui, &name, &display(23.0), CHALK).0);
    let side = names.iter().map(|name| name.size().x).fold(0.0, f32::max) + 52.0;
    let middle = space.x + 36.0;
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(side * 2.0 + middle, HEIGHT), Sense::hover());
    let painter = ui.painter();
    for (team, name) in TeamId::ALL.into_iter().zip(names) {
        let (left, outward, [west, east]) = match team {
            TeamId::Hulks => (rect.left(), -1.0, [10, 0]),
            TeamId::Opponents => (rect.right() - side, 1.0, [0, 10]),
        };
        let corners = CornerRadius {
            nw: west,
            sw: west,
            ne: east,
            se: east,
        };
        let block = Rect::from_min_size(egui::pos2(left, rect.top()), egui::vec2(side, HEIGHT));
        painter.rect_filled(block, corners, team_color(team));
        painter.galley(block.center() - name.size() / 2.0, name, CHALK);
        if kicking == Some(team) {
            let ball = block.center() + egui::vec2(outward * (side / 2.0 - 14.0), 0.0);
            painter.circle_filled(ball, 4.5, CHALK);
        }
    }
    let block = Rect::from_center_size(rect.center(), egui::vec2(middle, HEIGHT));
    painter.rect_filled(block, 0.0, CHALK);
    painter.galley(block.center() - score.size() / 2.0, score, INK);
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fonts_and_colors_are_ready_on_the_first_frame() {
        let context = egui::Context::default();
        install(&context);
        let _ = context.run_ui(egui::RawInput::default(), |ui| {
            assert_eq!(ui.visuals().selection.bg_fill, CHALK);
            ui.label(RichText::new("0").font(display(20.0)));
        });
    }
}
