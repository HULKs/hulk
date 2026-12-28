//! Dot-matrix text for the scoreboard and the perimeter boards, one texel per LED.
use bevy::prelude::*;

pub const SCOREBOARD: UVec2 = UVec2::new(96, 25);
pub const BANNER: UVec2 = UVec2::new(252, 12);
pub const OFF: [u8; 4] = [9, 11, 14, 255];

const WHITE: [u8; 4] = [244, 240, 226, 255];
const BLUE: [u8; 4] = [92, 168, 255, 255];
const RED: [u8; 4] = [255, 104, 96, 255];
const AMBER: [u8; 4] = [255, 178, 62, 255];

/// Five columns per glyph with the top row in the lowest bit: 0-9, then A-Z.
#[rustfmt::skip]
const GLYPHS: [[u8; 5]; 36] = [
    [0x3e, 0x51, 0x49, 0x45, 0x3e], [0x00, 0x42, 0x7f, 0x40, 0x00], [0x72, 0x49, 0x49, 0x49, 0x46],
    [0x21, 0x41, 0x49, 0x4d, 0x33], [0x18, 0x14, 0x12, 0x7f, 0x10], [0x27, 0x45, 0x45, 0x45, 0x39],
    [0x3c, 0x4a, 0x49, 0x49, 0x31], [0x41, 0x21, 0x11, 0x09, 0x07], [0x36, 0x49, 0x49, 0x49, 0x36],
    [0x46, 0x49, 0x49, 0x29, 0x1e],
    [0x7c, 0x12, 0x11, 0x12, 0x7c], [0x7f, 0x49, 0x49, 0x49, 0x36], [0x3e, 0x41, 0x41, 0x41, 0x22],
    [0x7f, 0x41, 0x41, 0x41, 0x3e], [0x7f, 0x49, 0x49, 0x49, 0x41], [0x7f, 0x09, 0x09, 0x09, 0x01],
    [0x3e, 0x41, 0x41, 0x51, 0x73], [0x7f, 0x08, 0x08, 0x08, 0x7f], [0x00, 0x41, 0x7f, 0x41, 0x00],
    [0x20, 0x40, 0x41, 0x3f, 0x01], [0x7f, 0x08, 0x14, 0x22, 0x41], [0x7f, 0x40, 0x40, 0x40, 0x40],
    [0x7f, 0x02, 0x1c, 0x02, 0x7f], [0x7f, 0x04, 0x08, 0x10, 0x7f], [0x3e, 0x41, 0x41, 0x41, 0x3e],
    [0x7f, 0x09, 0x09, 0x09, 0x06], [0x3e, 0x41, 0x51, 0x21, 0x5e], [0x7f, 0x09, 0x19, 0x29, 0x46],
    [0x26, 0x49, 0x49, 0x49, 0x32], [0x03, 0x01, 0x7f, 0x01, 0x03], [0x3f, 0x40, 0x40, 0x40, 0x3f],
    [0x1f, 0x20, 0x40, 0x20, 0x1f], [0x3f, 0x40, 0x38, 0x40, 0x3f], [0x63, 0x14, 0x08, 0x14, 0x63],
    [0x03, 0x04, 0x78, 0x04, 0x03], [0x61, 0x59, 0x49, 0x4d, 0x43],
];

fn glyph(character: char) -> [u8; 5] {
    match character {
        '0'..='9' => GLYPHS[character as usize - '0' as usize],
        'A'..='Z' => GLYPHS[10 + character as usize - 'A' as usize],
        ':' => [0x00, 0x00, 0x14, 0x00, 0x00],
        '-' => [0x08; 5],
        '*' => [0x08, 0x1c, 0x3e, 0x1c, 0x08],
        _ => [0; 5],
    }
}

fn width(text: &str) -> u32 {
    (text.chars().count() as u32 * 6).saturating_sub(1)
}

fn text(pixels: &mut [u8], size: UVec2, origin: UVec2, text: &str, color: [u8; 4]) {
    for (index, character) in text.chars().enumerate() {
        for (column, bits) in glyph(character).into_iter().enumerate() {
            let x = origin.x + index as u32 * 6 + column as u32;
            for row in (0..7).filter(|row| bits >> row & 1 == 1) {
                let y = origin.y + row;
                if x < size.x && y < size.y {
                    let offset = ((y * size.x + x) * 4) as usize;
                    pixels[offset..offset + 4].copy_from_slice(&color);
                }
            }
        }
    }
}

/// The score with team colors above the period and clock.
pub fn draw_scoreboard(pixels: &mut [u8], [score, clock]: &[String; 2]) {
    pixels
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .for_each(|pixel| pixel.copy_from_slice(&OFF));
    let mut x = (SCOREBOARD.x - width(score).min(SCOREBOARD.x)) / 2;
    let words = score.split(' ').count();
    for (index, word) in score.split(' ').enumerate() {
        let color = match index {
            0 => BLUE,
            _ if index + 1 == words => RED,
            _ => WHITE,
        };
        text(pixels, SCOREBOARD, UVec2::new(x, 4), word, color);
        x += width(word) + 7;
    }
    let x = (SCOREBOARD.x - width(clock).min(SCOREBOARD.x)) / 2;
    text(pixels, SCOREBOARD, UVec2::new(x, 14), clock, AMBER);
}

pub fn draw_banner(pixels: &mut [u8]) {
    let mut x = 3;
    for (word, color) in [
        ("HULKS", BLUE),
        ("*", AMBER),
        ("ROBOT FOOTBALL", WHITE),
        ("*", AMBER),
        ("MOIN HAMBURG", WHITE),
        ("*", AMBER),
    ] {
        text(pixels, BANNER, UVec2::new(x, 3), word, color);
        x += width(word) + 8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoreboard_fits_double_digits_and_redraws_from_blank() {
        let mut first = vec![0; (SCOREBOARD.x * SCOREBOARD.y * 4) as usize];
        let mut second = first.clone();
        let full = ["HULKS 10:10 OPP".to_owned(), "2ND 10:00".to_owned()];
        assert!(full.iter().all(|line| width(line) <= SCOREBOARD.x));
        draw_scoreboard(&mut first, &["HULKS 0:0 OPP".into(), "1ST 9:59".into()]);
        draw_scoreboard(&mut first, &full);
        draw_scoreboard(&mut second, &full);
        assert!(first == second, "the previous text must not remain");
    }
}
