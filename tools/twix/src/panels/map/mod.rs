use std::time::Duration;

use coordinate_systems::{Field, Ground, Robot};
use eframe::egui::{ComboBox, Popup, PopupCloseBehavior, Ui};
use linear_algebra::{Isometry2, Isometry3, point, vector};
use ros_z::{
    qos::{QosDurability, QosProfile},
    time::Time,
};
use ros_z_debug::{ObservationPolicy, RetentionPolicy, TopicObservation};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use types::{
    field_dimensions::FieldDimensions,
    localization::{LocalizationEstimate, MAX_GROUND_POSE_TIME_DISTANCE, project_ground_to_field},
};

use crate::{
    backend::RobotBackend,
    panel::{Panel, PanelCreationContext, PanelUiContext},
};
use twix_visualization::{
    twix_painter::{Orientation, TwixPainter},
    zoom_and_pan::ZoomAndPanTransform,
};

use self::layer::{EnabledLayer, Layer};

mod layer;
mod layers;

struct GroundToField {
    localization: TopicObservation<LocalizationEstimate>,
    robot_to_ground: TopicObservation<Option<Isometry3<Robot, Ground>>>,
}

impl GroundToField {
    fn new(backend: &RobotBackend) -> Self {
        let retention = RetentionPolicy::time_window(Duration::from_secs(2))
            .expect("ball trail duration must be non-zero");
        let localization = backend
            .observer()
            .observe_typed("localization/estimate")
            .expect("failed to construct localization observer")
            .retention(retention)
            .spawn();
        let robot_to_ground = backend
            .observer()
            .observe_typed("robot_to_ground")
            .expect("failed to construct robot_to_ground observer")
            .retention(retention)
            .spawn();

        Self {
            localization,
            robot_to_ground,
        }
    }

    fn latest(&self) -> Option<Isometry2<Ground, Field>> {
        self.project(&self.localization.latest()?.value)
    }

    fn nearest(&self, time: Time) -> Option<Isometry2<Ground, Field>> {
        let estimate = self.localization.get_nearest(time)?;
        if estimate.value.time.abs_diff(time) > MAX_GROUND_POSE_TIME_DISTANCE {
            return None;
        }
        self.project(&estimate.value)
    }

    fn project(&self, estimate: &LocalizationEstimate) -> Option<Isometry2<Ground, Field>> {
        let robot_to_field = estimate.robot_to_field.as_ref()?.pose;
        let ground = self.robot_to_ground.get_nearest(estimate.time)?;
        if ground.source_time.abs_diff(estimate.time) > MAX_GROUND_POSE_TIME_DISTANCE {
            return None;
        }
        Some(project_ground_to_field(robot_to_field, ground.value?))
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
enum PlotType {
    Field,
    Ground,
}

impl PlotType {
    fn ground_transform(
        self,
        pose: Option<Isometry2<Ground, Field>>,
    ) -> Option<Isometry2<Ground, Field>> {
        // Only a robot-centred view can draw Ground layers without localization.
        match self {
            Self::Field => pose,
            Self::Ground => Some(pose.unwrap_or_default()),
        }
    }
}

trait GenericLayer {
    fn generic_paint(
        &mut self,
        painter: &TwixPainter<Field>,
        ground_to_field: Option<Isometry2<Ground, Field>>,
        field_dimensions: &FieldDimensions,
    );
}

impl<T: Layer<Field>> GenericLayer for EnabledLayer<T, Field> {
    fn generic_paint(
        &mut self,
        painter: &TwixPainter<Field>,
        _ground_to_field: Option<Isometry2<Ground, Field>>,
        field_dimensions: &FieldDimensions,
    ) {
        self.paint_or_disable(painter, field_dimensions)
    }
}

impl<T: Layer<Ground>> GenericLayer for EnabledLayer<T, Ground> {
    fn generic_paint(
        &mut self,
        painter: &TwixPainter<Field>,
        ground_to_field: Option<Isometry2<Ground, Field>>,
        field_dimensions: &FieldDimensions,
    ) {
        let Some(ground_to_field) = ground_to_field else {
            return;
        };
        self.paint_or_disable(
            &painter.transform_painter(ground_to_field.inverse()),
            field_dimensions,
        )
    }
}

pub struct MapPanel {
    current_plot_type: PlotType,

    field_dimensions: TopicObservation<FieldDimensions>,
    ground_to_field: GroundToField,
    zoom_and_pan: ZoomAndPanTransform,

    field: EnabledLayer<layers::Field, Field>,
    ball_search_heatmap: EnabledLayer<layers::BallSearchHeatmap, Field>,
    path_obstacles: EnabledLayer<layers::PathObstacles, Ground>,
    obstacles: EnabledLayer<layers::Obstacles, Ground>,
    path: EnabledLayer<layers::Path, Ground>,
    robot_pose: EnabledLayer<layers::RobotPose, Ground>,
    odometry: EnabledLayer<layers::Odometry, Field>,
    ball_percepts: EnabledLayer<layers::BallPercepts, Ground>,
    ball_position: EnabledLayer<layers::BallPosition, Field>,
    ball_filter: EnabledLayer<layers::BallFilter, Ground>,
    obstacle_filter: EnabledLayer<layers::ObstacleFilter, Ground>,
    voronoi_cells: EnabledLayer<layers::VoronoiCell, Field>,
}

impl Panel for MapPanel {
    const STORAGE_ID: &'static str = "map";
    const DISPLAY_NAME: &'static str = "Map";
    const ICON: &'static str = egui_material_icons::icons::ICON_MAP.codepoint;

    fn new(context: PanelCreationContext) -> Self {
        let field = EnabledLayer::new(context.backend.clone(), context.value, true);
        let ball_search_heatmap = EnabledLayer::new(context.backend.clone(), context.value, false);
        let path_obstacles = EnabledLayer::new(context.backend.clone(), context.value, false);
        let obstacles = EnabledLayer::new(context.backend.clone(), context.value, false);
        let path = EnabledLayer::new(context.backend.clone(), context.value, false);
        let robot_pose = EnabledLayer::new(context.backend.clone(), context.value, true);
        let odometry = EnabledLayer::new(context.backend.clone(), context.value, false);
        let ball_percepts = EnabledLayer::new(context.backend.clone(), context.value, false);
        let ball_position = EnabledLayer::new(context.backend.clone(), context.value, true);
        let ball_filter = EnabledLayer::new(context.backend.clone(), context.value, false);
        let obstacle_filter = EnabledLayer::new(context.backend.clone(), context.value, false);
        let voronoi_cells = EnabledLayer::new(context.backend.clone(), context.value, false);

        let runtime_handle = context.backend.runtime_handle().clone();
        let _runtime_context = runtime_handle.enter();
        let field_dimensions = context
            .backend
            .observer()
            .observe_typed("field_dimensions")
            .expect("failed to construct field_dimensions observer")
            .policy(
                ObservationPolicy::default().with_subscriber_qos(QosProfile {
                    durability: QosDurability::TransientLocal,
                    ..Default::default()
                }),
            )
            .spawn();
        let ground_to_field = GroundToField::new(&context.backend);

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
            field_dimensions,
            ground_to_field,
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
                self.field.checkbox(ui);
                self.ball_search_heatmap.checkbox(ui);
                self.path_obstacles.checkbox(ui);
                self.obstacles.checkbox(ui);
                self.path.checkbox(ui);
                self.robot_pose.checkbox(ui);
                self.odometry.checkbox(ui);
                self.ball_percepts.checkbox(ui);
                self.ball_position.checkbox(ui);
                self.ball_filter.checkbox(ui);
                self.obstacle_filter.checkbox(ui);
                self.voronoi_cells.checkbox(ui);
            });
        ComboBox::from_id_salt("plot_type_selector")
            .selected_text(format!("{:?}", self.current_plot_type))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.current_plot_type, PlotType::Ground, "Ground");
                ui.selectable_value(&mut self.current_plot_type, PlotType::Field, "Field");
            });
    }

    fn ui(&mut self, ui: &mut Ui, _context: PanelUiContext<'_>) {
        let field_dimensions: FieldDimensions = match self.field_dimensions.latest().as_deref() {
            Some(sample_record) => sample_record.value,
            None => {
                ui.label("no response for field dimensions");
                return;
            }
        };

        let ground_to_field = self
            .current_plot_type
            .ground_transform(self.ground_to_field.latest());
        let (response, mut painter) = match self.current_plot_type {
            PlotType::Field => {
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
                (
                    response,
                    painter.transform_painter(ground_to_field.unwrap_or_default()),
                )
            }
        };
        self.zoom_and_pan.apply(ui, &mut painter, &response);

        // draw largest layers first so they don't obscure smaller ones
        self.field
            .generic_paint(&painter, ground_to_field, &field_dimensions);

        self.ball_search_heatmap
            .generic_paint(&painter, ground_to_field, &field_dimensions);
        self.path_obstacles
            .generic_paint(&painter, ground_to_field, &field_dimensions);
        self.obstacles
            .generic_paint(&painter, ground_to_field, &field_dimensions);
        self.path
            .generic_paint(&painter, ground_to_field, &field_dimensions);
        self.robot_pose
            .generic_paint(&painter, ground_to_field, &field_dimensions);
        self.odometry
            .generic_paint(&painter, ground_to_field, &field_dimensions);
        self.ball_percepts
            .generic_paint(&painter, ground_to_field, &field_dimensions);
        self.ball_position
            .generic_paint(&painter, ground_to_field, &field_dimensions);
        self.ball_filter
            .generic_paint(&painter, ground_to_field, &field_dimensions);
        self.obstacle_filter
            .generic_paint(&painter, ground_to_field, &field_dimensions);
        self.voronoi_cells
            .generic_paint(&painter, ground_to_field, &field_dimensions);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ground_layers_need_a_pose_only_in_field_view() {
        let pose = Isometry2::new(vector![2.0, -1.0], 0.5);
        assert_eq!(PlotType::Field.ground_transform(None), None);
        assert_eq!(
            PlotType::Ground.ground_transform(None),
            Some(Isometry2::default())
        );
        for view in [PlotType::Field, PlotType::Ground] {
            assert_eq!(view.ground_transform(Some(pose)), Some(pose));
        }
    }
}
