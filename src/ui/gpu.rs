//! 3D-Oberfläche auf der Grafikkarte. Gezeichnet wird nur, wenn sich etwas ändert.

use crate::core::grid::{Raster, Rect};
use crate::core::job::{Job, Poll};
use eframe::egui::{Color32, TextureId};
use eframe::egui_wgpu::RenderState;
use eframe::wgpu::{self, util::DeviceExt};
use std::num::NonZeroU64;
use std::sync::Arc;

pub type Mat4 = [[f32; 4]; 4]; // spaltenweise

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Self = Self::new(0.0, 0.0, 0.0);

    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }
}

impl std::ops::Add for Vec3 {
    type Output = Self;
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}

impl std::ops::Mul<f32> for Vec3 {
    type Output = Self;
    fn mul(self, k: f32) -> Self {
        Self::new(self.x * k, self.y * k, self.z * k)
    }
}

fn mul(a: Mat4, b: Mat4) -> Mat4 {
    std::array::from_fn(|c| std::array::from_fn(|r| (0..4).map(|k| a[k][r] * b[c][k]).sum()))
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Camera {
    pub yaw: f32,
    pub pitch: f32,
    pub dist: f32,
    pub target: Vec3,
}

impl Default for Camera {
    fn default() -> Self {
        Self { yaw: -0.7, pitch: 0.6, dist: 3.3, target: Vec3::ZERO }
    }
}

fn cross(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x)
}

impl Camera {
    /// Rechts, oben, zum Betrachter. Z zeigt nach oben.
    pub fn axes(&self) -> [Vec3; 3] {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        let back = Vec3::new(sy * cp, -cy * cp, sp);
        let right = Vec3::new(cy, sy, 0.0);
        [right, cross(back, right), back]
    }

    pub fn matrix(&self, aspect: f32) -> Mat4 {
        let [r, u, b] = self.axes();
        let eye = self.target + b * self.dist;
        let d = |a: Vec3| -(a.x * eye.x + a.y * eye.y + a.z * eye.z);
        let view = [[r.x, u.x, b.x, 0.0], [r.y, u.y, b.y, 0.0], [r.z, u.z, b.z, 0.0], [d(r), d(u), d(b), 1.0]];
        let f = 1.0 / (0.35f32).tan();
        let (n, z) = (self.dist * 0.01, self.dist + 4.0);
        let proj = [[f / aspect, 0.0, 0.0, 0.0], [0.0, f, 0.0, 0.0], [0.0, 0.0, z / (n - z), -1.0], [0.0, 0.0, n * z / (n - z), 0.0]];
        mul(proj, view)
    }
}

/// Punkt → Bildkoordinaten (−1…1, y nach oben); `None` hinter der Kamera.
pub fn project(m: &Mat4, p: Vec3) -> Option<[f32; 2]> {
    let v = [p.x, p.y, p.z, 1.0];
    let o: [f32; 4] = std::array::from_fn(|r| (0..4).map(|c| m[c][r] * v[c]).sum());
    (o[3] > 1e-4).then(|| [o[0] / o[3], o[1] / o[3]])
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable, PartialEq)]
struct Uniform {
    mvp: Mat4,
    /// Ausdehnung in X, Y, Z; w = Schattierung
    size: [f32; 4],
    /// Breite, Höhe, unterer und oberer Farbwert
    dims: [f32; 4],
    /// Blickrichtung zum Licht
    light: [f32; 4],
    lut: [[f32; 4]; 256],
}

#[derive(Clone, Copy, PartialEq)]
pub struct Look {
    pub size: [f32; 3],
    pub range: (f32, f32),
    pub shade: f32,
}

const SHADER: &str = r#"
struct U { mvp: mat4x4f, size: vec4f, dims: vec4f, light: vec4f, lut: array<vec4f, 256> };
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var heights: texture_2d<f32>;

struct V { @builtin(position) pos: vec4f, @location(0) t: f32, @location(1) n: vec3f, @location(2) ok: f32 };

const INVALID: f32 = 1e30;

fn raw(i: i32, j: i32) -> f32 {
    let d = vec2i(u.dims.xy);
    return textureLoad(heights, clamp(vec2i(i, j), vec2i(0), d - 1), 0).r;
}
fn level(z: f32) -> f32 { return (z - u.dims.z) / max(u.dims.w - u.dims.z, 1e-20); }

@vertex fn vs(@builtin(vertex_index) k: u32) -> V {
    let w = u32(u.dims.x);
    let i = i32(k % w);
    let j = i32(k / w);
    let z = raw(i, j);
    var o: V;
    o.ok = select(1.0, 0.0, z >= INVALID);
    let t = select(level(z), 0.0, z >= INVALID);
    var xm = raw(i - 1, j); var xp = raw(i + 1, j);
    var ym = raw(i, j - 1); var yp = raw(i, j + 1);
    if (xm >= INVALID) { xm = z; }
    if (xp >= INVALID) { xp = z; }
    if (ym >= INVALID) { ym = z; }
    if (yp >= INVALID) { yp = z; }
    let step = vec2f(u.size.x / (u.dims.x - 1.0), u.size.y / (u.dims.y - 1.0));
    let s = u.size.z / max(u.dims.w - u.dims.z, 1e-20);
    o.n = vec3f(-(xp - xm) * s / (2.0 * step.x), -(yp - ym) * s / (2.0 * step.y), 1.0);
    if (o.ok < 0.5) { o.n = vec3f(0.0, 0.0, 1.0); }
    let p = vec3f(
        (f32(i) / (u.dims.x - 1.0) - 0.5) * u.size.x,
        (f32(j) / (u.dims.y - 1.0) - 0.5) * u.size.y,
        (clamp(t, -0.15, 1.15) - 0.5) * u.size.z);
    o.pos = u.mvp * vec4f(p, 1.0);
    o.t = t;
    return o;
}

@fragment fn fs(v: V) -> @location(0) vec4f {
    if (v.ok < 0.999) { discard; }
    let f = clamp(v.t, 0.0, 1.0) * 255.0;
    let a = u32(floor(f));
    let c = mix(u.lut[a].rgb, u.lut[min(a + 1u, 255u)].rgb, fract(f));
    let n = normalize(v.n);
    let l = 0.45 + 0.75 * abs(dot(n, normalize(u.light.xyz)));
    return vec4f(clamp(c * mix(1.0, l, u.size.w), vec3f(0.0), vec3f(1.0)), 1.0);
}
"#;

struct Mesh {
    rect: Rect,
    bind: wgpu::BindGroup,
    index: wgpu::Buffer,
    count: u32,
    w: usize,
    h: usize,
}

/// Breite, Höhe, Eckenliste und deren Länge eines früheren Netzes
type Old = Option<(usize, usize, wgpu::Buffer, u32)>;

impl Mesh {
    fn new(d: &wgpu::Device, q: &wgpu::Queue, layout: &wgpu::BindGroupLayout, uniform: &wgpu::Buffer, old: Old, r: &Raster) -> Option<Self> {
        if r.w < 2 || r.h < 2 {
            return None;
        }
        let vals: Vec<f32> = r.vals.iter().map(|v| if v.is_finite() { *v } else { 1e30 }).collect();
        let tex = d.create_texture_with_data(
            q,
            &wgpu::TextureDescriptor {
                label: Some("hoehen"),
                size: wgpu::Extent3d { width: r.w as u32, height: r.h as u32, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R32Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            bytemuck::cast_slice(&vals),
        );
        let bind = d.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&tex.create_view(&Default::default())) },
            ],
        });
        let (index, count) = match old {
            Some((w, h, index, count)) if (w, h) == (r.w, r.h) => (index, count),
            _ => {
                let mut v: Vec<u32> = Vec::with_capacity((r.w - 1) * (r.h - 1) * 6);
                for j in 0..r.h - 1 {
                    for i in 0..r.w - 1 {
                        let a = (j * r.w + i) as u32;
                        let b = a + r.w as u32;
                        v.extend([a, a + 1, b, b, a + 1, b + 1]);
                    }
                }
                let buf = d.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("netz"),
                    contents: bytemuck::cast_slice(&v),
                    usage: wgpu::BufferUsages::INDEX,
                });
                (buf, v.len() as u32)
            }
        };
        Some(Self { rect: r.rect, bind, index, count, w: r.w, h: r.h })
    }
}

struct Target {
    size: [u32; 2],
    color: wgpu::TextureView,
    msaa: wgpu::TextureView,
    depth: wgpu::TextureView,
}

pub struct Renderer {
    rs: RenderState,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    mesh: Option<Mesh>,
    /// Baut das nächste Netz; große Netze brauchen dafür Sekunden.
    next: Option<Job<Option<Mesh>>>,
    target: Option<Target>,
    id: Option<TextureId>,
    last: Option<Box<Uniform>>,
}

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

impl Renderer {
    pub fn new(rs: &RenderState) -> Self {
        let d = &rs.device;
        let module =
            d.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("oberflaeche"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let layout = d.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(size_of::<Uniform>() as u64),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let pl = d.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = d.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("oberflaeche"),
            layout: Some(&pl),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState { count: 4, ..Default::default() },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(FORMAT.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let uniform = d.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: size_of::<Uniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self { rs: rs.clone(), pipeline, layout, uniform, mesh: None, next: None, target: None, id: None, last: None }
    }

    /// Größte Kantenlänge des Netzes, die Grafikspeichergrenzen einhält.
    pub fn max_side(&self) -> usize {
        let l = self.rs.device.limits();
        let by_buffer = ((l.max_buffer_size / 24) as f64).sqrt() as usize;
        by_buffer.min(l.max_texture_dimension_2d as usize)
    }

    /// Baut das Netz im Hintergrund. Bis es fertig ist, bleibt das bisherige stehen.
    pub fn set_data(&mut self, r: Arc<Raster>) {
        let (d, q) = (self.rs.device.clone(), self.rs.queue.clone());
        let (layout, uniform) = (self.layout.clone(), self.uniform.clone());
        let old = self.mesh.as_ref().map(|m| (m.w, m.h, m.index.clone(), m.count));
        self.next = Some(Job::spawn("Netz aufbauen", move |_| Mesh::new(&d, &q, &layout, &uniform, old, &r)));
    }

    /// Übernimmt ein fertiges Netz. Liefert, ob noch eines gebaut wird.
    pub fn poll(&mut self) -> bool {
        match self.next.as_ref().map(Job::poll) {
            Some(Poll::Pending) => return true,
            Some(Poll::Ready(m)) => (self.mesh, self.next, self.last) = (m, None, None),
            Some(Poll::Failed) => self.next = None,
            None => {}
        }
        false
    }

    /// Ausschnitt, den das gezeigte Netz abdeckt
    pub fn shown(&self) -> Option<Rect> {
        self.mesh.as_ref().map(|m| m.rect)
    }

    fn resize(&mut self, size: [u32; 2]) {
        if self.target.as_ref().is_some_and(|t| t.size == size) {
            return;
        }
        let d = &self.rs.device;
        let make = |format, sample_count, usage| {
            d.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
            .create_view(&Default::default())
        };
        let att = wgpu::TextureUsages::RENDER_ATTACHMENT;
        let t = Target {
            size,
            color: make(FORMAT, 1, att | wgpu::TextureUsages::TEXTURE_BINDING),
            msaa: make(FORMAT, 4, att),
            depth: make(DEPTH, 4, att),
        };
        let mut r = self.rs.renderer.write();
        match self.id {
            Some(id) => r.update_egui_texture_from_wgpu_texture(d, &t.color, wgpu::FilterMode::Linear, id),
            None => self.id = Some(r.register_native_texture(d, &t.color, wgpu::FilterMode::Linear)),
        }
        drop(r);
        self.target = Some(t);
        self.last = None;
    }

    pub fn render(&mut self, size: [u32; 2], mvp: Mat4, cam: &Camera, look: Look, lut: &[Color32; 256]) -> Option<TextureId> {
        let (w, h) = self.mesh.as_ref().map(|m| (m.w, m.h))?;
        let max = self.rs.device.limits().max_texture_dimension_2d;
        self.resize(size.map(|s| s.clamp(1, max)));
        let [r, u, b] = cam.axes();
        let l = b + r * -0.6 + u * 0.8;
        let un = Box::new(Uniform {
            mvp,
            size: [look.size[0], look.size[1], look.size[2], look.shade],
            dims: [w as f32, h as f32, look.range.0, look.range.1],
            light: [l.x, l.y, l.z, 0.0],
            lut: std::array::from_fn(|i| {
                let c = lut[i];
                [c.r() as f32 / 255.0, c.g() as f32 / 255.0, c.b() as f32 / 255.0, 1.0]
            }),
        });
        if self.last.as_ref() != Some(&un) {
            self.rs.queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&*un));
            self.last = Some(un);
            let (t, m) = (self.target.as_ref()?, self.mesh.as_ref()?);
            let mut enc = self.rs.device.create_command_encoder(&Default::default());
            {
                let mut p = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("oberflaeche"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &t.msaa,
                        depth_slice: None,
                        resolve_target: Some(&t.color),
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Discard },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &t.depth,
                        depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                p.set_pipeline(&self.pipeline);
                p.set_bind_group(0, &m.bind, &[]);
                p.set_index_buffer(m.index.slice(..), wgpu::IndexFormat::Uint32);
                p.draw_indexed(0..m.count, 0, 0..1);
            }
            self.rs.queue.submit([enc.finish()]);
        }
        self.id
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            self.rs.renderer.write().free_texture(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kamera() {
        let c = Camera { yaw: 0.0, pitch: 0.0, ..Default::default() };
        let m = c.matrix(1.0);
        let p = project(&m, Vec3::ZERO).unwrap();
        assert!(p[0].abs() < 1e-6 && p[1].abs() < 1e-6);
        assert!(project(&m, Vec3::new(0.5, 0.0, 0.0)).unwrap()[0] > 0.1, "X zeigt nach rechts");
        assert!(project(&m, Vec3::new(0.0, 0.0, 0.5)).unwrap()[1] > 0.1, "Z zeigt nach oben");
        assert!(project(&m, Vec3::new(0.0, -10.0, 0.0)).is_none(), "hinter der Kamera");
    }
}
