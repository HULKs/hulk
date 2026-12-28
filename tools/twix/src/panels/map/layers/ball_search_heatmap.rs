use color_eyre::{Result, eyre::ensure};
use coordinate_systems::Field;
use eframe::epaint::Color32;
use linear_algebra::point;
use ros_z_debug::{
    SampleRecord,
    query::{Frame, FrameQuery, topic},
};
use types::{field_dimensions::FieldDimensions, heatmap::Heatmap};

use crate::panels::map::layer::{Latest, Layer};
use twix_visualization::twix_painter::TwixPainter;

pub struct BallSearchHeatmap {
    ball_search_heatmap: Latest<Heatmap>,
}

impl Layer for BallSearchHeatmap {
    type Space = Field;
    type Dimensions = FieldDimensions;
    const NAME: &'static str = "Ball Search Heatmap";

    fn new(query: &mut FrameQuery) -> Result<Self> {
        Ok(Self {
            ball_search_heatmap: query.include(topic::<Heatmap>("ball_search_heatmap").latest()),
        })
    }

    fn paint(
        &self,
        frame: &Frame,
        painter: &TwixPainter<Field>,
        field_dimensions: &FieldDimensions,
    ) -> Result<()> {
        let latest_sample = frame.get(self.ball_search_heatmap)?;

        let Some(SampleRecord { value: heatmap, .. }) = latest_sample.as_deref() else {
            return Ok(());
        };
        let length = heatmap.length as usize;
        let width = heatmap.width as usize;
        ensure!(length > 0 && width > 0, "heatmap dimensions are empty");
        ensure!(
            length.checked_mul(width) == Some(heatmap.values.len()),
            "heatmap dimensions do not match its number of values"
        );

        let offset = (field_dimensions.length / 2.0, field_dimensions.width / 2.0);
        let cell_length = field_dimensions.length / length as f32;
        let cell_width = field_dimensions.width / width as f32;
        for (x, row) in heatmap.values.chunks_exact(width).enumerate() {
            for (y, value) in row.iter().enumerate() {
                let first_point = point![
                    x as f32 * cell_length - offset.0,
                    y as f32 * cell_width - offset.1,
                ];
                let second_point = point![
                    (x + 1) as f32 * cell_length - offset.0,
                    (y + 1) as f32 * cell_width - offset.1,
                ];
                const HEATMAP_OPACITY_SCALE: f32 = 3.0;
                painter.rect_filled(
                    first_point,
                    second_point,
                    Color32::from_rgba_unmultiplied(
                        0,
                        0,
                        255,
                        (value.powf(1.2) * 255.0 * HEATMAP_OPACITY_SCALE) as u8,
                    ),
                );
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::RobotBackend;
    use crate::{
        panel::{Panel, PanelCreationContext},
        panels::map::{EnabledLayer, MapPanel},
    };
    use eframe::egui::{self, Rect, pos2};
    use ros_z::qos::{QosDurability, QosProfile};
    use std::time::Duration;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn field_only_heatmap_advances_past_dimensions_and_survives_layer_toggle() -> Result<()> {
        const TIMEOUT: Duration = Duration::from_secs(5);
        let backend = RobotBackend::isolated_for_test(
            tokio::runtime::Handle::current(),
            "/heatmap_test".into(),
        )
        .await?;
        let node = backend.node();
        let settings = serde_json::json!({
            "field": {"active": false},
            "robot_pose": {"active": false},
            "ball_position": {"active": false},
        });
        let context = PanelCreationContext {
            backend: backend.into(),
            value: Some(&settings),
            egui_context: Default::default(),
        };
        let mut panel = MapPanel::new(context.clone());
        panel.update(&context)?;
        assert!(panel.presentation.is_none());
        panel.ball_search_heatmap = EnabledLayer::new(None, true);
        panel.layers_changed = true;
        panel.update(&context)?;
        assert!(panel.presentation.is_some());
        let publisher = node
            .publisher::<Heatmap>("/heatmap_test/ball_search_heatmap")
            .build()
            .await?;
        let dimensions = node
            .publisher("/heatmap_test/field_dimensions")
            .qos(QosProfile {
                durability: QosDurability::TransientLocal,
                ..Default::default()
            })
            .build()
            .await?;
        assert!(publisher.wait_for_subscribers(1, TIMEOUT).await);
        assert!(dimensions.wait_for_subscribers(1, TIMEOUT).await);
        // The producer stores x as the outer dimension and y as the inner one.
        // Rectangular cells must cover the complete field in x-then-y order.
        let heatmap = Heatmap {
            length: 3,
            width: 2,
            values: vec![0.01, 0.05, 0.1, 0.15, 0.2, 1.0],
        };
        let time = node.clock().now();
        dimensions
            .publish(
                time - Duration::from_secs(1),
                &FieldDimensions {
                    length: 2.25,
                    width: 1.0,
                    ..FieldDimensions::SPL_2025
                },
            )
            .await?;
        publisher.publish(time, &heatmap).await?;
        // The heatmap is volatile. Enabling another layer must keep its only sample.
        for toggle in [false, true] {
            if toggle {
                panel.obstacles = EnabledLayer::new(None, true);
                panel.layers_changed = true;
            }
            tokio::time::timeout(TIMEOUT, async {
                loop {
                    panel.update(&context)?;
                    if let Some(data) = &panel.data
                        && data.frame.time() == Some(time)
                        && data.field_dimensions.is_some()
                    {
                        return Ok::<_, color_eyre::Report>(());
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await??;
        }
        let invalid_ground = node
            .publisher::<u64>("/heatmap_test/ground_to_robot")
            .build()
            .await?;
        assert!(invalid_ground.wait_for_subscribers(1, TIMEOUT).await);
        invalid_ground.publish(time, &1).await?;
        tokio::time::timeout(TIMEOUT, async {
            loop {
                panel.update(&context)?;
                if let Some(data) = &panel.data
                    && data
                        .diagnostics
                        .iter()
                        .any(|message| message.contains("ground_to_robot"))
                {
                    return Ok::<_, color_eyre::Report>(());
                }
                tokio::task::yield_now().await;
            }
        })
        .await??;
        let data = panel.data.as_ref().unwrap();
        assert_eq!(data.frame.time(), Some(time));
        assert!(data.ground_to_field.is_none());
        let field_dimensions = data.field_dimensions.unwrap();

        let output = context
            .egui_context
            .run_ui(egui::RawInput::default(), |ui| {
                let painter = TwixPainter::paint_at(
                    ui,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 100.0)),
                );
                panel
                    .ball_search_heatmap
                    .paint(&data.frame, Some((&painter, &field_dimensions)));
            });
        let cells: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| {
                if let egui::Shape::Path(path) = &shape.shape {
                    Some(path)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(cells.len(), 6);
        for (index, cell) in cells.iter().enumerate() {
            let x = (index / 2) as f32 * 0.75 - 1.125;
            let y = (index % 2) as f32 * 0.5 - 0.5;
            assert_eq!(
                cell.points,
                [
                    pos2(x, y),
                    pos2(x + 0.75, y),
                    pos2(x + 0.75, y + 0.5),
                    pos2(x, y + 0.5)
                ]
            );
        }
        assert!(
            cells
                .windows(2)
                .all(|pair| pair[0].fill.a() < pair[1].fill.a())
        );
        assert_eq!(cells[5].fill, Color32::BLUE);
        panel.ball_search_heatmap = EnabledLayer::new(None, false);
        panel.obstacles = EnabledLayer::new(None, false);
        panel.layers_changed = true;
        panel.update(&context)?;
        panel.update(&context)?;
        assert!(panel.presentation.is_none() && panel.data.is_none());
        Ok(())
    }
}
