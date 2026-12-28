use crate::{
    graph::TopicCompletionQuery,
    panel::{Panel, PanelCreationContext, PanelUiContext},
    repaint::{ObservationContext, ObservationRepaint, RepaintOnUpdates},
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
use inputs::OverlayInput;
use linear_algebra::{point, vector};
use ros_z::{Message, message::WireDecoder, time::Time};
use ros_z_debug::{
    TargetIdentity, TopicReference,
    query::{
        Connection, Cursor, CursorHandle, CursorPosition, TimeEncoding, TimeProjection,
        TypedPlanObservation,
        plan::{self, Frame, Sample, Selection, Source, State, TopicSource},
    },
};
use ros2::sensor_msgs::image::Image as RosImage;
use serde_json::{Value, json};
use std::{num::NonZeroUsize, time::Instant};
use twix_visualization::{
    twix_painter::{Orientation, TwixPainter},
    zoom_and_pan::ZoomAndPanTransform,
};
use types::nv12_image::Nv12Image;

mod image_overlay;
mod inputs;
mod overlays;
pub(crate) use overlays::register_field_renderer;
mod playback;
use crate::panels::sample::SampleIdentity;
use playback::{LiveClock, Replay};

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
        let nv12 = is_nv12(context, &topic);
        Ok(Self {
            target,
            topic,
            nv12,
            generation: backend.presentation_identity().0,
        })
    }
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
    observation: TypedPlanObservation<Option<Frame>>,
    cursor: CursorHandle,
    playback: Playback,
    binding: Binding,
    _repaint: ObservationRepaint,
    render_cache: RenderedImageCache,
}

enum Playback {
    Live(LiveImage),
    Replay(Replay),
}

struct LiveImage {
    latest: TypedPlanObservation<Option<Time>>,
    watermark: Option<TypedPlanObservation<Option<Time>>>,
    next: TypedPlanObservation<Vec<Frame>>,
    clock: LiveClock,
}

impl LiveImage {
    fn new(
        connection: &Connection,
        cursor: &CursorHandle,
        images: &Source,
        inputs: &[OverlayInput],
    ) -> Result<Self, Report> {
        let times: Vec<_> = inputs
            .iter()
            .filter(|input| input.tracked)
            .map(|input| input.spec.source.latest(plan::cursor()).effective_time())
            .collect();
        let watermark = if times.is_empty() {
            None
        } else {
            Some(
                plan::available(times)
                    .min()
                    .observe(connection.backend.clone(), connection.cursor.clone())?,
            )
        };
        Ok(Self {
            watermark,
            latest: images
                .latest(plan::cursor())
                .effective_time()
                .observe(connection.backend.clone(), connection.cursor.clone())?,
            next: images
                .select(
                    Selection::After {
                        count: NonZeroUsize::MIN,
                    },
                    plan::cursor(),
                )
                .attach(inputs.iter().map(|input| input.spec.clone()))
                .observe(connection.backend.clone(), cursor.clone())?,
            clock: LiveClock::default(),
        })
    }

    fn watermark(&self) -> Option<Time> {
        match self.watermark.as_ref()?.snapshot().state {
            State::Ready(time) => time,
            _ => None,
        }
    }

    fn select(
        &mut self,
        now: Instant,
        cursor: &CursorHandle,
        observation: &TypedPlanObservation<Option<Frame>>,
    ) -> State<Option<Frame>> {
        let latest = match self.latest.snapshot().state {
            State::Ready(Some(time)) => time,
            State::Ready(None) => {
                self.clock = LiveClock::default();
                return State::Ready(None);
            }
            State::Failed(error) => return State::Failed(error),
            State::Pending => return State::Pending,
        };
        let watermark = self.watermark();
        let time = self.clock.advance(now, latest, watermark);
        cursor.advance(time);
        let floor = latest.saturating_sub(playback::MAX_LAG);
        match observation.snapshot().state {
            State::Ready(None) => {}
            State::Ready(Some(frame)) if frame.primary.record.time < floor => {}
            state => return state,
        }
        // No frame in [floor, cursor]: the next frame is the earliest within budget.
        match self.next.snapshot().state {
            State::Ready(mut frames) => {
                let next = frames.pop().filter(|f| f.primary.record.time <= latest);
                if let Some(frame) = &next {
                    self.clock.skip_to(now, frame.primary.record.time);
                }
                State::Ready(next)
            }
            State::Pending => State::Pending,
            State::Failed(error) => State::Failed(error),
        }
    }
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
            Playback::Live(live) => live.select(now, cursor, &self.observation),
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
            && matches!(old.playback, Playback::Live(_)) == (position.cursor == Cursor::Live)
        {
            return Ok(());
        }
        let supported =
            binding.topic == TopicReference::new(DEFAULT_IMAGE_TOPIC)?.resolve(&binding.target)?;
        let images = image_source(&binding.topic, binding.nv12)?;
        let connection = context.backend().query_connection();
        let _runtime = context.backend().runtime_handle().enter();
        let inputs = self.overlays.inputs(supported.then_some(&binding.target));
        let cursor = CursorHandle::new(position.cursor);
        let mut playback = match position.cursor {
            Cursor::Live => Playback::Live(LiveImage::new(&connection, &cursor, &images, &inputs)?),
            Cursor::At(_) => Playback::Replay(Replay::default()),
        };
        let observation = images
            .latest(plan::cursor())
            .attach(inputs.into_iter().map(|input| input.spec))
            .observe(connection.backend, cursor.clone())?;
        let repaint = match &playback {
            // Live ticks every 20 ms, so paced playback continues after input stops.
            Playback::Live(live) => live.latest.raw(),
            Playback::Replay(_) => observation.raw(),
        }
        .repaint_on_updates(context);
        // Keep shared Live feeds leased until their replacement is observing them.
        let render_cache = if let Some(old) = previous {
            if let (Playback::Live(new), Playback::Live(old)) = (&mut playback, &mut old.playback) {
                new.clock = std::mem::take(&mut old.clock);
            }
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
    use ros_z::pubsub::Publisher;
    use std::{sync::Arc, time::Duration};
    use tokio::runtime::Handle;
    use types::object_detection::{Object, RobocupObjectLabel};

    const TIMEOUT: Duration = Duration::from_secs(5);

    async fn wait_until(mut ready: impl FnMut() -> bool) {
        tokio::time::timeout(TIMEOUT, async {
            while !ready() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    fn observed(panel: &ImagePanel) -> &ObservedImage {
        panel.observation.as_ref().unwrap().as_ref().unwrap()
    }

    async fn image_context(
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

    fn black_image(frame_identifier: u32) -> Nv12Image {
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
        let panel = ImagePanel::new(context.clone());
        assert!(images.wait_for_subscribers(1, TIMEOUT).await);
        let capture_time = Time::from_nanos(10);
        images
            .publish(capture_time, &black_image(42))
            .await
            .unwrap();
        wait_until(|| {
            let State::Ready(Some(frame)) = observed(&panel).observation.snapshot().state else {
                return false;
            };
            assert_eq!(frame.primary.record.time, capture_time);
            assert_eq!(
                decode_color_image(&frame.primary).unwrap().pixels,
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_plays_intermediate_images_and_seeks_directly() {
        fn live(panel: &ImagePanel) -> &LiveImage {
            let Playback::Live(live) = &observed(panel).playback else {
                panic!("expected Live playback")
            };
            live
        }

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
        let first = Time::from_nanos(1_000_000_000);
        let skipped = first.saturating_add(Duration::from_millis(10));
        let matched = skipped.saturating_add(Duration::from_millis(10));
        let last = first.saturating_add(Duration::from_millis(100));
        let now = Instant::now();
        let before_history = first.saturating_sub(Duration::from_millis(10));
        objects.publish(before_history, &Vec::new()).await.unwrap();
        wait_until(|| live(&panel).watermark() == Some(before_history)).await;
        for (id, time) in [first, skipped, matched, last].into_iter().enumerate() {
            images.publish(time, &black_image(id as u32)).await.unwrap();
        }
        let step = |panel: &mut ImagePanel, ms, expected| {
            panel.refresh(&context, now + Duration::from_millis(ms), false);
            assert_eq!(
                observed(panel)
                    .render_cache
                    .displayed
                    .as_ref()
                    .unwrap()
                    .sample
                    .time(),
                expected
            );
        };
        wait_until(|| live(&panel).latest.snapshot().state == State::Ready(Some(last))).await;
        step(&mut panel, 0, first);
        objects.publish(matched, &Vec::new()).await.unwrap();
        wait_until(|| live(&panel).watermark() == Some(matched)).await;
        step(&mut panel, 10, skipped);
        step(&mut panel, 20, matched);

        // The floor is 50 ms: choose 100 ms, not the stale 20 ms or newest 250 ms.
        let newest = first.saturating_add(Duration::from_millis(250));
        images.publish(newest, &black_image(4)).await.unwrap();
        wait_until(|| live(&panel).latest.snapshot().state == State::Ready(Some(newest))).await;
        step(&mut panel, 25, last);
        step(&mut panel, 225, newest);

        let cursor = context.backend.query_connection().cursor;
        cursor.set(Cursor::At(skipped));
        step(&mut panel, 230, skipped);
    }
}
