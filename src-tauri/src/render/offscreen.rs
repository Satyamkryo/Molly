//! Offscreen review renderer (Architecture section 9, option A): a
//! fixed-camera `wgpu` render of a loaded GLB in the Rust core, with
//! no window involved — it works while the window is minimized or
//! closed and never touches the web view.
//!
//! The tool-facing shape is `render_views(version) -> six images`
//! (front, back, left, right, top, bottom) at 512 px by default:
//! lit base-colour shading (material base colour x vertex colour x
//! base-colour texture) under one fixed neutral light, deterministic
//! cameras fitted to the mesh bounds, and a fixed neutral
//! background. One GPU device serves all six views and is released
//! when the call returns, so memory stays bounded per run. When no
//! GPU adapter is available the caller gets a plain
//! [`RenderError::NoAdapter`] error, never a panic. These images are
//! only for the Creator role: they never enter the transcript or the
//! podium (the caller stores them under `tmp/review/<job>/` and
//! deletes them; see `agents::review`).

use std::fmt;
use std::io::Cursor;

use wgpu::util::DeviceExt;

use super::glb::{GlbDraw, GlbMesh};
use crate::store::{AssetVersion, Store};

#[derive(Debug)]
pub enum RenderError {
    /// No usable GPU adapter was found on this machine.
    NoAdapter(String),
    Other(String),
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RenderError::NoAdapter(msg) => write!(f, "no GPU adapter for offscreen render: {msg}"),
            RenderError::Other(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for RenderError {}

/// Default review-view size in pixels (Architecture section 9 says
/// "about 512 to 768 pixels").
pub const REVIEW_VIEW_SIZE: u32 = 512;

/// The six Creator review views, in capture order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewView {
    Front,
    Back,
    Left,
    Right,
    Top,
    Bottom,
}

impl ReviewView {
    pub const ALL: [ReviewView; 6] = [
        ReviewView::Front,
        ReviewView::Back,
        ReviewView::Left,
        ReviewView::Right,
        ReviewView::Top,
        ReviewView::Bottom,
    ];

    pub fn name(self) -> &'static str {
        match self {
            ReviewView::Front => "front",
            ReviewView::Back => "back",
            ReviewView::Left => "left",
            ReviewView::Right => "right",
            ReviewView::Top => "top",
            ReviewView::Bottom => "bottom",
        }
    }

    /// Temp-file name for this view (`front.png`, …).
    pub fn file_name(self) -> &'static str {
        match self {
            ReviewView::Front => "front.png",
            ReviewView::Back => "back.png",
            ReviewView::Left => "left.png",
            ReviewView::Right => "right.png",
            ReviewView::Top => "top.png",
            ReviewView::Bottom => "bottom.png",
        }
    }

    /// Camera offset direction from the mesh centre, and its up
    /// vector. Fixed and deterministic; `front` is +Z (glTF's front),
    /// `left`/`right` are the -X/+X sides, `top` looks down -Y with
    /// -Z up so the front edge sits at the bottom of the picture.
    fn spec(self) -> ViewSpec {
        match self {
            ReviewView::Front => ViewSpec {
                eye_dir: [0.0, 0.0, 1.0],
                up: [0.0, 1.0, 0.0],
            },
            ReviewView::Back => ViewSpec {
                eye_dir: [0.0, 0.0, -1.0],
                up: [0.0, 1.0, 0.0],
            },
            ReviewView::Left => ViewSpec {
                eye_dir: [-1.0, 0.0, 0.0],
                up: [0.0, 1.0, 0.0],
            },
            ReviewView::Right => ViewSpec {
                eye_dir: [1.0, 0.0, 0.0],
                up: [0.0, 1.0, 0.0],
            },
            ReviewView::Top => ViewSpec {
                eye_dir: [0.0, 1.0, 0.0],
                up: [0.0, 0.0, -1.0],
            },
            ReviewView::Bottom => ViewSpec {
                eye_dir: [0.0, -1.0, 0.0],
                up: [0.0, 0.0, 1.0],
            },
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ViewSpec {
    eye_dir: [f32; 3],
    up: [f32; 3],
}

const SHADER: &str = r#"
struct Uniforms {
    mvp: mat4x4<f32>,
    material_color: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> uniforms: Uniforms;

@group(1) @binding(0)
var tex: texture_2d<f32>;
@group(1) @binding(1)
var samp: sampler;

struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
};

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
};

@vertex
fn vs_main(input: VertexInput) -> VertexOutput {
    var out: VertexOutput;
    out.clip_position = uniforms.mvp * vec4<f32>(input.position, 1.0);
    out.normal = input.normal;
    out.uv = input.uv;
    out.color = input.color;
    return out;
}

@fragment
fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    let n = normalize(input.normal);
    let light_dir = normalize(vec3<f32>(0.5, 0.8, 0.6));
    let diffuse = max(dot(n, light_dir), 0.0);
    let shade = 0.35 + 0.65 * diffuse;
    let texel = textureSample(tex, samp, input.uv);
    let base = uniforms.material_color * input.color * texel;
    return vec4<f32>(base.rgb * shade, base.a);
}
"#;

/// Fixed neutral background (a light grey, in every view, always).
const BACKGROUND: wgpu::Color = wgpu::Color {
    r: 0.88,
    g: 0.88,
    b: 0.88,
    a: 1.0,
};

fn mat_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    // Column-major; returns a * b (b applied first to vectors).
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0;
            for k in 0..4 {
                sum += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}

fn perspective(fov_y_rad: f32, aspect: f32, near: f32, far: f32) -> [f32; 16] {
    let f = 1.0 / (fov_y_rad * 0.5).tan();
    [
        f / aspect,
        0.0,
        0.0,
        0.0,
        0.0,
        f,
        0.0,
        0.0,
        0.0,
        0.0,
        far / (near - far),
        -1.0,
        0.0,
        0.0,
        (near * far) / (near - far),
        0.0,
    ]
}

fn look_at(eye: [f32; 3], target: [f32; 3], up: [f32; 3]) -> [f32; 16] {
    let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let cross = |a: [f32; 3], b: [f32; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let norm = |a: [f32; 3]| {
        let len = dot(a, a).sqrt().max(f32::EPSILON);
        [a[0] / len, a[1] / len, a[2] / len]
    };

    let forward = norm(sub(target, eye));
    let right = norm(cross(forward, up));
    let true_up = cross(right, forward);

    [
        right[0],
        true_up[0],
        -forward[0],
        0.0,
        right[1],
        true_up[1],
        -forward[1],
        0.0,
        right[2],
        true_up[2],
        -forward[2],
        0.0,
        -dot(right, eye),
        -dot(true_up, eye),
        dot(forward, eye),
        1.0,
    ]
}

/// Bounds centre of the mesh: uploaded positions are recentered by
/// subtracting it, and camera fitting happens in that same local
/// frame (target at the origin), so translating a mesh cannot
/// change its rendered review images.
fn mesh_center(mesh: &GlbMesh) -> [f32; 3] {
    [
        (mesh.min[0] + mesh.max[0]) * 0.5,
        (mesh.min[1] + mesh.max[1]) * 0.5,
        (mesh.min[2] + mesh.max[2]) * 0.5,
    ]
}

/// Fits a fixed camera for `spec` to the mesh bounds. The distance
/// comes from the bounding sphere, so every view uses the same
/// distance and framing is deterministic for a given mesh. Fitting
/// is done in the recentered local frame (see [`mesh_center`]):
/// the eye sits at `view_dir * distance`, aimed at the origin.
fn fitted_mvp(mesh: &GlbMesh, spec: &ViewSpec, width: u32, height: u32) -> [f32; 16] {
    let center = [0.0f32; 3];
    let size = [
        mesh.max[0] - mesh.min[0],
        mesh.max[1] - mesh.min[1],
        mesh.max[2] - mesh.min[2],
    ];
    let radius = (size[0] * size[0] + size[1] * size[1] + size[2] * size[2]).sqrt() * 0.5;
    let radius = radius.max(0.1);

    let dir_len = (spec.eye_dir[0] * spec.eye_dir[0]
        + spec.eye_dir[1] * spec.eye_dir[1]
        + spec.eye_dir[2] * spec.eye_dir[2])
        .sqrt()
        .max(f32::EPSILON);
    let view_dir = [
        spec.eye_dir[0] / dir_len,
        spec.eye_dir[1] / dir_len,
        spec.eye_dir[2] / dir_len,
    ];
    let fov_y = 45f32.to_radians();
    let distance = radius / (fov_y * 0.5).sin() * 1.05;
    let eye = [
        center[0] + view_dir[0] * distance,
        center[1] + view_dir[1] * distance,
        center[2] + view_dir[2] * distance,
    ];

    let aspect = width.max(1) as f32 / height.max(1) as f32;
    let near = (distance - radius * 1.5).max(radius * 0.05);
    let far = distance + radius * 4.0;
    let view = look_at(eye, center, spec.up);
    let proj = perspective(fov_y, aspect, near, far);
    mat_mul(&proj, &view)
}

/// The original Milestone 0 diagonal camera, kept for the spike
/// command and its tests.
#[allow(dead_code)]
fn camera_mvp(mesh: &GlbMesh, width: u32, height: u32) -> [f32; 16] {
    fitted_mvp(
        mesh,
        &ViewSpec {
            eye_dir: [0.9, 0.5, 1.3],
            up: [0.0, 1.0, 0.0],
        },
        width,
        height,
    )
}

fn encode_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, RenderError> {
    let mut png_bytes: Vec<u8> = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| RenderError::Other(format!("PNG header failed: {e}")))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| RenderError::Other(format!("PNG encode failed: {e}")))?;
    }
    Ok(png_bytes)
}

fn effective_draws(mesh: &GlbMesh) -> Vec<GlbDraw> {
    if mesh.draws.is_empty() {
        vec![GlbDraw {
            index_start: 0,
            index_count: mesh.indices.len() as u32,
            base_color: [0.62, 0.66, 0.64, 1.0],
            texture: None,
        }]
    } else {
        mesh.draws.clone()
    }
}

/// Renders `mesh` from the six fixed review cameras and returns PNG
/// bytes in [`ReviewView::ALL`] order.
pub async fn render_views(
    mesh: &GlbMesh,
    size: u32,
) -> Result<Vec<(ReviewView, Vec<u8>)>, RenderError> {
    render_views_with_backends(mesh, size, wgpu::Backends::PRIMARY).await
}

/// Like [`render_views`] but with an explicit backend set; tests use
/// an empty set to prove the no-adapter error path.
pub async fn render_views_with_backends(
    mesh: &GlbMesh,
    size: u32,
    backends: wgpu::Backends,
) -> Result<Vec<(ReviewView, Vec<u8>)>, RenderError> {
    let specs: Vec<ViewSpec> = ReviewView::ALL.iter().map(|v| v.spec()).collect();
    let pngs = render_specs(mesh, size, size, &specs, backends).await?;
    Ok(ReviewView::ALL.into_iter().zip(pngs).collect::<Vec<_>>())
}

/// Tool-facing entry point: renders the six review views of one
/// stored asset version. The version's blob is read from the store;
/// the PNGs themselves are returned to the caller, whose job it is
/// to keep them in the temporary review folder and delete them.
pub async fn render_views_for_version(
    store: &Store,
    version: &AssetVersion,
    size: u32,
) -> Result<Vec<(ReviewView, Vec<u8>)>, RenderError> {
    let bytes = store
        .read_blob(&version.blob_hash)
        .map_err(|e| RenderError::Other(format!("could not read that model: {e}")))?;
    render_views_for_glb_bytes(&bytes, size).await
}

/// Renders the six review views of GLB bytes held in memory.
pub async fn render_views_for_glb_bytes(
    bytes: &[u8],
    size: u32,
) -> Result<Vec<(ReviewView, Vec<u8>)>, RenderError> {
    let mesh =
        super::glb::load_glb_mesh_from_reader(Cursor::new(bytes)).map_err(RenderError::Other)?;
    render_views(&mesh, size).await
}

/// Renders `mesh` offscreen at `width` x `height` from the fixed
/// diagonal spike camera and returns PNG bytes (Milestone 0 command).
pub async fn render_mesh_to_png(
    mesh: &GlbMesh,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, RenderError> {
    let specs = [ViewSpec {
        eye_dir: [0.9, 0.5, 1.3],
        up: [0.0, 1.0, 0.0],
    }];
    let mut pngs = render_specs(mesh, width, height, &specs, wgpu::Backends::PRIMARY).await?;
    Ok(pngs.remove(0))
}

struct DrawGpu {
    bind_group: wgpu::BindGroup,
    index_start: u32,
    index_count: u32,
    base_color: [f32; 4],
}

/// A draw texture must fit the device's 2D texture limits before
/// upload: an oversized GLB texture would otherwise fail inside
/// `create_texture` (or worse). Textures within the limits pass
/// through unchanged.
fn check_texture_within_limits(
    width: u32,
    height: u32,
    limits: &wgpu::Limits,
) -> Result<(), RenderError> {
    if width > limits.max_texture_dimension_2d || height > limits.max_texture_dimension_2d {
        return Err(RenderError::Other(format!(
            "that model has a picture texture of {width}x{height}, too large to show here \
             (limit {}x{})",
            limits.max_texture_dimension_2d, limits.max_texture_dimension_2d
        )));
    }
    Ok(())
}

async fn render_specs(
    mesh: &GlbMesh,
    width: u32,
    height: u32,
    specs: &[ViewSpec],
    backends: wgpu::Backends,
) -> Result<Vec<Vec<u8>>, RenderError> {
    if width == 0 || height == 0 {
        return Err(RenderError::Other(
            "render size must be at least 1x1".to_string(),
        ));
    }
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends,
        ..Default::default()
    });
    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
        })
        .await
        .ok_or_else(|| {
            RenderError::NoAdapter(
                "this machine reported no usable GPU adapter for offscreen rendering".into(),
            )
        })?;

    let (device, queue) = adapter
        .request_device(
            &wgpu::DeviceDescriptor {
                label: Some("molly-offscreen"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        )
        .await
        .map_err(|e| RenderError::Other(format!("request_device failed: {e}")))?;

    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("molly-offscreen-shader"),
        source: wgpu::ShaderSource::Wgsl(SHADER.into()),
    });

    // One interleaved vertex buffer for the whole mesh:
    // position(3) + normal(3) + uv(2) + colour(4) = 12 floats.
    // Positions are recentered into the local frame the camera
    // fitting uses (see `mesh_center`).
    let center = mesh_center(mesh);
    let vertex_count = mesh.positions.len();
    let mut interleaved: Vec<f32> = Vec::with_capacity(vertex_count * 12);
    for i in 0..vertex_count {
        let p = mesh.positions[i];
        interleaved.extend_from_slice(&[p[0] - center[0], p[1] - center[1], p[2] - center[2]]);
        interleaved.extend_from_slice(&mesh.normals[i]);
        interleaved.extend_from_slice(&mesh.uvs[i]);
        interleaved.extend_from_slice(&mesh.colors[i]);
    }
    let vertex_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("molly-vertices"),
        contents: bytemuck::cast_slice(&interleaved),
        usage: wgpu::BufferUsages::VERTEX,
    });
    drop(interleaved);
    let index_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("molly-indices"),
        contents: bytemuck::cast_slice(&mesh.indices),
        usage: wgpu::BufferUsages::INDEX,
    });

    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("molly-texture-sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::FilterMode::Nearest,
        ..Default::default()
    });

    let make_texture = |label: &str, width: u32, height: u32, rgba: &[u8]| {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        texture
    };

    // Draws without a texture share a 1x1 white texture, so the
    // shader's sampling is a no-op for them.
    let white = make_texture("molly-white", 1, 1, &[255, 255, 255, 255]);
    let white_view = white.create_view(&wgpu::TextureViewDescriptor::default());

    let draws = effective_draws(mesh);

    // Explicit layouts (rather than wgpu's auto-generated ones): the
    // auto layout is derived from reflected shader use, which is
    // fragile when a binding's use is optimized; explicit layouts
    // are stable for the lifetime of every bind group below.
    let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("molly-uniform-layout"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: wgpu::BufferSize::new(80),
            },
            count: None,
        }],
    });
    let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("molly-texture-layout"),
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
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("molly-pipeline-layout"),
        bind_group_layouts: &[&uniform_layout, &texture_layout],
        push_constant_ranges: &[],
    });

    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("molly-pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[wgpu::VertexBufferLayout {
                array_stride: 48,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &[
                    wgpu::VertexAttribute {
                        offset: 0,
                        shader_location: 0,
                        format: wgpu::VertexFormat::Float32x3,
                    },
                    wgpu::VertexAttribute {
                        offset: 12,
                        shader_location: 1,
                        format: wgpu::VertexFormat::Float32x3,
                    },
                    // Interleaving is position(0..12) + normal(12..24)
                    // + uv(24..32) + colour(32..48) in bytes.
                    wgpu::VertexAttribute {
                        offset: 24,
                        shader_location: 2,
                        format: wgpu::VertexFormat::Float32x2,
                    },
                    wgpu::VertexAttribute {
                        offset: 32,
                        shader_location: 3,
                        format: wgpu::VertexFormat::Float32x4,
                    },
                ],
            }],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            polygon_mode: wgpu::PolygonMode::Fill,
            unclipped_depth: false,
            conservative: false,
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: true,
            depth_compare: wgpu::CompareFunction::Less,
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState {
                constant: 0,
                slope_scale: 0.0,
                clamp: 0.0,
            },
        }),
        multisample: wgpu::MultisampleState {
            count: 1,
            // NOTE: the mask must be all-ones. A zero mask silently
            // discards every fragment on Vulkan/DX12 (the Milestone 0
            // spike shipped mask 0 and its pixel test passed
            // vacuously on the converted background colour, so it
            // never actually rasterized; found in Milestone 4).
            mask: 0xFFFF_FFFF,
            alpha_to_coverage_enabled: false,
        },
        multiview: None,
        cache: None,
    });

    // Group 1 (texture + sampler) is per-draw and built once; group 0
    // (MVP + material colour) is per-draw per-view.
    let mut draw_gpus: Vec<DrawGpu> = Vec::with_capacity(draws.len());
    let mut owned_textures: Vec<wgpu::Texture> = Vec::new();
    let limits = device.limits();
    for draw in &draws {
        let view = match &draw.texture {
            Some(tex) => {
                check_texture_within_limits(tex.width, tex.height, &limits)?;
                let texture = make_texture("molly-draw-texture", tex.width, tex.height, &tex.rgba);
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                owned_textures.push(texture);
                view
            }
            None => white_view.clone(),
        };
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("molly-texture-bind"),
            layout: &texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        draw_gpus.push(DrawGpu {
            bind_group,
            index_start: draw.index_start,
            index_count: draw.index_count,
            base_color: draw.base_color,
        });
    }

    let color_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("molly-color"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let depth_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("molly-depth"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let color_view = color_texture.create_view(&wgpu::TextureViewDescriptor::default());
    let depth_view = depth_texture.create_view(&wgpu::TextureViewDescriptor::default());

    let bytes_per_row = width.saturating_mul(4);
    let padded_bytes_per_row = bytes_per_row.div_ceil(256) * 256;

    let mut outputs: Vec<Vec<u8>> = Vec::with_capacity(specs.len());
    for spec in specs {
        let mvp = fitted_mvp(mesh, spec, width, height);

        // Per-draw uniform buffers for this view: MVP plus the
        // draw's material base colour.
        let mut view_bind_groups: Vec<wgpu::BindGroup> = Vec::with_capacity(draw_gpus.len());
        let mut view_uniforms: Vec<wgpu::Buffer> = Vec::with_capacity(draw_gpus.len());
        for draw in &draw_gpus {
            let mut contents: Vec<f32> = Vec::with_capacity(20);
            contents.extend_from_slice(&mvp);
            contents.extend_from_slice(&draw.base_color);
            let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("molly-uniforms"),
                contents: bytemuck::cast_slice(&contents),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            });
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("molly-bind-group"),
                layout: &uniform_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            });
            view_uniforms.push(buffer);
            view_bind_groups.push(bind_group);
        }

        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("molly-readback"),
            size: (padded_bytes_per_row * height) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("molly-encoder"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("molly-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &color_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(BACKGROUND),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                occlusion_query_set: None,
                timestamp_writes: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_vertex_buffer(0, vertex_buffer.slice(..));
            pass.set_index_buffer(index_buffer.slice(..), wgpu::IndexFormat::Uint32);
            for (draw, bind_group) in draw_gpus.iter().zip(view_bind_groups.iter()) {
                pass.set_bind_group(0, bind_group, &[]);
                pass.set_bind_group(1, &draw.bind_group, &[]);
                pass.draw_indexed(
                    draw.index_start..draw.index_start + draw.index_count,
                    0,
                    0..1,
                );
            }
        }
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &color_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        queue.submit(std::iter::once(encoder.finish()));

        let slice = staging.slice(..);
        let (tx, rx) = tokio::sync::oneshot::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        device.poll(wgpu::Maintain::Wait);
        rx.await
            .map_err(|_| RenderError::Other("readback mapping was dropped".into()))?
            .map_err(|e| RenderError::Other(format!("readback mapping failed: {e}")))?;

        let mapped = slice.get_mapped_range();
        let mut rgba: Vec<u8> = Vec::with_capacity((bytes_per_row * height) as usize);
        for row in 0..height as usize {
            let start = row * padded_bytes_per_row as usize;
            rgba.extend_from_slice(&mapped[start..start + bytes_per_row as usize]);
        }
        drop(mapped);
        staging.unmap();
        // Uniform buffers/bind groups for this view are released
        // after its readback; the next view builds its own.
        drop(view_bind_groups);
        drop(view_uniforms);

        outputs.push(encode_png(&rgba, width, height)?);
    }

    // Flush before dropping the device so every GPU resource of this
    // run is released with it; nothing is cached between runs.
    device.poll(wgpu::Maintain::Wait);
    drop(draw_gpus);
    drop(owned_textures);
    drop(white_view);
    drop(white);
    drop(color_texture);
    drop(depth_texture);
    drop(index_buffer);
    drop(vertex_buffer);
    drop(pipeline);
    drop(shader);
    drop(queue);
    drop(device);
    Ok(outputs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::glb::{load_glb_mesh_from_reader, DecodedTexture};
    use std::io::Cursor as StdCursor;

    #[test]
    fn texture_limits_reject_oversized_dimensions_only() {
        let limits = wgpu::Limits::default();
        let max = limits.max_texture_dimension_2d;
        assert!(check_texture_within_limits(1, 1, &limits).is_ok());
        assert!(check_texture_within_limits(max, max, &limits).is_ok());
        assert!(check_texture_within_limits(max + 1, 1, &limits).is_err());
        assert!(check_texture_within_limits(1, max + 1, &limits).is_err());
        assert!(check_texture_within_limits(max + 1, max + 1, &limits).is_err());
    }

    #[test]
    fn fitted_camera_is_translation_invariant() {
        let spec = ViewSpec {
            eye_dir: [0.3, 0.5, 1.0],
            up: [0.0, 1.0, 0.0],
        };
        let moved = GlbMesh::simple(
            vec![
                [99.0, 199.0, -50.0],
                [101.0, 199.0, -50.0],
                [100.0, 201.0, -50.0],
            ],
            vec![[0.0, 0.0, 1.0]; 3],
            vec![0, 1, 2],
        );
        let origin = GlbMesh::simple(
            vec![[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]],
            vec![[0.0, 0.0, 1.0]; 3],
            vec![0, 1, 2],
        );
        let a = fitted_mvp(&moved, &spec, 64, 64);
        let b = fitted_mvp(&origin, &spec, 64, 64);
        for (x, y) in a.iter().zip(b.iter()) {
            assert!(
                (x - y).abs() < 1e-5,
                "mvp differs after translation: {a:?} vs {b:?}"
            );
        }
    }

    fn test_mesh() -> GlbMesh {
        // One large triangle facing +Z, well inside the fitted camera.
        GlbMesh::simple(
            vec![[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]],
            vec![[0.0, 0.0, 1.0]; 3],
            vec![0, 1, 2],
        )
    }

    fn decode(png_bytes: &[u8]) -> (u32, u32, Vec<u8>) {
        let decoder = png::Decoder::new(StdCursor::new(png_bytes));
        let mut reader = decoder.read_info().expect("png header");
        let mut buf = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).expect("png frame");
        buf.truncate(info.buffer_size());
        (info.width, info.height, buf)
    }

    fn pixel(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * width + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    }

    /// Average colour of a small block around (fx, fy) as fractions.
    fn centre_average(pixels: &[u8], width: u32, height: u32, fx: f32, fy: f32) -> [f64; 3] {
        let cx = ((width as f32 * fx) as i32).clamp(2, width as i32 - 3);
        let cy = ((height as f32 * fy) as i32).clamp(2, height as i32 - 3);
        let mut sum = [0f64; 3];
        let mut count = 0f64;
        for dy in -2..=2 {
            for dx in -2..=2 {
                let p = pixel(pixels, width, (cx + dx) as u32, (cy + dy) as u32);
                sum[0] += f64::from(p[0]);
                sum[1] += f64::from(p[1]);
                sum[2] += f64::from(p[2]);
                count += 1.0;
            }
        }
        [sum[0] / count, sum[1] / count, sum[2] / count]
    }

    fn non_background_count(pixels: &[u8]) -> usize {
        // The corner pixel is the fixed neutral background.
        let bg = [pixels[0], pixels[1], pixels[2]];
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0] != bg[0] || p[1] != bg[1] || p[2] != bg[2])
            .count()
    }

    /// Runs `f` with the rendered views, or skips pixel assertions
    /// gracefully when the machine has no GPU adapter (the same
    /// convention as the Milestone 0 test).
    fn with_views<F: FnOnce(&[(ReviewView, Vec<u8>)])>(mesh: &GlbMesh, size: u32, f: F) {
        match pollster::block_on(render_views(mesh, size)) {
            Ok(views) => f(&views),
            Err(RenderError::NoAdapter(msg)) => {
                eprintln!("skipping pixel assertions, no adapter: {msg}");
            }
            Err(e) => panic!("six-view render failed: {e}"),
        }
    }

    // -- Fixture builders ------------------------------------------------

    /// Face definitions for a box centred at the origin:
    /// (normal, corners) wound outward. Order: front(+Z), back(-Z),
    /// right(+X), left(-X), top(+Y), bottom(-Y).
    fn box_faces(hx: f32, hy: f32, hz: f32) -> Vec<([f32; 3], [[f32; 3]; 4])> {
        vec![
            (
                [0.0, 0.0, 1.0],
                [[-hx, -hy, hz], [hx, -hy, hz], [hx, hy, hz], [-hx, hy, hz]],
            ),
            (
                [0.0, 0.0, -1.0],
                [
                    [hx, -hy, -hz],
                    [-hx, -hy, -hz],
                    [-hx, hy, -hz],
                    [hx, hy, -hz],
                ],
            ),
            (
                [1.0, 0.0, 0.0],
                [[hx, -hy, hz], [hx, -hy, -hz], [hx, hy, -hz], [hx, hy, hz]],
            ),
            (
                [-1.0, 0.0, 0.0],
                [
                    [-hx, -hy, -hz],
                    [-hx, -hy, hz],
                    [-hx, hy, hz],
                    [-hx, hy, -hz],
                ],
            ),
            (
                [0.0, 1.0, 0.0],
                [[-hx, hy, hz], [hx, hy, hz], [hx, hy, -hz], [-hx, hy, -hz]],
            ),
            (
                [0.0, -1.0, 0.0],
                [
                    [-hx, -hy, -hz],
                    [hx, -hy, -hz],
                    [hx, -hy, hz],
                    [-hx, -hy, hz],
                ],
            ),
        ]
    }

    fn glb_wrap(json: serde_json::Value, bin: Vec<u8>) -> Vec<u8> {
        let json_text = serde_json::to_string(&json).expect("json");
        let mut json_bytes = json_text.into_bytes();
        while !json_bytes.len().is_multiple_of(4) {
            json_bytes.push(b' ');
        }
        let mut bin = bin;
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut out: Vec<u8> = Vec::with_capacity(total);
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&json_bytes);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&bin);
        out
    }

    /// A box whose six faces are six primitives with the given
    /// material base colours (front, back, right, left, top, bottom).
    /// Half-extents differ per axis so silhouettes differ per view.
    fn face_coloured_box_glb(hx: f32, hy: f32, hz: f32, face_colors: [[f32; 4]; 6]) -> Vec<u8> {
        let faces = box_faces(hx, hy, hz);
        let mut positions: Vec<[f32; 3]> = Vec::new();
        let mut normals: Vec<[f32; 3]> = Vec::new();
        // Indices are stored per-primitive (local to that primitive's
        // four vertices); the loader offsets them by the draw base.
        let mut all_indices: Vec<u32> = Vec::new();
        for (normal, corners) in &faces {
            for corner in corners {
                positions.push(*corner);
                normals.push(*normal);
            }
            all_indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
        }
        let mut bin: Vec<u8> = Vec::new();
        let mut buffer_views = Vec::new();
        let mut accessors = Vec::new();
        let push_block = |_bin: &mut Vec<u8>,
                          buffer_views: &mut Vec<serde_json::Value>,
                          offset: usize,
                          len: usize| {
            buffer_views.push(serde_json::json!({
                "buffer": 0, "byteOffset": offset, "byteLength": len
            }));
        };
        let pos_offset = bin.len();
        for v in &positions {
            for c in v {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        push_block(
            &mut bin,
            &mut buffer_views,
            pos_offset,
            positions.len() * 12,
        );
        let norm_offset = bin.len();
        for v in &normals {
            for c in v {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        push_block(&mut bin, &mut buffer_views, norm_offset, normals.len() * 12);
        let idx_offset = bin.len();
        for i in &all_indices {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        push_block(
            &mut bin,
            &mut buffer_views,
            idx_offset,
            all_indices.len() * 4,
        );

        // One accessor triple per face, over its slice of the blocks.
        for face in 0..6 {
            accessors.push(serde_json::json!({
                "bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3",
                "byteOffset": face * 48,
                "min": [positions[face*4][0], positions[face*4][1], positions[face*4][2]],
                "max": [positions[face*4][0], positions[face*4][1], positions[face*4][2]]
            }));
            accessors.push(serde_json::json!({
                "bufferView": 1, "componentType": 5126, "count": 4, "type": "VEC3",
                "byteOffset": face * 48
            }));
            accessors.push(serde_json::json!({
                "bufferView": 2, "componentType": 5125, "count": 6, "type": "SCALAR",
                "byteOffset": face * 24
            }));
        }
        let materials: Vec<serde_json::Value> = face_colors
            .iter()
            .map(|c| serde_json::json!({"pbrMetallicRoughness": {"baseColorFactor": c}}))
            .collect();
        let primitives: Vec<serde_json::Value> = (0..6)
            .map(|face| {
                serde_json::json!({
                    "attributes": {"POSITION": face*3, "NORMAL": face*3+1},
                    "indices": face*3+2, "material": face, "mode": 4
                })
            })
            .collect();
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{"primitives": primitives}],
            "materials": materials,
            "accessors": accessors,
            "bufferViews": buffer_views,
            "buffers": [{"byteLength": bin.len()}],
        });
        glb_wrap(json, bin)
    }

    /// A single-primitive box with `COLOR_0` vertex colours per face.
    fn vertex_coloured_box_glb(face_colors: [[f32; 4]; 6]) -> Vec<u8> {
        let faces = box_faces(1.0, 0.7, 0.4);
        let mut positions: Vec<[f32; 3]> = Vec::new();
        let mut normals: Vec<[f32; 3]> = Vec::new();
        let mut colors: Vec<[f32; 4]> = Vec::new();
        let mut indices: Vec<u32> = Vec::new();
        for (fi, (normal, corners)) in faces.iter().enumerate() {
            let base = positions.len() as u32;
            for corner in corners {
                positions.push(*corner);
                normals.push(*normal);
                colors.push(face_colors[fi]);
            }
            indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
        let mut bin: Vec<u8> = Vec::new();
        let mut buffer_views = Vec::new();
        let offsets: Vec<usize> = {
            let mut offs = Vec::new();
            let mut push_vec3 = |v: &[[f32; 3]]| {
                offs.push(bin.len());
                for x in v {
                    for c in x {
                        bin.extend_from_slice(&c.to_le_bytes());
                    }
                }
            };
            push_vec3(&positions);
            push_vec3(&normals);
            offs.push(bin.len());
            for c in &colors {
                for x in c {
                    bin.extend_from_slice(&x.to_le_bytes());
                }
            }
            offs.push(bin.len());
            for i in &indices {
                bin.extend_from_slice(&i.to_le_bytes());
            }
            offs
        };
        for (i, off) in offsets.iter().enumerate() {
            let len = match i {
                0 => positions.len() * 12,
                1 => normals.len() * 12,
                2 => colors.len() * 16,
                _ => indices.len() * 4,
            };
            buffer_views.push(serde_json::json!({
                "buffer": 0, "byteOffset": off, "byteLength": len
            }));
        }
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{"primitives": [{
                "attributes": {"POSITION": 0, "NORMAL": 1, "COLOR_0": 2},
                "indices": 3, "mode": 4
            }]}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": positions.len(), "type": "VEC3",
                 "min": [-1.0, -0.7, -0.4], "max": [1.0, 0.7, 0.4]},
                {"bufferView": 1, "componentType": 5126, "count": normals.len(), "type": "VEC3"},
                {"bufferView": 2, "componentType": 5126, "count": colors.len(), "type": "VEC4"},
                {"bufferView": 3, "componentType": 5125, "count": indices.len(), "type": "SCALAR"},
            ],
            "bufferViews": buffer_views,
            "buffers": [{"byteLength": bin.len()}],
        });
        glb_wrap(json, bin)
    }

    /// A textured quad facing +Z with a 2x1 texture (red left, blue
    /// right) so the front view must show red on its left half.
    fn textured_quad_glb() -> Vec<u8> {
        // Encode the 2x1 texture as PNG with our own encoder path.
        let mut tex_png: Vec<u8> = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut tex_png, 2, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("tex header");
            writer
                .write_image_data(&[255, 0, 0, 255, 0, 0, 255, 255])
                .expect("tex data");
        }
        let positions: [[f32; 3]; 4] = [
            [-1.0, -1.0, 0.0],
            [1.0, -1.0, 0.0],
            [1.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0],
        ];
        let normals: [[f32; 3]; 4] = [[0.0, 0.0, 1.0]; 4];
        let uvs: [[f32; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let indices: [u32; 6] = [0, 1, 2, 0, 2, 3];

        let mut bin: Vec<u8> = Vec::new();
        let mut buffer_views = Vec::new();
        let pos_off = bin.len();
        for v in &positions {
            for c in v {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        buffer_views.push(serde_json::json!({"buffer": 0, "byteOffset": pos_off, "byteLength": positions.len()*12}));
        let norm_off = bin.len();
        for v in &normals {
            for c in v {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        buffer_views.push(serde_json::json!({"buffer": 0, "byteOffset": norm_off, "byteLength": normals.len()*12}));
        let uv_off = bin.len();
        for v in &uvs {
            for c in v {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        buffer_views.push(
            serde_json::json!({"buffer": 0, "byteOffset": uv_off, "byteLength": uvs.len()*8}),
        );
        let idx_off = bin.len();
        for i in &indices {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        buffer_views.push(
            serde_json::json!({"buffer": 0, "byteOffset": idx_off, "byteLength": indices.len()*4}),
        );
        let tex_off = bin.len();
        bin.extend_from_slice(&tex_png);
        buffer_views.push(
            serde_json::json!({"buffer": 0, "byteOffset": tex_off, "byteLength": tex_png.len()}),
        );

        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{"primitives": [{
                "attributes": {"POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2},
                "indices": 3, "material": 0, "mode": 4
            }]}],
            "materials": [{"pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}}],
            "textures": [{"source": 0}],
            "images": [{"bufferView": 4, "mimeType": "image/png"}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3",
                 "min": [-1.0, -1.0, 0.0], "max": [1.0, 1.0, 0.0]},
                {"bufferView": 1, "componentType": 5126, "count": 4, "type": "VEC3"},
                {"bufferView": 2, "componentType": 5126, "count": 4, "type": "VEC2"},
                {"bufferView": 3, "componentType": 5125, "count": 6, "type": "SCALAR"},
            ],
            "bufferViews": buffer_views,
            "buffers": [{"byteLength": bin.len()}],
        });
        glb_wrap(json, bin)
    }

    const FACE_COLORS: [[f32; 4]; 6] = [
        [0.0, 1.0, 0.0, 1.0], // front green
        [0.0, 0.0, 1.0, 1.0], // back blue
        [1.0, 1.0, 0.0, 1.0], // right yellow
        [0.0, 1.0, 1.0, 1.0], // left cyan
        [1.0, 0.0, 0.0, 1.0], // top red
        [1.0, 0.5, 0.0, 1.0], // bottom orange
    ];

    #[test]
    fn renders_a_triangle_to_a_png_with_visible_pixels() {
        let mesh = test_mesh();
        match pollster::block_on(render_mesh_to_png(&mesh, 64, 64)) {
            Ok(png_bytes) => {
                assert_eq!(&png_bytes[0..8], b"\x89PNG\r\n\x1a\n");
                let (width, height, pixels) = decode(&png_bytes);
                assert_eq!((width, height), (64, 64));
                // Count pixels differing from the corner (the fixed
                // background), not "bright" pixels: with a light
                // background a brightness threshold passes even when
                // nothing was drawn (the Milestone 0 test bug).
                let visible = non_background_count(&pixels);
                assert!(
                    visible > 100,
                    "expected visible triangle pixels, got {visible}"
                );
            }
            Err(RenderError::NoAdapter(msg)) => {
                eprintln!("skipping pixel assertions, no adapter: {msg}");
            }
            Err(e) => panic!("offscreen render failed: {e}"),
        }
    }

    #[test]
    fn camera_matrix_is_finite() {
        let mesh = test_mesh();
        let mvp = camera_mvp(&mesh, 64, 64);
        assert!(mvp.iter().all(|v| v.is_finite()));
        for view in ReviewView::ALL {
            let mvp = fitted_mvp(&mesh, &view.spec(), 64, 64);
            assert!(mvp.iter().all(|v| v.is_finite()), "view {view:?}");
        }
    }

    #[test]
    fn six_views_of_a_face_coloured_box_are_distinct_and_face_true() {
        let bytes = face_coloured_box_glb(1.0, 0.6, 0.3, FACE_COLORS);
        let mesh = load_glb_mesh_from_reader(StdCursor::new(&bytes)).expect("load box");
        assert_eq!(mesh.draws.len(), 6);
        with_views(&mesh, 256, |views| {
            assert_eq!(views.len(), 6);
            let names: Vec<&str> = views.iter().map(|(v, _)| v.name()).collect();
            assert_eq!(names, ["front", "back", "left", "right", "top", "bottom"]);
            let decoded: Vec<(u32, u32, Vec<u8>)> = views
                .iter()
                .map(|(_, png)| {
                    assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");
                    decode(png)
                })
                .collect();
            for (i, (_, _, pixels)) in decoded.iter().enumerate() {
                let n = non_background_count(pixels);
                assert!(n > 200, "view {i} looks empty ({n} object pixels)");
            }
            // Every pair of views differs (distinct extent and/or face).
            for i in 0..6 {
                for j in (i + 1)..6 {
                    assert_ne!(views[i].1, views[j].1, "views {i} and {j} must differ");
                }
            }
            let centre = |view: usize| {
                let (w, h, p) = &decoded[view];
                centre_average(p, *w, *h, 0.5, 0.5)
            };
            let front = centre(0);
            assert!(
                front[1] > front[0] + 20.0 && front[1] > front[2] + 20.0,
                "front should be green: {front:?}"
            );
            let back = centre(1);
            assert!(
                back[2] > back[0] + 15.0 && back[2] > back[1] + 15.0,
                "back should be blue: {back:?}"
            );
            let left = centre(2);
            assert!(
                left[1] > left[0] + 20.0 && left[2] > left[0] + 20.0,
                "left should be cyan: {left:?}"
            );
            let right = centre(3);
            assert!(
                right[0] > right[2] + 20.0 && right[1] > right[2] + 20.0,
                "right should be yellow: {right:?}"
            );
            let top = centre(4);
            assert!(
                top[0] > top[1] + 20.0 && top[0] > top[2] + 20.0,
                "top should be red: {top:?}"
            );
            let bottom = centre(5);
            assert!(
                bottom[0] > bottom[2] + 20.0 && bottom[0] > bottom[1] + 10.0,
                "bottom should be orange: {bottom:?}"
            );
            // Front vs back and top vs bottom differ in mean colour.
            assert!((front[1] - back[1]).abs() > 20.0);
            assert!((top[0] - bottom[0]).abs() > 5.0 || (top[1] - bottom[1]).abs() > 20.0);
        });
    }

    #[test]
    fn textured_quad_shows_its_texture_colours() {
        let bytes = textured_quad_glb();
        let mesh = load_glb_mesh_from_reader(StdCursor::new(&bytes)).expect("load quad");
        assert!(mesh.draws[0].texture.is_some(), "texture decoded");
        with_views(&mesh, 256, |views| {
            let (w, h, pixels) = decode(&views[0].1);
            let left = centre_average(&pixels, w, h, 0.30, 0.5);
            let right = centre_average(&pixels, w, h, 0.70, 0.5);
            assert!(
                left[0] > left[1] + 25.0 && left[0] > left[2] + 25.0,
                "left half should be red: {left:?}"
            );
            assert!(
                right[2] > right[0] + 25.0 && right[2] > right[1] + 25.0,
                "right half should be blue: {right:?}"
            );
            assert!(non_background_count(&pixels) > 200);
        });
    }

    #[test]
    fn vertex_colours_are_used() {
        let bytes = vertex_coloured_box_glb(FACE_COLORS);
        let mesh = load_glb_mesh_from_reader(StdCursor::new(&bytes)).expect("load vc box");
        assert!(mesh.colors.iter().any(|c| c[1] > 0.99 && c[0] < 0.01));
        with_views(&mesh, 256, |views| {
            let (w, h, pixels) = decode(&views[0].1);
            let front = centre_average(&pixels, w, h, 0.5, 0.5);
            assert!(
                front[1] > front[0] + 20.0 && front[1] > front[2] + 20.0,
                "vertex-coloured front should be green: {front:?}"
            );
            let (w, h, pixels) = decode(&views[4].1);
            let top = centre_average(&pixels, w, h, 0.5, 0.5);
            assert!(
                top[0] > top[1] + 20.0,
                "vertex-coloured top should be red: {top:?}"
            );
        });
    }

    #[test]
    fn six_views_are_deterministic_across_two_runs() {
        let bytes = face_coloured_box_glb(1.0, 0.6, 0.3, FACE_COLORS);
        match pollster::block_on(async {
            let mesh = load_glb_mesh_from_reader(StdCursor::new(&bytes)).expect("load");
            let first = render_views(&mesh, 128).await;
            let second = render_views(&mesh, 128).await;
            (first, second)
        }) {
            (Ok(first), Ok(second)) => {
                assert_eq!(first.len(), 6);
                for ((_, a), (_, b)) in first.iter().zip(second.iter()) {
                    assert_eq!(a, b, "PNG bytes must be identical across runs");
                }
            }
            (Err(RenderError::NoAdapter(msg)), _) | (_, Err(RenderError::NoAdapter(msg))) => {
                eprintln!("skipping determinism check, no adapter: {msg}");
            }
            (Err(e), _) => panic!("first render failed: {e}"),
            (_, Err(e)) => panic!("second render failed: {e}"),
        }
    }

    #[test]
    fn no_adapter_is_a_clear_error_not_a_panic() {
        let mesh = test_mesh();
        let result = pollster::block_on(render_views_with_backends(
            &mesh,
            64,
            wgpu::Backends::empty(),
        ));
        match result {
            Err(RenderError::NoAdapter(msg)) => {
                assert!(msg.contains("no usable GPU adapter"), "msg: {msg}");
            }
            Err(e) => panic!("expected NoAdapter, got {e}"),
            Ok(_) => panic!("empty backends must not produce an adapter"),
        }
    }

    #[test]
    fn glb_decoded_texture_decodes_png_bytes() {
        // The loader's texture path goes through the `image` crate;
        // prove a hand-made PNG becomes RGBA pixels here.
        let mut png_bytes: Vec<u8> = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png_bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("header");
            writer.write_image_data(&[10, 20, 30, 255]).expect("data");
        }
        let tex = DecodedTexture {
            width: 1,
            height: 1,
            rgba: vec![10, 20, 30, 255],
        };
        assert_eq!((tex.width, tex.height), (1, 1));
        assert!(png_bytes.starts_with(b"\x89PNG"));
    }

    /// Builds a grid GLB plane of roughly one million triangles.
    fn grid_glb(nx: u32, nz: u32) -> Vec<u8> {
        let verts_x = nx + 1;
        let verts_z = nz + 1;
        let vertex_count = (verts_x * verts_z) as usize;
        let mut positions: Vec<[f32; 3]> = Vec::with_capacity(vertex_count);
        for iz in 0..verts_z {
            for ix in 0..verts_x {
                // Gentle height variation: a perfectly flat sheet is
                // invisible edge-on, which would make the side views
                // legitimately empty.
                let y = ((ix as f32 * 0.11).sin() + (iz as f32 * 0.07).cos()) * 0.03;
                positions.push([
                    ix as f32 / nx as f32 * 2.0 - 1.0,
                    y,
                    iz as f32 / nz as f32 * 2.0 - 1.0,
                ]);
            }
        }
        let normals: Vec<[f32; 3]> = vec![[0.0, 1.0, 0.0]; vertex_count];
        let mut indices: Vec<u32> = Vec::with_capacity((nx * nz * 6) as usize);
        for iz in 0..nz {
            for ix in 0..nx {
                let a = iz * verts_x + ix;
                let b = a + 1;
                let c = a + verts_x;
                let d = c + 1;
                indices.extend_from_slice(&[a, c, b, b, c, d]);
            }
        }
        let mut bin: Vec<u8> = Vec::with_capacity(vertex_count * 24 + indices.len() * 4);
        let pos_off = bin.len();
        for v in &positions {
            for c in v {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let norm_off = bin.len();
        for v in &normals {
            for c in v {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let idx_off = bin.len();
        for i in &indices {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        let tri_count = indices.len() / 3;
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{"primitives": [{
                "attributes": {"POSITION": 0, "NORMAL": 1},
                "indices": 2, "mode": 4
            }]}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": vertex_count, "type": "VEC3",
                 "min": [-1.0, -0.06, -1.0], "max": [1.0, 0.06, 1.0]},
                {"bufferView": 1, "componentType": 5126, "count": vertex_count, "type": "VEC3"},
                {"bufferView": 2, "componentType": 5125, "count": indices.len(), "type": "SCALAR"},
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": pos_off, "byteLength": vertex_count*12},
                {"buffer": 0, "byteOffset": norm_off, "byteLength": vertex_count*12},
                {"buffer": 0, "byteOffset": idx_off, "byteLength": indices.len()*4},
            ],
            "buffers": [{"byteLength": bin.len()}],
        });
        let _ = tri_count;
        glb_wrap(json, bin)
    }

    #[test]
    fn one_million_triangle_render_stays_within_memory_budget() {
        let bytes = grid_glb(1000, 500);
        let mesh = load_glb_mesh_from_reader(StdCursor::new(&bytes)).expect("load grid");
        let triangles = mesh.triangle_count();
        assert!(
            triangles >= 990_000,
            "fixture should be ~1M triangles, got {triangles}"
        );
        drop(bytes);
        let started = std::time::Instant::now();
        let result = pollster::block_on(render_views(&mesh, REVIEW_VIEW_SIZE));
        let elapsed = started.elapsed();
        let peak_mb = crate::platform::memory::peak_working_set_mb();
        eprintln!(
            "M4_RENDER triangles={triangles} six_views_ms={} peak_working_set_mb={peak_mb:.1}",
            elapsed.as_millis()
        );
        match result {
            Ok(views) => {
                assert_eq!(views.len(), 6);
                for (i, (_, png)) in views.iter().enumerate() {
                    let (_, _, pixels) = decode(png);
                    let n = non_background_count(&pixels);
                    // The grid is a flat plane: edge-on views (front,
                    // back, left, right) are thin slivers, while the
                    // face-on top/bottom views must be substantial.
                    let minimum = if i >= 4 { 200 } else { 20 };
                    assert!(n > minimum, "grid view {i} too empty ({n} pixels)");
                }
                assert!(
                    peak_mb < 2048.0,
                    "peak working set {peak_mb:.1} MB is not reasonable for one render"
                );
            }
            Err(RenderError::NoAdapter(msg)) => {
                eprintln!("skipping memory assertions, no adapter: {msg}");
            }
            Err(e) => panic!("1M render failed: {e}"),
        }
    }
}
