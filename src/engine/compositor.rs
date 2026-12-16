    use super::sys::{BufferPool, ColorMatrix, PixelBuffer};
    use crate::config::{ChatHighlight, ChatMessage, ChatOverlayStyle, Countdown, Scene, SourceKind, TwitchAlert, contain};
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64};

    pub(crate) static MEASURE_METAL: AtomicBool = AtomicBool::new(false);
    pub(crate) static METAL_NS: AtomicU64 = AtomicU64::new(0);
    pub(crate) static SCALED_PREVIEWS: AtomicU64 = AtomicU64::new(0);

    pub struct SourceFrame {
        pub stamp: u64,
        pub frame: PixelBuffer,
        pub person: Option<PixelBuffer>,
    }

    #[derive(Clone)]
    enum CpuContent {
        Color(u32),
        Frame(PixelBuffer),
        Text { text: String, size: f32, rgb: u32, bold: bool },
        /// Tarjeta con fondo redondeado y líneas ya resueltas (chat/alertas).
        Card { bg: u32, bg_alpha: f32, radius: f32, pad: f32, lines: Vec<(String, f32, u32, bool)> },
    }

    /// Capa ya resuelta en CPU: contenido + rectángulo destino en el lienzo.
    /// Forma de recorte/borde/sombra de una capa (SDF en el pintado).
    #[derive(Clone)]
    struct ShapeFx {
        cx: f32,
        cy: f32,
        hw: f32,
        hh: f32,
        radius: f32,
        border_width: f32,
        border_rgb: u32,
        blur: f32,
    }

    impl ShapeFx {
        /// Distancia con signo a la caja redondeada (negativo = dentro).
        fn sdf(&self, px: f32, py: f32) -> f32 {
            let r = self.radius.min(self.hw.min(self.hh));
            let qx = (px - self.cx).abs() - (self.hw - r);
            let qy = (py - self.cy).abs() - (self.hh - r);
            let ax = qx.max(0.0);
            let ay = qy.max(0.0);
            (ax * ax + ay * ay).sqrt() + qx.max(qy).min(0.0) - r
        }
        fn alpha(&self, px: f32, py: f32) -> f32 {
            (0.5 - self.sdf(px, py)).clamp(0.0, 1.0)
        }
    }

    #[derive(Clone)]
    pub struct Layer {
        content: CpuContent,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        opacity: f32,
        region: [f32; 4],
        person: Option<PixelBuffer>,
        shape: Option<ShapeFx>,
        shadow: bool,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Target {
        Program,
        Preview(u32, u32),
    }

    /// Trabajo terminado en el stub: el frame ya está compuesto en CPU.
    pub struct PendingRender {
        frame: Option<PixelBuffer>,
        preview: Option<PixelBuffer>,
    }

    pub struct TwitchLayers {
        pub layers: Vec<Layer>,
        /// Es una prueba del editor: sólo para el preview.
        pub preview_only: bool,
    }

    /// Recursos GPU: en Windows llegan con D3D11/wgpu (M5). `Clone` como el
    /// real (referencias compartidas a dispositivo y colas).
    #[derive(Clone)]
    /// Estado wgpu compartido (device/queue/pipeline) del compositor GPU.
    /// En macOS no existe: allí manda Metal. Si no hay adaptador, `None` y
    /// el compositor sigue en CPU.
    pub struct GpuState {
        name: String,
        device: wgpu::Device,
        queue: wgpu::Queue,
        pipeline: wgpu::RenderPipeline,
        bind_layout: wgpu::BindGroupLayout,
        sampler: wgpu::Sampler,
    }

    const GPU_SHADER: &str = r#"
struct Uniforms {
    dest: vec4f,
    region: vec4f,
    canvas_opacity: vec4f,
    shape_center_radius: vec4f,
    shape_half_blur: vec4f,
    border_rgb: vec4f,
    tint: vec4f,
};
@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

struct VsOut {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
};

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> VsOut {
    var corner = vec2f(0.0, 0.0);
    switch (vi) {
        case 0u: { corner = vec2f(0.0, 0.0); }
        case 1u: { corner = vec2f(1.0, 0.0); }
        case 2u: { corner = vec2f(0.0, 1.0); }
        case 3u: { corner = vec2f(1.0, 1.0); }
        case 4u: { corner = vec2f(1.0, 0.0); }
        default: { corner = vec2f(0.0, 1.0); }
    }
    let dest = u.dest.xy + corner * u.dest.zw;
    let x = dest.x / u.canvas_opacity.x * 2.0 - 1.0;
    let y = 1.0 - dest.y / u.canvas_opacity.y * 2.0;
    var out: VsOut;
    out.pos = vec4f(x, y, 0.0, 1.0);
    out.uv = mix(u.region.xy, u.region.zw, corner);
    return out;
}

fn sdf(px: vec2f) -> f32 {
    let center = u.shape_center_radius.xy;
    let half = u.shape_half_blur.xy;
    let r = min(u.shape_center_radius.z, min(half.x, half.y));
    let q = abs(px - center) - (half - vec2f(r));
    return length(max(q, vec2f(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

@fragment
fn fs(@location(0) uv: vec2f, @builtin(position) pos: vec4f) -> @location(0) vec4f {
    let opacity = u.canvas_opacity.z;
    let mode = u.canvas_opacity.w;
    let sd = sdf(pos.xy);
    if (mode > 0.5 && mode < 1.5) {
        let a = clamp(-sd / max(u.shape_half_blur.z, 1.0), 0.0, 1.0) * 0.45 * opacity;
        return vec4f(0.0, 0.0, 0.0, a);
    }
    var texel = vec4f(1.0);
    if (u.shape_half_blur.w > 0.5) {
        texel = textureSample(tex, samp, uv);
    }
    var col = texel * u.tint;
    var a = col.a * opacity;
    if (mode > 1.5) {
        a *= clamp(0.5 - sd, 0.0, 1.0);
    }
    col = vec4f(col.rgb, a);
    let border_w = u.shape_center_radius.w;
    if (border_w > 0.0 && sd < 0.0) {
        let t = clamp(1.0 + sd / border_w, 0.0, 1.0) * opacity;
        col = vec4f(mix(col.rgb, u.border_rgb.rgb, t), max(col.a, t));
    }
    return col;
}
"#;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct GpuUniforms {
        dest: [f32; 4],
        region: [f32; 4],
        canvas_opacity: [f32; 4],
        shape_center_radius: [f32; 4],
        shape_half_blur: [f32; 4],
        border_rgb: [f32; 4],
        tint: [f32; 4],
    }

    fn gpu_block_on<F: std::future::Future>(fut: F) -> F::Output {
        struct Noop;
        impl std::task::Wake for Noop {
            fn wake(self: std::sync::Arc<Self>) {}
        }
        let waker = std::task::Waker::from(std::sync::Arc::new(Noop));
        let mut cx = std::task::Context::from_waker(&waker);
        let mut fut = Box::pin(fut);
        loop {
            match std::future::Future::poll(fut.as_mut(), &mut cx) {
                std::task::Poll::Ready(value) => return value,
                std::task::Poll::Pending => std::thread::sleep(std::time::Duration::from_millis(1)),
            }
        }
    }

    impl GpuState {
        pub fn name(&self) -> &str {
            &self.name
        }

        fn new() -> Option<Self> {
            let mut instance_desc = wgpu::InstanceDescriptor::new_without_display_handle();
            instance_desc.backends = wgpu::Backends::PRIMARY;
            let instance = wgpu::Instance::new(instance_desc);
            let adapter = gpu_block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            }))
            .ok()?;
            let info = adapter.get_info();
            log::info!("Compositor GPU: adaptador {}", info.name);
            let (device, queue) = gpu_block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("midulive-compositor"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::downlevel_defaults(),
                ..Default::default()
            }))
            .ok()?;
            // Sin esto, un error de validación tumba el hilo del compositor;
            // mejor registrarlo y caer a CPU en el siguiente frame.
            device.on_uncaptured_error(Arc::new(|error| {
                log::warn!("wgpu: {error}");
            }));
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("midulive-compositor"),
                source: wgpu::ShaderSource::Wgsl(GPU_SHADER.into()),
            });
            let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("midulive-compositor-layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: true, min_binding_size: None },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("midulive-compositor-pipeline-layout"),
                bind_group_layouts: &[Some(&bind_layout)],
                immediate_size: 0,
            });
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("midulive-compositor-pipeline"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                multiview_mask: None,
                cache: None,
            });
            let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("midulive-compositor-sampler"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            });
            Some(Self { name: info.name.clone(), device, queue, pipeline, bind_layout, sampler })
        }
    }

    #[derive(Clone)]
    pub struct MetalResources {
        gpu: Option<Arc<GpuState>>,
    }

    impl MetalResources {
        pub fn prepare() -> Option<Self> {
            // wgpu (DX12) en Windows; None deja el compositor en CPU.
            Some(Self { gpu: GpuState::new().map(Arc::new) })
        }
    }

    /// Convierte un frame (BGRA o NV12) a RGBA8 compacto para subirlo a GPU.
    fn frame_to_rgba(frame: &PixelBuffer) -> Option<(Vec<u8>, u32, u32)> {
        let (w, h) = (frame.width(), frame.height());
        if w == 0 || h == 0 {
            return None;
        }
        let lock = frame.lock_read()?;
        let mut rgba = vec![0u8; w * h * 4];
        if frame.is_planar() {
            let y_plane = lock.plane(0)?;
            let uv_plane = lock.plane(1)?;
            let bt709 = !frame.is_bt601();
            for y in 0..h {
                for x in 0..w {
                    let lum = y_plane.data[y * y_plane.stride + x] as f32 - 16.0;
                    let u = uv_plane.data[(y / 2) * uv_plane.stride + (x & !1)] as f32 - 128.0;
                    let v = uv_plane.data[(y / 2) * uv_plane.stride + (x & !1) + 1] as f32 - 128.0;
                    let (r, g, b) = if bt709 {
                        (1.164 * lum + 1.793 * v, 1.164 * lum - 0.533 * v - 0.213 * u, 1.164 * lum + 2.115 * u)
                    } else {
                        (1.164 * lum + 1.596 * v, 1.164 * lum - 0.813 * v - 0.391 * u, 1.164 * lum + 2.018 * u)
                    };
                    let i = (y * w + x) * 4;
                    rgba[i] = r.round().clamp(0.0, 255.0) as u8;
                    rgba[i + 1] = g.round().clamp(0.0, 255.0) as u8;
                    rgba[i + 2] = b.round().clamp(0.0, 255.0) as u8;
                    rgba[i + 3] = 255;
                }
            }
        } else {
            let plane = lock.plane(0)?;
            for y in 0..h {
                let s = y * plane.stride;
                for x in 0..w {
                    let si = s + x * 4;
                    let di = (y * w + x) * 4;
                    rgba[di] = plane.data[si + 2];
                    rgba[di + 1] = plane.data[si + 1];
                    rgba[di + 2] = plane.data[si];
                    rgba[di + 3] = plane.data[si + 3];
                }
            }
        }
        Some((rgba, w as u32, h as u32))
    }


    pub struct Compositor {
        /// Tamaño nativo de cada fuente (según el último frame o recurso cargado).
        pub native_sizes: HashMap<u64, (f32, f32)>,
        /// Dónde queda la tarjeta del chat en el lienzo, ya reposada.
        pub chat_rect: Option<(f32, f32, f32, f32)>,
        sizes_changed: bool,
        canvas: (u32, u32),
        images: HashMap<String, PixelBuffer>,
        gpu: Option<Arc<GpuState>>,
        gpu_failed: std::cell::Cell<bool>,
        gpu_textures: std::cell::RefCell<HashMap<(u32, u32), wgpu::Texture>>,
        chat: Option<Arc<ChatHighlight>>,
        feed_messages: Arc<Vec<crate::config::ChatMessage>>,
        feed_live: bool,
        alert: Option<Arc<crate::config::TwitchAlert>>,
    }

    /// Bilineal de un canal con función de acceso (x, y) ya acotada.
    fn bilinear(get: impl Fn(usize, usize) -> f32, w: usize, h: usize, x: f32, y: f32) -> f32 {
        let x = x.clamp(0.0, w.saturating_sub(1) as f32);
        let y = y.clamp(0.0, h.saturating_sub(1) as f32);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let top = get(x0, y0) * (1.0 - fx) + get(x1, y0) * fx;
        let bottom = get(x0, y1) * (1.0 - fx) + get(x1, y1) * fx;
        top * (1.0 - fy) + bottom * fy
    }

    impl Compositor {
        pub fn new(metal: MetalResources) -> Self {
            Self { native_sizes: HashMap::new(), chat_rect: None, sizes_changed: false, canvas: (0, 0), images: HashMap::new(), chat: None, feed_messages: Arc::new(Vec::new()), feed_live: false, alert: None, gpu: metal.gpu.clone(), gpu_failed: std::cell::Cell::new(false), gpu_textures: std::cell::RefCell::new(HashMap::new()) }
        }

        pub fn renderer(&self) -> super::gpu::Renderer {
            super::gpu::Renderer::Gpu {
                name: self.gpu.as_ref().map(|gpu| gpu.name().to_string()).unwrap_or_else(|| "CPU".to_string()),
            }
        }

        pub fn set_canvas(&mut self, width: u32, height: u32) {
            self.canvas = (width, height);
        }
        pub fn release_unused_pools(&mut self, _program: bool, _preview: bool) {}
        pub fn finish_transition(&self) {}
        pub fn share_images(&mut self, _other: &Compositor) {}
        pub fn trim_hidden(&self, _now: std::time::Instant) {}
        pub fn clear_images(&mut self) {
            self.images.clear();
        }

        pub fn retain_sources(&mut self, keep: &HashMap<u64, bool>, chat: Option<Arc<ChatHighlight>>) {
            self.chat = chat;
            self.native_sizes.retain(|id, _| keep.contains_key(id));
        }

        pub fn take_sizes_changed(&mut self) -> bool {
            std::mem::take(&mut self.sizes_changed)
        }

        fn note_size(&mut self, id: u64, size: (f32, f32)) {
            if self.native_sizes.get(&id) != Some(&size) {
                self.native_sizes.insert(id, size);
                self.sizes_changed = true;
            }
        }

        fn load_image(&mut self, path: &str) -> Option<PixelBuffer> {
            if let Some(buffer) = self.images.get(path) {
                return Some(buffer.clone());
            }
            let image = image::open(path).ok()?.to_rgba8();
            let (w, h) = (image.width(), image.height());
            let mut pool = BufferPool::new(w, h, platform::cv::FORMAT_BGRA, ColorMatrix::Bt709)?;
            let mut frame = pool.next_mut()?;
            {
                let mut lock = frame.lock()?;
                let plane = lock.plane_mut(0)?;
                for y in 0..h as usize {
                    let src = &image.as_raw()[y * w as usize * 4..(y + 1) * w as usize * 4];
                    let dst = &mut plane.data[y * plane.stride..y * plane.stride + src.len()];
                    // RGBA -> BGRA por píxel.
                    for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                        d[0] = s[2];
                        d[1] = s[1];
                        d[2] = s[0];
                        d[3] = s[3];
                    }
                }
            }
            let shared = frame.into_shared();
            self.images.insert(path.to_string(), shared.clone());
            Some(shared)
        }

        pub fn compose(&mut self, scene: &Scene, frame_for: impl FnMut(usize) -> Option<SourceFrame>) -> Vec<Layer> {
            self.compose_at(scene, crate::config::now_ms(), frame_for)
        }

        pub fn compose_at(
            &mut self,
            scene: &Scene,
            _now_ms: u64,
            mut frame_for: impl FnMut(usize) -> Option<SourceFrame>,
        ) -> Vec<Layer> {
            // CPU v1: color, frames con contain+crop (pantalla/ventana/
            // cámara/vídeo/web) e imagen de disco. Texto, cuentas atrás,
            // chat, alertas y navegador se componen en M5 (raster/GPU), y
            // los efectos de forma/borde/sombra también; la máscara de
            // persona sí se aplica (recorte por alfa).
            let mut layers = Vec::with_capacity(scene.sources.len());
            for (index, source) in scene.sources.iter().enumerate() {
                let layout = source.layout(crate::config::Canvas::Main);
                if !layout.visible || layout.w < 1.0 || layout.h < 1.0 || source.opacity <= 0.001 {
                    continue;
                }
                let rect = (layout.x, layout.y, layout.w, layout.h);
                let layer = match &source.kind {
                    SourceKind::Color { rgb } => Some(Layer {
                        content: CpuContent::Color(*rgb),
                        x: rect.0,
                        y: rect.1,
                        w: rect.2,
                        h: rect.3,
                        opacity: source.opacity,
                        region: [0.0, 0.0, 1.0, 1.0],
                        person: None,
                        shape: None,
                        shadow: false,
                    }),
                    SourceKind::Image { path } => {
                        let Some(buffer) = self.load_image(path) else { continue };
                        let (iw, ih) = (buffer.width() as f32, buffer.height() as f32);
                        self.note_size(source.id, (iw, ih));
                        let ((x, y, w, h), _) = contain(rect, layout.crop.visible((iw, ih)));
                        Some(Layer {
                            content: CpuContent::Frame(buffer),
                            x,
                            y,
                            w,
                            h,
                            opacity: source.opacity,
                            region: layout.crop.uv((iw, ih)),
                            person: None,
                            shape: None,
                            shadow: false,
                        })
                    }
                    SourceKind::Display { .. }
                    | SourceKind::Window { .. }
                    | SourceKind::Camera { .. }
                    | SourceKind::Video { .. }
                    | SourceKind::Browser(_) => {
                        let Some(sampled) = frame_for(index) else { continue };
                        let (iw, ih) = (sampled.frame.width() as f32, sampled.frame.height() as f32);
                        if iw < 1.0 || ih < 1.0 {
                            continue;
                        }
                        self.note_size(source.id, (iw, ih));
                        let ((x, y, w, h), _) = contain(rect, layout.crop.visible((iw, ih)));
                        Some(Layer {
                            content: CpuContent::Frame(sampled.frame),
                            x,
                            y,
                            w,
                            h,
                            opacity: source.opacity,
                            region: layout.crop.uv((iw, ih)),
                            person: sampled.person.filter(|_| source.effects.remove_background),
                            shape: None,
                            shadow: false,
                        })
                    }
                    SourceKind::Chat(style) => {
                        let Some(chat) = self.chat.clone() else { continue };
                        let (rect, lines, bg, bg_alpha) = chat_card_lines(&chat, style.size, layout.x, layout.y, layout.w, layout.h, self.canvas);
                        self.chat_rect = Some(rect);
                        Some(Layer {
                            content: CpuContent::Card { bg, bg_alpha, radius: style.size * 0.35, pad: style.size * 0.4, lines },
                            x: rect.0,
                            y: rect.1,
                            w: rect.2,
                            h: rect.3,
                            opacity: source.opacity,
                            region: [0.0, 0.0, 1.0, 1.0],
                            person: None,
                            shape: None,
                            shadow: false,
                        })
                    }
                    SourceKind::ChatFeed(style) => {
                        let (rect, lines) = chat_feed_lines(&self.feed_messages, style, layout.x, layout.y, layout.w, layout.h);
                        let (bg, bg_alpha) = match style.background {
                            crate::config::ChatBackground::None => (style.bg_rgb, 0.0),
                            _ => (style.bg_rgb, style.bg_opacity),
                        };
                        (!lines.is_empty()).then(|| Layer {
                            content: CpuContent::Card { bg, bg_alpha, radius: style.bg_radius, pad: style.size * 0.35, lines },
                            x: rect.0,
                            y: rect.1,
                            w: rect.2,
                            h: rect.3,
                            opacity: source.opacity,
                            region: [0.0, 0.0, 1.0, 1.0],
                            person: None,
                            shape: None,
                            shadow: false,
                        })
                    }
                    SourceKind::TwitchAlerts(style) => {
                        let Some(alert) = self.alert.clone() else { continue };
                        if !alert.test && !style.shows(alert.event) {
                            None
                        } else {
                            let (rect, lines) = alert_card_lines(&alert, style, layout.x, layout.y, layout.w, layout.h);
                            Some(Layer {
                                content: CpuContent::Card { bg: style.bg_rgb, bg_alpha: style.bg_opacity, radius: style.size * 0.3, pad: style.size * 0.4, lines },
                                x: rect.0,
                                y: rect.1,
                                w: rect.2,
                                h: rect.3,
                                opacity: source.opacity,
                                region: [0.0, 0.0, 1.0, 1.0],
                                person: None,
                                shape: None,
                                shadow: false,
                            })
                        }
                    }
                    SourceKind::Text { text, size, rgb } => Some(Layer {
                        content: CpuContent::Text { text: text.clone(), size: *size, rgb: *rgb, bold: false },
                        x: rect.0,
                        y: rect.1,
                        w: rect.2,
                        h: rect.3,
                        opacity: source.opacity,
                        region: [0.0, 0.0, 1.0, 1.0],
                        person: None,
                        shape: None,
                        shadow: false,
                    }),
                    SourceKind::Countdown(countdown) => Some(Layer {
                        content: CpuContent::Text {
                            text: countdown.layout_texts().join("\n"),
                            size: countdown.style.size,
                            rgb: countdown.style.rgb,
                            bold: matches!(countdown.style.weight, crate::config::CountdownWeight::Bold | crate::config::CountdownWeight::Black),
                        },
                        x: rect.0,
                        y: rect.1,
                        w: rect.2,
                        h: rect.3,
                        opacity: source.opacity,
                        region: [0.0, 0.0, 1.0, 1.0],
                        person: None,
                        shape: None,
                        shadow: false,
                    }),
                    _ => None,
                };
                if let Some(mut layer) = layer {
                    if let Some(shape) = shape_of(&source.effects, layer.x, layer.y, layer.w, layer.h) {
                        if source.effects.shadow {
                            let blur = shape.blur;
                            layers.push(Layer {
                                content: CpuContent::Color(0),
                                x: layer.x - blur * 1.5,
                                y: layer.y - blur * 1.5 + blur * 0.45,
                                w: layer.w + blur * 3.0,
                                h: layer.h + blur * 3.0,
                                opacity: layer.opacity,
                                region: [0.0, 0.0, 1.0, 1.0],
                                person: layer.person.clone(),
                                shape: Some(shape.clone()),
                                shadow: true,
                            });
                        }
                        layer.shape = Some(shape);
                    }
                    layers.push(layer);
                }
            }
            layers
        }

        pub fn recycle_layers(&mut self, _layers: Vec<Layer>) {}
        pub fn recycle_alert_layers(&mut self, _layers: Vec<Layer>) {}
        pub fn poll_images(&self) {}
        pub fn waiting_for_images(&self) -> bool {
            false
        }
        pub fn has_fresh_images(&self) -> bool {
            false
        }
        pub fn set_clock(&mut self, _tick: std::time::Instant) {}
        pub fn animating(&self) -> bool {
            false
        }

        pub fn update_feeds(&mut self, messages: &Arc<Vec<crate::config::ChatMessage>>, live: bool) -> bool {
            let changed = live != self.feed_live || !Arc::ptr_eq(messages, &self.feed_messages);
            if changed {
                self.feed_messages = messages.clone();
                self.feed_live = live;
            }
            changed
        }

        pub fn needs_chat_settle(&self) -> bool {
            false
        }

        fn target_size(&self, target: Target) -> (u32, u32) {
            match target {
                Target::Program => {
                    if self.canvas == (0, 0) {
                        (1280, 720)
                    } else {
                        self.canvas
                    }
                }
                Target::Preview(w, h) => (w.max(16), h.max(16)),
            }
        }

        /// Compone las capas en un lienzo BGRA nuevo (o sobre uno dado, para
        /// la segunda mitad de una transición).
        fn draw_layers(&self, target: Target, layers: &[Layer], mut canvas: Option<Vec<u8>>, alpha_scale: f32) -> Option<(Vec<u8>, u32, u32)> {
            let (w, h) = self.target_size(target);
            let (w, h) = (w as usize, h as usize);
            let mut bgra = canvas.take().unwrap_or_else(|| {
                let mut v = vec![0u8; w * h * 4];
                for px in v.chunks_exact_mut(4) {
                    px[3] = 255;
                }
                v
            });
            for layer in layers {
               Self::draw_layer(&mut bgra, w, h, layer, alpha_scale);
            }
            Some((bgra, w as u32, h as u32))
        }

        fn draw_layer(bgra: &mut [u8], cw: usize, ch: usize, layer: &Layer, alpha_scale: f32) {
            let x0 = layer.x.round().max(0.0) as i32;
            let y0 = layer.y.round().max(0.0) as i32;
            let x1 = (layer.x + layer.w).round().min(cw as f32) as i32;
            let y1 = (layer.y + layer.h).round().min(ch as f32) as i32;
            if x1 <= x0 || y1 <= y0 || layer.w < 1.0 || layer.h < 1.0 {
                return;
            }
            let global_alpha = (layer.opacity * alpha_scale).clamp(0.0, 1.0);
            if layer.shadow {
                Self::draw_shadow(bgra, cw, layer, global_alpha);
                return;
            }
            match &layer.content {
                CpuContent::Card { bg, bg_alpha, radius, pad, lines } => {
                    if *bg_alpha > 0.0 {
                        let shape = ShapeFx {
                            cx: layer.x + layer.w / 2.0,
                            cy: layer.y + layer.h / 2.0,
                            hw: layer.w / 2.0,
                            hh: layer.h / 2.0,
                            radius: *radius,
                            border_width: 0.0,
                            border_rgb: 0,
                            blur: 0.0,
                        };
                        let (br, bgc, bb) = (((bg >> 16) & 0xFF) as f32, ((bg >> 8) & 0xFF) as f32, (bg & 0xFF) as f32);
                        for y in y0..y1 {
                            for x in x0..x1 {
                                let a = global_alpha * bg_alpha * shape.alpha(x as f32 + 0.5, y as f32 + 0.5);
                                if a <= 0.0 {
                                    continue;
                                }
                                let i = (y as usize * cw + x as usize) * 4;
                                bgra[i] = (bb * a + bgra[i] as f32 * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
                                bgra[i + 1] = (bgc * a + bgra[i + 1] as f32 * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
                                bgra[i + 2] = (br * a + bgra[i + 2] as f32 * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
                            }
                        }
                    }
                    let mut cursor_y = layer.y + pad;
                    for (text, size, rgb, bold) in lines {
                        let line_h = size * 1.25;
                        draw_text_into(bgra, cw, ch, layer.x + pad, cursor_y, (layer.w - 2.0 * pad).max(1.0), line_h, text, *size, *rgb, *bold, global_alpha, layer.shape.as_ref(), true);
                        cursor_y += line_h;
                    }
                }
                CpuContent::Color(rgb) => {
                    let (r, g, b) = (((rgb >> 16) & 0xFF) as f32, ((rgb >> 8) & 0xFF) as f32, (rgb & 0xFF) as f32);
                    for y in y0..y1 {
                        for x in x0..x1 {
                            let (ga, border) = shape_alpha_border(layer, x as f32 + 0.5, y as f32 + 0.5, global_alpha);
                            if ga <= 0.0 {
                                continue;
                            }
                            let i = (y as usize * cw + x as usize) * 4;
                            bgra[i] = (b * ga + bgra[i] as f32 * (1.0 - ga)).round().clamp(0.0, 255.0) as u8;
                            bgra[i + 1] = (g * ga + bgra[i + 1] as f32 * (1.0 - ga)).round().clamp(0.0, 255.0) as u8;
                            bgra[i + 2] = (r * ga + bgra[i + 2] as f32 * (1.0 - ga)).round().clamp(0.0, 255.0) as u8;
                            if border > 0.0 && let Some(shape) = &layer.shape {
                                let (br, bg, bb) = (((shape.border_rgb >> 16) & 0xFF) as f32, ((shape.border_rgb >> 8) & 0xFF) as f32, (shape.border_rgb & 0xFF) as f32);
                                bgra[i] = (bb * border + bgra[i] as f32 * (1.0 - border)).round().clamp(0.0, 255.0) as u8;
                                bgra[i + 1] = (bg * border + bgra[i + 1] as f32 * (1.0 - border)).round().clamp(0.0, 255.0) as u8;
                                bgra[i + 2] = (br * border + bgra[i + 2] as f32 * (1.0 - border)).round().clamp(0.0, 255.0) as u8;
                            }
                        }
                    }
                }
                CpuContent::Text { text, size, rgb, bold } => {
                    draw_text_into(bgra, cw, ch, layer.x, layer.y, layer.w, layer.h, text, *size, *rgb, *bold, global_alpha, layer.shape.as_ref(), false);
                }
                CpuContent::Frame(frame) => {
                    let Some(lock) = frame.lock_read() else { return };
                    let Some(person_lock) = layer.person.as_ref().and_then(|p| p.lock_read()) else {
                        // Sin máscara sigue el camino normal de abajo.
                        Self::draw_frame(bgra, cw, ch, layer, frame, &lock, None, global_alpha);
                        return;
                    };
                    Self::draw_frame(bgra, cw, ch, layer, frame, &lock, Some(&person_lock), global_alpha);
                }
            }
        }

        fn draw_shadow(bgra: &mut [u8], cw: usize, layer: &Layer, global_alpha: f32) {
            let Some(shape) = &layer.shape else { return };
            let x0 = layer.x.round().max(0.0) as i32;
            let y0 = layer.y.round().max(0.0) as i32;
            let ch = bgra.len() / (cw * 4);
            let x1 = (layer.x + layer.w).round().min(cw as f32) as i32;
            let y1 = (layer.y + layer.h).round().min(ch as f32) as i32;
            for y in y0..y1 {
                for x in x0..x1 {
                    let sd = shape.sdf(x as f32 + 0.5, y as f32 + 0.5);
                    let a = ((-sd) / shape.blur.max(1.0)).clamp(0.0, 1.0) * 0.45 * global_alpha;
                    if a <= 0.0 {
                        continue;
                    }
                    let i = (y as usize * cw + x as usize) * 4;
                    bgra[i] = (bgra[i] as f32 * (1.0 - a)).round() as u8;
                    bgra[i + 1] = (bgra[i + 1] as f32 * (1.0 - a)).round() as u8;
                    bgra[i + 2] = (bgra[i + 2] as f32 * (1.0 - a)).round() as u8;
                }
            }
        }

        fn draw_frame(
            bgra: &mut [u8],
            cw: usize,
            ch: usize,
            layer: &Layer,
            frame: &PixelBuffer,
            lock: &platform::cv::ReadLock<'_>,
            person_lock: Option<&platform::cv::ReadLock<'_>>,
            global_alpha: f32,
        ) {
            let (iw, ih) = (frame.width(), frame.height());
            if iw == 0 || ih == 0 {
                return;
            }
            let planar = frame.is_planar();
            let bt709 = !frame.is_bt601();
            let x0 = layer.x.round().max(0.0) as i32;
            let y0 = layer.y.round().max(0.0) as i32;
            let x1 = (layer.x + layer.w).round().min(cw as f32) as i32;
            let y1 = (layer.y + layer.h).round().min(ch as f32) as i32;
            let Some(y_plane) = lock.plane(0) else { return };
            let uv_plane = if planar { lock.plane(1) } else { None };
            for dy in y0..y1 {
                let v = layer.region[1] + (dy as f32 + 0.5 - layer.y) / layer.h * (layer.region[3] - layer.region[1]);
                let sy = v.clamp(0.0, 1.0) * ih as f32 - 0.5;
                for dx in x0..x1 {
                    let u = layer.region[0] + (dx as f32 + 0.5 - layer.x) / layer.w * (layer.region[2] - layer.region[0]);
                    let sx = u.clamp(0.0, 1.0) * iw as f32 - 0.5;
                    let (r, g, b, a) = if planar {
                        let lum = bilinear(|x, y| y_plane.data[y * y_plane.stride + x] as f32, iw, ih, sx, sy);
                        let Some(uv) = &uv_plane else { continue };
                        let (uw, uh) = (iw / 2, ih / 2);
                        let uu = bilinear(|x, y| uv.data[y * uv.stride + x * 2] as f32, uw.max(1), uh.max(1), sx / 2.0, sy / 2.0) - 128.0;
                        let vv = bilinear(|x, y| uv.data[y * uv.stride + x * 2 + 1] as f32, uw.max(1), uh.max(1), sx / 2.0, sy / 2.0) - 128.0;
                        let c = lum - 16.0;
                        if bt709 {
                            (1.164 * c + 1.793 * vv, 1.164 * c - 0.533 * vv - 0.213 * uu, 1.164 * c + 2.115 * uu, 255.0)
                        } else {
                            (1.164 * c + 1.596 * vv, 1.164 * c - 0.813 * vv - 0.391 * uu, 1.164 * c + 2.018 * uu, 255.0)
                        }
                    } else {
                        let chan = |c: usize| bilinear(|x, y| y_plane.data[y * y_plane.stride + x * 4 + c] as f32, iw, ih, sx, sy);
                        (chan(2), chan(1), chan(0), chan(3))
                    };
                    let (shape_alpha, border_mix) = shape_alpha_border(layer, dx as f32 + 0.5, dy as f32 + 0.5, 1.0);
                    let mut alpha = global_alpha * (a / 255.0) * shape_alpha;
                    if let Some(mask_lock) = person_lock
                        && let Some(mask_plane) = mask_lock.plane(0)
                    {
                        let mx = ((u.clamp(0.0, 1.0) * (mask_plane.width as f32 - 1.0)).round() as usize).min(mask_plane.width - 1);
                        let my = ((v.clamp(0.0, 1.0) * (mask_plane.height as f32 - 1.0)).round() as usize).min(mask_plane.height - 1);
                        alpha *= mask_plane.data[my * mask_plane.stride + mx] as f32 / 255.0;
                    }
                    if alpha <= 0.0 {
                        continue;
                    }
                    let i = (dy as usize * cw + dx as usize) * 4;
                    bgra[i] = (b * alpha + bgra[i] as f32 * (1.0 - alpha)).round().clamp(0.0, 255.0) as u8;
                    bgra[i + 1] = (g * alpha + bgra[i + 1] as f32 * (1.0 - alpha)).round().clamp(0.0, 255.0) as u8;
                    bgra[i + 2] = (r * alpha + bgra[i + 2] as f32 * (1.0 - alpha)).round().clamp(0.0, 255.0) as u8;
                    if border_mix > 0.0 && let Some(shape) = &layer.shape {
                        let ba = border_mix * global_alpha;
                        let (br, bgc, bb) = (((shape.border_rgb >> 16) & 0xFF) as f32, ((shape.border_rgb >> 8) & 0xFF) as f32, (shape.border_rgb & 0xFF) as f32);
                        bgra[i] = (bb * ba + bgra[i] as f32 * (1.0 - ba)).round().clamp(0.0, 255.0) as u8;
                        bgra[i + 1] = (bgc * ba + bgra[i + 1] as f32 * (1.0 - ba)).round().clamp(0.0, 255.0) as u8;
                        bgra[i + 2] = (br * ba + bgra[i + 2] as f32 * (1.0 - ba)).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }

        /// BGRA (lienzo) → frame NV12 BT.709 de rango vídeo para el encoder.
        fn to_nv12(bgra: &[u8], w: u32, h: u32) -> Option<PixelBuffer> {
            let pool = BufferPool::new(w, h, platform::cv::FORMAT_NV12_VIDEO, ColorMatrix::Bt709)?;
            let mut frame = pool.next_mut()?;
            let (wu, hu) = (w as usize, h as usize);
            {
                let mut lock = frame.lock()?;
                let y_plane = lock.plane_mut(0)?;
                for y in 0..hu {
                    for x in 0..wu {
                        let i = (y * wu + x) * 4;
                        let (b, g, r) = (bgra[i] as f32, bgra[i + 1] as f32, bgra[i + 2] as f32);
                        y_plane.data[y * y_plane.stride + x] =
                            (16.0 + (0.2126 * r + 0.7152 * g + 0.0722 * b) * 219.0 / 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                }
                let uv_plane = lock.plane_mut(1)?;
                for y in 0..hu / 2 {
                    for x in 0..wu / 2 {
                        // Promedio del bloque 2×2 para el croma.
                        let (mut r, mut g, mut b) = (0f32, 0f32, 0f32);
                        for dy in 0..2 {
                            for dx in 0..2 {
                                let i = ((y * 2 + dy) * wu + x * 2 + dx) * 4;
                                b += bgra[i] as f32;
                                g += bgra[i + 1] as f32;
                                r += bgra[i + 2] as f32;
                            }
                        }
                        let (r, g, b) = (r / 4.0, g / 4.0, b / 4.0);
                        uv_plane.data[y * uv_plane.stride + x * 2] =
                            (128.0 + (-0.1146 * r - 0.3854 * g + 0.5 * b) * 224.0 / 255.0).round().clamp(0.0, 255.0) as u8;
                        uv_plane.data[y * uv_plane.stride + x * 2 + 1] =
                            (128.0 + (0.5 * r - 0.4542 * g - 0.0458 * b) * 224.0 / 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
            Some(frame.into_shared())
        }

        fn render_canvas(&self, target: Target, layers: &[Layer]) -> Option<PixelBuffer> {
            if let Some(gpu) = &self.gpu
                && !self.gpu_failed.get()
            {
                match self.gpu_render(gpu, target, layers) {
                    Some(frame) => return Some(frame),
                    None => {
                        self.gpu_failed.set(true);
                        log::warn!("Compositor GPU no disponible; se sigue en CPU");
                    }
                }
            }
            self.render_canvas_cpu(target, layers)
        }

        /// Camino GPU del render: cada capa es un quad texturizado (o un
        /// rectángulo de color) sobre la textura del lienzo, leída de vuelta
        /// a NV12 para el encoder. La máscara de persona sigue en CPU.
        fn gpu_render(&self, gpu: &GpuState, target: Target, layers: &[Layer]) -> Option<PixelBuffer> {
            if layers.iter().any(|l| l.person.is_some() && !l.shadow) {
                return None; // fallback CPU para este frame (máscara)
            }
            let (w, h) = self.target_size(target);
            let canvas = {
                let mut cache = self.gpu_textures.borrow_mut();
                cache
                    .entry((w, h))
                    .or_insert_with(|| {
                        gpu.device.create_texture(&wgpu::TextureDescriptor {
                            label: Some("midulive-canvas"),
                            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                            mip_level_count: 1,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format: wgpu::TextureFormat::Rgba8Unorm,
                            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                            view_formats: &[],
                        })
                    })
                    .clone()
            };
            let view = canvas.create_view(&wgpu::TextureViewDescriptor::default());
            let dummy = Self::gpu_upload_rgba(gpu, &[255, 255, 255, 255], 1, 1);
            let slots = layers.len().max(1);
            let uniform_buf = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("midulive-uniforms"),
                size: (slots * 256) as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("midulive-frame") });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("midulive-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }), store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&gpu.pipeline);
                for (index, layer) in layers.iter().enumerate() {
                    let (uniforms, texture) = self.gpu_layer(gpu, layer, target, w, h, &dummy)?;
                    let offset = (index * 256) as u64;
                    let mut bytes = Vec::with_capacity(std::mem::size_of::<GpuUniforms>());
                    for value in uniforms.dest.iter().chain(&uniforms.region).chain(&uniforms.canvas_opacity).chain(&uniforms.shape_center_radius).chain(&uniforms.shape_half_blur).chain(&uniforms.border_rgb).chain(&uniforms.tint) {
                        bytes.extend_from_slice(&value.to_ne_bytes());
                    }
                    gpu.queue.write_buffer(&uniform_buf, offset, &bytes);
                    let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("midulive-layer"),
                        layout: &gpu.bind_layout,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &uniform_buf, offset: 0, size: Some(std::num::NonZeroU64::new(std::mem::size_of::<GpuUniforms>() as u64).unwrap()) }),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::TextureView(&texture.create_view(&wgpu::TextureViewDescriptor::default())),
                            },
                            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&gpu.sampler) },
                        ],
                    });
                    pass.set_bind_group(0, &bind, &[offset as u32]);
                    pass.draw(0..6, 0..1);
                }
            }
            // Readback a CPU (pitch alineado a 256) y conversión a NV12.
            let pitch = ((w * 4 + 255) / 256 * 256) as usize;
            let staging = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("midulive-readback"),
                size: (pitch * h as usize) as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo { texture: &canvas, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::TexelCopyBufferInfo {
                    buffer: &staging,
                    layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(pitch as u32), rows_per_image: Some(h) },
                },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
            gpu.queue.submit(Some(encoder.finish()));
            let slice = staging.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
            let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None });
            match rx.recv() {
                Ok(Ok(())) => {}
                _ => return None,
            }
            let mut bgra = vec![0u8; w as usize * h as usize * 4];
            {
                let data = slice.get_mapped_range().ok()?;
                for y in 0..h as usize {
                    let s = y * pitch;
                    let d = y * w as usize * 4;
                    bgra[d..d + w as usize * 4].copy_from_slice(&data[s..s + w as usize * 4]);
                }
            }
            staging.unmap();
            // La textura guarda RGBA; el conversor a NV12 espera BGRA.
            for px in bgra.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            Self::to_nv12(&bgra, w, h)
        }

        fn gpu_upload_rgba(gpu: &GpuState, rgba: &[u8], w: u32, h: u32) -> wgpu::Texture {
            let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("midulive-layer-texture"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            gpu.queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                rgba,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
            texture
        }

        /// Uniforms + textura de una capa para el pipeline GPU.
        fn gpu_layer(
            &self,
            gpu: &GpuState,
            layer: &Layer,
            _target: Target,
            canvas_w: u32,
            canvas_h: u32,
            dummy: &wgpu::Texture,
        ) -> Option<(GpuUniforms, wgpu::Texture)> {
            let shape = layer.shape.clone();
            let ((cx, cy), (hw, hh), radius, border_w, border_rgb, blur) = match &shape {
                Some(s) => ((s.cx, s.cy), (s.hw, s.hh), s.radius.min(s.hw.min(s.hh)), s.border_width, s.border_rgb, s.blur),
                None => ((layer.x + layer.w / 2.0, layer.y + layer.h / 2.0), (layer.w / 2.0, layer.h / 2.0), 0.0, 0.0, 0, 0.0),
            };
            let mode = if layer.shadow {
                1.0
            } else if shape.is_some() {
                2.0
            } else {
                0.0
            };
            let mut uniforms = GpuUniforms {
                dest: [layer.x, layer.y, layer.w, layer.h],
                region: layer.region,
                canvas_opacity: [canvas_w as f32, canvas_h as f32, layer.opacity, mode],
                shape_center_radius: [cx, cy, radius, border_w],
                shape_half_blur: [hw, hh, blur, 0.0],
                border_rgb: [
                    ((border_rgb >> 16) & 0xFF) as f32 / 255.0,
                    ((border_rgb >> 8) & 0xFF) as f32 / 255.0,
                    (border_rgb & 0xFF) as f32 / 255.0,
                    0.0,
                ],
                tint: [1.0, 1.0, 1.0, 1.0],
            };
            let texture = match &layer.content {
                CpuContent::Color(rgb) => {
                    uniforms.tint = [
                        ((rgb >> 16) & 0xFF) as f32 / 255.0,
                        ((rgb >> 8) & 0xFF) as f32 / 255.0,
                        (rgb & 0xFF) as f32 / 255.0,
                        1.0,
                    ];
                    dummy.clone()
                }
                CpuContent::Frame(frame) => {
                    let (rgba, tw, th) = frame_to_rgba(frame)?;
                    Self::gpu_upload_rgba(gpu, &rgba, tw, th)
                }
                CpuContent::Text { .. } | CpuContent::Card { .. } => {
                    // El texto se rasteriza en CPU (como hasta ahora) y el
                    // resultado se sube como textura de la capa.
                    let (lw, lh) = ((layer.w.round() as u32).max(1), (layer.h.round() as u32).max(1));
                    let mut shifted = layer.clone();
                    shifted.x = 0.0;
                    shifted.y = 0.0;
                    if let Some(s) = &mut shifted.shape {
                        s.cx -= layer.x;
                        s.cy -= layer.y;
                    }
                    let mut bgra = vec![0u8; lw as usize * lh as usize * 4];
                    Self::draw_layer(&mut bgra, lw as usize, lh as usize, &shifted, 1.0);
                    uniforms.region = [0.0, 0.0, 1.0, 1.0];
                    let mut rgba = bgra;
                    for px in rgba.chunks_exact_mut(4) {
                        px.swap(0, 2);
                    }
                    Self::gpu_upload_rgba(gpu, &rgba, lw, lh)
                }
            };
            if !matches!(layer.content, CpuContent::Color(_)) {
                uniforms.shape_half_blur[3] = 1.0;
            }
            Some((uniforms, texture))
        }

        fn render_canvas_cpu(&self, target: Target, layers: &[Layer]) -> Option<PixelBuffer> {
            let (bgra, w, h) = self.draw_layers(target, layers, None, 1.0)?;
            Self::to_nv12(&bgra, w, h)
        }

        pub fn render(&mut self, layers: &[Layer], target: Target) -> Option<PixelBuffer> {
            self.render_canvas(target, layers)
        }

        pub fn render_frame(
            &mut self,
            layers: &[Layer],
            target: Target,
            _preview_size: Option<(u32, u32)>,
        ) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
            self.render_canvas(target, layers).map(|frame| (frame, None))
        }

        pub fn submit_frame(
            &mut self,
            layers: &[Layer],
            target: Target,
            _preview_size: Option<(u32, u32)>,
        ) -> Option<PendingRender> {
            self.render_canvas(target, layers).map(|frame| PendingRender { frame: Some(frame), preview: None })
        }

        #[cfg(test)]
        pub fn render_transition(
            &mut self,
            first: &[Layer],
            second: Option<&[Layer]>,
            opacity: f32,
            target: Target,
            preview_size: Option<(u32, u32)>,
        ) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
            let pending = self.submit_transition(first, second, opacity, target, preview_size)?;
            self.complete_render(pending)
        }

        pub fn submit_transition(
            &mut self,
            first: &[Layer],
            second: Option<&[Layer]>,
            opacity: f32,
            target: Target,
            _preview_size: Option<(u32, u32)>,
        ) -> Option<PendingRender> {
            let (mut bgra, w, h) = self.draw_layers(target, first, None, 1.0)?;
            if let Some(second) = second {
                let (drawn, _, _) = self.draw_layers(target, second, Some(std::mem::take(&mut bgra)), opacity)?;
                bgra = drawn;
            }
            Self::to_nv12(&bgra, w, h).map(|frame| PendingRender { frame: Some(frame), preview: None })
        }

        pub fn complete_render(&mut self, mut pending: PendingRender) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
            Some((pending.frame.take()?, pending.preview.take()))
        }

        pub fn full_layer(&self, frame: PixelBuffer, opacity: f32) -> Layer {
            let (w, h) = if self.canvas == (0, 0) {
                (frame.width() as f32, frame.height() as f32)
            } else {
                (self.canvas.0 as f32, self.canvas.1 as f32)
            };
            Layer { content: CpuContent::Frame(frame), x: 0.0, y: 0.0, w, h, opacity, region: [0.0, 0.0, 1.0, 1.0], person: None, shape: None, shadow: false }
        }

        pub fn render_preview_from_output(&mut self, output: &PixelBuffer, pw: u32, ph: u32) -> Option<PixelBuffer> {
            // Igual que en macOS se devuelve directo si el programa ya es
            // grande; si no, se escala el programa al tamaño del preview.
            if direct_preview(output, pw, ph) {
                return Some(output.clone());
            }
            let layer = Layer {
                content: CpuContent::Frame(output.clone()),
                x: 0.0,
                y: 0.0,
                w: pw as f32,
                h: ph as f32,
                opacity: 1.0,
                region: [0.0, 0.0, 1.0, 1.0],
                person: None,
                shape: None,
                shadow: false,
            };
            self.render_canvas(Target::Preview(pw, ph), &[layer])
        }

        pub fn set_twitch_alert(&mut self, alert: Option<Arc<TwitchAlert>>) {
            self.alert = alert;
        }

        pub fn take_twitch_layers(&mut self) -> Option<TwitchLayers> {
            None
        }

        pub fn append_live_alert(&mut self, _layers: &mut Vec<Layer>) {}

        pub fn needs_alert_variant(&self, _twitch_only: bool) -> bool {
            false
        }
    }

    /// Fuente del sistema para el texto CPU: Segoe UI en Windows (con
    /// negrita si se pide), DejaVu/Arial de respaldo. Sin raster de
    /// CoreGraphics en Windows: ab_glyph pinta la cobertura glifo a glifo.
    fn system_font(bold: bool) -> Option<&'static ab_glyph::FontArc> {
        use std::sync::OnceLock;
        static REGULAR: OnceLock<Option<ab_glyph::FontArc>> = OnceLock::new();
        static BOLD: OnceLock<Option<ab_glyph::FontArc>> = OnceLock::new();
        let load = |paths: &[&str]| -> Option<ab_glyph::FontArc> {
            paths.iter().find_map(|path| {
                let bytes = std::fs::read(path).ok()?;
                ab_glyph::FontArc::try_from_vec(bytes).ok()
            })
        };
        let cell = if bold { &BOLD } else { &REGULAR };
        cell.get_or_init(|| {
            load(&[
                if bold { r"C:\Windows\Fonts\segoeuib.ttf" } else { r"C:\Windows\Fonts\segoeui.ttf" },
                r"C:\Windows\Fonts\arialbd.ttf",
                r"C:\Windows\Fonts\arial.ttf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            ])
            .or_else(|| load(&[r"C:\Windows\Fonts\segoeui.ttf"]))
        })
        .as_ref()
    }

    fn draw_text_into(
        bgra: &mut [u8],
        cw: usize,
        ch: usize,
        rx: f32,
        ry: f32,
        rw: f32,
        rh: f32,
        text: &str,
        size: f32,
        rgb: u32,
        bold: bool,
        alpha: f32,
        shape: Option<&ShapeFx>,
        align_left: bool,
    ) {
        use ab_glyph::{Font as _, PxScale, ScaleFont as _};
        let Some(font) = system_font(bold) else { return };
        let scale = PxScale::from(size.max(4.0));
        let scaled = font.as_scaled(scale);
        let measure = |line: &str| -> f32 {
            line.chars().map(|c| scaled.h_advance(font.glyph_id(c))).sum()
        };
        // Envolver por palabras al ancho de la caja.
        let mut lines: Vec<String> = Vec::new();
        for paragraph in text.split('\n') {
            let mut current = String::new();
            for word in paragraph.split_whitespace() {
                let candidate = if current.is_empty() { word.to_string() } else { format!("{current} {word}") };
                if measure(&candidate) <= rw.max(1.0) || current.is_empty() {
                    current = candidate;
                } else {
                    lines.push(std::mem::take(&mut current));
                    current = word.to_string();
                }
            }
            lines.push(current);
        }
        let line_height = size * 1.25;
        let block_top = ry + ((rh - lines.len() as f32 * line_height) / 2.0).max(0.0);
        let (r, g, b) = (
            ((rgb >> 16) & 0xFF) as f32,
            ((rgb >> 8) & 0xFF) as f32,
            (rgb & 0xFF) as f32,
        );
        for (index, line) in lines.iter().enumerate() {
            let line_width = measure(line);
            let mut pen_x = if align_left { rx } else { rx + ((rw - line_width) / 2.0).max(0.0) };
            let baseline = block_top + index as f32 * line_height + size * 0.9;
            for chr in line.chars() {
                let glyph = scaled.outline_glyph(ab_glyph::Glyph { id: font.glyph_id(chr), scale: scale.into(), position: ab_glyph::point(0.0, 0.0) });
                if let Some(outline) = glyph {
                    let bounds = outline.px_bounds();
                    let mut coverage: Vec<(u32, u32, f32)> = Vec::new();
                    outline.draw(|gx, gy, cov| coverage.push((gx, gy, cov)));
                    for (gx, gy, cov) in coverage {
                        let px = pen_x + bounds.min.x + gx as f32;
                        let py = baseline + bounds.min.y + gy as f32;
                        let (ix, iy) = (px.round() as i32, py.round() as i32);
                        if ix < 0 || iy < 0 || ix as usize >= cw || iy as usize >= ch {
                            continue;
                        }
                        let a = alpha * cov * shape.map_or(1.0, |s| s.alpha(px, py));
                        if a <= 0.0 {
                            continue;
                        }
                        let i = (iy as usize * cw + ix as usize) * 4;
                        bgra[i] = (b * a + bgra[i] as f32 * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
                        bgra[i + 1] = (g * a + bgra[i + 1] as f32 * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
                        bgra[i + 2] = (r * a + bgra[i + 2] as f32 * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
                    }
                }
                pen_x += scaled.h_advance(font.glyph_id(chr));
            }
        }
    }

    /// Alfa de la forma en un punto y mezcla de borde (0 si no hay borde).
    fn shape_alpha_border(layer: &Layer, px: f32, py: f32, global_alpha: f32) -> (f32, f32) {
        let Some(shape) = &layer.shape else { return (global_alpha, 0.0) };
        let sd = shape.sdf(px, py);
        let border = if shape.border_width > 0.0 && sd < 0.0 {
            (1.0 + sd / shape.border_width).clamp(0.0, 1.0) * global_alpha
        } else {
            0.0
        };
        (global_alpha * shape.alpha(px, py), border)
    }

    /// Forma de una fuente según sus efectos (None si no recorta ni sombrea).
    fn shape_of(effects: &crate::config::Effects, x: f32, y: f32, w: f32, h: f32) -> Option<ShapeFx> {
        use crate::config::Mask;
        let border = effects.border_width.clamp(0.0, w.min(h) / 2.0);
        if effects.mask == Mask::None && border <= 0.0 && !effects.shadow {
            return None;
        }
        let radius = match effects.mask {
            Mask::None => 0.0,
            Mask::Rounded => effects.radius.max(0.0),
            Mask::Circle => 1.0e6,
        };
        let (hw, hh) = if effects.mask == Mask::Circle {
            let m = w.min(h) / 2.0;
            (m, m)
        } else {
            (w / 2.0, h / 2.0)
        };
        Some(ShapeFx {
            cx: x + w / 2.0,
            cy: y + h / 2.0,
            hw,
            hh,
            radius,
            border_width: border,
            border_rgb: effects.border_rgb,
            blur: if effects.shadow { (w.min(h) * 0.05).clamp(6.0, 48.0) } else { 0.0 },
        })
    }


    #[cfg(test)]
    mod cpu_effects_tests {
        use super::*;

        fn solid_frame(w: u32, h: u32, bgra: [u8; 4]) -> PixelBuffer {
            let pool = BufferPool::new(w, h, platform::cv::FORMAT_BGRA, ColorMatrix::Bt709).unwrap();
            let mut frame = pool.next_mut().unwrap();
            {
                let mut lock = frame.lock().unwrap();
                let plane = lock.plane_mut(0).unwrap();
                for px in plane.data.chunks_exact_mut(4) {
                    px.copy_from_slice(&bgra);
                }
            }
            frame.into_shared()
        }

        #[test]
        fn circle_mask_cuts_corners_and_border_paints_edge() {
            let mut comp = Compositor::new(MetalResources { gpu: None });
            comp.set_canvas(64, 64);
            let mut scene = Scene::new("t");
            let mut src = crate::config::Source::new(
                "s",
                SourceKind::Color { rgb: 0xFF0000 },
                (64, 64),
            );
            src.effects.mask = crate::config::Mask::Circle;
            src.effects.border_width = 4.0;
            src.effects.border_rgb = 0x00FF00;
            scene.sources.push(src);
            let layers = comp.compose_at(&scene, 0, |_| None);
            let frame = comp.render(&layers, Target::Program).unwrap();
            // La salida es NV12: se lee el plano Y (luma).
            let lock = frame.lock_read().unwrap();
            let plane = lock.plane(0).unwrap();
            let y_at = |x: usize, y: usize| plane.data[y * plane.stride + x];
            // Esquina fuera del circulo: fondo negro (Y~16), no rojo (Y~63).
            let corner = y_at(2, 2);
            assert!(corner < 40, "corner should be cut: Y={corner}");
            // Centro dentro: rojo de la fuente (Y~63).
            let center = y_at(32, 32);
            assert!((50..=80).contains(&center), "center should be red: Y={center}");
            // Junto al borde superior del circulo manda el borde verde (Y~173).
            let edge = y_at(32, 1);
            assert!(edge > 120, "edge should show border green: Y={edge}");
        }
    }

    /// Ancho de una línea con la fuente del sistema (0 si no hay fuente).
    fn measure_text(text: &str, size: f32, bold: bool) -> f32 {
        use ab_glyph::{Font as _,PxScale, ScaleFont as _};
        let Some(font) = system_font(bold) else { return 0.0 };
        let scaled = font.as_scaled(PxScale::from(size.max(4.0)));
        text.chars().map(|c| scaled.h_advance(font.glyph_id(c))).sum()
    }

    fn wrap_text(text: &str, size: f32, bold: bool, max_w: f32) -> Vec<String> {
        let mut lines = Vec::new();
        for paragraph in text.split('\n') {
            let mut current = String::new();
            for word in paragraph.split_whitespace() {
                let candidate = if current.is_empty() { word.to_string() } else { format!("{current} {word}") };
                if measure_text(&candidate, size, bold) <= max_w.max(1.0) || current.is_empty() {
                    current = candidate;
                } else {
                    lines.push(std::mem::take(&mut current));
                    current = word.to_string();
                }
            }
            lines.push(current);
        }
        lines
    }

    /// Tarjeta del mensaje destacado: (rect colocado, líneas, fondo, alfa).
    fn chat_card_lines(
        chat: &ChatHighlight,
        size: f32,
        sx: f32,
        sy: f32,
        sw: f32,
        sh: f32,
        canvas: (u32, u32),
    ) -> ((f32, f32, f32, f32), Vec<(String, f32, u32, bool)>, u32, f32) {
        let pad = size * 0.4;
        let wrap = sw.max(120.0);
        let text_rgb = if chat.background.is_some() { chat.color } else { 0xFFFFFF };
        let mut lines: Vec<(String, f32, u32, bool)> = Vec::new();
        if !chat.name.is_empty() {
            lines.push((chat.name.clone(), size * 0.75, chat.color, true));
        }
        for line in wrap_text(&chat.text, size, false, wrap - 2.0 * pad) {
            lines.push((line, size, text_rgb, false));
        }
        let intrinsic_w = lines
            .iter()
            .map(|(text, s, _, b)| measure_text(text, *s, *b))
            .fold(0.0f32, f32::max)
            + 2.0 * pad;
        let intrinsic_h = lines.iter().map(|(_, s, _, _)| s * 1.25).sum::<f32>() + 2.0 * pad;
        let fit = (sw / intrinsic_w.max(1.0)).min(sh / intrinsic_h.max(1.0)).min(1.0);
        let (w, h) = (intrinsic_w * fit, intrinsic_h * fit);
        let (x, y) = if canvas.1 > canvas.0 {
            (sx + (sw - w) / 2.0, sy + (sh - h) / 2.0)
        } else {
            (sx, sy + sh - h)
        };
        if fit < 1.0 {
            for line in &mut lines {
                line.1 *= fit;
            }
        }
        let (bg, bg_alpha) = match chat.background {
            Some(rgb) => (rgb, 0.95),
            None => (0x1A1C22, 0.82),
        };
        ((x, y, w, h), lines, bg, bg_alpha)
    }

    /// Líneas del feed (los más recientes que caben), de abajo hacia arriba.
    fn chat_feed_lines(
        messages: &[crate::config::ChatMessage],
        style: &crate::config::ChatFeed,
        sx: f32,
        sy: f32,
        sw: f32,
        sh: f32,
    ) -> ((f32, f32, f32, f32), Vec<(String, f32, u32, bool)>) {
        let pad = style.size * 0.35;
        let inner_w = (sw - 2.0 * pad).max(1.0);
        let line_h = style.size * 1.25;
        let mut groups: Vec<Vec<(String, f32, u32, bool)>> = Vec::new();
        let mut used_h = 2.0 * pad;
        for message in messages.iter().rev() {
            if !style.platforms.includes(message.platform) {
                continue;
            }
            let content = &message.content;
            let line_rgb = style.name_rgb.unwrap_or(content.color);
            let combined = format!("{}: {}", content.name, content.text);
            let wrapped = wrap_text(&combined, style.size, false, inner_w);
            let group_h = wrapped.len() as f32 * line_h + style.gap;
            if used_h + group_h > sh && !groups.is_empty() {
                break;
            }
            used_h += group_h;
            groups.push(
                wrapped
                    .into_iter()
                    .map(|text| (text, style.size, if style.name_rgb.is_some() { line_rgb } else { style.rgb }, false))
                    .collect(),
            );
        }
        groups.reverse();
        let lines: Vec<(String, f32, u32, bool)> = groups.into_iter().flatten().collect();
        ((sx, sy + sh - used_h, sw, used_h), lines)
    }

    /// Tarjeta centrada de una alerta de Twitch.
    fn alert_card_lines(
        alert: &crate::config::TwitchAlert,
        style: &crate::config::TwitchAlertStyle,
        sx: f32,
        sy: f32,
        sw: f32,
        sh: f32,
    ) -> ((f32, f32, f32, f32), Vec<(String, f32, u32, bool)>) {
        let pad = style.size * 0.4;
        let mut lines: Vec<(String, f32, u32, bool)> = Vec::new();
        if !alert.name.is_empty() {
            lines.push((alert.name.clone(), style.size * 0.8, alert.color, true));
        }
        for line in wrap_text(&alert.title, style.size, true, (sw - 2.0 * pad).max(1.0)) {
            lines.push((line, style.size, style.rgb, true));
        }
        if !alert.text.is_empty() {
            for line in wrap_text(&alert.text, style.size * 0.7, false, (sw - 2.0 * pad).max(1.0)) {
                lines.push((line, style.size * 0.7, style.rgb, false));
            }
        }
        let w = (lines
            .iter()
            .map(|(text, s, _, b)| measure_text(text, *s, *b))
            .fold(0.0f32, f32::max)
            + 2.0 * pad)
            .min(sw.max(1.0));
        let h = lines.iter().map(|(_, s, _, _)| s * 1.25).sum::<f32>() + 2.0 * pad;
        ((sx + (sw - w) / 2.0, sy + (sh - h) / 2.0, w, h), lines)
    }

    /// GPUI puede leer directamente el programa: mismo umbral lineal que en macOS.
    pub fn direct_preview(frame: &PixelBuffer, w: u32, h: u32) -> bool {
        frame.width() * 4 <= w as usize * 5 && frame.height() * 4 <= h as usize * 5
    }

    /// Tamaño en píxeles de una imagen en disco: llega con el rasterizador de M5.
    pub fn image_size(_path: &str) -> Option<(f32, f32)> {
        None
    }

    pub fn chat_size(_chat: &ChatHighlight, _style: &ChatOverlayStyle, _max_width: f32) -> Option<(f32, f32)> {
        None
    }

    pub fn countdown_size(countdown: &Countdown) -> Option<(f32, f32)> {
        // Mide con la misma fuente que rasteriza el texto CPU: el mayor
        // ancho de las líneas y la altura de bloque (+ relleno si hay fondo).
        use ab_glyph::{Font as _, PxScale, ScaleFont as _};
        let bold = matches!(
            countdown.style.weight,
            crate::config::CountdownWeight::Bold | crate::config::CountdownWeight::Black
        );
        let font = system_font(bold)?;
        let scaled = font.as_scaled(PxScale::from(countdown.style.size.max(4.0)));
        let texts = countdown.layout_texts();
        let width: f32 = texts
            .iter()
            .map(|line| line.chars().map(|c| scaled.h_advance(font.glyph_id(c))).sum::<f32>())
            .fold(0.0f32, f32::max);
        let pad = if countdown.style.background { countdown.style.bg_padding } else { 0.0 };
        let height = texts.len() as f32 * countdown.style.size * 1.25;
        Some(((width + 2.0 * pad).ceil(), (height + 2.0 * pad).ceil()))
    }
