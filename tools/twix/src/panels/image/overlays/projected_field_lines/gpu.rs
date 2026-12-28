use std::sync::{Arc, OnceLock};

use eframe::{egui, egui_wgpu, wgpu};

// Matches Uniforms in field.wgsl, including the padding on each matrix column.
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub(super) struct Uniforms {
    pub pixel_to_field: [[f32; 4]; 3],
    pub origin: [f32; 2],
    pub scale: f32,
    pub segment_count: u32,
    pub half_size: [f32; 2],
    pub center_radius: f32,
    pub corner_radius: f32,
    pub segments: [[f32; 4]; 21],
}

struct FieldPipeline(wgpu::RenderPipeline);

pub(crate) fn register_field_renderer(state: &egui_wgpu::RenderState) {
    let shader = state
        .device
        .create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Projected field lines"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(
                    include_str!("../../../field_markings.wgsl"),
                    "\n",
                    include_str!("field.wgsl")
                )
                .into(),
            ),
        });
    let pipeline = state
        .device
        .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Projected field lines"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: state.target_format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
    state
        .renderer
        .write()
        .callback_resources
        .insert(FieldPipeline(pipeline));
}

struct Bindings {
    buffer: wgpu::Buffer,
    group: wgpu::BindGroup,
}

#[derive(Default)]
pub(super) struct FieldRenderer {
    bindings: Arc<OnceLock<Bindings>>,
}

impl FieldRenderer {
    pub(super) fn callback(&self, rect: egui::Rect, uniforms: Uniforms) -> egui::PaintCallback {
        egui_wgpu::Callback::new_paint_callback(
            rect,
            FieldCallback {
                bindings: self.bindings.clone(),
                uniforms,
            },
        )
    }
}

struct FieldCallback {
    bindings: Arc<OnceLock<Bindings>>,
    uniforms: Uniforms,
}

impl egui_wgpu::CallbackTrait for FieldCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        screen: &egui_wgpu::ScreenDescriptor,
        _encoder: &mut wgpu::CommandEncoder,
        resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let Some(FieldPipeline(pipeline)) = resources.get() else {
            return Vec::new();
        };
        let bindings = self.bindings.get_or_init(|| {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Projected field uniforms"),
                size: size_of::<Uniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Projected field lines"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            });
            Bindings { buffer, group }
        });

        let mut uniforms = self.uniforms;
        uniforms.scale /= screen.pixels_per_point;
        queue.write_buffer(&bindings.buffer, 0, bytemuck::bytes_of(&uniforms));
        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        resources: &egui_wgpu::CallbackResources,
    ) {
        if let Some(FieldPipeline(pipeline)) = resources.get()
            && let Some(bindings) = self.bindings.get()
        {
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bindings.group, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}
