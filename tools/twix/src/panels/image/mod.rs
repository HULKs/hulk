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
        Cursor, CursorHandle, TimeEncoding, TimeProjection, TypedPlanObservation,
        plan::{self, Sample, Selection, Source, State, TopicSource},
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
use uuid::Uuid;

mod image_overlay;
mod inputs;
mod overlays;
mod playback;
use crate::panels::sample::SampleIdentity;
use playback::Playback;

pub const DEFAULT_IMAGE_TOPIC: &str = "inputs/left_image";

pub struct ImagePanel {
    topic_editor: String,
    focus_topic_requested: bool,
    topic: String,
    observation: Result<Option<ObservedImage>, String>,
    overlays: ImageOverlays,
    zoom_and_pan: ZoomAndPanTransform,
}

#[derive(PartialEq, Eq)]
struct Binding {
    namespace: String,
    topic: String,
    generation: u64,
    follow: bool,
    nv12: bool,
}

struct ObservedImage {
    observation: TypedPlanObservation<Option<Sample>>,
    pending: Option<(u64, Instant, Sample)>,
    live: Option<LiveImage>,
    supported: bool,
    binding: Binding,
    _repaint: ObservationRepaint,
    render_cache: RenderedImageCache,
}

struct LiveImage {
    latest: TypedPlanObservation<Option<Time>>,
    next: TypedPlanObservation<Vec<Sample>>,
    cursor: CursorHandle,
    playback: Playback,
}

impl ObservedImage {
    fn select(&mut self, now: Instant, watermark: Option<Time>) -> State<Option<Sample>> {
        let Some(live) = &mut self.live else {
            return self.observation.snapshot().state;
        };
        let latest = match live.latest.snapshot().state {
            State::Ready(Some(time)) => time,
            State::Ready(None) => {
                live.playback = Playback::default();
                return State::Ready(None);
            }
            State::Failed(error) => return State::Failed(error),
            State::Pending => return State::Pending,
        };
        let time = live.playback.advance(now, latest, watermark);
        live.cursor.advance(time);
        let floor = latest.saturating_sub(playback::MAX_LAG);
        match self.observation.snapshot().state {
            State::Ready(sample) if sample.as_ref().is_none_or(|s| s.record.time < floor) => {}
            state => return state,
        }
        // No frame in [floor, cursor]: the next frame is the earliest within budget.
        match live.next.snapshot().state {
            State::Ready(mut samples) => {
                let next = samples.pop().filter(|s| s.record.time <= latest);
                if let Some(sample) = &next {
                    live.playback.skip_to(now, sample.record.time);
                }
                State::Ready(next)
            }
            State::Pending => State::Pending,
            State::Failed(error) => State::Failed(error),
        }
    }
}

impl ImagePanel {
    fn binding(&self, context: &impl ObservationContext) -> (Binding, u64) {
        let namespace = context.backend().namespace();
        let topic = TargetIdentity::new(&namespace)
            .and_then(|identity| TopicReference::new(&self.topic)?.resolve(&identity));
        let nv12 = topic.is_ok_and(|name| {
            context
                .backend()
                .topics()
                .snapshot()
                .topics
                .iter()
                .any(|topic| topic.name == name && topic.type_info.name == Nv12Image::type_name())
        });
        let position = context.backend().query_connection().cursor.position();
        let binding = Binding {
            namespace,
            nv12,
            topic: self.topic.clone(),
            generation: context.backend().presentation_identity().0,
            follow: position.cursor == Cursor::Live,
        };
        (binding, position.revision)
    }

    fn recreate(&mut self, context: &impl ObservationContext, binding: Binding) {
        let result = (|| -> Result<Option<ObservedImage>, Report> {
            if self.topic.is_empty() {
                return Ok(None);
            }
            let identity = TargetIdentity::new(&binding.namespace)?;
            let topic = TopicReference::new(&self.topic)?.resolve(&identity)?;
            let supported =
                topic == TopicReference::new(DEFAULT_IMAGE_TOPIC)?.resolve(&identity)?;
            let images = Source::from(TopicSource::new(
                topic,
                if binding.nv12 {
                    TimeProjection::SourceTime
                } else {
                    TimeProjection::field(".header.stamp", TimeEncoding::RosTime)?
                },
            ));
            let connection = context.backend().query_connection();
            let _runtime = context.backend().runtime_handle().enter();
            let live = if binding.follow {
                let cursor = CursorHandle::new(Cursor::Live);
                Some(LiveImage {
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
                        .observe(connection.backend.clone(), cursor.clone())?,
                    cursor,
                    playback: Playback::default(),
                })
            } else {
                None
            };
            let cursor = live
                .as_ref()
                .map_or(connection.cursor, |live| live.cursor.clone());
            let observation = images
                .latest(plan::cursor())
                .observe(connection.backend, cursor)?;
            let repaint = match &live {
                // Live ticks every 20 ms, so paced playback continues after input stops.
                Some(live) => live.latest.raw(),
                None => observation.raw(),
            }
            .repaint_on_updates(context);
            let render_cache = match &mut self.observation {
                Ok(Some(old))
                    if old.binding.namespace == binding.namespace
                        && old.binding.topic == binding.topic
                        && old.binding.generation == binding.generation
                        && old.binding.nv12 == binding.nv12 =>
                {
                    std::mem::replace(&mut old.render_cache, RenderedImageCache::new())
                }
                _ => RenderedImageCache::new(),
            };
            Ok(Some(ObservedImage {
                observation,
                pending: None,
                live,
                supported,
                binding,
                _repaint: repaint,
                render_cache,
            }))
        })();
        self.observation = result.map_err(|error| format!("{error:#}"));
    }

    fn refresh(&mut self, context: &impl ObservationContext, now: Instant) {
        let (binding, revision) = self.binding(context);
        if self
            .observation
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .is_none_or(|observed| observed.binding != binding)
        {
            self.recreate(context, binding);
        }
        let Ok(Some(observed)) = &mut self.observation else {
            self.overlays.sync(context, false);
            return;
        };
        self.overlays.sync(context, observed.supported);
        // Continuous playback keeps its revision; a seek invalidates the waiting frame.
        let (state, deadline) = match observed.pending.take() {
            Some((rev, deadline, sample)) if rev == revision => {
                (State::Ready(Some(sample)), Some(deadline))
            }
            _ => (observed.select(now, self.overlays.watermark()), None),
        };
        let cache = &mut observed.render_cache;
        match state {
            State::Ready(Some(sample)) => {
                if observed.binding.follow
                    && cache
                        .sample
                        .as_ref()
                        .is_some_and(|old| sample.record.time < old.time)
                {
                    return;
                }
                let ready = self.overlays.ready(sample.record.time);
                let until = deadline.unwrap_or(now + playback::MAX_LAG);
                if !ready && !observed.binding.follow && cache.can_wait(&sample, now, until) {
                    observed.pending = Some((revision, until, sample));
                    context.egui_context().request_repaint_after(until - now);
                    return;
                }
                cache.refresh(&context.egui_context(), &sample);
                if deadline.is_some() {
                    // A newer image may already have arrived while overlays were pending.
                    context.egui_context().request_repaint();
                }
            }
            State::Ready(None) => cache.clear(),
            State::Failed(error) => cache.error = Some(error),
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
            topic_editor: topic.clone(),
            focus_topic_requested: false,
            topic,
            observation: Ok(None),
            overlays: ImageOverlays::new(context.value.and_then(|value| value.get("overlays"))),
            zoom_and_pan: context
                .value
                .and_then(|value| value.get("zoom_and_pan"))
                .and_then(|value| serde_json::from_value::<ZoomAndPanTransform>(value.clone()).ok())
                .unwrap_or_default(),
        };
        panel.refresh(&context, Instant::now());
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
            let response = ui.add(
                CompletionEdit::new(
                    ui.scope_id().with("image_topic"),
                    &completions,
                    &mut self.topic_editor,
                )
                .request_focus(std::mem::take(&mut self.focus_topic_requested)),
            );
            if response.changed() {
                self.topic = self.topic_editor.trim().to_string();
            }
            if self.overlays.ui(ui)
                && let Ok(Some(observed)) = &mut self.observation
            {
                observed.pending = None;
            }
            self.refresh(&context, Instant::now());
            let sample = self
                .observation
                .as_ref()
                .ok()
                .and_then(Option::as_ref)
                .and_then(|observed| observed.render_cache.sample.as_ref());
            if let Some(sample) = sample {
                ui.label(format_image_time(sample.time))
                    .on_hover_text("Capture time of the displayed image");
                ui.label(sample.type_name())
                    .on_hover_text("Subscribed image type");
            }
        });
    }

    fn ui(&mut self, ui: &mut Ui, _context: PanelUiContext<'_>) {
        if self.topic.is_empty() {
            ui.label("Enter an image topic.");
            return;
        }
        let observed = match &self.observation {
            Ok(Some(observed)) => observed,
            Ok(None) => {
                ui.label("No observation.");
                return;
            }
            Err(error) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
                return;
            }
        };
        if let Some(error) = &observed.render_cache.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let Some(texture) = &observed.render_cache.texture else {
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
        if let Some(sample) = &observed.render_cache.sample {
            let image_rect = eframe::egui::Rect::from_min_max(
                painter.transform_world_to_pixel(point![0.0, 0.0]),
                painter.transform_world_to_pixel(point![width as f32, height as f32]),
            );
            self.overlays
                .paint(&painter.with_clip_rect(image_rect), sample.time);
        }
        if let Some(position) = response.hover_pos() {
            let pixel = painter.transform_pixel_to_world(position);
            response.on_hover_text_at_pointer(format!("x: {:.1}, y: {:.1}", pixel.x(), pixel.y()));
        }
    }

    fn save(&self) -> Value {
        json!({
            "topic": self.topic,
            "overlays": self.overlays.save(),
            "zoom_and_pan": serde_json::to_value(&self.zoom_and_pan)
                .expect("failed to serialize image zoom and pan"),
        })
    }
}

fn decode_color_image(sample: &Sample) -> Result<ColorImage, Report> {
    let image = if sample.topic.type_info == Nv12Image::type_info() {
        <Nv12Image as Message>::Codec::deserialize(&sample.record.data)?
            .into_ros_image(Default::default())
    } else if sample.topic.type_info == RosImage::type_info() {
        <RosImage as Message>::Codec::deserialize(&sample.record.data)?
    } else {
        bail!(
            "unsupported image source type {}",
            sample.topic.type_info.name
        );
    };
    if image.width == 0 || image.height == 0 {
        bail!("image has no pixels");
    }
    let rgb: RgbImage = image.try_into()?;
    Ok(ColorImage::from_rgb(
        [rgb.width() as usize, rgb.height() as usize],
        rgb.as_raw(),
    ))
}

struct RenderedImageCache {
    sample: Option<SampleIdentity<'static>>,
    failed: Option<SampleIdentity<'static>>,
    texture: Option<TextureHandle>,
    error: Option<String>,
    texture_name: String,
}

impl RenderedImageCache {
    fn can_wait(&self, sample: &Sample, now: Instant, deadline: Instant) -> bool {
        let identity = SampleIdentity::from(sample);
        now < deadline
            && !self
                .sample
                .iter()
                .chain(&self.failed)
                .any(|old| *old == identity)
    }

    fn clear(&mut self) {
        self.sample = None;
        self.failed = None;
        self.texture = None;
        self.error = None;
    }

    fn new() -> Self {
        Self {
            sample: None,
            failed: None,
            texture: None,
            error: None,
            texture_name: format!("twix-image-{}", Uuid::new_v4().simple()),
        }
    }

    fn refresh(&mut self, context: &Context, sample: &Sample) -> bool {
        let identity = SampleIdentity::from(sample);
        if self.sample.as_ref().is_some_and(|old| *old == identity) {
            self.error = None;
            return true;
        }
        if self.failed.as_ref().is_some_and(|old| *old == identity) {
            return false;
        }
        match decode_color_image(sample) {
            Ok(image) => {
                self.sample = Some(identity.into_owned());
                self.failed = None;
                self.error = None;
                self.texture =
                    Some(context.load_texture(&self.texture_name, image, TextureOptions::NEAREST));
                true
            }
            Err(error) => {
                self.failed = Some(identity.into_owned());
                self.error = Some(error.to_string());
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

    async fn image_context(
        value: Option<&Value>,
    ) -> (PanelCreationContext<'_>, Publisher<Nv12Image>) {
        let namespace = format!("/plan_image_{}", Uuid::new_v4().simple());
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
            Duration::from_secs(5),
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
        let mut panel = ImagePanel::new(context.clone());
        let image = black_image(42);
        let capture_time = Time::from_nanos(10);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                images.publish(capture_time, &image).await.unwrap();
                panel.refresh(&context, Instant::now());
                let observed = panel.observation.as_ref().unwrap().as_ref().unwrap();
                if let State::Ready(Some(sample)) = observed.observation.snapshot().state {
                    assert_eq!(sample.record.time, capture_time);
                    assert_eq!(
                        decode_color_image(&sample).unwrap().pixels,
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
            let mut value = image(id, [255, 0, 0]);
            value.width = width;
            raw_sample("/image", id, id as i64, id as i64, &value)
        };
        let context = Context::default();
        let mut cache = RenderedImageCache::new();
        let good = sample(1, 1);
        let now = Instant::now();
        let deadline = now + playback::MAX_LAG;
        assert!(cache.can_wait(&good, now, deadline));
        assert!(!cache.can_wait(&good, deadline, deadline));
        let payload = Arc::downgrade(&good.record.data);
        assert!(cache.refresh(&context, &good));
        assert!(!cache.can_wait(&good, deadline, deadline + playback::MAX_LAG));
        drop(good);
        assert!(
            payload.upgrade().is_none(),
            "texture cache must retain identity, not the wire payload"
        );
        let texture = cache.texture.as_ref().unwrap().id();
        assert!(cache.refresh(&context, &sample(1, 1)));
        assert_eq!(cache.texture.as_ref().unwrap().id(), texture);
        let bad = sample(2, 0);
        let payload = Arc::downgrade(&bad.record.data);
        assert!(!cache.refresh(&context, &bad));
        drop(bad);
        assert!(
            payload.upgrade().is_none(),
            "failed images must not retain payload buffers either"
        );
        assert_eq!(cache.texture.as_ref().unwrap().id(), texture);
        assert!(cache.error.is_some());
        assert!(cache.refresh(&context, &sample(1, 1)));
        assert!(cache.error.is_none());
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
    async fn live_plays_intermediate_images_and_seeks_directly() {
        fn observed(panel: &ImagePanel) -> &ObservedImage {
            panel.observation.as_ref().unwrap().as_ref().unwrap()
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
        let timeout = Duration::from_secs(5);
        assert!(images.wait_for_subscribers(1, timeout).await);
        assert!(objects.wait_for_subscribers(1, timeout).await);
        let first = Time::from_nanos(1_000_000_000);
        let skipped = first.saturating_add(Duration::from_millis(10));
        let matched = skipped.saturating_add(Duration::from_millis(10));
        let last = first.saturating_add(Duration::from_millis(100));
        let shown_time = |panel: &ImagePanel| {
            observed(panel)
                .render_cache
                .sample
                .as_ref()
                .map(|sample| sample.time)
        };
        let now = Instant::now();
        let before_history = first.saturating_sub(Duration::from_millis(10));
        objects.publish(before_history, &Vec::new()).await.unwrap();
        tokio::time::timeout(timeout, async {
            while panel.overlays.watermark() != Some(before_history)
                || !observed(&panel).binding.nv12
            {
                panel.refresh(&context, now);
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        for (id, time) in [first, skipped, matched, last].into_iter().enumerate() {
            images.publish(time, &black_image(id as u32)).await.unwrap();
        }
        let latest = |panel: &ImagePanel| {
            observed(panel)
                .live
                .as_ref()
                .unwrap()
                .latest
                .snapshot()
                .state
        };
        tokio::time::timeout(timeout, async {
            while latest(&panel) != State::Ready(Some(last)) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        panel.refresh(&context, now);
        assert_eq!(shown_time(&panel), Some(first));
        objects.publish(matched, &Vec::new()).await.unwrap();
        tokio::time::timeout(timeout, async {
            while panel.overlays.watermark() != Some(matched) {
                panel.refresh(&context, now);
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        panel.refresh(&context, now + Duration::from_millis(10));
        assert_eq!(shown_time(&panel), Some(skipped));
        panel.refresh(&context, now + Duration::from_millis(20));
        assert_eq!(shown_time(&panel), Some(matched));

        // The floor is 50 ms: choose 100 ms, not the stale 20 ms or newest 250 ms.
        let newest = first.saturating_add(Duration::from_millis(250));
        images.publish(newest, &black_image(4)).await.unwrap();
        tokio::time::timeout(timeout, async {
            while latest(&panel) != State::Ready(Some(newest)) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        panel.refresh(&context, now + Duration::from_millis(25));
        assert_eq!(shown_time(&panel), Some(last));
        panel.refresh(&context, now + Duration::from_millis(225));
        assert_eq!(shown_time(&panel), Some(newest));

        let cursor = context.backend.query_connection().cursor;
        cursor.set(Cursor::At(skipped));
        panel.refresh(&context, now + Duration::from_millis(230));
        assert_eq!(shown_time(&panel), Some(skipped));
    }
}
