// ── GPU resources / paint callback ───────────────────────────────────────────

use std::sync::Arc;

use eframe::egui_wgpu::{self, CallbackTrait};
use eframe::wgpu;
use eframe::wgpu::util::DeviceExt;
use egui::Color32;
use log::{debug, info, warn};

use super::SurfaceMesh;
use super::shaders::{BLIT_WGSL, MESH_WGSL};

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct Vertex {
    position: [f32; 3],
    _pad0: f32,
    normal: [f32; 3],
    _pad1: f32,
}

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct CameraUniform {
    view_proj: [[f32; 4]; 4],
    camera_pos: [f32; 4],
    light_dir: [f32; 4],
    /// `.x` = global isodose alpha, applied by the shader to any material
    /// flagged with `params.w = 1.0`. It rides here rather than in the
    /// per-mesh material buffers because this uniform is rewritten every frame
    /// anyway — so dragging the transparency slider costs one small buffer
    /// write instead of re-uploading every vertex buffer in the scene.
    /// `.yzw` are reserved padding.
    extra: [f32; 4],
}

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct MaterialUniform {
    /// base_color.rgb, base_color.a = alpha for blending.
    base_color: [f32; 4],
    /// .x = ambient, .y = diffuse, .z = specular (currently unused),
    /// .w = 1.0 marks an isodose shell, whose alpha the shader scales by the
    /// live `CameraUniform::extra.x`. Every other material leaves it at 0.
    params: [f32; 4],
}

/// Persistent GPU state, stashed in egui_wgpu callback resources so it survives
/// across frames. Created once via `ensure_renderer`.
pub(super) struct GpuRenderer {
    pipeline_opaque: wgpu::RenderPipeline,
    pipeline_blend: wgpu::RenderPipeline,
    camera_buf: wgpu::Buffer,
    camera_bg: wgpu::BindGroup,
    material_bg_layout: wgpu::BindGroupLayout,

    // Per-mesh GPU state, indexed by generation; rebuilt when gen changes.
    cached: Option<GpuMeshes>,
    /// Generation that `cached` was built for; mismatches force re-upload.
    cached_generation: u64,

    // Offscreen targets for depth-tested rendering.
    offscreen: Option<OffscreenTargets>,
    /// Last requested offscreen size (logical pixels).
    last_size: (u32, u32),

    // Blit (sample offscreen into egui's render pass).
    blit_pipeline: wgpu::RenderPipeline,
    blit_sampler: wgpu::Sampler,
    blit_bg_layout: wgpu::BindGroupLayout,
    blit_bg: Option<wgpu::BindGroup>,
}

struct OffscreenTargets {
    /// Color texture is referenced via `color_view` for the render pass and
    /// via the blit bind group for sampling; the handle is retained so the GPU
    /// resource lives for the lifetime of the views that point at it.
    #[allow(dead_code)]
    color_tex: wgpu::Texture,
    color_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
}

struct GpuMeshes {
    skin: Option<GpuMesh>,
    bone: Option<GpuMesh>,
    structures: Vec<StructureGpuMesh>,
    /// Isodose shells, ascending by dose level — the order they are drawn in,
    /// so hotter levels paint over cooler ones.
    isodose: Vec<GpuMesh>,
}

struct GpuMesh {
    vbuf: wgpu::Buffer,
    ibuf: wgpu::Buffer,
    nidx: u32,
    material_bg: wgpu::BindGroup,
}

struct StructureGpuMesh {
    mesh: GpuMesh,
}

const OFFSCREEN_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

pub(in crate::ui::mpr_viewer) fn ensure_renderer(render_state: &egui_wgpu::RenderState) {
    let mut writer = render_state.renderer.write();
    if writer.callback_resources.get::<GpuRenderer>().is_some() {
        return;
    }
    let device = &render_state.device;
    let target_format = render_state.target_format;
    info!(
        "[3D] renderer init: max_buffer_size={} B",
        device.limits().max_buffer_size
    );

    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("three_d.mesh.wgsl"),
        source: wgpu::ShaderSource::Wgsl(MESH_WGSL.into()),
    });
    let blit_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("three_d.blit.wgsl"),
        source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()),
    });

    let camera_bg_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("three_d.camera.layout"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let material_bg_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("three_d.material.layout"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("three_d.pipeline_layout"),
        bind_group_layouts: &[Some(&camera_bg_layout), Some(&material_bg_layout)],
        immediate_size: 0,
    });

    let vertex_layout = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Vertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[
            wgpu::VertexAttribute {
                shader_location: 0,
                offset: 0,
                format: wgpu::VertexFormat::Float32x3,
            },
            wgpu::VertexAttribute {
                shader_location: 1,
                offset: 16,
                format: wgpu::VertexFormat::Float32x3,
            },
        ],
    };

    let pipeline_opaque = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("three_d.opaque"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[Some(vertex_layout.clone())],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: OFFSCREEN_FORMAT,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });

    let pipeline_blend = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("three_d.blend"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[Some(vertex_layout)],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: OFFSCREEN_FORMAT,
                blend: Some(wgpu::BlendState {
                    color: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::SrcAlpha,
                        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                        operation: wgpu::BlendOperation::Add,
                    },
                    alpha: wgpu::BlendComponent::OVER,
                }),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            // Test against depth so bone occludes back-facing skin, but do not
            // write — keeps order-independence within the transparent pass.
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });

    let camera_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("three_d.camera_buf"),
        size: std::mem::size_of::<CameraUniform>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let camera_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("three_d.camera_bg"),
        layout: &camera_bg_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: camera_buf.as_entire_binding(),
        }],
    });

    // Blit pipeline: samples the offscreen color into egui's render pass.
    let blit_bg_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("three_d.blit.layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let blit_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("three_d.blit.pipeline_layout"),
        bind_group_layouts: &[Some(&blit_bg_layout)],
        immediate_size: 0,
    });
    let blit_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("three_d.blit.pipeline"),
        layout: Some(&blit_layout),
        vertex: wgpu::VertexState {
            module: &blit_shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &blit_shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: target_format,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });
    let blit_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("three_d.blit.sampler"),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });

    let renderer = GpuRenderer {
        pipeline_opaque,
        pipeline_blend,
        camera_buf,
        camera_bg,
        material_bg_layout,
        cached: None,
        cached_generation: u64::MAX,
        offscreen: None,
        last_size: (0, 0),
        blit_pipeline,
        blit_sampler,
        blit_bg_layout,
        blit_bg: None,
    };
    writer.callback_resources.insert(renderer);
}

fn build_gpu_mesh(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    mesh: &SurfaceMesh,
    material: MaterialUniform,
    label: &str,
) -> Option<GpuMesh> {
    if mesh.indices.is_empty() {
        return None;
    }
    // A buffer over the device limit is a wgpu validation error, which wgpu
    // treats as fatal (panic). A dense iso-surface can get there — the MR
    // envelope of a 256×256×73 series produced 8.6M vertices ≈ 262 MiB
    // against the 256 MiB default — so drop the mesh instead of the app.
    let max = device.limits().max_buffer_size;
    let vbuf_bytes = (mesh.vertices.len() * std::mem::size_of::<Vertex>()) as u64;
    let ibuf_bytes = std::mem::size_of_val(mesh.indices.as_slice()) as u64;
    if vbuf_bytes > max || ibuf_bytes > max {
        warn!(
            "[3D] {label} mesh not uploaded: vertex buffer {vbuf_bytes} B / index buffer \
             {ibuf_bytes} B exceeds the device's max_buffer_size of {max} B"
        );
        return None;
    }
    let verts: Vec<Vertex> = mesh
        .vertices
        .iter()
        .zip(mesh.normals.iter())
        .map(|(p, n)| Vertex {
            position: *p,
            _pad0: 0.0,
            normal: *n,
            _pad1: 0.0,
        })
        .collect();
    let vbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(&format!("three_d.{label}.vbuf")),
        contents: bytemuck::cast_slice(&verts),
        usage: wgpu::BufferUsages::VERTEX,
    });
    let ibuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(&format!("three_d.{label}.ibuf")),
        contents: bytemuck::cast_slice(&mesh.indices),
        usage: wgpu::BufferUsages::INDEX,
    });
    let mat_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(&format!("three_d.{label}.mat")),
        contents: bytemuck::bytes_of(&material),
        usage: wgpu::BufferUsages::UNIFORM,
    });
    let material_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(&format!("three_d.{label}.material_bg")),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: mat_buf.as_entire_binding(),
        }],
    });
    Some(GpuMesh {
        vbuf,
        ibuf,
        nidx: mesh.indices.len() as u32,
        material_bg,
    })
}

fn log_mesh_aabb(label: &str, verts: Option<&[[f32; 3]]>) {
    let Some(v) = verts else {
        return;
    };
    if v.is_empty() {
        info!("[3D] aabb {label}: <empty>");
        return;
    }
    let mut mn = [f32::INFINITY; 3];
    let mut mx = [f32::NEG_INFINITY; 3];
    for p in v {
        for ax in 0..3 {
            if p[ax] < mn[ax] {
                mn[ax] = p[ax];
            }
            if p[ax] > mx[ax] {
                mx[ax] = p[ax];
            }
        }
    }
    info!(
        "[3D] aabb {label}: x=[{:.1},{:.1}] y=[{:.1},{:.1}] z=[{:.1},{:.1}] n_verts={}",
        mn[0],
        mx[0],
        mn[1],
        mx[1],
        mn[2],
        mx[2],
        v.len()
    );
}

// ── Paint callback ──────────────────────────────────────────────────────────

/// Visible to `mpr_viewer` (not just `three_d`): built and handed to
/// `egui_wgpu::Callback::new_paint_callback` from `info_pane/three_d_pane.rs`,
/// one module outside this one's parent.
pub(in super::super) struct ThreeDPaintCallback {
    pub(in super::super) view_proj: [[f32; 4]; 4],
    pub(in super::super) camera_pos: [f32; 3],
    pub(in super::super) light_dir: [f32; 3],
    pub(in super::super) generation: u64,
    pub(in super::super) viewport_size: (u32, u32),
    /// Opacity of the isodose shells in `[0, 1]`. Applied per frame through
    /// the camera uniform, so changing it never invalidates the mesh cache.
    pub(in super::super) isodose_alpha: f32,
    /// Snapshot of the CPU meshes — moved into the callback for upload when
    /// the GPU cache is out of date. `None` means "use whatever is cached".
    pub(in super::super) upload: Option<MeshUpload>,
}

/// Built every frame but read only when the GPU cache is stale, so the meshes
/// are shared rather than copied.
pub(in super::super) struct MeshUpload {
    pub(in super::super) skin: Option<Arc<SurfaceMesh>>,
    pub(in super::super) bone: Option<Arc<SurfaceMesh>>,
    pub(in super::super) structures: Vec<(Arc<SurfaceMesh>, Color32)>,
    /// Isodose shells with their dose-wash colours, ascending by level.
    pub(in super::super) isodose: Vec<(Arc<SurfaceMesh>, Color32)>,
}

impl CallbackTrait for ThreeDPaintCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen_descriptor: &egui_wgpu::ScreenDescriptor,
        encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let Some(renderer) = callback_resources.get_mut::<GpuRenderer>() else {
            return Vec::new();
        };

        // Upload fresh meshes if the generation moved on.
        if let Some(upload) = &self.upload
            && renderer.cached_generation != self.generation
        {
            info!(
                "[3D] gpu upload gen {} -> {}: skin_v={} bone_v={} structures={} isodose={}",
                renderer.cached_generation,
                self.generation,
                upload.skin.as_ref().map(|m| m.vertices.len()).unwrap_or(0),
                upload.bone.as_ref().map(|m| m.vertices.len()).unwrap_or(0),
                upload.structures.len(),
                upload.isodose.len(),
            );
            log_mesh_aabb("skin", upload.skin.as_ref().map(|m| m.vertices.as_slice()));
            log_mesh_aabb("bone", upload.bone.as_ref().map(|m| m.vertices.as_slice()));
            for (i, (m, _)) in upload.structures.iter().enumerate() {
                log_mesh_aabb(&format!("struct[{i}]"), Some(m.vertices.as_slice()));
            }
            let skin = upload.skin.as_ref().and_then(|m| {
                build_gpu_mesh(
                    device,
                    &renderer.material_bg_layout,
                    m,
                    MaterialUniform {
                        base_color: [0.95, 0.78, 0.66, 0.28],
                        params: [0.18, 0.9, 0.0, 0.0],
                    },
                    "skin",
                )
            });
            let bone = upload.bone.as_ref().and_then(|m| {
                build_gpu_mesh(
                    device,
                    &renderer.material_bg_layout,
                    m,
                    MaterialUniform {
                        base_color: [0.94, 0.92, 0.85, 1.0],
                        params: [0.22, 0.9, 0.0, 0.0],
                    },
                    "bone",
                )
            });
            let mut structures = Vec::with_capacity(upload.structures.len());
            for (i, (mesh, color)) in upload.structures.iter().enumerate() {
                let r = color.r() as f32 / 255.0;
                let g = color.g() as f32 / 255.0;
                let b = color.b() as f32 / 255.0;
                let material = MaterialUniform {
                    base_color: [r, g, b, 0.55],
                    params: [0.25, 0.85, 0.0, 0.0],
                };
                if let Some(gpu) = build_gpu_mesh(
                    device,
                    &renderer.material_bg_layout,
                    mesh,
                    material,
                    &format!("structure_{i}"),
                ) {
                    structures.push(StructureGpuMesh { mesh: gpu });
                }
            }
            // Isodose shells. `params.w = 1.0` hands the transparency to the
            // per-frame camera uniform; the base alpha carries a gentle ramp
            // so the *cooler, outer* shells are the more transparent ones.
            // Without it a nested set is a wall: each shell contributes two
            // blended faces, so with six levels at a flat alpha the hot spot
            // would sit behind ten of them and vanish. The slider still scales
            // the whole ramp, so it keeps meaning "how solid is the dose".
            let n_isodose = upload.isodose.len();
            let mut isodose = Vec::with_capacity(n_isodose);
            for (i, (mesh, color)) in upload.isodose.iter().enumerate() {
                let base_alpha = if n_isodose <= 1 {
                    1.0
                } else {
                    0.55 + 0.45 * (i as f32 / (n_isodose - 1) as f32)
                };
                let material = MaterialUniform {
                    base_color: [
                        color.r() as f32 / 255.0,
                        color.g() as f32 / 255.0,
                        color.b() as f32 / 255.0,
                        base_alpha,
                    ],
                    params: [0.22, 0.85, 0.0, 1.0],
                };
                if let Some(gpu) = build_gpu_mesh(
                    device,
                    &renderer.material_bg_layout,
                    mesh,
                    material,
                    &format!("isodose_{i}"),
                ) {
                    isodose.push(gpu);
                }
            }
            renderer.cached = Some(GpuMeshes {
                skin,
                bone,
                structures,
                isodose,
            });
            renderer.cached_generation = self.generation;
        }

        // (Re)allocate offscreen targets to match the viewport.
        // Access the egui_wgpu renderer to register/free our color view as a
        // texture. We need the renderer reference outside of callback_resources;
        // unfortunately it isn't passed in here. As a workaround we re-create the
        // offscreen targets via the device and store the views — we don't expose
        // them as egui textures, since we composite via the blit pipeline in
        // `paint()` below.
        let size = self.viewport_size;
        if renderer.offscreen.is_none() || renderer.last_size != size {
            renderer.last_size = (size.0.max(1), size.1.max(1));
            let color_tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("three_d.offscreen.color"),
                size: wgpu::Extent3d {
                    width: renderer.last_size.0,
                    height: renderer.last_size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: OFFSCREEN_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let color_view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("three_d.offscreen.depth"),
                size: wgpu::Extent3d {
                    width: renderer.last_size.0,
                    height: renderer.last_size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());

            renderer.blit_bg = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("three_d.blit.bg"),
                layout: &renderer.blit_bg_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&color_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&renderer.blit_sampler),
                    },
                ],
            }));

            renderer.offscreen = Some(OffscreenTargets {
                color_tex,
                color_view,
                depth_view,
            });
        }

        // Update camera uniform.
        let camera = CameraUniform {
            view_proj: self.view_proj,
            camera_pos: [
                self.camera_pos[0],
                self.camera_pos[1],
                self.camera_pos[2],
                1.0,
            ],
            light_dir: [self.light_dir[0], self.light_dir[1], self.light_dir[2], 0.0],
            extra: [self.isodose_alpha.clamp(0.0, 1.0), 0.0, 0.0, 0.0],
        };
        queue.write_buffer(&renderer.camera_buf, 0, bytemuck::bytes_of(&camera));

        // Render to offscreen. Black background matches the BEV / MPR slice
        // panels.
        let have_meshes = renderer.cached.is_some();
        if let (Some(off), Some(meshes)) = (renderer.offscreen.as_ref(), renderer.cached.as_ref()) {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("three_d.offscreen.pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &off.color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &off.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            pass.set_bind_group(0, &renderer.camera_bg, &[]);

            // Opaque pass: bone first.
            pass.set_pipeline(&renderer.pipeline_opaque);
            if let Some(b) = meshes.bone.as_ref() {
                pass.set_bind_group(1, &b.material_bg, &[]);
                pass.set_vertex_buffer(0, b.vbuf.slice(..));
                pass.set_index_buffer(b.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..b.nidx, 0, 0..1);
            }
            // RT structures: render in opaque pass with alpha blend disabled would
            // require their own pipeline. Treat them as translucent so the user
            // can see internal structures through skin/bone.
            pass.set_pipeline(&renderer.pipeline_blend);
            for s in &meshes.structures {
                pass.set_bind_group(1, &s.mesh.material_bg, &[]);
                pass.set_vertex_buffer(0, s.mesh.vbuf.slice(..));
                pass.set_index_buffer(s.mesh.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..s.mesh.nidx, 0, 0..1);
            }
            // Isodose shells over the structures, ascending by level: the blend
            // pipeline does not write depth, so paint order *is* layer order
            // for transparent geometry and the hotter levels end up on top.
            for d in &meshes.isodose {
                pass.set_bind_group(1, &d.material_bg, &[]);
                pass.set_vertex_buffer(0, d.vbuf.slice(..));
                pass.set_index_buffer(d.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..d.nidx, 0, 0..1);
            }
            // Skin last, blended on top of everything.
            if let Some(s) = meshes.skin.as_ref() {
                pass.set_bind_group(1, &s.material_bg, &[]);
                pass.set_vertex_buffer(0, s.vbuf.slice(..));
                pass.set_index_buffer(s.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..s.nidx, 0, 0..1);
            }
            let bone_n = meshes.bone.as_ref().map(|b| b.nidx).unwrap_or(0);
            let skin_n = meshes.skin.as_ref().map(|s| s.nidx).unwrap_or(0);
            debug!(
                "[3D] offscreen pass drew bone={} skin={} structures={} isodose={} viewport={}x{} cam=({:.1},{:.1},{:.1})",
                bone_n,
                skin_n,
                meshes.structures.len(),
                meshes.isodose.len(),
                self.viewport_size.0,
                self.viewport_size.1,
                self.camera_pos[0],
                self.camera_pos[1],
                self.camera_pos[2],
            );
        } else if !have_meshes {
            debug!("[3D] prepare: no cached meshes yet (offscreen render skipped)");
        }
        Vec::new()
    }

    fn paint(
        &self,
        info: egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &egui_wgpu::CallbackResources,
    ) {
        let Some(renderer) = callback_resources.get::<GpuRenderer>() else {
            debug!("[3D] paint: GpuRenderer missing from callback_resources");
            return;
        };
        let Some(blit_bg) = renderer.blit_bg.as_ref() else {
            debug!("[3D] paint: blit_bg missing (no offscreen target yet)");
            return;
        };
        // Explicitly set the viewport to the egui-requested pixel rect so the
        // NDC [-1,1] fullscreen quad maps to exactly our pane area, regardless
        // of how egui-wgpu has set up the surrounding render pass.
        let v = info.viewport_in_pixels();
        render_pass.set_viewport(
            v.left_px as f32,
            v.top_px as f32,
            v.width_px as f32,
            v.height_px as f32,
            0.0,
            1.0,
        );
        render_pass.set_pipeline(&renderer.blit_pipeline);
        render_pass.set_bind_group(0, blit_bg, &[]);
        render_pass.draw(0..4, 0..1);
    }
}
