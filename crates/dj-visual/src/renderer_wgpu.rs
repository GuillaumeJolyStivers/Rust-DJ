//! Rendu wgpu : scène procédurale, réduction pour l'IA, composition finale.
//!
//! ```text
//! scène future (540p) ─▶ réduction N×N ─▶ tampon lisible ─▶ IA ─▶ couches datées ─┐
//! scène présente (≤1080p, HDR) ───────────▶ composition + agrandissement ◀────────┘
//! ```
//!
//! Rien ici n'attend le GPU pendant le mix : les relectures sont asynchrones et une image sans
//! relecture libre se passe simplement de relecture.

use crate::audio_bridge::SPECTRUM_BANDS;
use bytemuck::{Pod, Zeroable};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::Instant;
use wgpu::util::DeviceExt as _;

/// Définitions possibles du fond, toujours en 16:9.
pub const HEIGHTS: [u32; 5] = [540, 720, 1080, 1440, 2160];
/// En dessous, une petite fenêtre montrerait des bords crénelés pour un gain infime.
const FULL_HD: u32 = 1080;
const SCENE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// Format des images échangées avec l'IA.
const AI_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

#[derive(Debug, thiserror::Error)]
pub enum GpuError {
    #[error("aucun GPU utilisable : {0}")]
    NoAdapter(#[from] wgpu::RequestAdapterError),
    #[error("GPU refusé : {0}")]
    Device(#[from] wgpu::RequestDeviceError),
    #[error("le GPU ne répond plus")]
    Lost,
}

/// Carte graphique ouverte.
pub struct Gpu {
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub info: wgpu::AdapterInfo,
    failed: Arc<AtomicBool>,
}

impl Gpu {
    /// Interfaces graphiques à essayer. La variable WGPU_BACKEND (dx12, vulkan, gl, metal) l'emporte.
    ///
    /// Pas de Vulkan sous Windows : certains pilotes Intel (igvk64.dll 31.0.101.2127) y plantent dès
    /// l'ouverture de la carte. C'est un plantage natif, que rien ne rattrape ici.
    pub fn backends() -> wgpu::Backends {
        wgpu::Backends::from_env().unwrap_or(if cfg!(windows) {
            wgpu::Backends::PRIMARY - wgpu::Backends::VULKAN
        } else {
            wgpu::Backends::PRIMARY
        })
    }

    pub fn instance() -> wgpu::Instance {
        wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: Self::backends(),
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        })
    }

    /// Ouvre le GPU le plus puissant, compatible avec `surface` si elle est donnée.
    pub fn open(
        instance: &wgpu::Instance,
        surface: Option<&wgpu::Surface<'_>>,
    ) -> Result<Self, GpuError> {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: surface,
            ..Default::default()
        }))?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("dj-visual"),
                required_features: adapter.features() & wgpu::Features::TIMESTAMP_QUERY,
                ..Default::default()
            }))?;
        // Par défaut, wgpu panique : inacceptable dans une application qui joue du son.
        let failed = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&failed);
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
            eprintln!("dj-visual, erreur GPU : {e}");
            flag.store(true, Ordering::Relaxed);
        }));
        let flag = Arc::clone(&failed);
        device.set_device_lost_callback(move |_, _| flag.store(true, Ordering::Relaxed));
        Ok(Self {
            info: adapter.get_info(),
            adapter,
            device,
            queue,
            failed,
        })
    }

    /// Vrai après une perte du GPU ou une erreur : tout est à recréer.
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }

    pub(crate) fn wait(&self) -> Result<(), GpuError> {
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map(|_| ())
            .map_err(|_| GpuError::Lost)
    }
}

/// Paramètres des shaders. Même disposition que `Globals` dans common.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct Globals {
    pub scene_px: [f32; 2],
    pub scene_uv: [f32; 2],
    pub target_px: [f32; 2],
    pub time: f32,
    pub beat: f32,
    pub bass: f32,
    pub mid: f32,
    pub treble: f32,
    pub level: f32,
    pub kick: f32,
    pub ai_mix: f32,
    pub ai_amount: f32,
    pub ai_px: f32,
    pub layer_a: u32,
    pub layer_b: u32,
    pub pad: [f32; 2],
    pub spectrum: [f32; SPECTRUM_BANDS],
}

const FREE: u8 = 0;
const BUSY: u8 = 1;
const READY: u8 = 2;
const FAILED: u8 = 3;

/// Tampons relus par le processeur sans jamais attendre le GPU.
struct Readback<T> {
    slots: Vec<(wgpu::Buffer, Arc<AtomicU8>, Option<T>)>,
    next: usize,
}

impl<T> Readback<T> {
    fn new(device: &wgpu::Device, label: &str, size: u64, count: usize) -> Self {
        let slot = |_| {
            let buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            (buf, Arc::new(AtomicU8::new(FREE)), None)
        };
        Self {
            slots: (0..count).map(slot).collect(),
            next: 0,
        }
    }

    fn free_slot(&self) -> Option<usize> {
        self.slots
            .iter()
            .position(|s| s.1.load(Ordering::Acquire) == FREE)
    }

    /// À appeler après `submit`.
    fn request(&mut self, i: usize, tag: T) {
        let (buf, state, t) = &mut self.slots[i];
        *t = Some(tag);
        state.store(BUSY, Ordering::Release);
        let s = Arc::clone(state);
        buf.map_async(wgpu::MapMode::Read, .., move |r| {
            s.store(if r.is_ok() { READY } else { FAILED }, Ordering::Release);
        });
    }

    /// Remet à `f` un tampon arrivé, s'il y en a un.
    fn take<R>(&mut self, f: impl FnOnce(&[u8], T) -> R) -> Option<R> {
        for _ in 0..self.slots.len() {
            let i = self.next;
            self.next = (self.next + 1) % self.slots.len();
            let (buf, state, tag) = &mut self.slots[i];
            match state.load(Ordering::Acquire) {
                READY => {
                    let out = match (buf.get_mapped_range(..), tag.take()) {
                        (Ok(view), Some(tag)) => Some(f(&view, tag)),
                        _ => None,
                    };
                    buf.unmap();
                    state.store(FREE, Ordering::Release);
                    return out;
                }
                FAILED => state.store(FREE, Ordering::Release),
                _ => {}
            }
        }
        None
    }
}

struct Timer {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    results: Readback<()>,
    period_ns: f32,
}

/// Textures dépendant de la taille des images IA.
struct AiTextures {
    size: u32,
    small: wgpu::Texture,
    small_view: wgpu::TextureView,
    layers: wgpu::Texture,
    capture: Readback<u32>,
    layers_view: wgpu::TextureView,
    bind: wgpu::BindGroup,
    /// Mêmes sources, mais avec la scène anticipée.
    ahead_sources: wgpu::BindGroup,
}

pub const fn width(height: u32) -> u32 {
    height * 16 / 9
}

/// Définition utile pour cette cible : inutile de calculer des pixels que l'écran n'a pas.
fn useful_height(target: (u32, u32)) -> u32 {
    let need = target.1.max(target.0 * 9 / 16).max(FULL_HD);
    HEIGHTS.into_iter().find(|h| *h >= need).unwrap_or(2160)
}

fn scene_texture(d: &wgpu::Device, label: &str, height: u32) -> wgpu::TextureView {
    target_texture(d, label, SCENE_FORMAT, width(height), height).create_view(&Default::default())
}

pub struct Renderer {
    uniform: wgpu::Buffer,
    uniform_bind: wgpu::BindGroup,
    ahead_uniform: wgpu::Buffer,
    ahead_bind: wgpu::BindGroup,
    ahead_view: wgpu::TextureView,
    ahead_height: u32,
    sampler: wgpu::Sampler,
    source_layout: wgpu::BindGroupLayout,
    scene_pipe: wgpu::RenderPipeline,
    shrink_pipe: wgpu::RenderPipeline,
    compose_pipe: wgpu::RenderPipeline,
    scene_view: wgpu::TextureView,
    /// Hauteur de cette texture ; la scène peut n'en occuper qu'une partie.
    scene_height: u32,
    /// Hauteur calculée à la dernière image.
    rendered: u32,
    ai: AiTextures,
    timer: Option<Timer>,
    /// Images envoyées au GPU et pas encore terminées, avec leur numéro et leur heure d'envoi.
    in_flight: VecDeque<(u64, Instant)>,
    sent: u64,
    done: Arc<AtomicU64>,
    height: u32,
}

/// Une image à dessiner.
pub struct Draw<'a> {
    pub target: &'a wgpu::TextureView,
    pub target_size: (u32, u32),
    pub globals: Globals,
    /// Scène à dessiner en plus pour l'IA, souvent celle d'un instant futur, et son étiquette.
    pub capture: Option<(u32, Globals)>,
}

impl Renderer {
    /// `format` : celui de la fenêtre ou de la texture de sortie.
    pub fn new(gpu: &Gpu, format: wgpu::TextureFormat) -> Self {
        let d = &gpu.device;
        let shader = |name: &str, body: &str| {
            d.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(name),
                source: wgpu::ShaderSource::Wgsl(
                    format!("{}\n{body}", include_str!("../shaders/common.wgsl")).into(),
                ),
            })
        };
        let scene = shader("scène", include_str!("../shaders/scene.wgsl"));
        let post = shader("composition", include_str!("../shaders/post.wgsl"));

        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let texture = |view_dimension| wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension,
            multisampled: false,
        };
        let uniform_layout = d.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("paramètres"),
            entries: &[entry(
                0,
                wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
            )],
        });
        let source_layout = d.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sources"),
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
                entry(1, texture(wgpu::TextureViewDimension::D2)),
                entry(2, texture(wgpu::TextureViewDimension::D2Array)),
            ],
        });
        let pipe = |module: &wgpu::ShaderModule,
                    entry,
                    format,
                    layouts: &[Option<&wgpu::BindGroupLayout>]| {
            let layout = d.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(entry),
                bind_group_layouts: layouts,
                immediate_size: 0,
            });
            d.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState::from(format))],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let both = [Some(&uniform_layout), Some(&source_layout)];
        let scene_pipe = pipe(&scene, "scene", SCENE_FORMAT, &both[..1]);
        let shrink_pipe = pipe(&post, "shrink", AI_FORMAT, &both);
        let compose_pipe = pipe(&post, "compose", format, &both);

        let uniforms = || {
            let buffer = d.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("paramètres"),
                contents: bytemuck::bytes_of(&Globals::default()),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            });
            let bind = d.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("paramètres"),
                layout: &uniform_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            });
            (buffer, bind)
        };
        let (uniform, uniform_bind) = uniforms();
        let (ahead_uniform, ahead_bind) = uniforms();
        let ahead_view = scene_texture(d, "scène anticipée", 540);
        let sampler = d.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("bilinéaire"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        // Toujours en 1080p : baisser la définition n'utilise qu'une partie de la texture, sans
        // rien réallouer, donc sans à-coup.
        let scene_view = scene_texture(d, "scène", FULL_HD);
        let timer = gpu
            .device
            .features()
            .contains(wgpu::Features::TIMESTAMP_QUERY)
            .then(|| Timer {
                queries: d.create_query_set(&wgpu::QuerySetDescriptor {
                    label: Some("durée"),
                    ty: wgpu::QueryType::Timestamp,
                    count: 2,
                }),
                resolve: d.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("durée"),
                    size: 16,
                    usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                }),
                results: Readback::new(d, "durée", 16, 4),
                period_ns: gpu.queue.get_timestamp_period(),
            });
        let ai = AiTextures::new(
            d,
            &source_layout,
            &sampler,
            [&scene_view, &ahead_view],
            256,
            2,
        );
        Self {
            uniform,
            uniform_bind,
            ahead_uniform,
            ahead_bind,
            ahead_view,
            ahead_height: 540,
            sampler,
            source_layout,
            scene_pipe,
            shrink_pipe,
            compose_pipe,
            scene_view,
            scene_height: FULL_HD,
            rendered: FULL_HD,
            ai,
            timer,
            in_flight: VecDeque::new(),
            sent: 0,
            done: Arc::default(),
            height: FULL_HD,
        }
    }

    /// Définition maximale du fond. Celle de la cible la limite aussi.
    pub fn set_height(&mut self, height: u32) {
        self.height = height.clamp(180, 2160);
    }

    /// Hauteur réellement calculée à la dernière image.
    pub fn rendered_height(&self) -> u32 {
        self.rendered
    }

    /// Prépare les échanges avec l'IA. À faire quand l'image stylisée est invisible.
    pub fn configure_ai(&mut self, gpu: &Gpu, size: u32, layers: u32) {
        if self.ai.size != size || self.ai.layers.depth_or_array_layers() != layers {
            // Assez de pixels pour l'entrée de l'IA, sans plus.
            let ahead = size.max(540);
            if ahead != self.ahead_height {
                self.ahead_view = scene_texture(&gpu.device, "scène anticipée", ahead);
                self.ahead_height = ahead;
            }
            self.ai = AiTextures::new(
                &gpu.device,
                &self.source_layout,
                &self.sampler,
                [&self.scene_view, &self.ahead_view],
                size,
                layers,
            );
        }
    }

    pub fn ai_size(&self) -> u32 {
        self.ai.size
    }

    /// Texture intermédiaire N×N remise à l'IA, réutilisable par un autre module sur le même GPU.
    pub fn ai_input(&self) -> &wgpu::Texture {
        &self.ai.small
    }

    pub fn can_capture(&self) -> bool {
        self.ai.capture.free_slot().is_some()
    }

    /// Image réduite arrivée du GPU, en RVBA 8 bits, avec son étiquette.
    pub fn take_capture<R>(&mut self, f: impl FnOnce(&[u8], u32) -> R) -> Option<R> {
        self.ai.capture.take(f)
    }

    /// Dépose une image stylisée dans une couche. Ignorée si sa taille n'est plus la bonne.
    pub fn upload_ai(&self, gpu: &Gpu, layer: u32, rgba: &[u8]) {
        let n = self.ai.size;
        if rgba.len() != (n * n * 4) as usize || layer >= self.ai.layers.depth_or_array_layers() {
            return;
        }
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.ai.layers,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: 0,
                    y: 0,
                    z: layer,
                },
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(n * 4),
                rows_per_image: Some(n),
            },
            wgpu::Extent3d {
                width: n,
                height: n,
                depth_or_array_layers: 1,
            },
        );
    }

    pub fn has_gpu_timer(&self) -> bool {
        self.timer.is_some()
    }

    /// Durée GPU, en ms, d'une image terminée récemment. Ne voit pas l'attente derrière un autre
    /// travail (IA, autre programme) : voir [`Self::backlog_ms`].
    pub fn take_gpu_ms(&mut self) -> Option<f32> {
        let t = self.timer.as_mut()?;
        let period = t.period_ns;
        t.results.take(|bytes, ()| {
            let [a, b]: [u64; 2] = bytemuck::pod_read_unaligned(bytes);
            b.saturating_sub(a) as f32 * period * 1e-6
        })
    }

    /// Âge, en ms, de la plus ancienne image envoyée et pas encore terminée. Appelé juste avant
    /// l'image suivante, il dépasse la durée d'une image dès que le GPU prend du retard, quelle
    /// qu'en soit la cause.
    pub fn backlog_ms(&mut self) -> f32 {
        let done = self.done.load(Ordering::Acquire);
        while self.in_flight.front().is_some_and(|(n, _)| *n <= done) {
            self.in_flight.pop_front();
        }
        self.in_flight
            .front()
            .map_or(0.0, |(_, t)| t.elapsed().as_secs_f32() * 1000.0)
    }

    pub fn draw(&mut self, gpu: &Gpu, frame: Draw<'_>) {
        let h = self.height.min(useful_height(frame.target_size));
        let w = width(h);
        self.rendered = h;
        if h > self.scene_height {
            // Plein écran sur un écran plus grand : les images de l'IA sont conservées.
            self.scene_view = scene_texture(&gpu.device, "scène", h);
            self.scene_height = h;
            let (layout, sampler) = (&self.source_layout, &self.sampler);
            self.ai.bind = bind_sources(
                &gpu.device,
                layout,
                sampler,
                &self.scene_view,
                &self.ai.layers_view,
            );
        }
        let globals = Globals {
            scene_px: [w as f32, h as f32],
            scene_uv: [
                w as f32 / width(self.scene_height) as f32,
                h as f32 / self.scene_height as f32,
            ],
            target_px: [frame.target_size.0 as f32, frame.target_size.1 as f32],
            ai_px: self.ai.size as f32,
            ..frame.globals
        };
        gpu.queue
            .write_buffer(&self.uniform, 0, bytemuck::bytes_of(&globals));
        let capture = frame
            .capture
            .and_then(|(tag, g)| Some((self.ai.capture.free_slot()?, tag, g)));
        if let Some((_, _, future)) = &capture {
            let globals = Globals {
                scene_px: [width(self.ahead_height) as f32, self.ahead_height as f32],
                scene_uv: [1.0; 2],
                ai_px: self.ai.size as f32,
                ..*future
            };
            gpu.queue
                .write_buffer(&self.ahead_uniform, 0, bytemuck::bytes_of(&globals));
        }

        let mut enc = gpu.device.create_command_encoder(&Default::default());
        let time_slot = self.timer.as_ref().and_then(|t| t.results.free_slot());
        let stamps = |begin, end| {
            let t = self.timer.as_ref().filter(|_| time_slot.is_some())?;
            Some(wgpu::RenderPassTimestampWrites {
                query_set: &t.queries,
                beginning_of_pass_write_index: begin,
                end_of_pass_write_index: end,
            })
        };
        let mut pass =
            |label, view, pipe, viewport: Option<(u32, u32)>, params, sources, timestamp_writes| {
                let mut p = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some(label),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    timestamp_writes,
                    ..Default::default()
                });
                if let Some((w, h)) = viewport {
                    p.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
                }
                p.set_pipeline(pipe);
                p.set_bind_group(0, params, &[]);
                if let Some(s) = sources {
                    p.set_bind_group(1, s, &[]);
                }
                p.draw(0..3, 0..1);
            };
        let now = &self.uniform_bind;
        pass(
            "scène",
            &self.scene_view,
            &self.scene_pipe,
            Some((w, h)),
            now,
            None::<&wgpu::BindGroup>,
            stamps(Some(0), None),
        );
        if capture.is_some() {
            let ahead = &self.ahead_bind;
            pass(
                "scène anticipée",
                &self.ahead_view,
                &self.scene_pipe,
                None,
                ahead,
                None,
                None,
            );
            let sources = Some(&self.ai.ahead_sources);
            pass(
                "réduction",
                &self.ai.small_view,
                &self.shrink_pipe,
                None,
                ahead,
                sources,
                None,
            );
        }
        pass(
            "composition",
            frame.target,
            &self.compose_pipe,
            None,
            now,
            Some(&self.ai.bind),
            stamps(None, Some(1)),
        );

        if let Some((slot, ..)) = capture {
            let n = self.ai.size;
            enc.copy_texture_to_buffer(
                self.ai.small.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &self.ai.capture.slots[slot].0,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(n * 4),
                        rows_per_image: Some(n),
                    },
                },
                self.ai.small.size(),
            );
        }
        if let (Some(t), Some(slot)) = (&self.timer, time_slot) {
            enc.resolve_query_set(&t.queries, 0..2, &t.resolve, 0);
            enc.copy_buffer_to_buffer(&t.resolve, 0, &t.results.slots[slot].0, 0, 16);
        }
        gpu.queue.submit([enc.finish()]);
        self.sent += 1;
        self.in_flight.push_back((self.sent, Instant::now()));
        let (done, n) = (Arc::clone(&self.done), self.sent);
        gpu.queue.on_submitted_work_done(move || {
            done.fetch_max(n, Ordering::AcqRel);
        });
        if let Some((slot, tag, _)) = capture {
            self.ai.capture.request(slot, tag);
        }
        if let (Some(t), Some(slot)) = (&mut self.timer, time_slot) {
            t.results.request(slot, ());
        }
    }

    /// Dessine une image et attend sa fin. Réservé à la calibration : bloque le thread appelant.
    /// Renvoie la durée GPU, puis la durée totale vue du processeur, attentes comprises.
    pub fn draw_and_time(&mut self, gpu: &Gpu, frame: Draw<'_>) -> Result<(f32, f32), GpuError> {
        let t0 = Instant::now();
        self.draw(gpu, frame);
        gpu.wait()?;
        if gpu.failed() {
            return Err(GpuError::Lost);
        }
        let wall = t0.elapsed().as_secs_f32() * 1000.0;
        self.backlog_ms();
        // Sans horodatage GPU, la durée vue du processeur : un peu pessimiste.
        Ok((self.take_gpu_ms().unwrap_or(wall), wall))
    }
}

impl AiTextures {
    fn new(
        d: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        scenes: [&wgpu::TextureView; 2],
        size: u32,
        layers: u32,
    ) -> Self {
        // La copie vers un tampon exige des lignes multiples de 256 octets.
        assert!(
            size.is_multiple_of(64) && size > 0 && layers >= 2,
            "taille IA {size}×{layers}"
        );
        let small = target_texture(d, "entrée IA", AI_FORMAT, size, size);
        let layers = d.create_texture(&wgpu::TextureDescriptor {
            label: Some("images stylisées"),
            size: wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: layers,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: AI_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = layers.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        let [bind, ahead_sources] = scenes.map(|s| bind_sources(d, layout, sampler, s, &view));
        Self {
            size,
            small_view: small.create_view(&Default::default()),
            small,
            layers,
            capture: Readback::new(d, "relecture IA", (size * size * 4) as u64, 2),
            layers_view: view,
            bind,
            ahead_sources,
        }
    }
}

fn bind_sources(
    d: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    scene: &wgpu::TextureView,
    layers: &wgpu::TextureView,
) -> wgpu::BindGroup {
    let view = wgpu::BindingResource::TextureView;
    let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
    d.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("sources"),
        layout,
        entries: &[
            entry(0, wgpu::BindingResource::Sampler(sampler)),
            entry(1, view(scene)),
            entry(2, view(layers)),
        ],
    })
}

fn target_texture(
    d: &wgpu::Device,
    label: &str,
    format: wgpu::TextureFormat,
    w: u32,
    h: u32,
) -> wgpu::Texture {
    d.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

/// Cible hors écran, pour la calibration, les tests ou une intégration dans une autre fenêtre.
pub fn offscreen(gpu: &Gpu, format: wgpu::TextureFormat, w: u32, h: u32) -> wgpu::Texture {
    target_texture(&gpu.device, "hors écran", format, w, h)
}

/// Relit une texture RVBA 8 bits. Bloque : tests et captures d'écran seulement.
pub fn read_rgba(gpu: &Gpu, t: &wgpu::Texture) -> Result<Vec<u8>, GpuError> {
    let row = (t.width() * 4).next_multiple_of(256);
    let mut rb = Readback::new(&gpu.device, "capture", (row * t.height()) as u64, 1);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        t.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &rb.slots[0].0,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: None,
            },
        },
        t.size(),
    );
    gpu.queue.submit([enc.finish()]);
    rb.request(0, ());
    gpu.wait()?;
    rb.take(|b, ()| {
        b.chunks(row as usize)
            .flat_map(|r| &r[..(t.width() * 4) as usize])
            .copied()
            .collect()
    })
    .ok_or(GpuError::Lost)
}
