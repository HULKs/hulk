use crate::{
    graph::TopicCompletionQuery,
    panel::{Panel, PanelCreationContext, PanelUiContext},
    repaint::{ObservationContext, ObservationRepaint, RepaintOnUpdates},
};
use chrono::{DateTime, Utc};
use color_eyre::{Report, eyre::bail};
use coordinate_systems::Pixel;
use eframe::egui::{ColorImage, Context, TextureHandle, TextureOptions, Ui};
use hulk_widgets::CompletionEdit;
use image::RgbImage;
use image_overlay::ImageOverlays;

use linear_algebra::{point, vector};
use ros_z::{Message, message::WireDecoder, time::Time};
use ros_z_debug::{
    TargetIdentity, TopicReference,
    query::{
        Cursor, CursorHandle, CursorPosition, TimeEncoding, TimeProjection, TypedPlanObservation,
        plan::{self, Frame, Sample, Source, State, TopicSource},
    },
};
use ros2::sensor_msgs::image::Image as RosImage;
use serde_json::{Value, json};
use std::time::Instant;
use twix_visualization::{
    twix_painter::{Orientation, TwixPainter},
    zoom_and_pan::ZoomAndPanTransform,
};
use types::nv12_image::Nv12Image;

mod image_overlay;
mod inputs;
mod overlays;
mod playback;
use crate::panels::sample::SampleIdentity;
use playback::Replay;

pub const DEFAULT_IMAGE_TOPIC: &str = "inputs/left_image";

pub struct ImagePanel {
    topic_editor: String,
    focus_topic_requested: bool,
    observation: Result<Option<ObservedImage>, String>,
    overlays: ImageOverlays,
    zoom_and_pan: ZoomAndPanTransform,
}

#[derive(PartialEq, Eq)]
struct Binding {
    target: TargetIdentity,
    topic: String,
    generation: u64,
    nv12: bool,
}

impl Binding {
    fn resolve(context: &impl ObservationContext, topic: &str) -> Result<Self, Report> {
        let backend = context.backend();
        let target = TargetIdentity::new(backend.namespace())?;
        let topic = TopicReference::new(topic)?.resolve(&target)?;
        let nv12 = backend
            .topics()
            .snapshot()
            .topics
            .iter()
            .any(|info| info.name == topic && info.type_info.name == Nv12Image::type_name());
        Ok(Self {
            target,
            topic,
            nv12,
            generation: backend.presentation_identity().0,
        })
    }

    fn source(&self) -> Result<Source, Report> {
        let projection = if self.nv12 {
            TimeProjection::SourceTime
        } else {
            TimeProjection::field(".header.stamp", TimeEncoding::RosTime)?
        };
        Ok(TopicSource::new(&self.topic, projection).into())
    }
}

struct ObservedImage {
    observation: TypedPlanObservation<Option<Frame>>,
    cursor: CursorHandle,
    playback: Playback,
    binding: Binding,
    _repaint: ObservationRepaint,
    render_cache: RenderedImageCache,
}

enum Playback {
    Live,
    Replay(Replay),
}

impl ObservedImage {
    fn select(
        &mut self,
        position: CursorPosition,
        now: Instant,
        context: &Context,
    ) -> State<Option<Frame>> {
        let cursor = &self.cursor;
        match &mut self.playback {
            Playback::Live => self.observation.snapshot().state,
            Playback::Replay(replay) => {
                replay.select(cursor, position, now, &self.render_cache, context, || {
                    let snapshot = self.observation.snapshot();
                    // A catch-up advance preserves the revision while the old request finishes.
                    if let Cursor::At(time) = cursor.position().cursor
                        && matches!(snapshot.state, State::Ready(_))
                        && !snapshot.raw.evaluation.valid_for.contains(time)
                    {
                        return State::Pending;
                    }
                    snapshot.state
                })
            }
        }
    }
}

impl ImagePanel {
    fn observe(
        &mut self,
        context: &impl ObservationContext,
        position: CursorPosition,
        overlays_changed: bool,
    ) -> Result<(), Report> {
        let topic = self.topic_editor.trim();
        if topic.is_empty() {
            self.overlays.update(None);
            self.observation = Ok(None);
            return Ok(());
        }
        let binding = Binding::resolve(context, topic)?;
        let previous = self
            .observation
            .as_mut()
            .ok()
            .and_then(Option::as_mut)
            .filter(|old| old.binding == binding);
        if !overlays_changed
            && let Some(old) = &previous
            && matches!(old.playback, Playback::Live) == (position.cursor == Cursor::Live)
        {
            return Ok(());
        }
        let supported =
            binding.topic == TopicReference::new(DEFAULT_IMAGE_TOPIC)?.resolve(&binding.target)?;
        let images = binding.source()?;
        let connection = context.backend().query_connection();
        let _runtime = context.backend().runtime_handle().enter();
        let inputs = self.overlays.inputs(supported.then_some(&binding.target));
        let cursor = CursorHandle::new(position.cursor);
        let playback = match position.cursor {
            Cursor::Live => Playback::Live,
            Cursor::At(_) => Playback::Replay(Replay::default()),
        };
        let preferences: Vec<_> = inputs
            .iter()
            .filter(|input| input.tracked)
            .map(|input| input.spec.source.latest(plan::cursor()).effective_time())
            .collect();
        let latest = images.latest(plan::cursor());
        let primary = if matches!(playback, Playback::Live) && !preferences.is_empty() {
            images
                .exact(plan::available(preferences).min())
                .or_else(latest)
        } else {
            latest
        };
        let observation = primary
            .attach(inputs.into_iter().map(|input| input.spec))
            .observe(connection.backend, cursor.clone())?;
        let repaint = observation.raw().repaint_on_updates(context);
        // Keep shared Live feeds leased until their replacement is observing them.
        let render_cache = if let Some(old) = previous {
            std::mem::take(&mut old.render_cache)
        } else {
            self.overlays.update(None);
            RenderedImageCache::default()
        };
        self.observation = Ok(Some(ObservedImage {
            observation,
            cursor,
            playback,
            binding,
            _repaint: repaint,
            render_cache,
        }));
        Ok(())
    }

    fn refresh(&mut self, context: &impl ObservationContext, now: Instant, overlays_changed: bool) {
        let position = context.backend().query_connection().cursor.position();
        if let Err(error) = self.observe(context, position, overlays_changed) {
            self.observation = Err(format!("{error:#}"));
            self.overlays.update(None);
            return;
        }
        let Ok(Some(observed)) = &mut self.observation else {
            return;
        };
        let context = context.egui_context();
        let state = observed.select(position, now, &context);
        let cache = &mut observed.render_cache;
        match state {
            State::Ready(Some(frame)) => {
                if position.cursor == Cursor::Live
                    && cache
                        .displayed
                        .as_ref()
                        .is_some_and(|old| frame.primary.record.time < old.sample.time())
                {
                    return;
                }
                if cache.refresh(&context, &frame.primary) {
                    self.overlays.update(Some(&frame));
                }
            }
            State::Ready(None) => {
                *cache = RenderedImageCache::default();
                self.overlays.update(None);
            }
            State::Failed(error) => cache.error = Some(ImageError::Query(error)),
            State::Pending => {}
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
        panel.refresh(&context, Instant::now(), false);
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
            self.refresh(&context, Instant::now(), overlays_changed);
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
        let Some(DisplayedImage { texture, sample }) = &observed.render_cache.displayed else {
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
        self.overlays
            .paint(&painter.with_clip_rect(image_rect), sample.time());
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
    if sample.topic.type_info == Nv12Image::type_info() {
        let image = <Nv12Image as Message>::Codec::deserialize(&sample.record.data)?;
        Ok(ColorImage::from_rgba_premultiplied(
            [image.width as usize, image.height as usize],
            &image.to_rgba()?,
        ))
    } else if sample.topic.type_info == RosImage::type_info() {
        let image = <RosImage as Message>::Codec::deserialize(&sample.record.data)?;
        if image.width == 0 || image.height == 0 {
            bail!("image has no pixels");
        }
        let rgb: RgbImage = image.try_into()?;
        Ok(ColorImage::from_rgb(
            [rgb.width() as usize, rgb.height() as usize],
            rgb.as_raw(),
        ))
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

    fn refresh(&mut self, context: &Context, sample: &Sample) -> bool {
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
    pub(super) use crate::panels::tests::raw_sample;
    use eframe::egui::Color32;
    use ros_z::time::Time;
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicU64, Ordering},
        },
        time::Duration,
    };
    use tokio::runtime::Handle;
    use types::{
        object_detection::{Object, RobocupObjectLabel},
        time_wrapper::TimeWrapper,
    };
    use uuid::Uuid;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn nv12_image_uses_publication_source_time() {
        let namespace = format!("/nv12_{}", Uuid::new_v4().simple());
        let backend = Arc::new(
            RobotBackend::isolated_for_test(Handle::current(), namespace.clone())
                .await
                .unwrap(),
        );
        let images = backend
            .node()
            .publisher::<Nv12Image>(&format!("{namespace}/{DEFAULT_IMAGE_TOPIC}"))
            .build()
            .await
            .unwrap();
        let context = PanelCreationContext {
            backend,
            value: None,
            egui_context: Context::default(),
        };
        let mut panel = ImagePanel::new(PanelCreationContext {
            backend: context.backend.clone(),
            value: None,
            egui_context: context.egui_context.clone(),
        });
        let image = Nv12Image {
            width: 2,
            height: 2,
            frame_identifier: 42,
            data: vec![16, 16, 16, 16, 128, 128],
        };
        let capture_time = Time::from_nanos(10);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                images.publish(capture_time, &image).await.unwrap();
                panel.refresh(&context, Instant::now(), false);
                let observed = panel.observation.as_ref().unwrap().as_ref().unwrap();
                if let State::Ready(Some(frame)) = observed.observation.snapshot().state {
                    assert_eq!(frame.primary.record.time, capture_time);
                    assert_eq!(
                        decode_color_image(&frame.primary).unwrap().pixels,
                        [Color32::BLACK; 4]
                    );
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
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
        assert!(cache.refresh(&context, &good));
        assert!(cache.is_displayed(&good));
        drop(good);
        assert!(
            payload.upgrade().is_none(),
            "texture cache must retain identity, not the wire payload"
        );
        let texture = cache.displayed.as_ref().unwrap().texture.id();
        assert!(cache.refresh(&context, &sample(1, 1)));
        assert_eq!(cache.displayed.as_ref().unwrap().texture.id(), texture);
        let bad = sample(2, 0);
        let payload = Arc::downgrade(&bad.record.data);
        assert!(!cache.refresh(&context, &bad));
        assert!(cache.failed(&bad));
        drop(bad);
        assert!(
            payload.upgrade().is_none(),
            "failed images must not retain payload buffers either"
        );
        assert_eq!(cache.displayed.as_ref().unwrap().texture.id(), texture);
        assert!(cache.error.is_some());
        assert!(cache.refresh(&context, &sample(1, 1)));
        assert!(cache.error.is_none());
        assert!(cache.refresh(&context, &sample(3, 1)));
        assert!(cache.is_displayed(&sample(3, 1)));
        assert_eq!(cache.displayed.as_ref().unwrap().texture.id(), texture);
    }

    fn image(time: u64, pixel: [u8; 3]) -> RosImage {
        let mut image = RosImage {
            width: 1,
            height: 1,
            step: 3,
            encoding: "rgb8".into(),
            data: pixel.to_vec(),
            ..Default::default()
        };
        image.header.stamp = Time::from_nanos(time as i64).to_wallclock().into();
        image
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn legacy_detection_schema_does_not_hold_back_live_images() {
        let namespace = format!("/wrong_overlay_{}", Uuid::new_v4().simple());
        let backend = Arc::new(
            RobotBackend::isolated_for_test(Handle::current(), namespace.clone())
                .await
                .unwrap(),
        );
        let node = backend.node();
        let images = node
            .publisher::<RosImage>(&format!("{namespace}/{DEFAULT_IMAGE_TOPIC}"))
            .build()
            .await
            .unwrap();
        let objects = node
            .publisher::<TimeWrapper<Vec<Object<RobocupObjectLabel>>>>(&format!(
                "{namespace}/detected_objects"
            ))
            .build()
            .await
            .unwrap();
        let saved = json!({"overlays":{"object_detection":{"active":true}}});
        let context = PanelCreationContext {
            backend,
            value: Some(&saved),
            egui_context: Context::default(),
        };
        let mut panel = ImagePanel::new(PanelCreationContext {
            backend: context.backend.clone(),
            value: Some(&saved),
            egui_context: context.egui_context.clone(),
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                images
                    .publish(node.clock().now(), &image(10, [255, 0, 0]))
                    .await
                    .unwrap();
                images
                    .publish(node.clock().now(), &image(20, [0, 255, 0]))
                    .await
                    .unwrap();
                objects
                    .publish(
                        node.clock().now(),
                        &TimeWrapper {
                            time: Time::from_nanos(10),
                            inner: Vec::new(),
                        },
                    )
                    .await
                    .unwrap();
                panel.refresh(&context, Instant::now(), false);
                if let State::Ready(Some(frame)) = panel
                    .observation
                    .as_ref()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .observation
                    .snapshot()
                    .state
                    && matches!(&frame.inputs[0], State::Failed(error) if error.contains("schema"))
                    && frame.primary.record.time == Time::from_nanos(20)
                {
                    assert_eq!(
                        decode_color_image(&frame.primary).unwrap().pixels,
                        [Color32::GREEN]
                    );
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sustained_live_plan_presents_matching_overlays_without_cursor_chasing() {
        let namespace = format!("/plan_image_{}", Uuid::new_v4().simple());
        let backend = Arc::new(
            RobotBackend::isolated_for_test(Handle::current(), namespace.clone())
                .await
                .unwrap(),
        );
        let node = backend.node();
        let images = node
            .publisher::<Nv12Image>(&format!("{namespace}/{DEFAULT_IMAGE_TOPIC}"))
            .build()
            .await
            .unwrap();
        let objects = node
            .publisher::<Vec<Object<RobocupObjectLabel>>>(&format!("{namespace}/detected_objects"))
            .build()
            .await
            .unwrap();
        let saved =
            json!({"overlays":{"object_detection":{"active":true},"horizon":{"active":true}}});
        let context = PanelCreationContext {
            backend: backend.clone(),
            value: Some(&saved),
            egui_context: Context::default(),
        };
        let mut panel = ImagePanel::new(PanelCreationContext {
            backend: backend.clone(),
            value: Some(&saved),
            egui_context: context.egui_context.clone(),
        });
        let paused = Arc::new(AtomicBool::new(false));
        let published = Arc::new(AtomicU64::new(0));
        let pause = paused.clone();
        let latest = published.clone();
        let publisher = tokio::spawn(async move {
            let mut time = 1u64;
            loop {
                if !pause.load(Ordering::Relaxed) {
                    images
                        .publish(
                            Time::from_nanos(time as i64),
                            &Nv12Image {
                                width: 2,
                                height: 2,
                                frame_identifier: time as u32,
                                data: vec![16, 16, 16, 16, 128, 128],
                            },
                        )
                        .await
                        .unwrap();
                    if time > 3 {
                        objects
                            .publish(
                                Time::from_nanos((time - 3) as i64),
                                &vec![Object::<RobocupObjectLabel>::from([
                                    0., 0., 1., 1., 0.9, 0.,
                                ])],
                            )
                            .await
                            .unwrap();
                    }
                    latest.store(time, Ordering::Relaxed);
                    time += 1;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        tokio::time::timeout(Duration::from_secs(8), async {
            let mut matched = 0;
            let mut previous = None;
            while matched < 20 {
                panel.refresh(&context, Instant::now(), false);
                let observed = panel.observation.as_ref().unwrap().as_ref().unwrap();
                if let State::Ready(Some(frame)) = observed.observation.snapshot().state {
                    // Detections follow all horizon inputs, which cannot gate this frame.
                    if let Some(State::Ready(records)) = frame.inputs.last()
                        && let Some(detection) = records.first()
                    {
                        assert_eq!(detection.record.source_time, frame.primary.record.time);
                        assert_eq!(frame.primary.topic.type_info, Nv12Image::type_info());
                        assert_eq!(
                            decode_color_image(&frame.primary).unwrap().pixels,
                            [Color32::BLACK; 4]
                        );
                        if previous != Some(frame.primary.record.time) {
                            matched += 1;
                            previous = Some(frame.primary.record.time);
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(17)).await;
            }
        })
        .await
        .unwrap();
        paused.store(true, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(30)).await;
        let time = Time::from_nanos(published.load(Ordering::Relaxed) as i64);
        backend.query_connection().cursor.set(Cursor::At(time));
        panel.refresh(&context, Instant::now(), false);
        let observed = panel.observation.as_ref().unwrap().as_ref().unwrap();
        let State::Ready(Some(frame)) = observed.observation.snapshot().state else {
            panic!("fixed frame missing")
        };
        assert_eq!(frame.primary.record.time, time);
        assert!(matches!(frame.inputs.last(), Some(State::Ready(records)) if records.is_empty()));
        let texture = observed
            .render_cache
            .displayed
            .as_ref()
            .unwrap()
            .texture
            .id();
        panel.refresh(&context, Instant::now(), false);
        assert_eq!(
            panel
                .observation
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap()
                .render_cache
                .displayed
                .as_ref()
                .unwrap()
                .texture
                .id(),
            texture
        );
        panel.topic_editor.clear();
        panel.refresh(&context, Instant::now(), false);
        assert!(matches!(panel.observation, Ok(None)));
        publisher.abort();
    }
}
