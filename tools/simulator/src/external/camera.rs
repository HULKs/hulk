//! Pixel observations. Never serialize a world transform, a landmark ID or
//! the identity of another player in this channel.
use super::wire::{
    CameraFeatures, CameraFrame, Detection, Marking, Pixel,
    detection::{Class, Jersey},
    marking::Kind,
};
use crate::{
    observations::{CameraScene, ObservationNoise},
    robot_io::Data,
};
use nalgebra::Point3;
use types::object_detection::RobocupObjectLabel as Label;

// MuJoCo's batched ray query uses the data stack. Share the immutable model
// and keep a private snapshot only for cameras that need marking rays.
#[derive(Default)]
pub(super) struct Scratch {
    data: Option<Data>,
    noise: ObservationNoise,
}

impl Scratch {
    fn snapshot(&mut self, data: &Data) -> &mut Data {
        if self
            .data
            .as_ref()
            .is_none_or(|copy| !std::ptr::eq(copy.model(), data.model()))
        {
            self.data = Some(Data::new(data.model_clone()));
        }
        let copy = self.data.as_mut().unwrap();
        data.copy_visual_to(copy)
            .expect("camera snapshot shares the current model");
        copy
    }
}

pub(super) fn capture(
    scene: CameraScene<'_>,
    features: CameraFeatures,
    scratch: &mut Scratch,
) -> CameraFrame {
    let CameraScene {
        data,
        sample,
        field,
        ..
    } = scene;
    let d = &field.dimensions;
    let lens = sample.head_to_pixel.intrinsic;
    let mut image = CameraFrame {
        width: sample.image_size.x() as u32,
        height: sample.image_size.y() as u32,
        fx: lens.focals.x,
        fy: lens.focals.y,
        cx: lens.optical_center.x(),
        cy: lens.optical_center.y(),
        ..Default::default()
    };
    let camera = sample.camera_to_world.inverse();
    let project = |p: Point3<f32>| {
        let v = camera * p;
        if v.z <= 0.01 {
            return None;
        }
        Some((
            Pixel {
                x: lens.focals.x * v.x / v.z + lens.optical_center.x(),
                y: lens.focals.y * v.y / v.z + lens.optical_center.y(),
            },
            v.z,
        ))
    };
    let inside = |p: Pixel| {
        (0.0..sample.image_size.x()).contains(&p.x) && (0.0..sample.image_size.y()).contains(&p.y)
    };
    if features != CameraFeatures::MarkingsOnly {
        for detection in scene.detections() {
            let Some(object) = scratch.noise.measure(detection.object, scene.observations) else {
                continue;
            };
            let label = match object.label {
                Label::Ball => Class::Ball,
                Label::GoalPost => Class::GoalPost,
                Label::Robot => Class::Robot,
                Label::LSpot => Class::L,
                Label::TSpot => Class::T,
                Label::XSpot => Class::X,
                Label::PenaltySpot => Class::PenaltyMark,
            };
            let r = object.bounding_box.area;
            image.objects.push(Detection {
                label: label.into(),
                min: Some(Pixel {
                    x: r.min.x(),
                    y: r.min.y(),
                }),
                max: Some(Pixel {
                    x: r.max.x(),
                    y: r.max.y(),
                }),
                jersey: detection
                    .robot
                    .as_ref()
                    .map_or(Jersey::Unknown, |r| jersey(&r.jersey))
                    .into(),
                fallen: detection.robot.is_some_and(|r| r.fallen),
            });
        }
    }
    if features == CameraFeatures::ObjectsOnly {
        return image;
    }
    // Let MuJoCo prepare one set of potential occluders for this camera.
    // Only on-screen samples need rays. Keep their original pixel indices
    // so off-screen gaps still split a curve into separate markings.
    let origin = sample.camera_to_world.translation.vector.cast::<f64>();
    let mut directions = Vec::new();
    let mut targets = Vec::new();
    let mut pixels = Vec::new();
    let mut curves = Vec::new();
    let mut curve = |kind: Kind, count: usize, at: &dyn Fn(f32) -> Point3<f32>| {
        let start = pixels.len();
        for n in 0..=count {
            let p = at(n as f32 / count as f32);
            let pixel = project(p)
                .filter(|(pixel, _)| inside(*pixel))
                .map(|(pixel, _)| {
                    let offset = p.coords.cast::<f64>() - origin;
                    let distance = offset.norm();
                    directions.push((offset / distance).into());
                    targets.push((pixels.len(), distance));
                    pixel
                });
            pixels.push(pixel);
        }
        curves.push((kind, start..pixels.len()));
    };
    let mut line = |kind, x: f32, y: f32, u: f32, v: f32| {
        let n = ((x - u).hypot(y - v) * 10.).ceil() as usize;
        if n > 0 {
            curve(kind, n, &|t| {
                Point3::new(x + t * (u - x), y + t * (v - y), 0.)
            });
        }
    };
    let (x, y) = (d.length / 2., d.width / 2.);
    line(Kind::Line, 0., -y, 0., y);
    for s in [-1., 1.] {
        for (kind, b) in [(Kind::Line, 0.), (Kind::TurfEdge, d.border_strip_width)] {
            let (a, c) = (x + b, y + b);
            line(kind, -a, s * c, a, s * c);
            line(kind, s * a, -c, s * a, c);
        }
        for (depth, width) in [
            (d.goal_box_area_length, d.goal_box_area_width),
            (d.penalty_area_length, d.penalty_area_width),
        ] {
            let u = s * (x - depth);
            let v = width / 2.;
            line(Kind::Line, u, -v, u, v);
            for h in [-v, v] {
                line(Kind::Line, u, h, s * x, h);
            }
        }
    }
    let r = d.center_circle_diameter / 2.;
    curve(Kind::CircleArc, 64, &|t| {
        let (s, c) = (t * std::f32::consts::TAU).sin_cos();
        Point3::new(r * c, r * s, 0.)
    });
    let (_, hits) = scratch.snapshot(data).multi_ray(
        origin.as_ref(),
        &directions,
        None,
        true,
        Some(sample.camera_housing),
        f64::INFINITY,
        None,
    );
    for ((index, distance), hit) in targets.into_iter().zip(hits) {
        if hit >= 0. && hit + f64::from(0.01_f32) < distance {
            pixels[index] = None;
        }
    }
    // Preserve the 10 cm sampling and split at both occlusions and image edges.
    for (kind, range) in curves {
        for run in pixels[range]
            .split(Option::is_none)
            .filter(|r| r.len() >= 2)
        {
            image.markings.push(Marking {
                kind: kind.into(),
                points: run.iter().flatten().copied().collect(),
            });
        }
    }
    image
}

fn jersey(color: &hsl_network_messages::TeamColor) -> Jersey {
    use hsl_network_messages::TeamColor::*;
    match color {
        Blue => Jersey::Blue,
        Red => Jersey::Red,
        Yellow => Jersey::Yellow,
        Black => Jersey::Black,
        White => Jersey::White,
        Green => Jersey::Green,
        Orange => Jersey::Orange,
        Purple => Jersey::Purple,
        Brown => Jersey::Brown,
        Gray => Jersey::Gray,
    }
}
