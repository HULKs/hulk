use std::{env::current_dir, path::PathBuf, str::FromStr, sync::Arc};

use clap::Parser;
use color_eyre::{
    Result,
    eyre::{Context as _, ContextCompat as _},
};
use configuration::{
    Configuration,
    keybind_plugin::{self, KeybindSystem},
    keys::KeybindAction,
};
use eframe::{
    App, CreationContext, Frame, NativeOptions, Renderer, Storage,
    egui::{CentralPanel, Layout, Panel as EguiPanel, Ui},
    egui_wgpu::{WgpuConfiguration, WgpuSetup},
    emath::Align,
    run_native,
};
use hulk_widgets::CompletionEdit;
use layout::{FocusDirection, TwixLayout};
use log::{error, warn};
use panels::{
    AudioPanel, BehaviorTreePanel, ImagePanel, Map3DPanel, MapPanel, ParameterPanel, PlotPanel,
    TextPanel, TimelinePanel,
};
use repository::{Repository, inspect_version::check_for_update};
use tracing_subscriber::{EnvFilter, fmt, layer::SubscriberExt, util::SubscriberInitExt};
use visuals::Visuals;

use crate::{backend::RobotBackend, repaint::ObservationRepaint};

mod backend;
mod configuration;
mod graph;
mod layout;
mod panel;
mod panels;
mod presets;
mod repaint;
mod replay;
mod selectable_panel_macro;
mod topic_source;
mod visuals;

impl_selectable_panel!(
    TextPanel,
    ImagePanel,
    MapPanel,
    Map3DPanel,
    ParameterPanel,
    AudioPanel,
    BehaviorTreePanel,
    PlotPanel,
    TimelinePanel
);

#[derive(Debug, Clone, clap::Parser)]
struct Arguments {
    /// Target ROS-Z namespace, for example /42.
    namespace: Option<String>,

    /// Native Zenoh session configuration file.
    #[arg(long, env = "ZENOH_CONFIG", value_name = "PATH")]
    config: Option<PathBuf>,

    /// Replace the Zenoh connection endpoints (repeatable).
    #[arg(long, value_name = "ENDPOINT")]
    connect: Vec<String>,

    /// Alternative repository root for local Twix version checks.
    #[arg(long)]
    repository_root: Option<PathBuf>,

    /// Start with one blank workspace, ignoring the saved session.
    #[arg(long)]
    clear: bool,
}

impl Arguments {
    fn zenoh_config(&self) -> zenoh::Result<zenoh::Config> {
        let mut config = self
            .config
            .as_deref()
            .map(zenoh::Config::from_file)
            .transpose()?
            .unwrap_or_default();
        if !self.connect.is_empty() {
            config.insert_json5(
                "connect/endpoints",
                &serde_json::json!(self.connect).to_string(),
            )?;
        }
        Ok(config)
    }
}

struct TwixApp {
    layout: TwixLayout,
    namespace_editor: String,
    _graph_repaint: ObservationRepaint,
    visual: Visuals,
    backend: Arc<RobotBackend>,
    runtime: tokio::runtime::Runtime,
}

impl TwixApp {
    fn create(
        creation_context: &CreationContext,
        arguments: Arguments,
        runtime: tokio::runtime::Runtime,
        backend: Arc<RobotBackend>,
        configuration: Configuration,
    ) -> Self {
        let namespace_editor = backend.namespace();
        let graph_repaint = ObservationRepaint::graph(&backend, creation_context.egui_ctx.clone());
        if let Some(render_state) = &creation_context.wgpu_render_state {
            panels::register_field_renderer(render_state);
            if supports_bevy(&render_state.device) {
                creation_context.egui_ctx.data_mut(|data| {
                    data.insert_temp(panel::render_state_id(), render_state.clone());
                });
            }
        }

        let layout = TwixLayout::load(
            creation_context.storage,
            &creation_context.egui_ctx,
            &backend,
            arguments.clear,
        );

        keybind_plugin::register(&creation_context.egui_ctx);
        creation_context
            .egui_ctx
            .set_keybinds(Arc::new(configuration.keys));

        let visual = creation_context
            .storage
            .and_then(|storage| storage.get_string("style"))
            .and_then(|theme| Visuals::from_str(&theme).ok())
            .unwrap_or(Visuals::Dark);
        visual.set_visual(&creation_context.egui_ctx);

        Self {
            layout,
            namespace_editor,
            _graph_repaint: graph_repaint,
            visual,
            backend,
            runtime,
        }
    }
}

impl App for TwixApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut Frame) {
        let _runtime_guard = self.runtime.enter();
        let context = ui.ctx().clone();
        let shortcuts_enabled = !self.layout.dialog_open();

        EguiPanel::top("top_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.label("Namespace:");
                    let namespaces = self.backend.namespaces();
                    let namespace_response = ui
                        .add(
                            CompletionEdit::new(
                                ui.scope_id().with("namespace"),
                                &namespaces,
                                &mut self.namespace_editor,
                            )
                            .request_focus(
                                shortcuts_enabled
                                    && context.keybind_pressed(KeybindAction::FocusNamespace),
                            ),
                        )
                        .on_hover_text(
                            "Discovered namespaces. You can also enter a namespace manually.",
                        );

                    if (namespace_response.changed() || namespace_response.lost_focus())
                        && self.namespace_editor != self.backend.namespace()
                        && let Err(error) =
                            self.backend.set_namespace(self.namespace_editor.clone())
                    {
                        log::error!("failed to set namespace: {error:#}");
                        self.namespace_editor = self.backend.namespace();
                    }
                });

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.menu_button("Settings", |ui| {
                        ui.menu_button("Theme", |ui| {
                            ui.vertical(|ui| {
                                for visual in Visuals::iter() {
                                    if ui.button(visual.to_string()).clicked() {
                                        self.visual = visual;
                                        self.visual.set_visual(&context);
                                    }
                                }
                            })
                        });
                    });
                });
            })
        });

        self.backend.replay().update(&context, &self.backend);

        CentralPanel::default().show(ui, |ui| {
            let layout = &mut self.layout;
            if shortcuts_enabled {
                if context.keybind_pressed(KeybindAction::FocusPanel) {
                    layout.open_selector(&context);
                }
                for (action, direction) in [
                    (KeybindAction::FocusLeft, FocusDirection::Left),
                    (KeybindAction::FocusBelow, FocusDirection::Below),
                    (KeybindAction::FocusAbove, FocusDirection::Above),
                    (KeybindAction::FocusRight, FocusDirection::Right),
                ] {
                    if context.keybind_pressed(action) {
                        layout.focus(direction, &context);
                    }
                }
                if context.keybind_pressed(KeybindAction::FocusTopic) {
                    layout.focus_topic(&context);
                }
                if context.keybind_pressed(KeybindAction::OpenSplit) {
                    layout.open_split(&self.backend, &context);
                }
                if context.keybind_pressed(KeybindAction::OpenTab) {
                    layout.open_tab(&self.backend, &context);
                }
                if context.keybind_pressed(KeybindAction::DuplicateTab) {
                    layout.duplicate_focused(&self.backend, &context);
                }
                if context.keybind_pressed(KeybindAction::CloseTab) {
                    layout.close_focused(&self.backend, &context);
                }
                if context.keybind_pressed(KeybindAction::CloseAll) {
                    layout.reset(&self.backend, &context);
                }
            }
            layout.ui(ui, &self.backend);
        });
        self.layout.dialogs(&context);
        self.backend.replay().dispatch(&context, &self.backend);
    }

    fn save(&mut self, storage: &mut dyn Storage) {
        self.layout.save(storage);
        storage.set_string("namespace", self.backend.namespace());
        storage.set_string("style", self.visual.to_string());
    }
}

fn setup_logger() -> Result<()> {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,bevy_render=warn"));
    let layer = fmt::layer()
        .with_target(true)
        .with_thread_ids(false)
        .with_level(true)
        .with_file(false)
        .with_line_number(true)
        .compact();

    tracing_subscriber::registry()
        .with(filter)
        .with(layer)
        .try_init()
        .wrap_err("failed to initialize tracing subscriber")?;

    Ok(())
}

// Bevy's 3D pipeline needs nine storage buffers per shader stage, one above WGPU's default.
const BEVY_STORAGE_BUFFERS: u32 = 9;

fn supports_bevy(device: &eframe::wgpu::Device) -> bool {
    device.limits().max_storage_buffers_per_shader_stage >= BEVY_STORAGE_BUFFERS
}

fn wgpu_configuration() -> WgpuConfiguration {
    let mut config = WgpuConfiguration::default();
    if let WgpuSetup::CreateNew(setup) = &mut config.wgpu_setup {
        let previous = setup.device_descriptor.clone();
        setup.device_descriptor = Arc::new(move |adapter| {
            let mut descriptor = previous(adapter);
            let available = adapter.limits().max_storage_buffers_per_shader_stage;
            descriptor
                .required_limits
                .max_storage_buffers_per_shader_stage = BEVY_STORAGE_BUFFERS.min(available);
            descriptor
        });
    }
    config
}

fn main() -> eframe::Result<()> {
    color_eyre::install().expect("failed to install color-eyre");
    setup_logger().expect("failed to setup logger");
    let arguments = Arguments::parse();
    let zenoh_config = arguments
        .zenoh_config()
        .map_err(eframe::Error::AppCreation)?;
    let repository = arguments
        .repository_root
        .clone()
        .map(Repository::new)
        .map(Ok)
        .unwrap_or_else(|| {
            let current_directory = current_dir().wrap_err("failed to get current directory")?;
            Repository::find_root(current_directory).wrap_err("failed to find repository root")
        });
    match &repository {
        Ok(repository) => {
            if let Err(error) = check_for_update(
                env!("CARGO_PKG_VERSION"),
                repository.root.join("tools/twix/Cargo.toml"),
                "twix",
            ) {
                error!("{error:#}");
            }
        }
        Err(error) => {
            warn!("{error:#}");
        }
    }

    let configuration = Configuration::load()
        .unwrap_or_else(|error| panic!("failed to load configuration: {error}"));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to build Tokio runtime");
    let runtime_handle = runtime.handle().clone();

    run_native(
        "Twix",
        NativeOptions {
            renderer: Renderer::Wgpu,
            wgpu_options: wgpu_configuration(),
            ..Default::default()
        },
        Box::new(move |creation_context| {
            egui_extras::install_image_loaders(&creation_context.egui_ctx);
            egui_material_icons::initialize(&creation_context.egui_ctx);
            let namespace = arguments
                .namespace
                .clone()
                .or_else(|| creation_context.storage?.get_string("namespace"))
                .unwrap_or_else(|| "/".to_string());
            let backend = runtime.block_on(RobotBackend::new(
                runtime_handle.clone(),
                namespace,
                zenoh_config,
            ))?;
            Ok(Box::new(TwixApp::create(
                creation_context,
                arguments.clone(),
                runtime,
                Arc::new(backend),
                configuration,
            )))
        }),
    )
}

#[cfg(test)]
mod tests {
    use std::{env, fs};

    use super::*;

    #[test]
    fn connect_replaces_only_the_configured_endpoints() {
        let base = r#"{
            mode: "client",
            connect: { endpoints: ["tcp/127.0.0.1:7447"], timeout_ms: 500 },
            listen: { endpoints: ["tcp/127.0.0.1:0"] },
            scouting: { multicast: { enabled: false } },
        }"#;
        let path = env::temp_dir().join(format!("twix-connect-{}.json5", uuid::Uuid::new_v4()));
        fs::write(&path, base).unwrap();

        let mut command = vec!["twix", "/42", "--config", path.to_str().unwrap()];
        let without_connect = Arguments::parse_from(&command).zenoh_config();
        command.extend([
            "--connect",
            "tcp/10.0.24.42:7447",
            "--connect",
            "tcp/10.0.24.43:7447",
        ]);
        let with_connect = Arguments::parse_from(&command).zenoh_config();
        fs::remove_file(path).unwrap();

        let mut expected = serde_json::to_value(zenoh::Config::from_json5(base).unwrap()).unwrap();
        assert_eq!(
            serde_json::to_value(without_connect.unwrap()).unwrap(),
            expected
        );
        expected["connect"]["endpoints"] =
            serde_json::json!(["tcp/10.0.24.42:7447", "tcp/10.0.24.43:7447"]);
        assert_eq!(
            serde_json::to_value(with_connect.unwrap()).unwrap(),
            expected
        );
    }

    #[test]
    fn invalid_endpoint_is_rejected_during_config_construction() {
        let arguments = Arguments {
            namespace: None,
            config: None,
            connect: vec!["not-an-endpoint".to_owned()],
            repository_root: None,
            clear: false,
        };
        assert!(arguments.zenoh_config().is_err());
    }
}
