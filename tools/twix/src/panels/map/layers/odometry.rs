use std::{sync::Arc, time::Duration};

use color_eyre::Result;
use eframe::epaint::{Color32, Stroke};

use coordinate_systems::{Field, Odometry as OdometryFrame};
use linear_algebra::{Point2, Pose2, point};
use ros_z_debug::{
    SampleRecord,
    query::{Frame, FrameQuery, topic},
};
use types::field_dimensions::FieldDimensions;

use crate::panels::map::layer::{History, Latest, Layer};
use twix_visualization::twix_painter::TwixPainter;

pub struct Odometry {
    pose: Latest<Pose2<OdometryFrame>>,
    booster_pose: Latest<Pose2<OdometryFrame>>,
    trail: History<Pose2<OdometryFrame>>,
    booster_trail: History<Pose2<OdometryFrame>>,
}

// History windows share the frame's 4,096-record limit, so trails may cover less than an hour.
const TRAIL_DURATION: Duration = Duration::from_secs(60 * 60);

impl Layer for Odometry {
    type Space = Field;
    type Dimensions = FieldDimensions;
    const NAME: &'static str = "Odometry";

    fn new(query: &mut FrameQuery) -> Result<Self> {
        let pose = topic::<Pose2<OdometryFrame>>("inputs/odometry");
        let booster_pose = topic::<Pose2<OdometryFrame>>("inputs/booster_odometry");
        Ok(Self {
            pose: query.include(pose.latest()),
            booster_pose: query.include(booster_pose.latest()),
            trail: query.include(pose.window(TRAIL_DURATION)),
            booster_trail: query.include(booster_pose.window(TRAIL_DURATION)),
        })
    }

    fn paint(
        &self,
        frame: &Frame,
        painter: &TwixPainter<Field>,
        _field_dimensions: &FieldDimensions,
    ) -> Result<()> {
        let paint = |pose: Latest<Pose2<OdometryFrame>>,
                     trail: History<Pose2<OdometryFrame>>,
                     color|
         -> Result<()> {
            let samples = frame.get(trail);
            if let Ok(samples) = &samples {
                paint_trail(painter, samples, color);
            }
            if let Some(sample) = frame.get(pose)? {
                let pose = odometry_pose_to_field(sample.value);
                painter.pose(pose, 0.15, 0.25, color, Stroke::new(0.02, Color32::BLACK));
            }
            samples?;
            Ok(())
        };
        let odometry = paint(self.pose, self.trail, Color32::CYAN);
        let booster = paint(self.booster_pose, self.booster_trail, Color32::RED);
        odometry.and(booster)
    }
}

fn paint_trail(
    painter: &TwixPainter<Field>,
    samples: &[Arc<SampleRecord<Pose2<OdometryFrame>>>],
    color: Color32,
) {
    let trail_color = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 96);
    painter.polyline(
        samples
            .iter()
            .map(|sample| odometry_position_to_field(sample.value)),
        Stroke {
            width: 0.01,
            color: trail_color,
        },
    );
}

fn odometry_pose_to_field(pose: Pose2<OdometryFrame>) -> Pose2<Field> {
    Pose2::<Field>::new(odometry_position_to_field(pose), pose.orientation().angle())
}

fn odometry_position_to_field(pose: Pose2<OdometryFrame>) -> Point2<Field> {
    point![<Field>, pose.position().x(), pose.position().y()]
}
