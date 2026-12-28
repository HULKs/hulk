use crate::{
    graph::TopicCompletionQuery,
    panel::{Panel, PanelCreationContext, PanelUiContext},
    panels::{presentation::Presentation, sample::SampleIdentity},
    repaint::ObservationContext,
};
use chrono::{DateTime, Utc};
use color_eyre::{
    Report,
    eyre::{OptionExt, bail},
};
use coordinate_systems::Pixel;
use eframe::egui::{ColorImage, Context, TextureHandle, TextureOptions, Ui};
use hulk_widgets::CompletionEdit;
use image::{DynamicImage, RgbImage, RgbaImage};
use image_overlay::ImageOverlays;
use linear_algebra::{point, vector};
use ros_z::{Message, message::WireDecoder, time::Time};
use ros_z_debug::{
    TargetIdentity, TopicReference,
    query::{
        Cursor, TimeEncoding, TimeProjection, frame,
        plan::{Sample, Source, TopicSource},
    },
};
use ros2::sensor_msgs::image::Image as RosImage;
use serde_json::{Value, json};
use twix_visualization::{
    twix_painter::{Orientation, TwixPainter},
    zoom_and_pan::ZoomAndPanTransform,
};
use types::nv12_image::Nv12Image;

mod image_overlay;
mod overlays;

pub(crate) use overlays::register_field_renderer;

pub const DEFAULT_IMAGE_TOPIC: &str = "inputs/left_image";

pub struct ImagePanel {
    topic_editor: String,
    focus_topic_requested: bool,
    observation: Result<Option<ObservedImage>, String>,
    overlays: ImageOverlays,
    zoom_and_pan: ZoomAndPanTransform,
}

pub(super) fn is_nv12(context: &impl ObservationContext, resolved_topic: &str) -> bool {
    context
        .backend()
        .topics()
        .snapshot()
        .topics
        .iter()
        .any(|info| info.name == resolved_topic && info.type_info.name == Nv12Image::type_name())
}

pub(super) fn image_source(topic: &str, nv12: bool) -> Result<Source, Report> {
    let projection = if nv12 {
        TimeProjection::SourceTime
    } else {
        TimeProjection::field(".header.stamp", TimeEncoding::RosTime)?
    };
    Ok(TopicSource::new(topic, projection).into())
}

struct ObservedImage {
    presentation: Presentation,
    topic: String,
    nv12: bool,
    render_cache: RenderedImageCache,
    diagnostics: Vec<String>,
}

impl ImagePanel {
    fn observe(
        &mut self,
        context: &impl ObservationContext,
        overlays_changed: bool,
    ) -> Result<(), Report> {
        let topic = self.topic_editor.trim();
        if topic.is_empty() {
            self.overlays.bind(None);
            self.observation = Ok(None);
            return Ok(());
        }
        let target = TargetIdentity::new(context.backend().namespace())?;
        let topic = TopicReference::new(topic)?.resolve(&target)?;
        let nv12 = is_nv12(context, &topic);
        let previous = self
            .observation
            .as_mut()
            .ok()
            .and_then(Option::as_mut)
            .filter(|old| {
                old.topic == topic && old.nv12 == nv12 && old.presentation.is_bound(context)
            });
        if previous.is_some() && !overlays_changed {
            return Ok(());
        }

        let mut query = frame(image_source(&topic, nv12)?);
        let supported = topic == TopicReference::new(DEFAULT_IMAGE_TOPIC)?.resolve(&target)?;
        if previous.is_none() {
            self.overlays.update(None);
        }
        self.overlays.bind(supported.then_some(&mut query));
        let presentation = Presentation::new(context, query)?;
        let render_cache = previous
            .map(|old| std::mem::take(&mut old.render_cache))
            .unwrap_or_default();
        self.observation = Ok(Some(ObservedImage {
            presentation,
            topic,
            nv12,
            render_cache,
            diagnostics: vec![],
        }));
        Ok(())
    }

    fn refresh(&mut self, context: &impl ObservationContext, overlays_changed: bool) {
        if let Err(error) = self.observe(context, overlays_changed) {
            self.observation = Err(format!("{error:#}"));
            self.overlays.bind(None);
            return;
        }
        let Ok(Some(observed)) = &mut self.observation else {
            return;
        };
        let cache = &mut observed.render_cache;
        match observed.presentation.update(context) {
            Ok(Some(frame)) => {
                observed.diagnostics = frame.diagnostics().to_vec();
                if let Some(sample) = frame.primary() {
                    let cursor = context
                        .backend()
                        .query_connection()
                        .cursor
                        .position()
                        .cursor;
                    if cache.refresh(&context.egui_context(), sample, cursor) {
                        self.overlays.update(Some(&frame));
                    }
                } else {
                    *cache = RenderedImageCache::default();
                    self.overlays.update(None);
                }
            }
            Err(error) => cache.error = Some(ImageError::Query(format!("{error:#}"))),
            Ok(None) => {}
        }
    }
}

impl Panel for ImagePanel {
    const STORAGE_ID: &'static str = "image";
    const DISPLAY_NAME: &'static str = "Image";
    const ICON: &'static str = egui_material_icons::icons::ICON_PHOTO_CAMERA.codepoint;

    fn new(context: PanelCreationContext<'_>) -> Self {
        let topic = context
            .value
            .and_then(|value| value.get("topic"))
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_IMAGE_TOPIC)
            .to_string();
        let mut panel = Self {
            topic_editor: topic,
            focus_topic_requested: false,
            observation: Ok(None),
            overlays: ImageOverlays::new(context.value.and_then(|value| value.get("overlays"))),
            zoom_and_pan: context
                .value
                .and_then(|value| value.get("zoom_and_pan"))
                .and_then(|value| serde_json::from_value::<ZoomAndPanTransform>(value.clone()).ok())
                .unwrap_or_default(),
        };
        panel.refresh(&context, false);
        panel
    }

    fn focus_topic(&mut self) {
        self.focus_topic_requested = true;
    }

    fn header_ui(&mut self, ui: &mut Ui, context: PanelUiContext<'_>) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Topic");
            let namespace = context.backend.namespace();
            let completions = {
                let topics = context.backend.topics().snapshot();
                TopicCompletionQuery::new(&namespace, &self.topic_editor)
                    .type_name(Nv12Image::type_name())
                    .type_name(RosImage::type_name())
                    .complete_topics(&topics.topics)
            };
            ui.add(
                CompletionEdit::new(
                    ui.scope_id().with("image_topic"),
                    &completions,
                    &mut self.topic_editor,
                )
                .request_focus(std::mem::take(&mut self.focus_topic_requested)),
            );
            let overlays_changed = self.overlays.ui(ui);
            self.refresh(&context, overlays_changed);
            if let Ok(Some(observed)) = &self.observation
                && let Some(DisplayedImage { sample, .. }) = &observed.render_cache.displayed
            {
                ui.label(format_image_time(sample.time()))
                    .on_hover_text("Capture time of the displayed image");
                ui.label(&sample.type_info.name)
                    .on_hover_text("Subscribed image type");
            }
        });
    }

    fn ui(&mut self, ui: &mut Ui, _context: PanelUiContext<'_>) {
        let observed = match &self.observation {
            Ok(Some(observed)) => observed,
            Ok(None) => {
                ui.label("Enter an image topic.");
                return;
            }
            Err(error) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
                return;
            }
        };
        if let Some(error) = &observed.render_cache.error {
            ui.colored_label(ui.visuals().error_fg_color, error.message());
        }
        for diagnostic in &observed.diagnostics {
            ui.colored_label(ui.visuals().error_fg_color, diagnostic);
        }
        let Some(DisplayedImage { texture, .. }) = &observed.render_cache.displayed else {
            ui.label("Waiting for first sample.");
            return;
        };
        let [width, height] = texture.size();
        let (response, mut painter) = TwixPainter::<Pixel>::allocate(
            ui,
            vector![width as f32, height as f32],
            point![0.0, 0.0],
            Orientation::LeftHanded,
        );
        self.zoom_and_pan.apply(ui, &mut painter, &response);
        painter.image(
            texture.id(),
            geometry::rectangle::Rectangle {
                min: point![0.0, 0.0],
                max: point![width as f32, height as f32],
            },
        );
        let image_rect = eframe::egui::Rect::from_min_max(
            painter.transform_world_to_pixel(point![0.0, 0.0]),
            painter.transform_world_to_pixel(point![width as f32, height as f32]),
        );
        self.overlays.paint(&painter.with_clip_rect(image_rect));
        if let Some(position) = response.hover_pos() {
            let pixel = painter.transform_pixel_to_world(position);
            response.on_hover_text_at_pointer(format!("x: {:.1}, y: {:.1}", pixel.x(), pixel.y()));
        }
    }

    fn save(&self) -> Value {
        json!({
            "topic": self.topic_editor.trim(),
            "overlays": self.overlays.save(),
            "zoom_and_pan": serde_json::to_value(&self.zoom_and_pan)
                .expect("failed to serialize image zoom and pan"),
        })
    }
}

fn decode_color_image(sample: &Sample) -> Result<ColorImage, Report> {
    let image = decode_image(sample)?;
    let size = [image.width() as usize, image.height() as usize];
    if let Some(rgb) = image.as_rgb8() {
        Ok(ColorImage::from_rgb(size, rgb))
    } else {
        Ok(ColorImage::from_rgba_premultiplied(
            size,
            &image.into_rgba8(),
        ))
    }
}

pub(super) fn decode_image(sample: &Sample) -> Result<DynamicImage, Report> {
    if sample.topic.type_info == Nv12Image::type_info() {
        let image = <Nv12Image as Message>::Codec::deserialize(&sample.record.data)?;
        let rgba = RgbaImage::from_raw(image.width, image.height, image.to_rgba()?)
            .ok_or_eyre("invalid decoded RGBA buffer")?;
        Ok(rgba.into())
    } else if sample.topic.type_info == RosImage::type_info() {
        let image = <RosImage as Message>::Codec::deserialize(&sample.record.data)?;
        if image.width == 0 || image.height == 0 {
            bail!("image has no pixels");
        }
        let rgb: RgbImage = image.try_into()?;
        if rgb.as_raw().len() != rgb.width() as usize * rgb.height() as usize * 3 {
            bail!("unexpected trailing RGB data");
        }
        Ok(rgb.into())
    } else {
        bail!(
            "unsupported image source type {}",
            sample.topic.type_info.name
        )
    }
}

struct DisplayedImage {
    sample: SampleIdentity,
    texture: TextureHandle,
}

#[derive(Default)]
struct RenderedImageCache {
    displayed: Option<DisplayedImage>,
    error: Option<ImageError>,
}

enum ImageError {
    Query(String),
    Decode(SampleIdentity, String),
}

impl ImageError {
    fn message(&self) -> &str {
        match self {
            Self::Query(message) | Self::Decode(_, message) => message,
        }
    }
}

impl RenderedImageCache {
    fn failed(&self, sample: &Sample) -> bool {
        matches!(&self.error, Some(ImageError::Decode(old, _)) if old.matches(sample))
    }

    fn is_displayed(&self, sample: &Sample) -> bool {
        self.displayed
            .as_ref()
            .is_some_and(|old| old.sample.matches(sample))
    }

    fn refresh(&mut self, context: &Context, sample: &Sample, cursor: Cursor) -> bool {
        // An overlay rebuild starts a new presentation with no previous exposure.
        if cursor == Cursor::Live
            && self
                .displayed
                .as_ref()
                .is_some_and(|old| sample.record.time < old.sample.time())
        {
            return false;
        }
        if self.is_displayed(sample) {
            self.error = None;
            return true;
        }
        if self.failed(sample) {
            return false;
        }
        match decode_color_image(sample) {
            Ok(image) => {
                if let Some(displayed) = &mut self.displayed {
                    displayed.texture.set(image, TextureOptions::NEAREST);
                    displayed.sample = sample.into();
                } else {
                    self.displayed = Some(DisplayedImage {
                        sample: sample.into(),
                        texture: context.load_texture(
                            &sample.topic.name,
                            image,
                            TextureOptions::NEAREST,
                        ),
                    });
                }
                self.error = None;
                true
            }
            Err(error) => {
                self.error = Some(ImageError::Decode(sample.into(), error.to_string()));
                false
            }
        }
    }
}

fn format_image_time(time: Time) -> String {
    let nanos = time.as_nanos();
    // ROS image stamps can use a simulation timeline. Do not turn small values
    // into misleading dates in 1970. Calendar timestamps use an explicit timezone.
    const UNIX_2000_NANOS: i64 = 946_684_800_000_000_000;
    if nanos >= UNIX_2000_NANOS {
        DateTime::<Utc>::from_timestamp_nanos(nanos)
            .format("%Y-%m-%d %H:%M:%S%.3f UTC")
            .to_string()
    } else {
        format!("{}.{:09} s", nanos / 1_000_000_000, nanos % 1_000_000_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::RobotBackend;
    use crate::panels::tests::raw_sample;
    use eframe::egui::Color32;
    use ros_z::pubsub::Publisher;
    use ros_z_debug::query::topic;
    use std::{sync::Arc, time::Duration};
    use tokio::runtime::Handle;
    use types::object_detection::{Object, RobocupObjectLabel};

    pub(super) const TIMEOUT: Duration = Duration::from_secs(5);

    async fn wait_until(mut ready: impl FnMut() -> bool) {
        tokio::time::timeout(TIMEOUT, async {
            while !ready() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    fn observed_mut(panel: &mut ImagePanel) -> &mut ObservedImage {
        panel.observation.as_mut().unwrap().as_mut().unwrap()
    }

    pub(super) async fn image_context(
        value: Option<&Value>,
    ) -> (PanelCreationContext<'_>, Publisher<Nv12Image>) {
        let namespace = format!("/plan_image_{}", uuid::Uuid::new_v4().simple());
        let backend = Arc::new(
            RobotBackend::isolated_for_test(Handle::current(), namespace.clone())
                .await
                .unwrap(),
        );
        let image_topic = format!("{namespace}/{DEFAULT_IMAGE_TOPIC}");
        let images = backend
            .node()
            .publisher::<Nv12Image>(&image_topic)
            .build()
            .await
            .unwrap();
        // The panel chooses its timestamp projection from the catalog at creation.
        let mut catalog = backend.topics().subscribe_updates();
        tokio::time::timeout(
            TIMEOUT,
            catalog.wait_for(|snapshot| {
                snapshot.topics.iter().any(|topic| {
                    topic.name == image_topic && topic.type_info.name == Nv12Image::type_name()
                })
            }),
        )
        .await
        .expect("NV12 image topic was not discovered")
        .unwrap();
        let context = PanelCreationContext {
            backend,
            value,
            egui_context: Context::default(),
        };
        (context, images)
    }

    pub(super) fn black_image(frame_identifier: u32) -> Nv12Image {
        Nv12Image {
            width: 2,
            height: 2,
            frame_identifier,
            data: vec![16, 16, 16, 16, 128, 128],
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn nv12_image_uses_publication_source_time() {
        let (context, images) = image_context(None).await;
        let mut panel = ImagePanel::new(context.clone());
        assert!(images.wait_for_subscribers(1, TIMEOUT).await);
        let capture_time = Time::from_nanos(10);
        images
            .publish(capture_time, &black_image(42))
            .await
            .unwrap();
        wait_until(|| {
            let Ok(Some(frame)) = observed_mut(&mut panel).presentation.update(&context) else {
                return false;
            };
            let Some(sample) = frame.primary() else {
                return false;
            };
            assert_eq!(sample.record.time, capture_time);
            assert_eq!(
                decode_color_image(sample).unwrap().pixels,
                [Color32::BLACK; 4]
            );
            true
        })
        .await;
    }

    #[test]
    fn image_cache_preserves_good_texture_and_reuses_selected_publication() {
        let sample = |id, width| {
            let value = RosImage {
                width,
                height: 1,
                step: 3,
                encoding: "rgb8".into(),
                data: vec![255, 0, 0],
                ..Default::default()
            };
            raw_sample("/image", id, id as i64, id as i64, &value)
        };
        let context = Context::default();
        let mut cache = RenderedImageCache::default();
        let good = sample(1, 1);
        assert!(!cache.is_displayed(&good));
        let payload = Arc::downgrade(&good.record.data);
        assert!(cache.refresh(&context, &good, Cursor::Live));
        assert!(cache.is_displayed(&good));
        drop(good);
        assert!(
            payload.upgrade().is_none(),
            "texture cache must retain identity, not the wire payload"
        );
        let texture = cache.displayed.as_ref().unwrap().texture.id();
        assert!(cache.refresh(&context, &sample(1, 1), Cursor::Live));
        assert_eq!(cache.displayed.as_ref().unwrap().texture.id(), texture);
        let mut republished = sample(1, 1);
        Arc::make_mut(&mut republished.record).publication = Some(([2; 16], 1));
        assert!(!cache.is_displayed(&republished));
        let bad = sample(2, 0);
        let payload = Arc::downgrade(&bad.record.data);
        assert!(!cache.refresh(&context, &bad, Cursor::Live));
        assert!(cache.failed(&bad));
        drop(bad);
        assert!(
            payload.upgrade().is_none(),
            "failed images must not retain payload buffers either"
        );
        assert_eq!(cache.displayed.as_ref().unwrap().texture.id(), texture);
        assert!(cache.error.is_some());
        assert!(cache.refresh(&context, &sample(1, 1), Cursor::Live));
        assert!(cache.error.is_none());
        assert!(cache.refresh(&context, &sample(3, 1), Cursor::Live));
        assert!(!cache.refresh(&context, &sample(1, 1), Cursor::Live));
        assert!(cache.is_displayed(&sample(3, 1)));
        assert!(cache.refresh(&context, &sample(1, 1), Cursor::At(Time::from_nanos(1))));
        assert_eq!(cache.displayed.as_ref().unwrap().texture.id(), texture);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_prefers_matching_detections_and_replay_seeks_directly() {
        let saved =
            json!({"overlays":{"object_detection":{"active":true},"horizon":{"active":true}}});
        let (context, images) = image_context(Some(&saved)).await;
        let namespace = context.backend.namespace();
        let objects = context
            .backend
            .node()
            .publisher::<Vec<Object<RobocupObjectLabel>>>(&format!("{namespace}/detected_objects"))
            .build()
            .await
            .unwrap();
        let mut panel = ImagePanel::new(context.clone());
        assert!(images.wait_for_subscribers(1, TIMEOUT).await);
        assert!(objects.wait_for_subscribers(1, TIMEOUT).await);
        let mut detections = topic::<Vec<Object<RobocupObjectLabel>>>("detected_objects")
            .latest()
            .observe(&context.backend.query_connection(), &namespace)
            .unwrap();
        let matched = context.backend.node().clock().now();
        let first = matched.saturating_sub(Duration::from_millis(20));
        let last = first.saturating_add(Duration::from_millis(100));
        let detection = Object::from([0.0, 0.0, 2.0, 2.0, 0.95, 0.0]);
        objects.publish(matched, &vec![detection]).await.unwrap();
        wait_until(|| detections.snapshot().unwrap().is_some()).await;
        for (id, time) in [first, matched, last].into_iter().enumerate() {
            images.publish(time, &black_image(id as u32)).await.unwrap();
        }
        let displayed = |panel: &mut ImagePanel, time| {
            panel.refresh(&context, false);
            observed_mut(panel)
                .render_cache
                .displayed
                .as_ref()
                .is_some_and(|image| image.sample.time() == time)
        };
        let draws_detection = |panel: &ImagePanel| {
            let output = Context::default().run_ui(Default::default(), |ui| {
                let (_, painter) = TwixPainter::allocate(
                    ui,
                    vector![2.0, 2.0],
                    point![0.0, 0.0],
                    Orientation::LeftHanded,
                );
                panel.overlays.paint(&painter);
            });
            output
                .shapes
                .iter()
                .any(|s| matches!(s.shape, eframe::egui::Shape::Text(_)))
        };
        wait_until(|| displayed(&mut panel, matched) && draws_detection(&panel)).await;
        let texture = |panel: &mut ImagePanel| {
            observed_mut(panel)
                .render_cache
                .displayed
                .as_ref()
                .map(|image| image.texture.id())
        };
        let original = texture(&mut panel);
        panel.observe(&context, true).unwrap();
        assert_eq!(texture(&mut panel), original);
        assert!(draws_detection(&panel));

        let cursor = context.backend.query_connection().cursor;
        for time in [first, last] {
            cursor.set(Cursor::At(time));
            panel.observe(&context, false).unwrap();
            assert!(texture(&mut panel).is_none());
            assert!(!draws_detection(&panel));
            wait_until(|| displayed(&mut panel, time)).await;
        }
    }
}
