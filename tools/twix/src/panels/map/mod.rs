use color_eyre::Result;
use coordinate_systems::{Field, Ground, Robot};
use eframe::egui::{ComboBox, Popup, PopupCloseBehavior, Ui};
use linear_algebra::{Isometry2, Isometry3, point, vector};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use types::localization::{
    LocalizationEstimate, LocalizationState, LocalizationStatus, MAX_GROUND_POSE_TIME_DISTANCE,
    project_ground_to_field,
};

use self::observation::{MapData, MapInputs};
use super::presentation::Presentation;
use crate::panel::{Panel, PanelCreationContext, PanelUiContext};
use crate::repaint::ObservationContext;
use twix_visualization::{
    twix_painter::{Orientation, TwixPainter},
    zoom_and_pan::ZoomAndPanTransform,
};

use self::layer::EnabledLayer;

mod layer;
mod layers;
mod observation;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
enum PlotType {
    Field,
    Ground,
}

pub struct MapPanel {
    current_plot_type: PlotType,

    presentation: Option<(Presentation, MapInputs)>,
    layers_changed: bool,
    data: Option<MapData>,
    zoom_and_pan: ZoomAndPanTransform,

    field: EnabledLayer<layers::Field>,
    ball_search_heatmap: EnabledLayer<layers::BallSearchHeatmap>,
    path_obstacles: EnabledLayer<layers::PathObstacles>,
    obstacles: EnabledLayer<layers::Obstacles>,
    path: EnabledLayer<layers::Path>,
    robot_pose: EnabledLayer<layers::RobotPose>,
    odometry: EnabledLayer<layers::Odometry>,
    ball_percepts: EnabledLayer<layers::BallPercepts>,
    ball_position: EnabledLayer<layers::BallPosition>,
    ball_filter: EnabledLayer<layers::BallFilter>,
    obstacle_filter: EnabledLayer<layers::ObstacleFilter>,
    voronoi_cells: EnabledLayer<layers::VoronoiCell>,
}

impl MapPanel {
    fn update(&mut self, context: &impl ObservationContext) -> Result<()> {
        if self.layers_changed
            || self
                .presentation
                .as_ref()
                .is_some_and(|(presentation, _)| !presentation.is_bound(context))
        {
            self.data = None;
            let (mut query, inputs) = MapInputs::query()?;
            let active = [
                self.field.declare(&mut query)?,
                self.ball_search_heatmap.declare(&mut query)?,
                self.path_obstacles.declare(&mut query)?,
                self.obstacles.declare(&mut query)?,
                self.path.declare(&mut query)?,
                self.robot_pose.declare(&mut query)?,
                self.ball_percepts.declare(&mut query)?,
                self.ball_position.declare(&mut query)?,
                self.ball_filter.declare(&mut query)?,
                self.obstacle_filter.declare(&mut query)?,
                self.voronoi_cells.declare(&mut query)?,
                self.odometry.declare(&mut query)?,
            ];
            // Acquire the new query's live feeds before releasing the previous leases.
            self.presentation = if active.contains(&true) {
                Some((Presentation::new(context, query)?, inputs))
            } else {
                None
            };
            self.layers_changed = false;
        }
        if let Some((presentation, inputs)) = &mut self.presentation
            && let Some(frame) = presentation.update(context)?
        {
            self.data = Some(inputs.read(frame));
        }
        Ok(())
    }
}

impl Panel for MapPanel {
    const STORAGE_ID: &'static str = "map";
    const DISPLAY_NAME: &'static str = "Map";
    const ICON: &'static str = egui_material_icons::icons::ICON_MAP.codepoint;

    fn new(context: PanelCreationContext) -> Self {
        let field = EnabledLayer::new(context.value, true);
        let ball_search_heatmap = EnabledLayer::new(context.value, false);
        let path_obstacles = EnabledLayer::new(context.value, false);
        let obstacles = EnabledLayer::new(context.value, false);
        let path = EnabledLayer::new(context.value, false);
        let robot_pose = EnabledLayer::new(context.value, true);
        let odometry = EnabledLayer::new(context.value, false);
        let ball_percepts = EnabledLayer::new(context.value, false);
        let ball_position = EnabledLayer::new(context.value, true);
        let ball_filter = EnabledLayer::new(context.value, false);
        let obstacle_filter = EnabledLayer::new(context.value, false);
        let voronoi_cells = EnabledLayer::new(context.value, false);

        let current_plot_type = context
            .value
            .and_then(|value| value.get("current_plot_type"))
            .and_then(|value| serde_json::from_value::<PlotType>(value.clone()).ok())
            .unwrap_or(PlotType::Ground);
        let zoom_and_pan = context
            .value
            .and_then(|value| value.get("zoom_and_pan"))
            .and_then(|value| serde_json::from_value::<ZoomAndPanTransform>(value.clone()).ok())
            .unwrap_or_default();

        Self {
            current_plot_type,
            presentation: None,
            layers_changed: true,
            data: None,
            zoom_and_pan,
            field,
            ball_search_heatmap,
            path_obstacles,
            obstacles,
            path,
            robot_pose,
            odometry,
            ball_percepts,
            ball_position,
            ball_filter,
            obstacle_filter,
            voronoi_cells,
        }
    }

    fn save(&self) -> Value {
        json!({
            "current_plot_type": self.current_plot_type,
            "zoom_and_pan": serde_json::to_value(&self.zoom_and_pan).expect("failed to serialize zoom_and_pan"),

            "field": self.field.save(),
            "ball_search_heatmap": self.ball_search_heatmap.save(),
            "path_obstacles": self.path_obstacles.save(),
            "obstacles": self.obstacles.save(),
            "path": self.path.save(),
            "robot_pose": self.robot_pose.save(),
            "odometry": self.odometry.save(),
            "ball_percepts": self.ball_percepts.save(),
            "ball_position": self.ball_position.save(),
            "ball_filter": self.ball_filter.save(),
            "obstacle_filter": self.obstacle_filter.save(),
            "voronoi_cells": self.voronoi_cells.save(),
        })
    }

    fn header_ui(&mut self, ui: &mut Ui, _context: PanelUiContext<'_>) {
        Popup::menu(&ui.button("Overlays"))
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                let changed = [
                    self.field.checkbox(ui),
                    self.ball_search_heatmap.checkbox(ui),
                    self.path_obstacles.checkbox(ui),
                    self.obstacles.checkbox(ui),
                    self.path.checkbox(ui),
                    self.robot_pose.checkbox(ui),
                    self.odometry.checkbox(ui),
                    self.ball_percepts.checkbox(ui),
                    self.ball_position.checkbox(ui),
                    self.ball_filter.checkbox(ui),
                    self.obstacle_filter.checkbox(ui),
                    self.voronoi_cells.checkbox(ui),
                ];
                self.layers_changed |= changed.contains(&true);
            });
        ComboBox::from_id_salt("plot_type_selector")
            .selected_text(format!("{:?}", self.current_plot_type))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.current_plot_type, PlotType::Ground, "Ground");
                ui.selectable_value(&mut self.current_plot_type, PlotType::Field, "Field");
            });
    }

    fn ui(&mut self, ui: &mut Ui, context: PanelUiContext<'_>) {
        if let Err(error) = self.update(&context) {
            ui.colored_label(ui.visuals().error_fg_color, error.to_string());
        }
        if self.presentation.is_none() {
            return;
        }
        let Some(data) = &self.data else {
            ui.label("no response for map");
            return;
        };
        let frame = &data.frame;
        for diagnostic in &data.diagnostics {
            ui.colored_label(ui.visuals().error_fg_color, diagnostic);
        }
        if frame.primary().is_none() {
            ui.label("no response for map");
            return;
        }
        let field_dimensions = data.field_dimensions.as_ref();
        let field_visible =
            self.current_plot_type == PlotType::Field || data.ground_to_field.is_some();
        let ground_visible =
            self.current_plot_type == PlotType::Ground || data.ground_to_field.is_some();
        // Without localization we can draw the origin in Ground but not the field pose.
        let ground_to_field = data.ground_to_field.unwrap_or_default();
        let (response, mut field_painter) = match self.current_plot_type {
            PlotType::Field => {
                let Some(field_dimensions) = field_dimensions else {
                    ui.label("no response for field dimensions");
                    return;
                };
                let width = field_dimensions.width;
                let length = field_dimensions.length;
                let border = field_dimensions.border_strip_width;

                TwixPainter::allocate(
                    ui,
                    vector![2.0 * border + length, 2.0 * border + width],
                    point![
                        border + field_dimensions.length / 2.0,
                        -border - field_dimensions.width / 2.0
                    ],
                    Orientation::RightHanded,
                )
            }
            PlotType::Ground => {
                let (response, painter) = TwixPainter::allocate(
                    ui,
                    vector![2.0, 2.0],
                    point![1.0, -1.0],
                    Orientation::RightHanded,
                );
                (response, painter.transform_painter(ground_to_field))
            }
        };
        self.zoom_and_pan.apply(ui, &mut field_painter, &response);
        let ground_painter = field_painter.transform_painter(ground_to_field.inverse());
        let field_painter = field_visible
            .then_some(&field_painter)
            .zip(field_dimensions);
        let ground_painter = ground_visible.then_some((&ground_painter, &()));

        // draw largest layers first so they don't obscure smaller ones
        self.field.paint(frame, field_painter);
        self.ball_search_heatmap.paint(frame, field_painter);
        self.path_obstacles.paint(frame, ground_painter);
        self.obstacles.paint(frame, ground_painter);
        self.path.paint(frame, ground_painter);
        self.robot_pose.paint(frame, ground_painter);
        self.odometry.paint(frame, field_painter);
        self.ball_percepts.paint(frame, ground_painter);
        self.ball_position.paint(frame, field_painter);
        self.ball_filter.paint(frame, ground_painter);
        self.obstacle_filter.paint(frame, ground_painter);
        self.voronoi_cells.paint(frame, field_painter);
    }
}

fn ground_to_field_at(
    estimate: &LocalizationEstimate,
    status: &LocalizationStatus,
    ground_time: ros_z::time::Time,
    ground: Option<Isometry3<Ground, Robot>>,
) -> Option<Isometry2<Ground, Field>> {
    if estimate.state != LocalizationState::Tracking
        || status.state != LocalizationState::Tracking
        || (estimate.epoch, estimate.generation) != (status.epoch, status.generation)
        || estimate.time.abs_diff(ground_time) > MAX_GROUND_POSE_TIME_DISTANCE
    {
        return None;
    }
    Some(project_ground_to_field(
        estimate.robot_to_field?.pose,
        ground?.inverse(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panels::tests::{tracking_estimate, tracking_status};
    use ros_z::time::Time;

    #[test]
    fn pose_uses_ground_transform_and_checks_freshness() {
        let time = 1_000_000_000;
        let mut estimate = tracking_estimate(time, 3.0);
        let mut status = tracking_status(time);
        let mut ground_time = estimate.time;
        let mut ground = Some(Isometry3::wrap(nalgebra::Isometry3::translation(
            0.2, 2.0, -0.5,
        )));
        let pose = ground_to_field_at(&estimate, &status, ground_time, ground).unwrap();
        assert!((pose.translation().x() - 3.2).abs() < 1e-6);
        assert!((pose.translation().y() - 2.0).abs() < 1e-6);
        status.generation = 3;
        assert!(ground_to_field_at(&estimate, &status, ground_time, ground).is_none());
        status.generation = 2;
        ground_time = Time::zero();
        assert!(ground_to_field_at(&estimate, &status, ground_time, ground).is_none());
        ground_time = estimate.time;
        ground = None;
        assert!(ground_to_field_at(&estimate, &status, ground_time, ground).is_none());
        ground = Some(Isometry3::identity());
        estimate.robot_to_field = None;
        assert!(ground_to_field_at(&estimate, &status, ground_time, ground).is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ground_fallback_then_localization_uses_nearest_ground_at_payload_time() -> Result<()> {
        use crate::backend::RobotBackend;
        use ros_z::qos::{QosDurability, QosProfile};
        use std::time::Duration;
        use tokio::time::timeout;

        const TIMEOUT: Duration = Duration::from_secs(5);
        let backend =
            RobotBackend::isolated_for_test(tokio::runtime::Handle::current(), "/map".into())
                .await?;
        let (query, inputs) = MapInputs::query()?;
        let mut observation = query.observe(&backend.query_connection(), &backend.namespace())?;
        let mut updates = observation.raw().subscribe_updates();
        let node = backend.node();
        let grounds = node
            .publisher::<Option<Isometry3<Ground, Robot>>>("/map/ground_to_robot")
            .build()
            .await?;
        let estimates = node.publisher("/map/localization/estimate").build().await?;
        let statuses = node
            .publisher("/map/localization/status")
            .qos(QosProfile {
                durability: QosDurability::TransientLocal,
                ..Default::default()
            })
            .build()
            .await?;
        assert!(grounds.wait_for_subscribers(1, TIMEOUT).await);
        assert!(estimates.wait_for_subscribers(1, TIMEOUT).await);
        assert!(statuses.wait_for_subscribers(1, TIMEOUT).await);

        let time = node.clock().now() - Duration::from_millis(10);
        let offset = Duration::from_millis(1);
        let translated = Isometry3::wrap(nalgebra::Isometry3::translation(0.2, 2.0, -0.5));
        for (stamp, ground) in [
            (time - offset, translated),
            (time + offset, Isometry3::identity()),
        ] {
            grounds.publish(stamp, &Some(ground)).await?;
            timeout(TIMEOUT, async {
                loop {
                    if let Some(frame) = observation.snapshot()?
                        && frame.time() == Some(stamp)
                    {
                        let data = inputs.read(frame);
                        assert!(data.field_dimensions.is_none() && data.ground_to_field.is_none());
                        return Ok::<_, color_eyre::Report>(());
                    }
                    updates.changed().await?;
                }
            })
            .await??;
        }
        let dimensions = node
            .publisher::<u64>("/map/field_dimensions")
            .qos(QosProfile {
                durability: QosDurability::TransientLocal,
                ..Default::default()
            })
            .build()
            .await?;
        assert!(dimensions.wait_for_subscribers(1, TIMEOUT).await);
        dimensions.publish(time, &1).await?;
        statuses
            .publish(time, &tracking_status(time.as_nanos()))
            .await?;
        estimates
            .publish(time + offset, &tracking_estimate(time.as_nanos(), 3.0))
            .await?;
        timeout(TIMEOUT, async {
            loop {
                if let Some(data) = observation.snapshot()?.map(|frame| inputs.read(frame))
                    && data.frame.time() == Some(time)
                    && data
                        .diagnostics
                        .iter()
                        .any(|message| message.contains("field_dimensions"))
                    && let Some(pose) = data.ground_to_field
                {
                    assert!(data.field_dimensions.is_none());
                    assert!((pose.translation().x() - 3.2).abs() < 1e-6);
                    return Ok::<_, color_eyre::Report>(());
                }
                updates.changed().await?;
            }
        })
        .await??;
        Ok(())
    }
}
