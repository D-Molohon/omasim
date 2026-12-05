//! The renderer: a formation's compute shader, Omasim's spring physics, the instanced
//! particles and the post-processing chain, all on the GPU. Per frame the CPU writes one
//! small uniform block and records about a dozen Vulkan commands; nothing scales with
//! particle count.

use crate::export::{Export, Physics};
use crate::vk::{self as v, Buffer, Gpu, Image, OUT_FORMAT, Swapchain};
use crate::wgsl;
use ash::vk;
use bytemuck::{Pod, Zeroable};
use std::rc::Rc;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct FrameUniform {
    pub view_proj: [[f32; 4]; 4],
    pub bg: [f32; 4],
    /// Colour (see `Renderer::set_tint`): saturation, then red, green and blue.
    pub tint: [f32; 4],
    pub time: f32,
    pub dt: f32,
    pub count: u32,
    pub seed: u32,
    pub m_ee: f32,
    pub m_ev: f32,
    pub swirl: f32,
    pub mode: u32,
    pub gain: f32,
    pub k: f32,
    pub trails: f32,
    pub opacity: f32,
    pub vig_offset: f32,
    pub vig_dark: f32,
    pub bloom_strength: f32,
    pub bloom_radius: f32,
    pub threshold: f32,
    pub m_ve: f32,
    pub flags: u32,
    pub stride: u32,
    pub grow: f32,
    pub snap: u32,
    pub crop_x: f32,
    pub crop_y: f32,
    pub m_vv: f32,
    pub jitter_reach: f32,
    pub jitter_rate: f32,
    pub shift: u32,
    /// The wallpaper darkened behind windows (see vk::Shade), in output pixels.
    pub shade: f32,
    pub shade_radius: f32,
    pub shade_count: u32,
    pub formation_seed: f32,
    pub rects: [[f32; 4]; MAX_SHADE_RECTS],
}

/// Windows past this many on one screen aren't shaded (they're rarely all visible).
pub const MAX_SHADE_RECTS: usize = 16;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BlurUniform {
    dir_inv: [f32; 4],
    radius: u32,
    pad: [u32; 3],
}

const COMMON: &str = include_str!("shaders/common.wgsl");
const FORMATION: &str = include_str!("shaders/formation.wgsl");
/// Jitter's reach per unit, as a share of the camera's distance: a picture's dot at 100%
/// is 0.00588 of its distance (50), and a jitter of 1 reaches 1.5 dots.
pub const JITTER_REACH: f64 = 1.5 * 0.00588;
const PHYSICS: &str = include_str!("shaders/physics.wgsl");
const SCENE: &str = include_str!("shaders/scene.wgsl");
const POST: &str = include_str!("shaders/post.wgsl");

const NMIPS: usize = 5;
/// Particle room a new formation must leave unused before the buffers shrink to it.
const SHRINK_BYTES: u64 = 8 << 20;
const DEPTH: vk::Format = vk::Format::D32_SFLOAT;
/// A frame can go to at most this many surfaces (the wallpaper and the screensaver).
/// Surfaces one frame can be drawn to: a wallpaper and a screensaver overlay per monitor,
/// for up to four mirrored monitors.
pub const MAX_OUTPUTS: usize = 8;
/// The probe's own uniform and frame set, after the outputs'.
const PROBE_UNIFORM: usize = MAX_OUTPUTS;

/// What the caller controls per frame.
pub struct FrameParams {
    pub time: f32,
    pub dt: f32,
    /// Physics steps per second (see `physics_rate`).
    pub step_hz: f32,
    pub view_proj: [[f32; 4]; 4],
    pub gain: f32,
    pub k: f32,
}

/// The GPU's BGRA8 pixels (`Renderer::still`) as RGBA8, opaque, in place.
#[cfg(test)]
pub fn bgra_to_rgba(px: &mut [u8]) {
    for p in px.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
        p[3] = 255;
    }
}

/// The share of the scene an output of another shape shows, centred, so it fills the
/// screen without stretching: a wider output shows the scene's full width and less of its
/// height, a narrower one the full height and less width.
pub fn cover(scene: (u32, u32), out: (u32, u32)) -> (f32, f32) {
    let a_scene = scene.0.max(1) as f32 / scene.1.max(1) as f32;
    let a_out = out.0.max(1) as f32 / out.1.max(1) as f32;
    if a_out >= a_scene {
        (1.0, a_scene / a_out)
    } else {
        (a_out / a_scene, 1.0)
    }
}

/// How stiffly `lerp` pulls particles in: a critically damped spring this fast settles
/// in about a quarter of a second, without overshooting.
const LERP_OMEGA: f64 = 16.0;

/// The exact solution of one physics step for a particle on a damped spring,
/// offset'' = -w² offset - c offset', as a matrix [ee, ev, ve, vv] taking (offset,
/// velocity) to their values `h` seconds later. `stiffness` is w², and `damping` the share
/// of its speed a particle loses every 1/60 s, whatever the step rate.
pub fn spring_step(physics: Physics, stiffness: f64, damping: f64, h: f64) -> [f32; 4] {
    let (w2, c) = match physics {
        Physics::Glide => (LERP_OMEGA * LERP_OMEGA, 2.0 * LERP_OMEGA),
        _ => (
            stiffness.max(0.0),
            -(1.0 - damping.clamp(0.0, 0.999)).ln() * 60.0,
        ),
    };
    let a = c / 2.0;
    let disc = a * a - w2;
    // cos/sin for an underdamped spring, cosh/sinh for an overdamped one, and the limit
    // between them when it's critically damped.
    let (co, si) = if disc < -1e-9 {
        let wd = (-disc).sqrt();
        ((wd * h).cos(), (wd * h).sin() / wd)
    } else if disc > 1e-9 {
        let b = disc.sqrt();
        ((b * h).cosh(), (b * h).sinh() / b)
    } else {
        (1.0, h)
    };
    let decay = (-a * h).exp();
    [
        (decay * (co + a * si)) as f32,
        (decay * si) as f32,
        (decay * -w2 * si) as f32,
        (decay * (co - a * si)) as f32,
    ]
}

/// Turbulence strength: `noise` from the formation, and a gentle flow even without it in
/// `fluid`, which is about swirling.
pub fn swirl_strength(physics: Physics, noise: f64) -> f32 {
    match physics {
        Physics::Flow => (if noise > 0.0 { noise * 15.0 } else { 6.0 }) as f32,
        _ => (noise * 6.0) as f32,
    }
}

/// How much bigger particles draw when only every stride-th is drawn, at `scale` of the
/// screen's resolution. Particles are around a pixel across, so at half resolution many
/// would fall between pixels and vanish; growing them keeps the thinner formation's shape.
pub fn particle_grow(sparseness: f64, scale: f64) -> f32 {
    (sparseness.max(1.0).powf(0.25) / scale.clamp(0.1, 1.0).powf(GROW_RES)) as f32
}
pub const GROW_RES: f64 = 1.0;

/// `particle_grow` for a formation. An image formation (`// @frames`) lays its grid out
/// from its particle count and sizes its dots to touch, so they're never enlarged further:
/// that would blur the picture into blobs.
pub fn particle_grow_for(export: &Export, sparseness: f64, scale: f64) -> f32 {
    if export.frames.is_some() {
        1.0
    } else {
        particle_grow(sparseness, scale)
    }
}

/// The physics rate for a display: about 60 steps a second. On a display
/// within 2% of a multiple of 60 Hz (59.95, 120, 240) it steps once every Nth refresh
/// instead, so every frame takes the same whole number of steps; a 60 Hz rate against a
/// 59.95 Hz display would add a step to one frame every 20 s, a visible hitch. Other rates
/// (75, 144) step at 60 Hz and some frames take one step more than others.
pub fn physics_rate(refresh_hz: f64) -> f32 {
    let n = (refresh_hz / 60.0).round().max(1.0);
    let locked = refresh_hz / n;
    if (locked - 60.0).abs() <= 1.2 {
        locked as f32
    } else {
        60.0
    }
}

/// How many physics steps a frame of `dt` seconds takes, carrying the fraction of a step
/// in `debt`. After a stall at most 8 steps catch up and the rest is dropped.
pub fn physics_steps(debt: &mut f32, dt: f32, step_hz: f32) -> u32 {
    *debt += dt * step_hz;
    // The small allowance keeps float rounding (3.9999 steps) from dropping a step.
    let steps = ((*debt + 1e-3).floor().max(0.0) as u32).min(8);
    *debt = (*debt - steps as f32).clamp(-0.5, 1.0);
    steps
}

/// The longest step turbulence and flocking take: their pushes are applied once per step,
/// so they need short steps to stay smooth.
const MAX_PUSHED_STEP: f32 = 1.0 / 30.0;

/// How a frame's `owed` steps of `h0` seconds are dispatched: as (steps, step length).
/// The formation's targets stay put through a frame and the spring step is exact for any
/// length, so without turbulence or flocking one long step gives the same result as many
/// short ones, at a fraction of the cost. With them, steps of at most MAX_PUSHED_STEP.
pub fn dispatches(owed: u32, h0: f32, physics: Physics, noise: f64) -> (u32, f32) {
    if owed == 0 {
        return (0, h0);
    }
    let total = owed as f32 * h0;
    let pushed = physics == Physics::Jostle || swirl_strength(physics, noise) > 0.0;
    let n = if pushed {
        (total / MAX_PUSHED_STEP - 1e-3).ceil().max(1.0) as u32
    } else {
        1
    };
    (n, total / n as f32)
}

/// OMASIM_TRACE_FRAMES=1 logs each frame's time step and physics steps (for checking pacing).
pub fn trace_frames() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("OMASIM_TRACE_FRAMES").is_some())
}

/// GPU time stamps, taken only by `omasim bench` (OMASIM_GPU_PROFILE set): after the
/// formation pass, the physics steps, the particles, bloom and the final pass.
const PASSES: [&str; 5] = ["formation", "physics", "particles", "bloom", "final"];

thread_local! {
    static GPROF: std::cell::RefCell<([f64; 5], u64)> = const { std::cell::RefCell::new(([0.0; 5], 0)) };
    static PROF: std::cell::RefCell<(f64, f64, u64, f64)> = const { std::cell::RefCell::new((0.0, 0.0, 0, 0.0)) };
}

type Stage = vk::PipelineStageFlags2;

/// substeps, physics state, trails frame, and each output's id.
type CacheKey = (u32, usize, usize, Vec<u64>);
type Access = vk::AccessFlags2;

/// The picture the window colours are read from: the frame as it's shown (scene, bloom,
/// trails, background, vignette, brightness and dimming: the final pass itself), at about
/// 320 pixels wide, without the shading behind windows.
struct Probe {
    scene_id: u64,
    image: Image,
    buf: Buffer,
    /// The final pass into the probe and the copy out, recorded once per source (the
    /// scene, or either trails frame) and submitted again for every read.
    cmds: [Option<vk::CommandBuffer>; 3],
    stage: ProbeStage,
}

/// A read rides on a frame: asked for, submitted after that frame's commands (covered by
/// its fence), done once the next frame has waited for that fence. Nothing waits for it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ProbeStage {
    Idle,
    Asked,
    InFlight,
    Ready,
}

struct Targets {
    scene: Image,
    depth: Image,
    bright: Image,
    h: Vec<Image>,
    v: Vec<Image>,
    history: [Image; 2],
    _placeholder: Image,
    sizes: Vec<(u32, u32)>,
    highpass_set: vk::DescriptorSet,
    blur_sets: Vec<vk::DescriptorSet>,
    final_sets: [vk::DescriptorSet; 2],
}

/// A frame's destination: a swapchain image or an offscreen image, and the layout it's
/// left in for whoever uses it next.
struct Out {
    /// Unique for the image's lifetime (handles can be reused), for the command cache.
    id: u64,
    image: vk::Image,
    view: vk::ImageView,
    after: (vk::ImageLayout, Stage, Access),
    /// Its size in pixels; the final pass draws at it.
    extent: (u32, u32),
    shade: crate::vk::Shade,
}

/// Still buffers given back (`Renderer::recycle_still`), for the next still to fill.
static STILL_BUFFERS: std::sync::Mutex<Vec<Vec<u8>>> = std::sync::Mutex::new(Vec::new());

pub struct Renderer {
    gpu: Rc<Gpu>,
    /// Time stamps for `omasim bench` (see `PASSES`), when asked for.
    queries: Option<vk::QueryPool>,
    pub export: Export,
    width: u32,
    height: u32,
    uniforms: Vec<Buffer>,
    blur_u: Vec<Buffer>,
    _storage: Vec<Buffer>,
    /// The formation's frames (`wgsl::FRAMES`), or a placeholder with none.
    sheet: Buffer,
    layouts: Vec<vk::DescriptorSetLayout>,
    formation_l: vk::DescriptorSetLayout,
    post_tex_l: vk::DescriptorSetLayout,
    formation_pl: vk::PipelineLayout,
    physics_pl: vk::PipelineLayout,
    scene_pl: vk::PipelineLayout,
    post_pl: vk::PipelineLayout,
    formation: vk::Pipeline,
    /// The next formation's pipeline being made, and ones overtaken by a later switch
    /// (destroyed once made).
    compiling: Option<Compiling>,
    abandoned: Vec<Compiling>,
    physics: vk::Pipeline,
    scene: vk::Pipeline,
    highpass: vk::Pipeline,
    blur: vk::Pipeline,
    final_plain: vk::Pipeline,
    final_trails: vk::Pipeline,
    finish_history: vk::Pipeline,
    static_pool: vk::DescriptorPool,
    target_pool: vk::DescriptorPool,
    formation_set: vk::DescriptorSet,
    physics_sets: [vk::DescriptorSet; 2],
    frame_sets: Vec<vk::DescriptorSet>,
    /// The first output's uniform last written: the probe's, less shading, is made from it.
    last_uniform: Option<FrameUniform>,
    scene_sets: [vk::DescriptorSet; 2],
    blur_u_sets: Vec<vk::DescriptorSet>,
    sampler: vk::Sampler,
    targets: Option<Targets>,
    /// The small images and buffer `probe` reads the frame's colours through, for the
    /// scene image they were made for.
    probe: Option<Probe>,
    /// The offscreen image and readback buffer `still` draws into, kept for the next
    /// (the lock's stills come every 100 ms as it takes hold), with their size.
    still_target: Option<(Image, Buffer, u32, u32)>,
    /// Recorded frames, replayed as they are: a frame only differs by its outputs, the
    /// number of physics substeps and the two ping-pong parities, so after the first few
    /// frames nothing is recorded at all.
    cache: std::collections::HashMap<CacheKey, vk::CommandBuffer>,
    /// Physics steps owed, as a fraction carried between frames (see `submit`).
    step_debt: f32,
    /// Simulate and draw only every stride-th particle (performance mode's lighter wallpaper).
    stride: u32,
    grow: f32,
    /// Jitter's reach (world units) and jumps a second.
    jitter: (f32, f32),
    /// How long trails last against the formation's own (`ExportOptions::trails` / 100).
    trail_length: f64,
    /// A particle count the GPU refused room for (`set_active`): not asked for again,
    /// every frame, until a different count is.
    refused: Option<u32>,
    /// Particles in use, up to `capacity`: resolution changes this as it moves. The rest
    /// keep their place, undrawn, until they're used again.
    active: u32,
    /// Particles the buffers hold. They grow when more are asked for (see `grow`).
    capacity: u32,
    /// The next frame moves each particle with its target (the count changed).
    shift: bool,
    square: bool,
    tint: [f32; 4],
    /// Places unsimulated particles on their targets in the next frame that steps (see
    /// physics.wgsl).
    snap: u32,
    fence: vk::Fence,
    state: usize,   // which position/velocity buffer is current
    history: usize, // which trails texture holds the last frame
    seed: u32,
}

fn vkerr(what: &'static str) -> impl Fn(vk::Result) -> String {
    move |e| format!("{}: {}", what, e)
}

fn set_layout(
    gpu: &Gpu,
    entries: &[(vk::DescriptorType, vk::ShaderStageFlags)],
) -> Result<vk::DescriptorSetLayout, String> {
    let b: Vec<_> = entries
        .iter()
        .enumerate()
        .map(|(i, &(t, s))| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(i as u32)
                .descriptor_type(t)
                .descriptor_count(1)
                .stage_flags(s)
        })
        .collect();
    unsafe {
        gpu.device.create_descriptor_set_layout(
            &vk::DescriptorSetLayoutCreateInfo::default().bindings(&b),
            None,
        )
    }
    .map_err(vkerr("vkCreateDescriptorSetLayout"))
}

fn pipeline_layout(
    gpu: &Gpu,
    sets: &[vk::DescriptorSetLayout],
) -> Result<vk::PipelineLayout, String> {
    unsafe {
        gpu.device.create_pipeline_layout(
            &vk::PipelineLayoutCreateInfo::default().set_layouts(sets),
            None,
        )
    }
    .map_err(vkerr("vkCreatePipelineLayout"))
}

fn compute_pipeline(
    gpu: &Gpu,
    layout: vk::PipelineLayout,
    src: &str,
) -> Result<vk::Pipeline, String> {
    compute_pipeline_on(&gpu.device, layout, src)
}

/// A compute pipeline from a device alone, so it can be made on another thread (creating
/// shader modules and pipelines needs no lock on the device).
fn compute_pipeline_on(
    device: &ash::Device,
    layout: vk::PipelineLayout,
    src: &str,
) -> Result<vk::Pipeline, String> {
    let words = Gpu::spirv(src)?;
    let module = unsafe {
        device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
    }
    .map_err(|e| format!("vkCreateShaderModule: {}", e))?;
    let stage = vk::PipelineShaderStageCreateInfo::default()
        .stage(vk::ShaderStageFlags::COMPUTE)
        .module(module)
        .name(c"main");
    let r = unsafe {
        device.create_compute_pipelines(
            vk::PipelineCache::null(),
            &[vk::ComputePipelineCreateInfo::default()
                .stage(stage)
                .layout(layout)],
            None,
        )
    };
    unsafe { device.destroy_shader_module(module, None) };
    r.map(|p| p[0])
        .map_err(|(_, e)| format!("compute pipeline: {}", e))
}

/// A formation's pipeline being made on another thread while the last one keeps drawing.
struct Compiling {
    generation: u64,
    export: Export,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<Result<vk::Pipeline, String>>>,
}

impl Compiling {
    fn start(device: &ash::Device, layout: vk::PipelineLayout, generation: u64, export: Export) -> Compiling {
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (device, flag, src) = (device.clone(), done.clone(), formation_src(&export));
        let thread = std::thread::Builder::new()
            .name("omasim-compile".into())
            .spawn(move || {
                let r = compute_pipeline_on(&device, layout, &src);
                flag.store(true, std::sync::atomic::Ordering::Release);
                r
            })
            .ok();
        if thread.is_none() {
            done.store(true, std::sync::atomic::Ordering::Release);
        }
        Compiling { generation, export, done, thread }
    }

    fn ready(&self) -> bool {
        self.done.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The pipeline, waiting for it if it isn't made yet.
    fn finish(&mut self) -> Result<vk::Pipeline, String> {
        match self.thread.take() {
            Some(t) => t.join().unwrap_or_else(|_| Err("the shader compiler failed".into())),
            None => Err("couldn't start the shader compiler".into()),
        }
    }
}

/// Where switching to a formation has got to.
pub enum Switch {
    /// Its shader is still being compiled; the last formation is still drawn.
    Compiling,
    /// Switched (true), or it couldn't be (false).
    Done(bool),
}

struct GraphicsDesc<'a> {
    vs: &'a str,
    fs: &'a str,
    colors: &'a [vk::Format],
    depth: bool,
    cull: bool,
}

fn graphics_pipeline(
    gpu: &Gpu,
    layout: vk::PipelineLayout,
    module: vk::ShaderModule,
    d: &GraphicsDesc,
) -> Result<vk::Pipeline, String> {
    let (vs, fs) = (v::cstring(d.vs), v::cstring(d.fs));
    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(module)
            .name(&vs),
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(module)
            .name(&fs),
    ];
    let vi = vk::PipelineVertexInputStateCreateInfo::default();
    let ia = vk::PipelineInputAssemblyStateCreateInfo::default()
        .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let vp = vk::PipelineViewportStateCreateInfo::default()
        .viewport_count(1)
        .scissor_count(1);
    // wgpu's defaults, which the shaders were written against: counter-clockwise front
    // faces, with the viewport flipped (see `viewport`).
    let rs = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(if d.cull {
            vk::CullModeFlags::BACK
        } else {
            vk::CullModeFlags::NONE
        })
        .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
        .line_width(1.0);
    let ms = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let ds = vk::PipelineDepthStencilStateCreateInfo::default()
        .depth_test_enable(d.depth)
        .depth_write_enable(d.depth)
        .depth_compare_op(vk::CompareOp::LESS);
    let blend: Vec<_> = d
        .colors
        .iter()
        .map(|_| {
            vk::PipelineColorBlendAttachmentState::default()
                .color_write_mask(vk::ColorComponentFlags::RGBA)
        })
        .collect();
    let cb = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend);
    let dyn_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dy = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states);
    let mut rendering = vk::PipelineRenderingCreateInfo::default()
        .color_attachment_formats(d.colors)
        .depth_attachment_format(if d.depth {
            DEPTH
        } else {
            vk::Format::UNDEFINED
        });
    let ci = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&vi)
        .input_assembly_state(&ia)
        .viewport_state(&vp)
        .rasterization_state(&rs)
        .multisample_state(&ms)
        .depth_stencil_state(&ds)
        .color_blend_state(&cb)
        .dynamic_state(&dy)
        .layout(layout)
        .push_next(&mut rendering);
    unsafe {
        gpu.device
            .create_graphics_pipelines(vk::PipelineCache::null(), &[ci], None)
    }
    .map(|p| p[0])
    .map_err(|(_, e)| format!("{}: {}", d.fs, e))
}

fn formation_src(export: &Export) -> String {
    format!(
        "{}\nconst LOOP_BUDGET: u32 = {}u;\n{}\n{}\n{}\n{}",
        COMMON,
        export.compiled.loop_budget,
        wgsl::PRELUDE,
        wgsl::FRAMES,
        export.compiled.wgsl,
        FORMATION
    )
}

/// The GPU buffer of a formation's frames: its sheet, or the placeholder with no frames.
fn sheet_buffer(gpu: &Rc<Gpu>, export: &Export) -> Result<Buffer, String> {
    let words = match &export.sheet {
        Some(s) => s.gpu_words(),
        None => crate::sheet::NO_FRAMES.to_vec(),
    };
    let bytes: &[u8] = bytemuck::cast_slice(&words);
    if bytes.len() as u64 > gpu.max_storage {
        return Err(format!(
            "the frames take {} MB; this GPU reads at most {} MB in one buffer",
            bytes.len() >> 20,
            gpu.max_storage >> 20
        ));
    }
    Buffer::with_data(gpu, vk::BufferUsageFlags::STORAGE_BUFFER, bytes)
}

fn as_bytes(data: &[[f32; 4]]) -> &[u8] {
    bytemuck::cast_slice(data)
}

/// The particle buffers for `count` particles: targets, colours, then the ping-pong
/// positions and velocities. Particles start scattered through a 100-unit cube, each
/// with its target where it is, and fly into the formation.
fn particle_buffers(gpu: &Rc<Gpu>, count: usize) -> Result<Vec<Buffer>, String> {
    let mut rng = 0x9e3779b9u32;
    let mut rand = || {
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        rng as f32 / 4294967296.0
    };
    let start: Vec<[f32; 4]> = (0..count)
        .map(|_| {
            [
                (rand() - 0.5) * 100.0,
                (rand() - 0.5) * 100.0,
                (rand() - 0.5) * 100.0,
                1.0,
            ]
        })
        .collect();
    let zeros = vec![[0.0f32; 4]; count];
    let green = wgsl::hex_to_linear(0x00ff88);
    let colors0: Vec<[f32; 4]> =
        vec![[green[0] as f32, green[1] as f32, green[2] as f32, 1.0]; count];
    // Copied from when the buffers grow (see `grow`), and read back by tests.
    let sb = vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_SRC;
    [&start, &colors0, &start, &start, &zeros, &zeros]
        .iter()
        .map(|data| Buffer::with_data(gpu, sb, as_bytes(data)))
        .collect()
}

impl Renderer {
    pub fn new(gpu: Rc<Gpu>, export: Export, width: u32, height: u32) -> Result<Self, String> {
        let g = &*gpu;
        let d = &g.device;
        let count = export.count as usize;
        let ub = vk::BufferUsageFlags::UNIFORM_BUFFER;
        // One per output, and one for the probe (PROBE_UNIFORM).
        let uniforms = (0..=MAX_OUTPUTS)
            .map(|_| Buffer::mapped(&gpu, std::mem::size_of::<FrameUniform>() as u64, ub))
            .collect::<Result<Vec<_>, _>>()?;
        let blur_u = (0..2 * NMIPS)
            .map(|_| Buffer::mapped(&gpu, std::mem::size_of::<BlurUniform>() as u64, ub))
            .collect::<Result<Vec<_>, _>>()?;

        let sheet = sheet_buffer(&gpu, &export)?;
        let storage = particle_buffers(&gpu, count)?;
        let (targets_b, colors_b, pos, vel) = (
            &storage[0],
            &storage[1],
            [&storage[2], &storage[3]],
            [&storage[4], &storage[5]],
        );

        let cs = vk::ShaderStageFlags::COMPUTE;
        let vs = vk::ShaderStageFlags::VERTEX;
        let fs = vk::ShaderStageFlags::FRAGMENT;
        let u = vk::DescriptorType::UNIFORM_BUFFER;
        let s = vk::DescriptorType::STORAGE_BUFFER;
        let tex = vk::DescriptorType::SAMPLED_IMAGE;
        let formation_l = set_layout(g, &[(u, cs), (s, cs), (s, cs), (s, cs), (s, cs), (s, cs)])?;
        let physics_l = set_layout(g, &[(u, cs), (s, cs), (s, cs), (s, cs), (s, cs), (s, cs)])?;
        let frame_l = set_layout(g, &[(u, vs | fs)])?;
        let scene_l = set_layout(g, &[(s, vs), (s, vs), (s, vs)])?;
        let post_tex_l = set_layout(
            g,
            &[
                (tex, fs),
                (vk::DescriptorType::SAMPLER, fs),
                (tex, fs),
                (tex, fs),
                (tex, fs),
                (tex, fs),
                (tex, fs),
                (tex, fs),
            ],
        )?;
        let blur_l = set_layout(g, &[(u, fs)])?;
        let formation_pl = pipeline_layout(g, &[formation_l])?;
        let physics_pl = pipeline_layout(g, &[physics_l])?;
        let scene_pl = pipeline_layout(g, &[frame_l, scene_l])?;
        let post_pl = pipeline_layout(g, &[frame_l, post_tex_l, blur_l])?;

        let formation = compute_pipeline(g, formation_pl, &formation_src(&export))?;
        let physics = compute_pipeline(g, physics_pl, &format!("{}\n{}", COMMON, PHYSICS))?;
        let scene_mod = g.shader_module(&Gpu::spirv(&format!("{}\n{}", COMMON, SCENE))?)?;
        let scene = graphics_pipeline(
            g,
            scene_pl,
            scene_mod,
            &GraphicsDesc {
                vs: "vs_scene",
                fs: "fs_scene",
                colors: &[g.hdr],
                depth: true,
                cull: false,
            },
        );
        unsafe { d.destroy_shader_module(scene_mod, None) };
        let scene = scene?;
        let post_mod = g.shader_module(&Gpu::spirv(&format!("{}\n{}", COMMON, POST))?)?;
        let quad = |fs: &str, colors: &[vk::Format]| {
            graphics_pipeline(
                g,
                post_pl,
                post_mod,
                &GraphicsDesc {
                    vs: "vs_quad",
                    fs,
                    colors,
                    depth: false,
                    cull: false,
                },
            )
        };
        let pipes = [
            quad("fs_highpass", &[g.hdr]),
            quad("fs_blur", &[g.hdr]),
            quad("fs_final", &[OUT_FORMAT]),
            quad("fs_final_trails", &[OUT_FORMAT, g.hdr]),
            quad("fs_finish_history", &[OUT_FORMAT]),
        ];
        unsafe { d.destroy_shader_module(post_mod, None) };
        let [highpass, blur, final_plain, final_trails, finish_history] = pipes;
        let (highpass, blur, final_plain, final_trails, finish_history) = (
            highpass?,
            blur?,
            final_plain?,
            final_trails?,
            finish_history?,
        );

        let sizes = |list: &[(vk::DescriptorType, u32)]| {
            list.iter()
                .map(|&(t, n)| vk::DescriptorPoolSize {
                    ty: t,
                    descriptor_count: n,
                })
                .collect::<Vec<_>>()
        };
        let static_pool = unsafe {
            d.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(32)
                    .pool_sizes(&sizes(&[(u, 32), (s, 32)])),
                None,
            )
        }
        .map_err(vkerr("vkCreateDescriptorPool"))?;
        let target_pool = unsafe {
            d.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(16)
                    .pool_sizes(&sizes(&[(tex, 112), (vk::DescriptorType::SAMPLER, 16)])),
                None,
            )
        }
        .map_err(vkerr("vkCreateDescriptorPool"))?;
        let alloc = |pool: vk::DescriptorPool, layouts: &[vk::DescriptorSetLayout]| unsafe {
            d.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(pool)
                    .set_layouts(layouts),
            )
            .map_err(vkerr("vkAllocateDescriptorSets"))
        };
        let formation_set = alloc(static_pool, &[formation_l])?[0];
        let ps = alloc(static_pool, &[physics_l, physics_l])?;
        let frame_sets = alloc(static_pool, &[frame_l; MAX_OUTPUTS + 1])?;
        let ss = alloc(static_pool, &[scene_l, scene_l])?;
        let blur_u_sets = alloc(static_pool, &[blur_l; 2 * NMIPS])?;

        // Static descriptors: they never change, so nothing is bound per frame beyond the
        // sets themselves.
        let buf = |set: vk::DescriptorSet, binding: u32, ty: vk::DescriptorType, b: &Buffer| {
            (set, binding, ty, b.info())
        };
        let mut writes = vec![
            buf(formation_set, 0, u, &uniforms[0]),
            buf(formation_set, 1, s, targets_b),
            buf(formation_set, 2, s, colors_b),
            buf(formation_set, 3, s, &sheet),
            buf(formation_set, 4, s, pos[0]),
            buf(formation_set, 5, s, pos[1]),
        ];
        for st in 0..2 {
            let dst = 1 - st;
            writes.extend([
                buf(ps[st], 0, u, &uniforms[0]),
                buf(ps[st], 1, s, targets_b),
                buf(ps[st], 2, s, pos[st]),
                buf(ps[st], 3, s, vel[st]),
                buf(ps[st], 4, s, pos[dst]),
                buf(ps[st], 5, s, vel[dst]),
                buf(ss[st], 0, s, pos[st]),
                buf(ss[st], 1, s, targets_b),
                buf(ss[st], 2, s, colors_b),
            ]);
        }
        for k in 0..=MAX_OUTPUTS {
            writes.push(buf(frame_sets[k], 0, u, &uniforms[k]));
        }
        for i in 0..2 * NMIPS {
            writes.push(buf(blur_u_sets[i], 0, u, &blur_u[i]));
        }
        let infos: Vec<[vk::DescriptorBufferInfo; 1]> = writes.iter().map(|w| [w.3]).collect();
        let vw: Vec<_> = writes
            .iter()
            .zip(&infos)
            .map(|(w, info)| {
                vk::WriteDescriptorSet::default()
                    .dst_set(w.0)
                    .dst_binding(w.1)
                    .descriptor_type(w.2)
                    .buffer_info(info)
            })
            .collect();
        unsafe { d.update_descriptor_sets(&vw, &[]) };

        let sampler = unsafe {
            d.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .max_lod(0.25),
                None,
            )
        }
        .map_err(vkerr("vkCreateSampler"))?;
        let fence = unsafe {
            d.create_fence(
                &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
                None,
            )
        }
        .map_err(vkerr("vkCreateFence"))?;

        let queries = if std::env::var_os("OMASIM_GPU_PROFILE").is_some() {
            Some(
                unsafe {
                    gpu.device.create_query_pool(
                        &vk::QueryPoolCreateInfo::default()
                            .query_type(vk::QueryType::TIMESTAMP)
                            .query_count(PASSES.len() as u32 + 1),
                        None,
                    )
                }
                .map_err(vkerr("vkCreateQueryPool"))?,
            )
        } else {
            None
        };
        let mut r = Renderer {
            queries,
            gpu: gpu.clone(),
            export,
            width,
            height,
            uniforms,
            blur_u,
            _storage: storage,
            sheet,
            layouts: vec![formation_l, physics_l, frame_l, scene_l, post_tex_l, blur_l],
            formation_l,
            post_tex_l,
            formation_pl,
            physics_pl,
            scene_pl,
            post_pl,
            formation,
            compiling: None,
            abandoned: vec![],
            physics,
            scene,
            highpass,
            blur,
            final_plain,
            final_trails,
            finish_history,
            static_pool,
            target_pool,
            formation_set,
            physics_sets: [ps[0], ps[1]],
            frame_sets,
            last_uniform: None,
            scene_sets: [ss[0], ss[1]],
            blur_u_sets,
            sampler,
            targets: None,
            probe: None,
            still_target: None,
            cache: Default::default(),
            step_debt: 0.0,
            stride: 1,
            grow: 1.0,
            jitter: (0.0, 0.0),
            trail_length: 1.0,
            refused: None,
            active: count as u32,
            capacity: count as u32,
            shift: false,
            square: false,
            tint: [1.0; 4],
            snap: 0,
            fence,
            state: 0,
            history: 0,
            seed: 1,
        };
        let _ = r.formation_l;
        r.make_targets()?;
        Ok(r)
    }

    /// Forgets the recorded frames (the targets or a pipeline changed).
    fn invalidate(&mut self) {
        self.wait();
        let cmds: Vec<_> = self.cache.drain().map(|(_, c)| c).collect();
        if !cmds.is_empty() {
            unsafe { self.gpu.device.free_command_buffers(self.gpu.pool, &cmds) };
        }
    }

    fn wait(&self) {
        v::wait_fence(&self.gpu.device, self.fence);
    }

    /// Every particle's colour and target (scale in w) as the formation last wrote them.
    #[cfg(test)]
    fn read_outputs(&self) -> (Vec<[f32; 4]>, Vec<[f32; 4]>) {
        self.wait();
        let read = |b: &Buffer| -> Vec<[f32; 4]> {
            let out =
                Buffer::readback(&self.gpu, b.size, vk::BufferUsageFlags::TRANSFER_DST).unwrap();
            self.gpu
                .one_time(|cmd| unsafe {
                    self.gpu.device.cmd_copy_buffer(
                        cmd,
                        b.buf,
                        out.buf,
                        &[vk::BufferCopy {
                            src_offset: 0,
                            dst_offset: 0,
                            size: b.size,
                        }],
                    )
                })
                .unwrap();
            bytemuck::cast_slice(out.read()).to_vec()
        };
        // storage holds targets, colours, then positions and velocities.
        (read(&self._storage[1]), read(&self._storage[0]))
    }

    /// Both ping-pong position buffers (tests).
    #[cfg(test)]
    fn read_positions(&self) -> [Vec<[f32; 4]>; 2] {
        let swap = |r: &Renderer, a: usize| {
            let b = &r._storage[a];
            let out = Buffer::readback(&r.gpu, b.size, vk::BufferUsageFlags::TRANSFER_DST).unwrap();
            r.gpu
                .one_time(|cmd| unsafe {
                    r.gpu.device.cmd_copy_buffer(
                        cmd,
                        b.buf,
                        out.buf,
                        &[vk::BufferCopy {
                            src_offset: 0,
                            dst_offset: 0,
                            size: b.size,
                        }],
                    );
                })
                .unwrap();
            bytemuck::cast_slice::<u8, [f32; 4]>(out.read()).to_vec()
        };
        self.wait();
        [swap(self, 2), swap(self, 3)]
    }

    /// Switches formation without resetting the particles, so they fly from the old
    /// formation into the new one. Returns false when it can't (a different particle
    /// count, or the shader failed to build); build a new Renderer then.
    #[cfg(test)]
    pub fn set_export(&mut self, export: Export) -> bool {
        let Ok(p) = compute_pipeline(&self.gpu, self.formation_pl, &formation_src(&export)) else {
            return false;
        };
        self.apply_export(export, p)
    }

    /// Switches to a formation without holding up frames: its shader is compiled on another
    /// thread (the driver's compile can take a good part of a second), and the formation
    /// drawn until then stays. Call it again (each frame) until it's done; a switch to a
    /// later `generation` overtakes one still compiling.
    pub fn switch_export(&mut self, generation: u64, export: &Export) -> Switch {
        self.reap_abandoned();
        // One compile at a time: a switch overtaken while its shader compiles finishes
        // first (its pipeline is destroyed), then only the latest is started, so a burst
        // of switches (`omasim set const.x N` in a loop) can't start a thread each.
        if let Some(c) = &self.compiling
            && c.generation != generation
        {
            if !c.ready() {
                return Switch::Compiling;
            }
            if let Some(c) = self.compiling.take() {
                self.abandoned.push(c);
            }
            self.reap_abandoned();
        }
        if self.compiling.is_none() {
            if export.count as u64 * 16 > self.gpu.max_storage {
                return Switch::Done(false);
            }
            self.compiling = Some(Compiling::start(&self.gpu.device, self.formation_pl, generation, export.clone()));
        }
        if !self.compiling.as_ref().is_some_and(Compiling::ready) {
            return Switch::Compiling;
        }
        let mut c = self.compiling.take().expect("compiling");
        match c.finish() {
            Ok(p) => Switch::Done(self.apply_export(c.export, p)),
            Err(e) => {
                eprintln!("omasim: {}", e);
                Switch::Done(false)
            }
        }
    }

    /// A formation's shader finished compiling, so `switch_export` will finish the switch.
    pub fn compiled(&self) -> bool {
        self.compiling.as_ref().is_some_and(Compiling::ready)
    }

    /// Destroys the pipelines of switches that were overtaken, once they're made.
    fn reap_abandoned(&mut self) {
        let mut k = 0;
        while k < self.abandoned.len() {
            if self.abandoned[k].ready() {
                let mut c = self.abandoned.swap_remove(k);
                if let Ok(p) = c.finish() {
                    unsafe { self.gpu.device.destroy_pipeline(p, None) };
                }
            } else {
                k += 1;
            }
        }
    }

    /// The switch to `export` with its formation pipeline made: room for its particles, its
    /// frames, the pipeline. False (and `p` destroyed) if it couldn't be done.
    fn apply_export(&mut self, export: Export, p: vk::Pipeline) -> bool {
        if export.count > self.capacity && self.grow(export.count).is_err() {
            unsafe { self.gpu.device.destroy_pipeline(p, None) };
            return false;
        }
        // After a big picture formation, a small one gives back the room it doesn't need
        // (six buffers of 16 bytes a particle: a 320k-dot video's are 30 MB). Kept when
        // the difference is small, so switching between Omasim's own costs nothing.
        let spare = self.capacity.saturating_sub(export.count);
        if spare > self.capacity / 2
            && spare as u64 * 16 * 6 >= SHRINK_BYTES
            && let Err(e) = self.reallocate(export.count.max(1))
        {
            eprintln!("omasim: {}", e);
        }
        // The frames go with the formation (a placeholder for one without); the old ones
        // stay bound until the GPU is done with them.
        // Unchanged frames (a constant changed) stay on the GPU.
        let same = matches!((&export.sheet, &self.export.sheet), (Some(a), Some(b)) if std::sync::Arc::ptr_eq(a, b));
        let sheet = if !same && (export.sheet.is_some() || self.export.sheet.is_some()) {
            match sheet_buffer(&self.gpu, &export) {
                Ok(b) => Some(b),
                Err(_) => {
                    unsafe { self.gpu.device.destroy_pipeline(p, None) };
                    return false;
                }
            }
        } else {
            None
        };
        self.invalidate();
        if let Some(b) = sheet {
            let info = [b.info()];
            let w = vk::WriteDescriptorSet::default()
                .dst_set(self.formation_set)
                .dst_binding(3)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&info);
            unsafe { self.gpu.device.update_descriptor_sets(&[w], &[]) };
            self.sheet = b;
        }
        unsafe { self.gpu.device.destroy_pipeline(self.formation, None) };
        self.formation = p;
        let trails_changed = export.trails.is_some() != self.export.trails.is_some();
        self.export = export;
        // Trails frames are made for formations that have trails (see `make_targets`).
        if trails_changed
            && self.targets.is_some()
            && let Err(e) = self.make_targets()
        {
            eprintln!("omasim: {}", e);
        }
        true
    }

    /// Makes room for `n` particles, keeping every one there is as it is (place, speed,
    /// target, colour): new buffers, the old ones copied into their start, and the
    /// formation, physics and scene passes pointed at them. The new particles start where
    /// their targets are, so they land in place when used (see formation.wgsl's shift).
    fn grow(&mut self, n: u32) -> Result<(), String> {
        if n <= self.capacity {
            return Ok(());
        }
        self.reallocate(n)
    }

    /// Room for `n` particles, keeping the first ones as they were (all of them when growing).
    fn reallocate(&mut self, n: u32) -> Result<(), String> {
        let bytes = n as u64 * 16;
        if bytes > self.gpu.max_storage {
            return Err(format!(
                "{} particles need more memory than the GPU gives one buffer",
                n
            ));
        }
        if (n as u64).div_ceil(64) > self.gpu.max_groups {
            return Err(format!("{} particles are more than the GPU runs in one pass", n));
        }
        let fresh = particle_buffers(&self.gpu, n as usize)?;
        self.wait();
        let old = self.capacity.min(n) as u64 * 16;
        self.gpu.one_time(|cmd| unsafe {
            for (a, b) in self._storage.iter().zip(&fresh) {
                self.gpu.device.cmd_copy_buffer(
                    cmd,
                    a.buf,
                    b.buf,
                    &[vk::BufferCopy {
                        src_offset: 0,
                        dst_offset: 0,
                        size: old,
                    }],
                );
            }
        })?;
        let s = vk::DescriptorType::STORAGE_BUFFER;
        let (t, c, p, v) = (
            &fresh[0],
            &fresh[1],
            [&fresh[2], &fresh[3]],
            [&fresh[4], &fresh[5]],
        );
        let mut writes = vec![
            (self.formation_set, 1, t),
            (self.formation_set, 2, c),
            (self.formation_set, 4, p[0]),
            (self.formation_set, 5, p[1]),
        ];
        for st in 0..2 {
            let (ps, ss) = (self.physics_sets[st], self.scene_sets[st]);
            writes.extend([
                (ps, 1, t),
                (ps, 2, p[st]),
                (ps, 3, v[st]),
                (ps, 4, p[1 - st]),
                (ps, 5, v[1 - st]),
            ]);
            writes.extend([(ss, 0, p[st]), (ss, 1, t), (ss, 2, c)]);
        }
        let infos: Vec<[vk::DescriptorBufferInfo; 1]> =
            writes.iter().map(|w| [w.2.info()]).collect();
        let vw: Vec<_> = writes
            .iter()
            .zip(&infos)
            .map(|(w, info)| {
                vk::WriteDescriptorSet::default()
                    .dst_set(w.0)
                    .dst_binding(w.1)
                    .descriptor_type(s)
                    .buffer_info(info)
            })
            .collect();
        self.invalidate();
        unsafe { self.gpu.device.update_descriptor_sets(&vw, &[]) };
        self._storage = fresh;
        self.capacity = n;
        if self.active > n {
            self.active = n;
            self.shift = true;
        }
        Ok(())
    }

    fn make_targets(&mut self) -> Result<(), String> {
        let gpu = self.gpu.clone();
        let d = &gpu.device;
        let (w, h) = (self.width.max(1), self.height.max(1));
        let color = vk::ImageUsageFlags::COLOR_ATTACHMENT
            | vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::TRANSFER_DST;
        let tex =
            |size: (u32, u32)| Image::new(&gpu, size, gpu.hdr, color, vk::ImageAspectFlags::COLOR);
        self.targets = None;
        unsafe { d.reset_descriptor_pool(self.target_pool, vk::DescriptorPoolResetFlags::empty()) }
            .map_err(vkerr("vkResetDescriptorPool"))?;

        // The scene is also read by `probe`.
        let scene = Image::new(
            &gpu,
            (w, h),
            gpu.hdr,
            color | vk::ImageUsageFlags::TRANSFER_SRC,
            vk::ImageAspectFlags::COLOR,
        )?;
        let depth = Image::new(
            &gpu,
            (w, h),
            DEPTH,
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT,
            vk::ImageAspectFlags::DEPTH,
        )?;
        // Bloom works from a quarter of the resolution down, halving per level. (Three's
        // UnrealBloomPass starts at half; at a quarter, with kernels half as many texels
        // wide, each level spans the same distance on screen for about a quarter of the
        // work, and looks the same.)
        let mut sizes = Vec::new();
        let (mut rx, mut ry) = (
            ((w as f32) / 4.0).round() as u32,
            ((h as f32) / 4.0).round() as u32,
        );
        for _ in 0..NMIPS {
            sizes.push((rx.max(1), ry.max(1)));
            rx = ((rx as f32) / 2.0).round() as u32;
            ry = ((ry as f32) / 2.0).round() as u32;
        }
        let bright = tex(sizes[0])?;
        let hs = sizes
            .iter()
            .map(|&s| tex(s))
            .collect::<Result<Vec<_>, _>>()?;
        let vs = sizes
            .iter()
            .map(|&s| tex(s))
            .collect::<Result<Vec<_>, _>>()?;
        // The trails frames only for a formation with trails (one in eight of Omasim's):
        // two full-screen targets are 18 MB of shared memory at 1920x1200.
        let hsize = if self.export.trails.is_some() {
            (w, h)
        } else {
            (1, 1)
        };
        let history = [tex(hsize)?, tex(hsize)?];
        // Unused slots get a 1x1 placeholder that no pass ever renders into.
        let placeholder = tex((1, 1))?;

        // Every sampled image starts cleared to black and ready to sample: the trails
        // frame is read before it's first written.
        gpu.one_time(|cmd| unsafe {
            let all: Vec<_> = [&scene, &bright, &history[0], &history[1], &placeholder]
                .into_iter()
                .chain(hs.iter())
                .chain(vs.iter())
                .collect();
            let to_dst: Vec<_> = all
                .iter()
                .map(|i| {
                    barrier(
                        i.image,
                        vk::ImageAspectFlags::COLOR,
                        (vk::ImageLayout::UNDEFINED, Stage::NONE, Access::NONE),
                        (
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            Stage::CLEAR,
                            Access::TRANSFER_WRITE,
                        ),
                    )
                })
                .collect();
            d.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&to_dst),
            );
            for i in &all {
                d.cmd_clear_color_image(
                    cmd,
                    i.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &vk::ClearColorValue { float32: [0.0; 4] },
                    &[v::range(vk::ImageAspectFlags::COLOR)],
                );
            }
            let to_read: Vec<_> = all
                .iter()
                .map(|i| {
                    barrier(
                        i.image,
                        vk::ImageAspectFlags::COLOR,
                        (
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            Stage::CLEAR,
                            Access::TRANSFER_WRITE,
                        ),
                        (
                            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            Stage::FRAGMENT_SHADER,
                            Access::SHADER_SAMPLED_READ,
                        ),
                    )
                })
                .collect();
            d.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&to_read),
            );
        })?;

        let layouts = [self.post_tex_l; 3 + 2 * NMIPS];
        let sets = unsafe {
            d.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(self.target_pool)
                    .set_layouts(&layouts),
            )
        }
        .map_err(vkerr("vkAllocateDescriptorSets"))?;
        let f = &placeholder;
        let mut groups: Vec<(vk::DescriptorSet, [&Image; 7])> =
            vec![(sets[0], [&scene, f, f, f, f, f, f])];
        // Each level: horizontal from the level above (or the bright pass), then vertical.
        for i in 0..NMIPS {
            groups.push((
                sets[1 + 2 * i],
                [if i == 0 { &bright } else { &vs[i - 1] }, f, f, f, f, f, f],
            ));
            groups.push((sets[2 + 2 * i], [&hs[i], f, f, f, f, f, f]));
        }
        // Final: scene, the five bloom levels (composited there), and a trails frame.
        let fin = 1 + 2 * NMIPS;
        for k in 0..2 {
            groups.push((
                sets[fin + k],
                [&scene, &vs[1], &vs[2], &vs[3], &vs[4], &vs[0], &history[k]],
            ));
        }
        let ro = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let infos: Vec<(
            vk::DescriptorSet,
            Vec<[vk::DescriptorImageInfo; 1]>,
            [vk::DescriptorImageInfo; 1],
        )> = groups
            .iter()
            .map(|(set, imgs)| {
                let t = imgs
                    .iter()
                    .map(|i| {
                        [vk::DescriptorImageInfo {
                            sampler: vk::Sampler::null(),
                            image_view: i.view,
                            image_layout: ro,
                        }]
                    })
                    .collect();
                (
                    *set,
                    t,
                    [vk::DescriptorImageInfo {
                        sampler: self.sampler,
                        image_view: vk::ImageView::null(),
                        image_layout: vk::ImageLayout::UNDEFINED,
                    }],
                )
            })
            .collect();
        let mut writes = vec![];
        for (set, texes, samp) in &infos {
            for (k, info) in texes.iter().enumerate() {
                let binding = if k == 0 { 0 } else { k as u32 + 1 };
                writes.push(
                    vk::WriteDescriptorSet::default()
                        .dst_set(*set)
                        .dst_binding(binding)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                        .image_info(info),
                );
            }
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(*set)
                    .dst_binding(1)
                    .descriptor_type(vk::DescriptorType::SAMPLER)
                    .image_info(samp),
            );
        }
        unsafe { d.update_descriptor_sets(&writes, &[]) };

        let kernels = [2u32, 3, 4, 5, 6];
        for i in 0..NMIPS {
            let (bw, bh) = sizes[i];
            let hu = BlurUniform {
                dir_inv: [1.0 / bw as f32, 0.0, 0.0, 0.0],
                radius: kernels[i],
                pad: [0; 3],
            };
            let vu = BlurUniform {
                dir_inv: [0.0, 1.0 / bh as f32, 0.0, 0.0],
                radius: kernels[i],
                pad: [0; 3],
            };
            self.blur_u[2 * i].write(0, bytemuck::bytes_of(&hu));
            self.blur_u[2 * i + 1].write(0, bytemuck::bytes_of(&vu));
        }
        self.targets = Some(Targets {
            scene,
            depth,
            bright,
            h: hs,
            v: vs,
            history,
            _placeholder: placeholder,
            sizes,
            highpass_set: sets[0],
            blur_sets: sets[1..fin].to_vec(),
            final_sets: [sets[fin], sets[fin + 1]],
        });
        self.history = 0;
        Ok(())
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if (width, height) == (self.width, self.height) || width == 0 || height == 0 {
            return;
        }
        self.invalidate();
        self.width = width;
        self.height = height;
        if let Err(e) = self.make_targets() {
            eprintln!("omasim: {}", e);
        }
    }

    fn uniform(
        &self,
        p: &FrameParams,
        dt: f32,
        opacity: f32,
        crop: (f32, f32),
        out: &Out,
    ) -> FrameUniform {
        // Window rectangles from the surface's logical size to the output's pixels.
        let sh = &out.shade;
        let (sx, sy) = (
            out.extent.0 as f32 / sh.logical.0.max(1.0),
            out.extent.1 as f32 / sh.logical.1.max(1.0),
        );
        let mut rects = [[0.0f32; 4]; MAX_SHADE_RECTS];
        let n = sh.rects.len().min(MAX_SHADE_RECTS);
        for (r, s) in rects.iter_mut().zip(&sh.rects) {
            *r = [s[0] * sx, s[1] * sy, s[2] * sx, s[3] * sy];
        }
        let e = &self.export;
        let bloom = e.bloom;
        let mut flags = 0;
        if e.trails.is_some() {
            flags |= 1;
        }
        if e.vignette.is_some() {
            flags |= 2;
        }
        if bloom.is_some() {
            flags |= 4;
        }
        if self.square {
            flags |= 8;
        }
        let m = spring_step(e.physics, e.stiffness, e.damping, dt as f64);
        FrameUniform {
            view_proj: p.view_proj,
            bg: [e.bg[0] as f32, e.bg[1] as f32, e.bg[2] as f32, 1.0],
            tint: self.tint,
            time: p.time,
            dt,
            count: self.active,
            seed: self.seed,
            m_ee: m[0],
            m_ev: m[1],
            swirl: swirl_strength(e.physics, e.noise),
            mode: match e.physics {
                Physics::Glide => 0,
                Physics::Elastic => 1,
                Physics::Jostle => 2,
                Physics::Flow => 3,
            },
            gain: p.gain,
            k: p.k,
            // AfterimagePass fades the last frame by `damp` once per frame, so trails would
            // last longer at low frame rates. Scale it to the frame's length so a trail lasts
            // as long as it does at 15 fps (the theme's rate), whatever the fps.
            trails: e.trails.map(|d| trail_damp(d, self.trail_length).powf(p.dt as f64 * 15.0)).unwrap_or(0.0) as f32,
            opacity,
            vig_offset: e.vignette.map(|v| v.0).unwrap_or(1.0) as f32,
            vig_dark: e.vignette.map(|v| v.1).unwrap_or(0.0) as f32,
            bloom_strength: bloom.map(|b| b.strength).unwrap_or(0.0) as f32,
            bloom_radius: bloom.map(|b| b.radius).unwrap_or(0.0) as f32,
            threshold: bloom.map(|b| b.threshold).unwrap_or(1.0) as f32,
            m_ve: m[2],
            flags,
            stride: self.stride,
            grow: self.grow,
            snap: self.snap,
            crop_x: crop.0,
            crop_y: crop.1,
            m_vv: m[3],
            jitter_reach: self.jitter.0,
            jitter_rate: self.jitter.1,
            shift: if self.shift { self.state as u32 + 1 } else { 0 },
            shade: if n > 0 {
                sh.amount.clamp(0.0, 1.0)
            } else {
                0.0
            },
            shade_radius: sh.radius * sx,
            shade_count: n as u32,
            formation_seed: e.seed as f32,
            rects,
        }
    }

    /// Advances the simulation by `p.dt` and draws the frame to each swapchain at its
    /// opacity (premultiplied), then presents. The simulation, scene and bloom run once
    /// however many outputs there are; each extra output costs one full-screen pass.
    /// `before_present` runs between the submit and the present (presenting commits the
    /// Wayland surface, so a frame callback has to be requested before it). Returns false
    /// if nothing could be drawn.
    pub fn frame(
        &mut self,
        outs: &mut [(&mut Swapchain, f32)],
        p: &FrameParams,
        not_before: Option<u64>,
        before_present: impl FnOnce(),
    ) -> bool {
        assert!(outs.len() <= MAX_OUTPUTS);
        self.wait();
        let mut ready = vec![];
        for (k, (sc, opacity)) in outs.iter_mut().enumerate() {
            if let Some(i) = sc.acquire() {
                ready.push((k, i, *opacity));
            }
        }
        if ready.is_empty() {
            return false;
        }
        let targets: Vec<(Out, f32)> = ready
            .iter()
            .map(|&(k, i, a)| {
                let sc = &outs[k].0;
                (
                    Out {
                        id: sc.ids[i as usize],
                        image: sc.images[i as usize],
                        view: sc.views[i as usize],
                        after: (vk::ImageLayout::PRESENT_SRC_KHR, Stage::NONE, Access::NONE),
                        extent: sc.extent,
                        shade: sc.shade.clone(),
                    },
                    a,
                )
            })
            .collect();
        let waits: Vec<_> = ready.iter().map(|&(k, _, _)| outs[k].0.acquired).collect();
        let signals: Vec<_> = ready
            .iter()
            .map(|&(k, i, _)| outs[k].0.drawn[i as usize])
            .collect();
        if let Err(e) = self.submit(&targets, p, &waits, &signals) {
            eprintln!("omasim: {}", e);
            return false;
        }
        before_present();
        let swapchains: Vec<_> = ready.iter().map(|&(k, _, _)| outs[k].0.handle()).collect();
        let indices: Vec<_> = ready.iter().map(|&(_, i, _)| i).collect();
        let mut results = vec![vk::Result::SUCCESS; ready.len()];
        let sd = self.gpu.swapchain_d.as_ref().expect("swapchain support");
        // Not shown before this time (CLOCK_MONOTONIC ns): the refresh the frame is for.
        // Only when every swapchain here takes present times.
        let domains: Option<Vec<_>> = ready
            .iter()
            .map(|&(k, _, _)| outs[k].0.timing_domain)
            .collect();
        let times: Vec<_> = match (not_before, &domains) {
            (Some(t), Some(d)) => d
                .iter()
                .map(|d| crate::vk::present_timing::TimingInfo::at(d.time(t), d.id))
                .collect(),
            _ => vec![],
        };
        let timing = crate::vk::present_timing::TimingsInfo::new(&times);
        let mut info = vk::PresentInfoKHR::default()
            .wait_semaphores(&signals)
            .swapchains(&swapchains)
            .image_indices(&indices)
            .results(&mut results);
        if !times.is_empty() {
            info.p_next = &timing as *const _ as *const std::ffi::c_void;
        }
        let r = unsafe { sd.queue_present(self.gpu.queue, &info) };
        for (n, &(k, _, _)) in ready.iter().enumerate() {
            if matches!(
                results[n],
                vk::Result::ERROR_OUT_OF_DATE_KHR | vk::Result::SUBOPTIMAL_KHR
            ) || matches!(r, Err(vk::Result::ERROR_OUT_OF_DATE_KHR))
            {
                outs[k].0.stale = true;
            }
        }
        true
    }

    /// Draws a frame into an offscreen image (screenshots and benchmarks), leaving it
    /// ready to copy from.
    pub fn frame_offscreen(&mut self, target: &Image, p: &FrameParams) -> Result<(), String> {
        self.wait();
        let out = Out {
            id: target.id,
            image: target.image,
            view: target.view,
            after: (
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                Stage::COPY,
                Access::TRANSFER_READ,
            ),
            extent: target.extent,
            shade: Default::default(),
        };
        self.submit(&[(out, 1.0)], p, &[], &[])
    }

    /// Waits for the last frame to finish (benchmarks).
    pub fn finish(&self) {
        let t = std::time::Instant::now();
        self.wait();
        PROF.with(|p| p.borrow_mut().3 += t.elapsed().as_secs_f64());
        if let Some(q) = self.queries {
            let mut ts = [0u64; PASSES.len() + 1];
            let got = unsafe {
                self.gpu.device.get_query_pool_results(
                    q,
                    0,
                    &mut ts,
                    vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
                )
            };
            if got.is_ok() {
                let period = self.gpu.ts_period;
                GPROF.with(|g| {
                    let mut g = g.borrow_mut();
                    for i in 0..PASSES.len() {
                        g.0[i] += ts[i + 1].saturating_sub(ts[i]) as f64 * period / 1e6;
                    }
                    g.1 += 1;
                });
            }
        }
    }

    pub fn profile() -> String {
        PROF.with(|p| {
            let p = p.borrow();
            let n = p.2.max(1) as f64;
            let mut s = format!(
                "record {:.0}us submit {:.0}us wait {:.0}us",
                p.0 / n * 1e6,
                p.1 / n * 1e6,
                p.3 / n * 1e6
            );
            GPROF.with(|g| {
                let g = g.borrow();
                if g.1 > 0 {
                    s += "\ngpu ms/frame:";
                    for (name, t) in PASSES.iter().zip(g.0) {
                        s += &format!(" {} {:.3}", name, t / g.1 as f64);
                    }
                }
            });
            s
        })
    }

    fn submit(
        &mut self,
        outs: &[(Out, f32)],
        p: &FrameParams,
        waits: &[vk::Semaphore],
        signals: &[vk::Semaphore],
    ) -> Result<(), String> {
        let t_start = std::time::Instant::now();
        let gpu = self.gpu.clone();
        let d = &gpu.device;
        // Physics runs in fixed steps of about 1/60 s, whatever the frame rate: carry the fraction of a
        // step over to the next frame. Above 60 fps some frames take no step, which keeps
        // the simulation at its own speed rather than running it faster. After a stall
        // (at most 8 steps catch up) the backlog is dropped rather than replayed.
        let owed = physics_steps(&mut self.step_debt, p.dt, p.step_hz);
        let (steps, h) = dispatches(
            owed,
            1.0 / p.step_hz,
            self.export.physics,
            self.export.noise,
        );
        if trace_frames() {
            eprintln!(
                "frame dt={:.5} owed={} steps={} h={:.5}",
                p.dt, owed, steps, h
            );
        }
        self.seed = self.seed.wrapping_mul(1103515245).wrapping_add(12345);
        let scene = self
            .targets
            .as_ref()
            .map(|t| t.scene.extent)
            .unwrap_or((1, 1));
        for (k, (o, opacity)) in outs.iter().enumerate() {
            let u = self.uniform(p, h, *opacity, cover(scene, o.extent), o);
            self.uniforms[k].write(0, bytemuck::bytes_of(&u));
            if k == 0 {
                self.last_uniform = Some(u);
            }
        }
        let trails = self.export.trails.is_some();
        let key: CacheKey = (
            steps,
            self.state,
            self.history,
            outs.iter().map(|(o, _)| o.id).collect(),
        );
        let cmd = match self.cache.get(&key) {
            Some(&c) => c,
            None => {
                // Outputs come and go (swapchains are recreated): don't let old ones pile up.
                if self.cache.len() >= 32 {
                    self.invalidate();
                }
                let c = unsafe {
                    d.allocate_command_buffers(
                        &vk::CommandBufferAllocateInfo::default()
                            .command_pool(gpu.pool)
                            .command_buffer_count(1),
                    )
                }
                .map_err(vkerr("vkAllocateCommandBuffers"))?[0];
                self.record(c, outs, steps)?;
                self.cache.insert(key, c);
                c
            }
        };
        // The formation pass runs every frame, so the move is done.
        self.shift = false;
        if steps > 0 {
            self.snap = 0;
        }
        self.state ^= (steps & 1) as usize;
        if trails {
            self.history = 1 - self.history;
        }
        let t_rec = std::time::Instant::now();
        unsafe {
            let wait_infos: Vec<_> = waits
                .iter()
                .map(|&s| {
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(s)
                        .stage_mask(Stage::COLOR_ATTACHMENT_OUTPUT)
                })
                .collect();
            let signal_infos: Vec<_> = signals
                .iter()
                .map(|&s| {
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(s)
                        .stage_mask(Stage::ALL_COMMANDS)
                })
                .collect();
            let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
            // A probe asked for rides after the frame, in its own batch so presenting
            // doesn't wait for it, under the same fence. One already sent is done: the
            // frame waited for that fence before coming here.
            let mut probe_cbs = vec![];
            if let Some(pr) = self.probe.as_mut()
                && pr.stage == ProbeStage::InFlight
            {
                pr.stage = ProbeStage::Ready;
            }
            if self
                .probe
                .as_ref()
                .is_some_and(|pr| pr.stage == ProbeStage::Asked)
                && let Some(c) = self.probe_cmd()
            {
                if let Some(pr) = self.probe.as_mut() {
                    pr.stage = ProbeStage::InFlight;
                }
                probe_cbs.push(vk::CommandBufferSubmitInfo::default().command_buffer(c));
            }
            let mut batches = vec![
                vk::SubmitInfo2::default()
                    .wait_semaphore_infos(&wait_infos)
                    .command_buffer_infos(&cbs)
                    .signal_semaphore_infos(&signal_infos),
            ];
            if !probe_cbs.is_empty() {
                batches.push(vk::SubmitInfo2::default().command_buffer_infos(&probe_cbs));
            }
            d.reset_fences(&[self.fence])
                .map_err(vkerr("vkResetFences"))?;
            d.queue_submit2(gpu.queue, &batches, self.fence)
                .map_err(vkerr("vkQueueSubmit2"))?;
        }
        let t_sub = std::time::Instant::now();
        PROF.with(|p| {
            let mut p = p.borrow_mut();
            p.0 += (t_rec - t_start).as_secs_f64();
            p.1 += (t_sub - t_rec).as_secs_f64();
            p.2 += 1;
        });
        Ok(())
    }

    /// Starts with every particle already in the formation instead of flying in.
    pub fn settle(&mut self) {
        self.snap = 1;
    }

    /// The particles in use (`set_active`): fewer than asked when the GPU refused room.
    pub fn active(&self) -> u32 {
        self.active
    }

    /// Particles simulated and drawn: all of them, or every stride-th.
    fn drawn(&self) -> u32 {
        self.active.div_ceil(self.stride)
    }

    /// Uses `n` of the particles (at most the formation's count), live. Recorded frames
    /// bake the count in, so a new one re-records them.
    ///
    /// The particles then move with their targets for a frame (see formation.wgsl). More
    /// than the buffers hold grows them, straight to room for the formation's 200%, so
    /// a slider moving up grows them once.
    pub fn set_active(&mut self, n: u32) {
        let n = n.max(1);
        if n > self.capacity && self.refused != Some(n) {
            let room = self.export.count_at(200.0).max(n);
            if let Err(e) = self.grow(room) {
                // Drawn with the room there is; said once, not tried again each frame.
                eprintln!("omasim: {} (drawing {} instead)", e, self.capacity);
                self.refused = Some(n);
            }
        }
        let n = n.min(self.capacity);
        if n != self.active {
            self.active = n;
            self.shift = true;
            self.invalidate();
        }
    }

    /// Thins the particles out (1 = all of them) and sizes the rest (see particle_grow).
    /// Recorded frames bake the counts in, so a new stride re-records them.
    /// Square particles instead of discs.
    pub fn set_square(&mut self, square: bool) {
        self.square = square;
    }

    /// The simulation's colour: saturation (0 grey, 1 as drawn, 2 twice as vivid) and how
    /// much of its red, green and blue shows (1 each: as drawn). Applied to the particles'
    /// and bloom's light before the theme's background shows through.
    pub fn set_tint(&mut self, saturation: f64, rgb: [f64; 3]) {
        self.tint = [saturation as f32, rgb[0] as f32, rgb[1] as f32, rgb[2] as f32];
    }

    /// Jitter, 0 (none) to 10, for a camera `distance` away (the formation's framing,
    /// before any zoom): as strong on screen whatever the formation's size. At 2 a particle jumps up to 0.0176 x the
    /// distance (3 dots of a picture at 100%), 17 times a second; at 10 five times as far,
    /// 20 times a second (more and the springs couldn't follow).
    /// Trails `length` times as long as the formation's own (0: none).
    pub fn set_trail_length(&mut self, length: f64) {
        self.trail_length = if length.is_finite() { length.clamp(0.0, 5.0) } else { 1.0 };
    }

    pub fn set_jitter(&mut self, jitter: f64, distance: f64) {
        let j = if jitter.is_finite() {
            jitter.clamp(0.0, 10.0)
        } else {
            0.0
        };
        self.jitter = (
            (j * JITTER_REACH * distance) as f32,
            (2.0 + j * 7.5).min(20.0) as f32,
        );
    }

    pub fn set_thinning(&mut self, stride: u32, grow: f32) {
        self.grow = grow;
        let stride = stride.clamp(1, 64);
        if stride < self.stride && self.snap != 1 {
            // Particles off the new grid haven't moved since thinning began.
            self.snap = if stride == 1 { self.stride } else { 1 };
        }
        if stride != self.stride {
            self.stride = stride;
            self.invalidate();
        }
    }

    /// Records a whole frame: simulation, scene, bloom and the final pass to each output.
    fn record(
        &self,
        cmd: vk::CommandBuffer,
        outs: &[(Out, f32)],
        steps: u32,
    ) -> Result<(), String> {
        let d = &self.gpu.device;
        let t = self.targets.as_ref().ok_or("no render targets")?;
        let mut state = self.state;
        let groups = self.drawn().div_ceil(64);
        let color = vk::ImageAspectFlags::COLOR;
        let attach = (
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            Stage::COLOR_ATTACHMENT_OUTPUT,
            Access::COLOR_ATTACHMENT_WRITE,
        );
        let sampled = (
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            Stage::FRAGMENT_SHADER,
            Access::SHADER_SAMPLED_READ,
        );
        let undefined = (
            vk::ImageLayout::UNDEFINED,
            Stage::COLOR_ATTACHMENT_OUTPUT,
            Access::NONE,
        );
        let mem_barrier = |src: Stage, sa: Access, dst: Stage, da: Access| {
            let m = [vk::MemoryBarrier2::default()
                .src_stage_mask(src)
                .src_access_mask(sa)
                .dst_stage_mask(dst)
                .dst_access_mask(da)];
            unsafe {
                d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().memory_barriers(&m))
            };
        };
        let stamp = |i: u32| {
            if let Some(q) = self.queries {
                unsafe { d.cmd_write_timestamp2(cmd, Stage::ALL_COMMANDS, q, i) };
            }
        };
        let images = |b: &[vk::ImageMemoryBarrier2]| unsafe {
            d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(b))
        };
        let viewport = |(w, h): (u32, u32)| unsafe {
            // Flipped, as wgpu does, so the shaders' coordinates mean what they did there.
            d.cmd_set_viewport(
                cmd,
                0,
                &[vk::Viewport {
                    x: 0.0,
                    y: h as f32,
                    width: w as f32,
                    height: -(h as f32),
                    min_depth: 0.0,
                    max_depth: 1.0,
                }],
            );
            d.cmd_set_scissor(
                cmd,
                0,
                &[vk::Rect2D {
                    offset: vk::Offset2D { x: 0, y: 0 },
                    extent: vk::Extent2D {
                        width: w,
                        height: h,
                    },
                }],
            );
        };
        let clear = vk::ClearValue {
            color: vk::ClearColorValue { float32: [0.0; 4] },
        };
        let color_att = |view: vk::ImageView| {
            vk::RenderingAttachmentInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::STORE)
                .clear_value(clear)
        };
        let render = |atts: &[vk::RenderingAttachmentInfo],
                      size: (u32, u32),
                      pipe: vk::Pipeline,
                      sets: &[vk::DescriptorSet],
                      layout: vk::PipelineLayout,
                      draw: (u32, u32)| unsafe {
            let area = vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: vk::Extent2D {
                    width: size.0,
                    height: size.1,
                },
            };
            d.cmd_begin_rendering(
                cmd,
                &vk::RenderingInfo::default()
                    .render_area(area)
                    .layer_count(1)
                    .color_attachments(atts),
            );
            viewport(size);
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipe);
            d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::GRAPHICS, layout, 0, sets, &[]);
            d.cmd_draw(cmd, draw.0, draw.1, 0, 0);
            d.cmd_end_rendering(cmd);
        };
        // A full-screen pass into an HDR target, left ready to sample.
        let quad = |target: &Image,
                    pipe: vk::Pipeline,
                    tex: vk::DescriptorSet,
                    blur: vk::DescriptorSet| {
            images(&[barrier(target.image, color, undefined, attach)]);
            render(
                &[color_att(target.view)],
                target.extent,
                pipe,
                &[self.frame_sets[0], tex, blur],
                self.post_pl,
                (3, 1),
            );
            images(&[barrier(target.image, color, attach, sampled)]);
        };

        unsafe {
            d.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default())
                .map_err(vkerr("vkBeginCommandBuffer"))?;
            if let Some(q) = self.queries {
                d.cmd_reset_query_pool(cmd, q, 0, PASSES.len() as u32 + 1);
                d.cmd_write_timestamp2(cmd, Stage::ALL_COMMANDS, q, 0);
            }
            // The previous frame's work is done (the fence); make its writes visible.
            mem_barrier(
                Stage::ALL_COMMANDS,
                Access::MEMORY_WRITE,
                Stage::ALL_COMMANDS,
                Access::MEMORY_READ | Access::MEMORY_WRITE,
            );

            // Formation, then the physics substeps, each reading the last one's output.
            let step = || {
                mem_barrier(
                    Stage::COMPUTE_SHADER,
                    Access::SHADER_WRITE,
                    Stage::COMPUTE_SHADER,
                    Access::SHADER_READ | Access::SHADER_WRITE,
                )
            };
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.formation);
            d.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.formation_pl,
                0,
                &[self.formation_set],
                &[],
            );
            d.cmd_dispatch(cmd, groups, 1, 1);
            step();
            stamp(1);
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.physics);
            for _ in 0..steps {
                d.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.physics_pl,
                    0,
                    &[self.physics_sets[state]],
                    &[],
                );
                d.cmd_dispatch(cmd, groups, 1, 1);
                step();
                state = 1 - state;
            }
            stamp(2);
            mem_barrier(
                Stage::COMPUTE_SHADER,
                Access::SHADER_WRITE,
                Stage::VERTEX_SHADER,
                Access::SHADER_STORAGE_READ,
            );
            // The particles.
            let depth_att = (
                vk::ImageLayout::DEPTH_ATTACHMENT_OPTIMAL,
                Stage::EARLY_FRAGMENT_TESTS | Stage::LATE_FRAGMENT_TESTS,
                Access::DEPTH_STENCIL_ATTACHMENT_WRITE,
            );
            images(&[
                barrier(t.scene.image, color, undefined, attach),
                barrier(
                    t.depth.image,
                    vk::ImageAspectFlags::DEPTH,
                    (
                        vk::ImageLayout::UNDEFINED,
                        Stage::EARLY_FRAGMENT_TESTS | Stage::LATE_FRAGMENT_TESTS,
                        Access::NONE,
                    ),
                    depth_att,
                ),
            ]);
            let size = t.scene.extent;
            let area = vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: vk::Extent2D {
                    width: size.0,
                    height: size.1,
                },
            };
            let catt = [color_att(t.scene.view)];
            let datt = vk::RenderingAttachmentInfo::default()
                .image_view(t.depth.view)
                .image_layout(vk::ImageLayout::DEPTH_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::DONT_CARE)
                .clear_value(vk::ClearValue {
                    depth_stencil: vk::ClearDepthStencilValue {
                        depth: 1.0,
                        stencil: 0,
                    },
                });
            d.cmd_begin_rendering(
                cmd,
                &vk::RenderingInfo::default()
                    .render_area(area)
                    .layer_count(1)
                    .color_attachments(&catt)
                    .depth_attachment(&datt),
            );
            viewport(size);
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, self.scene);
            d.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::GRAPHICS,
                self.scene_pl,
                0,
                &[self.frame_sets[0], self.scene_sets[state]],
                &[],
            );
            d.cmd_draw(cmd, 6, self.drawn(), 0, 0);
            d.cmd_end_rendering(cmd);
            stamp(3);
            images(&[barrier(t.scene.image, color, attach, sampled)]);
            // Bloom.
            if self.export.bloom.is_some() {
                quad(
                    &t.bright,
                    self.highpass,
                    t.highpass_set,
                    self.blur_u_sets[0],
                );
                for i in 0..NMIPS {
                    quad(
                        &t.h[i],
                        self.blur,
                        t.blur_sets[2 * i],
                        self.blur_u_sets[2 * i],
                    );
                    quad(
                        &t.v[i],
                        self.blur,
                        t.blur_sets[2 * i + 1],
                        self.blur_u_sets[2 * i + 1],
                    );
                }
            }
            stamp(4);
            // Final: scene + bloom, trails, background, vignette and tone, to each output.
            let present = |o: &Out| barrier(o.image, color, attach, o.after);
            let (prev, next) = (self.history, 1 - self.history);
            let trails = self.export.trails.is_some();
            for (k, (o, _)) in outs.iter().enumerate() {
                let size = o.extent;
                if trails && k == 0 {
                    // The first output's pass also writes the new trails frame.
                    let h = &t.history[next];
                    images(&[
                        barrier(o.image, color, undefined, attach),
                        barrier(
                            h.image,
                            color,
                            (
                                vk::ImageLayout::UNDEFINED,
                                Stage::FRAGMENT_SHADER,
                                Access::NONE,
                            ),
                            attach,
                        ),
                    ]);
                    render(
                        &[color_att(o.view), color_att(h.view)],
                        size,
                        self.final_trails,
                        &[self.frame_sets[0], t.final_sets[prev], self.blur_u_sets[0]],
                        self.post_pl,
                        (3, 1),
                    );
                    images(&[present(o), barrier(h.image, color, attach, sampled)]);
                } else {
                    // Without trails, from the scene; with them, any other output finishes
                    // from the trails frame just written.
                    let (pipe, set) = if trails {
                        (self.finish_history, t.final_sets[next])
                    } else {
                        (self.final_plain, t.final_sets[0])
                    };
                    images(&[barrier(o.image, color, undefined, attach)]);
                    render(
                        &[color_att(o.view)],
                        size,
                        pipe,
                        &[self.frame_sets[k], set, self.blur_u_sets[0]],
                        self.post_pl,
                        (3, 1),
                    );
                    images(&[present(o)]);
                }
            }
            stamp(5);
            d.end_command_buffer(cmd)
                .map_err(vkerr("vkEndCommandBuffer"))?;
        }
        Ok(())
    }

    /// A render target in the output format, for drawing frames that aren't shown.
    pub fn offscreen(&self, w: u32, h: u32) -> Result<Image, String> {
        Image::new(
            &self.gpu,
            (w, h),
            OUT_FORMAT,
            vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
            vk::ImageAspectFlags::COLOR,
        )
    }

    /// The size frames are drawn at (`snapshot`'s pixels).
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Gives a still's pixels back once written (see `still`), to be filled again. A few
    /// are kept: at most one each for two screens in flight.
    pub fn recycle_still(px: Vec<u8>) {
        if let Ok(mut b) = STILL_BUFFERS.lock()
            && b.len() < 4
        {
            b.push(px);
        }
    }

    /// Draws a frame offscreen and returns its pixels as the GPU holds them (BGRA8, alpha
    /// unset: a BMP's own order), for the lock's stills. Cheap enough to
    /// ride on the frame loop: the image and buffer are kept between calls and the pixels
    /// leave in one copy, the per-pixel work left to the caller's thread (`snapshot` took
    /// about 8 ms of the loop at 3440x1440, a dropped frame each time).
    pub fn still(&mut self, p: &FrameParams) -> Result<Vec<u8>, String> {
        let (w, h) = (self.width, self.height);
        if !matches!(&self.still_target, Some((_, _, tw, th)) if (*tw, *th) == (w, h)) {
            let img = self.offscreen(w, h)?;
            let buf = Buffer::readback(&self.gpu, w as u64 * h as u64 * 4, vk::BufferUsageFlags::TRANSFER_DST)?;
            self.still_target = Some((img, buf, w, h));
        }
        let (img, buf, _, _) = self.still_target.take().expect("made above");
        let out = (|| {
            self.frame_offscreen(&img, p)?;
            self.wait();
            let d = &self.gpu.device;
            self.gpu.one_time(|cmd| unsafe {
                let region = vk::BufferImageCopy::default()
                    .image_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .image_extent(vk::Extent3D { width: w, height: h, depth: 1 });
                d.cmd_copy_image_to_buffer(cmd, img.image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, buf.buf, &[region]);
            })?;
            // Into a buffer an earlier still was written from, if one's back: a fresh one
            // of tens of megabytes is faulted in page by page, ten times a second.
            let src = buf.read();
            let mut px = STILL_BUFFERS.lock().ok().and_then(|mut b| b.pop()).unwrap_or_default();
            px.clear();
            px.extend_from_slice(src);
            Ok(px)
        })();
        self.still_target = Some((img, buf, w, h));
        out
    }

    /// Draws a frame offscreen and returns it as RGBA8 pixels (screenshots and tests).
    pub fn snapshot(&mut self, p: &FrameParams) -> Result<Vec<u8>, String> {
        let (w, h) = (self.width, self.height);
        let img = self.offscreen(w, h)?;
        self.frame_offscreen(&img, p)?;
        self.wait();
        let buf = Buffer::readback(
            &self.gpu,
            (w * h * 4) as u64,
            vk::BufferUsageFlags::TRANSFER_DST,
        )?;
        let d = &self.gpu.device;
        self.gpu.one_time(|cmd| unsafe {
            let region = vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D {
                    width: w,
                    height: h,
                    depth: 1,
                });
            d.cmd_copy_image_to_buffer(
                cmd,
                img.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                buf.buf,
                &[region],
            );
        })?;
        Ok(buf
            .read()
            .chunks(4)
            .flat_map(|px| [px[2], px[1], px[0], 255])
            .collect())
    }

    /// The last frame's colours, cheaply: the scene (the particles, before bloom and the
    /// background) point-sampled by one blit to about 320 pixels wide and read back, the
    /// same density the palette sampler uses. (Averaging down instead blends neighbouring
    /// particles into hues that aren't on screen.) Called every few seconds after a frame,
    /// it costs well under a millisecond of GPU time and leaves the frames themselves
    /// untouched. RGBA8 in sRGB with its width and height; None if the GPU can't blit the
    /// HDR format.
    pub fn probe(&mut self) -> Option<(Vec<u8>, u32, u32)> {
        if !self.ensure_probe() {
            return None;
        }
        self.wait();
        let cmd = self.probe_cmd()?;
        let d = &self.gpu.device;
        let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
        unsafe {
            d.reset_fences(&[self.fence]).ok()?;
            d.queue_submit2(
                self.gpu.queue,
                &[vk::SubmitInfo2::default().command_buffer_infos(&cbs)],
                self.fence,
            )
            .ok()?;
        }
        self.wait();
        let p = self.probe.as_mut()?;
        p.stage = ProbeStage::Idle;
        Some(read_probe(p))
    }

    /// Asks for a probe with the next frame (see `ProbeStage`); `take_probe` hands it
    /// over a frame or so later. False if the GPU can't make one.
    pub fn probe_next(&mut self) -> bool {
        if !self.ensure_probe() {
            return false;
        }
        if let Some(p) = self.probe.as_mut()
            && p.stage == ProbeStage::Idle
        {
            p.stage = ProbeStage::Asked;
        }
        true
    }

    /// A probe is asked for or on its way.
    pub fn probe_busy(&self) -> bool {
        self.probe
            .as_ref()
            .is_some_and(|p| p.stage != ProbeStage::Idle)
    }

    /// The picture from a probe asked for with an earlier frame, once that frame is done.
    /// Never waits.
    pub fn take_probe(&mut self) -> Option<(Vec<u8>, u32, u32)> {
        let done = match self.probe.as_ref()?.stage {
            ProbeStage::Ready => true,
            ProbeStage::InFlight => {
                unsafe { self.gpu.device.get_fence_status(self.fence) }.unwrap_or(false)
            }
            _ => false,
        };
        if !done {
            return None;
        }
        let p = self.probe.as_mut()?;
        p.stage = ProbeStage::Idle;
        Some(read_probe(p))
    }

    /// The probe's image and buffer, made once per scene image. False before there's a
    /// scene, or if they can't be made.
    fn ensure_probe(&mut self) -> bool {
        let Some((scene_id, extent)) = self.targets.as_ref().map(|t| (t.scene.id, t.scene.extent))
        else {
            return false;
        };
        if self.probe.as_ref().map(|p| p.scene_id) == Some(scene_id) {
            return true;
        }
        self.drop_probe();
        let lw = extent.0.min(320);
        let lh = ((extent.1 as u64 * lw as u64 / extent.0.max(1) as u64) as u32).max(1);
        let Ok(image) = Image::new(
            &self.gpu,
            (lw, lh),
            OUT_FORMAT,
            vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
            vk::ImageAspectFlags::COLOR,
        ) else {
            return false;
        };
        let Ok(buf) = Buffer::readback(
            &self.gpu,
            (lw * lh * 4) as u64,
            vk::BufferUsageFlags::TRANSFER_DST,
        ) else {
            return false;
        };
        self.probe = Some(Probe {
            scene_id,
            image,
            buf,
            cmds: [None; 3],
            stage: ProbeStage::Idle,
        });
        true
    }

    /// The probe's commands for this frame's source (recorded the first time), with its
    /// uniform written: the first output's, whole scene, no shading, fully opaque.
    fn probe_cmd(&mut self) -> Option<vk::CommandBuffer> {
        let mut u = self.last_uniform?;
        u.crop_x = 1.0;
        u.crop_y = 1.0;
        u.shade = 0.0;
        u.shade_count = 0;
        u.opacity = 1.0;
        self.uniforms[PROBE_UNIFORM].write(0, bytemuck::bytes_of(&u));
        // With trails, the trails frame this frame wrote (`history` has moved on to it).
        let trails = self.export.trails.is_some();
        let variant = if trails { 1 + self.history } else { 0 };
        if let Some(c) = self.probe.as_ref()?.cmds[variant] {
            return Some(c);
        }
        let t = self.targets.as_ref()?;
        let (pipe, set) = if trails {
            (self.finish_history, t.final_sets[self.history])
        } else {
            (self.final_plain, t.final_sets[0])
        };
        let sets = [self.frame_sets[PROBE_UNIFORM], set, self.blur_u_sets[0]];
        let gpu = self.gpu.clone();
        let d = &gpu.device;
        let cmd = unsafe {
            d.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(gpu.pool)
                    .command_buffer_count(1),
            )
        }
        .ok()?[0];
        let p = self.probe.as_ref()?;
        let ok = unsafe {
            d.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default())
                .is_ok()
                && {
                    record_probe(d, cmd, p, pipe, self.post_pl, &sets);
                    d.end_command_buffer(cmd).is_ok()
                }
        };
        if !ok {
            unsafe { d.free_command_buffers(gpu.pool, &[cmd]) };
            return None;
        }
        self.probe.as_mut()?.cmds[variant] = Some(cmd);
        Some(cmd)
    }

    fn drop_probe(&mut self) {
        if let Some(p) = self.probe.take() {
            self.wait();
            let cmds: Vec<_> = p.cmds.iter().flatten().copied().collect();
            if !cmds.is_empty() {
                unsafe { self.gpu.device.free_command_buffers(self.gpu.pool, &cmds) };
            }
        }
    }

    #[allow(dead_code)]
    pub fn sizes(&self) -> Vec<(u32, u32)> {
        self.targets
            .as_ref()
            .map(|t| t.sizes.clone())
            .unwrap_or_default()
    }
}

/// The probe's commands: the final pass, drawn at the probe's size from what its frame
/// left ready to sample, then copied out. Nothing the frame uses is written, so the next
/// frame (which waits for this one's fence before it's sent) finds everything as it left it.
fn record_probe(
    d: &ash::Device,
    cmd: vk::CommandBuffer,
    p: &Probe,
    pipe: vk::Pipeline,
    layout: vk::PipelineLayout,
    sets: &[vk::DescriptorSet],
) {
    let color = vk::ImageAspectFlags::COLOR;
    let (w, h) = p.image.extent;
    let attach = (
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        Stage::COLOR_ATTACHMENT_OUTPUT,
        Access::COLOR_ATTACHMENT_WRITE,
    );
    let undefined = (
        vk::ImageLayout::UNDEFINED,
        Stage::COLOR_ATTACHMENT_OUTPUT,
        Access::NONE,
    );
    let src = (
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
        Stage::COPY,
        Access::TRANSFER_READ,
    );
    let area = vk::Rect2D {
        offset: vk::Offset2D { x: 0, y: 0 },
        extent: vk::Extent2D {
            width: w,
            height: h,
        },
    };
    let images = |b: &[vk::ImageMemoryBarrier2]| unsafe {
        d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(b))
    };
    images(&[barrier(p.image.image, color, undefined, attach)]);
    let att = [vk::RenderingAttachmentInfo::default()
        .image_view(p.image.view)
        .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .load_op(vk::AttachmentLoadOp::DONT_CARE)
        .store_op(vk::AttachmentStoreOp::STORE)];
    unsafe {
        d.cmd_begin_rendering(
            cmd,
            &vk::RenderingInfo::default()
                .render_area(area)
                .layer_count(1)
                .color_attachments(&att),
        );
        // Flipped, as the frame's own passes are.
        d.cmd_set_viewport(
            cmd,
            0,
            &[vk::Viewport {
                x: 0.0,
                y: h as f32,
                width: w as f32,
                height: -(h as f32),
                min_depth: 0.0,
                max_depth: 1.0,
            }],
        );
        d.cmd_set_scissor(cmd, 0, &[area]);
        d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipe);
        d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::GRAPHICS, layout, 0, sets, &[]);
        d.cmd_draw(cmd, 3, 1, 0, 0);
        d.cmd_end_rendering(cmd);
    }
    images(&[barrier(p.image.image, color, attach, src)]);
    let region = vk::BufferImageCopy::default()
        .image_subresource(vk::ImageSubresourceLayers {
            aspect_mask: color,
            mip_level: 0,
            base_array_layer: 0,
            layer_count: 1,
        })
        .image_extent(vk::Extent3D {
            width: w,
            height: h,
            depth: 1,
        });
    unsafe {
        d.cmd_copy_image_to_buffer(
            cmd,
            p.image.image,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            p.buf.buf,
            &[region],
        );
    }
}

/// A finished probe's picture: RGBA8, exactly the bytes the screen shows (the output
/// format is BGRA, unencoded: the final pass writes display values), with its size.
fn read_probe(p: &Probe) -> (Vec<u8>, u32, u32) {
    let (w, h) = p.image.extent;
    // One bulk copy out of the mapped memory, then the swizzle: picking bytes out of it
    // one at a time costs a read each wherever the memory isn't cached (see
    // Buffer::readback).
    let px = p.buf.read().to_vec();
    let mut out = vec![255u8; px.len() / 4 * 4];
    for (o, i) in out
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(px.as_chunks::<4>().0)
    {
        o[0] = i[2];
        o[1] = i[1];
        o[2] = i[0];
    }
    (out, w, h)
}

/// An image layout transition with its synchronisation.
fn barrier(
    image: vk::Image,
    aspect: vk::ImageAspectFlags,
    from: (vk::ImageLayout, Stage, Access),
    to: (vk::ImageLayout, Stage, Access),
) -> vk::ImageMemoryBarrier2<'static> {
    vk::ImageMemoryBarrier2::default()
        .src_stage_mask(from.1)
        .src_access_mask(from.2)
        .dst_stage_mask(to.1)
        .dst_access_mask(to.2)
        .old_layout(from.0)
        .new_layout(to.0)
        .image(image)
        .subresource_range(v::range(aspect))
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // Compiles in flight finish first: they use the device.
        for mut c in self.compiling.take().into_iter().chain(std::mem::take(&mut self.abandoned)) {
            if let Ok(p) = c.finish() {
                unsafe { self.gpu.device.destroy_pipeline(p, None) };
            }
        }
        self.wait();
        self.drop_probe();
        self.targets = None;
        let d = &self.gpu.device;
        unsafe {
            if let Some(q) = self.queries {
                d.destroy_query_pool(q, None);
            }
            for p in [
                self.formation,
                self.physics,
                self.scene,
                self.highpass,
                self.blur,
                self.final_plain,
                self.final_trails,
                self.finish_history,
            ] {
                d.destroy_pipeline(p, None);
            }
            for l in [
                self.formation_pl,
                self.physics_pl,
                self.scene_pl,
                self.post_pl,
            ] {
                d.destroy_pipeline_layout(l, None);
            }
            d.destroy_descriptor_pool(self.static_pool, None);
            d.destroy_descriptor_pool(self.target_pool, None);
            for l in &self.layouts {
                d.destroy_descriptor_set_layout(*l, None);
            }
            d.destroy_sampler(self.sampler, None);
            d.destroy_fence(self.fence, None);
            let cmds: Vec<_> = self.cache.drain().map(|(_, c)| c).collect();
            if !cmds.is_empty() {
                d.free_command_buffers(self.gpu.pool, &cmds);
            }
        }
    }
}

/// A trails damp (the share of the last frame kept each 1/15 s) for trails `length`
/// times as long: a trail fades to the same level in `length` times the time, so the
/// damp is the formation's to the power 1/length (0: no trails).
fn trail_damp(damp: f64, length: f64) -> f64 {
    if length <= 0.001 {
        return 0.0;
    }
    damp.clamp(0.0, 0.995).powf(1.0 / length).min(0.995)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trail_length_scales_how_long_trails_last() {
        // Frames (at 15 fps) a trail takes to fade below a tenth.
        let frames = |d: f64| (0.1f64.ln() / d.ln()).ceil();
        assert_eq!(trail_damp(0.75, 1.0), 0.75, "100% is the formation's own");
        assert_eq!(trail_damp(0.75, 0.0), 0.0, "0% is none");
        let (own, double) = (frames(0.75), frames(trail_damp(0.75, 2.0)));
        assert!((double - 2.0 * own).abs() <= 1.0, "{own} frames, doubled {double}");
        assert!(trail_damp(0.99, 5.0) <= 0.995, "never past the most a trail keeps");
    }

    /// The lock's still (`Renderer::still`, kept image and buffer, swizzled after) is the
    /// same picture a screenshot takes, call after call, and survives a resize.
    #[test]
    fn lock_stills_match_screenshots() {
        let Ok(gpu) = Gpu::new(None) else { return };
        let code = "// @count 4000\nconst a = i / count * 6.2831853 + time;\ntarget.set(Math.cos(a) * 30, Math.sin(a) * 30, 0);\ncolor.setRGB(1, 0.5, 0.2);\n";
        let export = crate::export::load(code, &Default::default()).unwrap();
        let (w, h) = (640, 400);
        let mut r = Renderer::new(gpu, export, w, h).unwrap();
        r.settle();
        let cam = crate::camera::Camera::new(100.0, 0.0, w as f64 / h as f64);
        for step in 1..4 {
            let p = FrameParams { time: step as f32 * 0.2, dt: 0.0, step_hz: 60.0, view_proj: cam.view_proj(), gain: 1.0, k: 0.0 };
            let shot = r.snapshot(&p).unwrap();
            let mut still = r.still(&p).unwrap();
            assert_eq!(still.len(), shot.len());
            bgra_to_rgba(&mut still);
            assert_eq!(still, shot, "step {step}");
            assert!(shot.chunks(4).any(|c| c[0] > 0), "something drawn");
        }
    }

    /// The probe is the picture on screen (here at half its size): as bright as the frame,
    /// following the brightness setting, and with trails when they're on.
    #[test]
    fn probe_shows_what_the_screen_shows() {
        let Ok(gpu) = Gpu::new(None) else { return };
        let code = "// @count 4000\nconst a = i / count * 6.2831853 + time;\ntarget.set(Math.cos(a) * 30, Math.sin(a) * 30, 0);\ncolor.setRGB(1, 0.5, 0.2);\n";
        let plain = crate::export::load(code, &Default::default()).unwrap();
        let trails =
            crate::export::load(&format!("// @trails 0.9\n{}", code), &Default::default()).unwrap();
        let (w, h) = (640, 400);
        let mut r = Renderer::new(gpu, plain, w, h).unwrap();
        r.settle();
        let cam = crate::camera::Camera::new(100.0, 0.0, w as f64 / h as f64);
        // Mean brightest channel, 0 to 255.
        let mean = |px: &[u8]| {
            px.chunks(4)
                .map(|c| c[0].max(c[1]).max(c[2]) as f64)
                .sum::<f64>()
                / (px.len() / 4) as f64
        };
        let mut time = 0.0;
        let mut frames = |r: &mut Renderer, gain: f32| {
            let mut shot = vec![];
            for _ in 0..20 {
                time += 1.0 / 30.0;
                let p = FrameParams {
                    time,
                    dt: 1.0 / 30.0,
                    step_hz: 60.0,
                    view_proj: cam.view_proj(),
                    gain,
                    k: 0.0,
                };
                shot = r.snapshot(&p).unwrap();
            }
            let (px, pw, ph) = r.probe().unwrap();
            assert_eq!((pw, ph), (320, 200));
            (mean(&shot), mean(&px))
        };
        let (screen, probe) = frames(&mut r, 1.0);
        assert!(screen > 1.0, "something drawn: {screen}");
        assert!(
            (probe - screen).abs() < screen * 0.15,
            "probe {probe} vs screen {screen}"
        );
        let (_, dim) = frames(&mut r, 0.5);
        assert!(
            (dim - probe * 0.5).abs() < probe * 0.15,
            "half the brightness, half as bright: {dim} vs {probe}"
        );
        assert!(r.set_export(trails));
        let (screen_t, probe_t) = frames(&mut r, 1.0);
        assert!(
            probe_t > probe * 1.3,
            "trails show in the probe: {probe_t} vs {probe}"
        );
        assert!(
            (probe_t - screen_t).abs() < screen_t * 0.15,
            "probe {probe_t} vs screen {screen_t}"
        );
    }

    #[test]
    fn steps_merge_when_exact() {
        let h = 1.0 / 60.0;
        assert_eq!(dispatches(4, h, Physics::Elastic, 0.0).0, 1);
        assert!((dispatches(4, h, Physics::Elastic, 0.0).1 - 4.0 * h).abs() < 1e-6);
        assert_eq!(dispatches(4, h, Physics::Elastic, 0.5).0, 2);
        assert_eq!(dispatches(2, h, Physics::Jostle, 0.0).0, 1);
        assert_eq!(dispatches(4, h, Physics::Flow, 0.0).0, 2);
        assert_eq!(dispatches(0, h, Physics::Elastic, 0.0).0, 0);
        // One long step is the same as the short ones it replaces.
        let one = spring_step(Physics::Elastic, 3.0, 0.1, 4.0 * h as f64);
        let s = spring_step(Physics::Elastic, 3.0, 0.1, h as f64);
        let (mut x, mut v) = (1.0f32, 0.3f32);
        for _ in 0..4 {
            (x, v) = (s[0] * x + s[1] * v, s[2] * x + s[3] * v);
        }
        assert!(
            (one[0] + one[1] * 0.3 - x).abs() < 1e-5 && (one[2] + one[3] * 0.3 - v).abs() < 1e-4
        );
    }

    /// One step of the matrix matches many tiny explicit steps of the same spring.
    #[test]
    fn spring_step_is_exact() {
        for (k, d) in [(2.0, 0.08), (40.0, 0.01), (0.0, 0.2), (5.0, 0.3)] {
            let m = spring_step(Physics::Elastic, k, d, 1.0 / 60.0);
            let c = -(1.0f64 - d).ln() * 60.0;
            let (mut x, mut v) = (1.0f64, 0.5f64);
            let n = 100_000;
            let h = 1.0 / 60.0 / n as f64;
            for _ in 0..n {
                let acc = -k * x - c * v;
                x += v * h;
                v += acc * h;
            }
            let (mx, mv) = (
                m[0] as f64 + m[1] as f64 * 0.5,
                m[2] as f64 + m[3] as f64 * 0.5,
            );
            assert!(
                (mx - x).abs() < 1e-4 && (mv - v).abs() < 1e-3,
                "k {} d {}: {} {} vs {} {}",
                k,
                d,
                mx,
                mv,
                x,
                v
            );
        }
        // Lerp never overshoots.
        let m = spring_step(Physics::Glide, 0.0, 0.0, 1.0 / 60.0);
        let (mut x, mut v) = (1.0f32, 0.0f32);
        for _ in 0..120 {
            (x, v) = (m[0] * x + m[1] * v, m[2] * x + m[3] * v);
            assert!(x >= -1e-4);
        }
        assert!(x.abs() < 0.01);
    }

    #[test]
    fn mirrored_outputs_crop_to_fill() {
        assert_eq!(cover((1920, 1080), (1920, 1080)), (1.0, 1.0));
        // A 16:10 screen mirroring a 16:9 scene shows its full height and 90% of its width.
        let (x, y) = cover((1920, 1080), (1920, 1200));
        assert!((x - 0.9).abs() < 1e-4 && y == 1.0);
        // An ultrawide shows the full width and 3/4 of the height.
        let (x, y) = cover((1920, 1080), (2560, 1080));
        assert!(x == 1.0 && (y - 0.75).abs() < 1e-4);
    }

    /// One frame drawn to targets of other shapes than the scene, each read back: the
    /// formation stays round and centred in all of them (OMASIM_TEST_OUT=dir saves them).
    /// Two frames of 2x2 dots: frame 0 red, green, blue, clear; frame 1 white, grey,
    /// yellow, black. Shows for 100 ms then 300 ms.
    fn two_frames(indexed: bool) -> crate::sheet::Sheet {
        use crate::sheet::{Pixels, Sheet};
        let f0 = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [0, 0, 0, 0],
        ];
        let f1 = [
            [255, 255, 255, 255],
            [128, 128, 128, 255],
            [255, 255, 0, 255],
            [0, 0, 0, 255],
        ];
        let pixels = if indexed {
            let pal = |f: &[[u8; 4]; 4]| {
                let mut p = [0u8; 1024];
                for (k, c) in f.iter().enumerate() {
                    p[k * 4..k * 4 + 4].copy_from_slice(c);
                }
                p
            };
            // Frame 1's indices run backwards, so a mix-up between frames shows.
            Pixels::Indexed {
                index: vec![0, 1, 2, 3, 3, 2, 1, 0],
                palettes: vec![pal(&f0), pal(&[f1[3], f1[2], f1[1], f1[0]])],
                palette_of: vec![0, 1],
            }
        } else {
            Pixels::Rgba(f0.iter().chain(f1.iter()).flatten().copied().collect())
        };
        Sheet {
            w: 2,
            h: 2,
            delays: vec![100, 300],
            pixels,
        }
    }

    #[test]
    fn image_formations_read_their_frames() {
        let Ok(gpu) = Gpu::new(None) else { return };
        // Dots 0-3 show the frame due now; dots 4-7 always frame 1; alpha sets the size.
        let text = "// @count 8\n// @frames test.frames.png\nconst k = i % 4;\nconst f = i < 4 ? frame() : 1;\nconst c = pixel(k % 2, Math.floor(k / 2), f);\ntarget.set(i, 0, 0);\ncolor.setRGB(c[0], c[1], c[2]);\nsize(c[3]);\n";
        let lin = |v: u8| v as f32 / 255.0;
        let f0 = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [0, 0, 0, 0],
        ];
        let f1 = [
            [255, 255, 255, 255],
            [128, 128, 128, 255],
            [255, 255, 0, 255],
            [0, 0, 0, 255],
        ];
        let check = |r: &Renderer, now: &[[u8; 4]; 4], what: &str| {
            let (colors, targets) = r.read_outputs();
            for i in 0..8 {
                let want = if i < 4 { now[i] } else { f1[i - 4] };
                let got = colors[i];
                for c in 0..3 {
                    assert!(
                        (got[c] - lin(want[c])).abs() < 2e-3,
                        "{}: dot {} {:?} want {:?}",
                        what,
                        i,
                        got,
                        want
                    );
                }
                assert!(
                    (targets[i][3] - want[3] as f32 / 255.0).abs() < 2e-3,
                    "{}: dot {} alpha",
                    what,
                    i
                );
            }
        };
        for indexed in [false, true] {
            let mut ex = crate::export::load(text, &Default::default()).unwrap();
            assert!(ex.compiled.uses_frames);
            ex.sheet = Some(std::sync::Arc::new(two_frames(indexed)));
            let mut r = Renderer::new(gpu.clone(), ex, 64, 64).unwrap();
            let cam = crate::camera::Camera::new(100.0, 0.0, 1.0);
            let img = r.offscreen(64, 64).unwrap();
            for (t, now) in [
                (0.05, &f0),
                (0.2, &f1),
                (0.399, &f1),
                (0.45, &f0),
                (40.1, &f1),
            ] {
                let p = FrameParams {
                    time: t,
                    dt: 1.0 / 30.0,
                    step_hz: 60.0,
                    view_proj: cam.view_proj(),
                    gain: 1.0,
                    k: 0.0,
                };
                r.frame_offscreen(&img, &p).unwrap();
                check(&r, now, &format!("indexed {} at {} s", indexed, t));
            }
            // Switching to the same formation without its frames file: every dot clear.
            let bare = crate::export::load(text, &Default::default()).unwrap();
            assert!(r.set_export(bare));
            let p = FrameParams {
                time: 0.05,
                dt: 1.0 / 30.0,
                step_hz: 60.0,
                view_proj: cam.view_proj(),
                gain: 1.0,
                k: 0.0,
            };
            r.frame_offscreen(&img, &p).unwrap();
            let (colors, targets) = r.read_outputs();
            assert!(
                colors
                    .iter()
                    .take(8)
                    .all(|c| c[0] == 0.0 && c[1] == 0.0 && c[2] == 0.0)
            );
            assert!(targets.iter().take(8).all(|t| t[3] == 0.0));
            // And back to frames: the new sheet is bound.
            let mut again = crate::export::load(text, &Default::default()).unwrap();
            again.sheet = Some(std::sync::Arc::new(two_frames(!indexed)));
            assert!(r.set_export(again));
            r.frame_offscreen(&img, &p).unwrap();
            check(&r, &f0, "after switching back");
        }
    }

    #[test]
    fn resolution_changes_the_particles_drawn_live() {
        let Ok(gpu) = Gpu::new(None) else { return };
        // Each particle's target is its own z: the frame's time. Only the particles in use
        // are given a target, so those with this frame's time are the ones drawn.
        let text = "// @name G\n// @count 400\ntarget.set(i % 20, Math.floor(i / 20), time);\n";
        let mut ex = crate::export::load(text, &Default::default()).unwrap();
        // Room for 100%: 200% grows it.
        ex.count = ex.at_resolution(100.0);
        assert_eq!(
            (ex.count, ex.count_at(200.0), ex.count_at(50.0)),
            (400, 1600, 100)
        );
        let mut r = Renderer::new(gpu, ex, 64, 64).unwrap();
        let img = r.offscreen(64, 64).unwrap();
        let cam = crate::camera::Camera::new(100.0, 0.0, 1.0);
        let used = |r: &mut Renderer, res: f64, time: f32| {
            r.set_active(r.export.count_at(res));
            let p = FrameParams {
                time,
                dt: 1.0 / 30.0,
                step_hz: 60.0,
                view_proj: cam.view_proj(),
                gain: 1.0,
                k: 0.0,
            };
            r.frame_offscreen(&img, &p).unwrap();
            r.read_outputs()
                .1
                .iter()
                .filter(|t| (t[2] - time).abs() < 1e-3)
                .count()
        };
        assert_eq!(used(&mut r, 100.0, 1.0), 400);
        assert_eq!(used(&mut r, 50.0, 2.0), 100);
        // Growing keeps every particle as it was.
        let (before, targets) = (r.read_positions(), r.read_outputs().1);
        r.set_active(r.export.count_at(200.0));
        assert_eq!(r.capacity, 1600);
        let (after, targets2) = (r.read_positions(), r.read_outputs().1);
        for k in 0..2 {
            assert_eq!(&before[k][..400], &after[k][..400]);
        }
        assert_eq!(&targets[..400], &targets2[..400]);
        assert_eq!(used(&mut r, 200.0, 3.0), 1600);
        assert_eq!(used(&mut r, 100.0, 4.0), 400);
        assert_eq!(r.capacity, 1600, "grown once, kept");
    }

    #[test]
    fn particles_keep_moving_after_a_resolution_change() {
        let Ok(gpu) = Gpu::new(None) else { return };
        // Soft springs (as Dipole Field's), targets running at 20 units a second, and
        // rows spaced by the count (as Ocean Grid's grid is), so a new count moves them.
        let text = "// @name M\n// @count 200\n// @physics elastic\n// @stiffness 5\n// @damping 0.14\ntarget.set(time * 20 + (i % 10), Math.floor(i / 10) * 200 / count, 0);\n";
        let mut ex = crate::export::load(text, &Default::default()).unwrap();
        ex.count = ex.at_resolution(200.0);
        let mut r = Renderer::new(gpu, ex, 64, 64).unwrap();
        let img = r.offscreen(64, 64).unwrap();
        let cam = crate::camera::Camera::new(100.0, 0.0, 1.0);
        let mut t = 0.0f32;
        // The particles' mean speed along x over a frame.
        let mut speed = |r: &mut Renderer| {
            let n = r.active as usize;
            let x = |r: &Renderer| {
                let p = r.read_positions();
                (0..n).map(|i| p[0][i][0].max(p[1][i][0])).sum::<f32>() / n as f32
            };
            let before = x(r);
            t += 1.0 / 30.0;
            let p = FrameParams {
                time: t,
                dt: 1.0 / 30.0,
                step_hz: 60.0,
                view_proj: cam.view_proj(),
                gain: 1.0,
                k: 0.0,
            };
            r.frame_offscreen(&img, &p).unwrap();
            (x(r) - before) * 30.0
        };
        // Settled, at 100%.
        r.set_active(r.export.count_at(100.0));
        let settled = (0..150).map(|_| speed(&mut r)).last().unwrap();
        // Down to 50% and on: the particles carry on at their speed, not from rest.
        r.set_active(r.export.count_at(50.0));
        let after: Vec<f32> = (0..10).map(|_| speed(&mut r)).collect();
        eprintln!("settled {:.1}, after {:?}", settled, after);
        // The first frame's mean jumps (the particles in use are different ones).
        assert!(
            after[1..].iter().all(|v| (v / settled - 1.0).abs() < 0.05),
            "settled {:.1}, after {:?}",
            settled,
            after
        );
        // And the rows are spaced for the new count at once (not flying over).
        let targets = r.read_outputs().1;
        let n = r.active as usize;
        let off = r
            .read_positions()
            .iter()
            .map(|p| {
                (0..n)
                    .map(|i| (p[i][1] - targets[i][1]).abs())
                    .fold(0.0f32, f32::max)
            })
            .fold(f32::MAX, f32::min);
        assert!(off < 0.05, "{}", off);
    }

    #[test]
    fn conduits_takes_new_paths_for_each_seed() {
        let Ok(gpu) = Gpu::new(None) else { return };
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../formations/conduits.formation.js");
        let targets = |seed: f64| {
            let mut ex = crate::export::load_file(&path, &Default::default()).unwrap();
            ex.count = 4000;
            ex.seed = seed;
            let mut r = Renderer::new(gpu.clone(), ex, 64, 64).unwrap();
            let img = r.offscreen(64, 64).unwrap();
            let cam = crate::camera::Camera::new(76.0, 38.0, 1.0);
            let p = FrameParams {
                time: 30.0,
                dt: 1.0 / 30.0,
                step_hz: 60.0,
                view_proj: cam.view_proj(),
                gain: 1.0,
                k: 0.0,
            };
            r.frame_offscreen(&img, &p).unwrap();
            let (colors, targets) = r.read_outputs();
            // How alike the pipes' hues are: 1 when all one hue, near 0 for the whole wheel.
            let (mut x, mut y, mut n) = (0.0f32, 0.0f32, 0.0f32);
            for (c, _) in colors.iter().zip(&targets).filter(|(c, t)| {
                t[3] > 0.0 && c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2]) > 0.05
            }) {
                let a = (3f32.sqrt() * (c[1] - c[2])).atan2(2.0 * c[0] - c[1] - c[2]);
                (x, y, n) = (x + a.cos(), y + a.sin(), n + 1.0);
            }
            (targets, (x * x + y * y).sqrt() / n.max(1.0))
        };
        let alike = |seed: f64| targets(seed).1;
        let targets = |seed: f64| targets(seed).0;
        // A rainbow, but one showing in twenty all one colour.
        let a: Vec<f32> = (0..200).map(|k| alike((k as f64 + 0.5) / 200.0)).collect();
        let single = a.iter().filter(|v| **v > 0.97).count();
        let rainbow = a.iter().filter(|v| **v < 0.5).count();
        eprintln!("single {} rainbow {} of 200", single, rainbow);
        assert!(
            (3..=20).contains(&single) && single + rainbow == 200,
            "single {} rainbow {}",
            single,
            rainbow
        );
        let (a, a2, b) = (targets(0.1), targets(0.1), targets(0.6));
        let differ = |x: &Vec<[f32; 4]>, y: &Vec<[f32; 4]>| {
            (0..4000)
                .filter(|&i| (0..3).any(|k| (x[i][k] - y[i][k]).abs() > 1e-3))
                .count()
        };
        assert_eq!(differ(&a, &a2), 0, "the same seed draws the same pipes");
        assert!(
            differ(&a, &b) > 3000,
            "another seed, other pipes: {}",
            differ(&a, &b)
        );
    }

    #[test]
    fn picture_jitter_is_as_strong_at_any_resolution() {
        let Ok(gpu) = Gpu::new(None) else { return };
        // A 400 x 300 picture (it holds 200%), turned face-on, shaken.
        let mut png = vec![];
        {
            let mut e = png::Encoder::new(&mut png, 400, 300);
            e.set_color(png::ColorType::Rgba);
            e.write_header()
                .unwrap()
                .write_image_data(&vec![200u8; 400 * 300 * 4])
                .unwrap();
        }
        let prep = crate::image::prepare(&png, "x", &crate::image::Options::default()).unwrap();
        let sheet = std::sync::Arc::new(crate::sheet::read(&prep.frames).unwrap());
        // The mean distance each dot's target moves, for a resolution and jitter.
        let shake_in = |text: &str,
                        sheet: Option<std::sync::Arc<crate::sheet::Sheet>>,
                        res: f64,
                        jitter: f64,
                        distance: f64|
         -> (f64, f64) {
            let targets = |j: f64| {
                let mut ex = crate::export::load(text, &Default::default()).unwrap();
                ex.count = ex.at_resolution(res);
                ex.sheet = sheet.clone();
                let n = ex.count;
                let mut r = Renderer::new(gpu.clone(), ex, 64, 64).unwrap();
                r.set_jitter(j, distance);
                let img = r.offscreen(64, 64).unwrap();
                let cam = crate::camera::Camera::new(100.0, 0.0, 1.0);
                let p = FrameParams {
                    time: 3.0,
                    dt: 1.0 / 30.0,
                    step_hz: 60.0,
                    view_proj: cam.view_proj(),
                    gain: 1.0,
                    k: 0.0,
                };
                r.frame_offscreen(&img, &p).unwrap();
                (r.read_outputs().1, n)
            };
            let ((still, n), (shaken, _)) = (targets(0.0), targets(jitter));
            let drawn: Vec<usize> = (0..n as usize).filter(|&i| still[i][3] > 0.0).collect();
            let d: f64 = drawn
                .iter()
                .map(|&i| {
                    (0..3)
                        .map(|k| ((shaken[i][k] - still[i][k]) as f64).powi(2))
                        .sum::<f64>()
                        .sqrt()
                })
                .sum::<f64>()
                / drawn.len() as f64;
            (d, still[drawn[0]][3] as f64)
        };
        let shake = |res: f64, jitter: f64| {
            shake_in(&prep.formation, Some(sheet.clone()), res, jitter, 50.0)
        };
        let spacing = (64.0f64 / 326.0).min(36.0 / 245.0);
        let unit = spacing * 2.0; // a dot at 100%
        let (low, low_dot) = shake(25.0, 10.0);
        let (usual, _) = shake(100.0, 10.0);
        let (high, high_dot) = shake(200.0, 10.0);
        let (two, _) = shake(100.0, 2.0);
        eprintln!(
            "jitter 10: {:.3} at 25%, {:.3} at 100%, {:.3} at 200%; 2 at 100%: {:.3}; a dot is {:.3}",
            low, usual, high, two, unit
        );
        // Each axis moves up to reach, so a dot moves about 0.96 x reach on average.
        let reach = |j: f64| j * 1.5 * unit;
        for (got, j) in [(low, 10.0), (usual, 10.0), (high, 10.0), (two, 2.0)] {
            assert!(
                (got / (0.96 * reach(j)) - 1.0).abs() < 0.12,
                "{} vs {}",
                got,
                0.96 * reach(j)
            );
        }
        assert!(
            low_dot > high_dot * 6.0,
            "25% draws much bigger dots than 200%"
        );
        // Any formation shakes the same on screen: twice as far from twice the distance.
        let (far, _) = shake_in(
            "// @name B\n// @count 500\ntarget.set(i % 20, Math.floor(i / 20), 0);\n",
            None,
            100.0,
            10.0,
            100.0,
        );
        assert!(
            (far / (2.0 * 0.96 * reach(10.0)) - 1.0).abs() < 0.12,
            "{}",
            far
        );
    }

    #[test]
    fn image_formations_sample_coarser_with_fewer_particles() {
        let Ok(gpu) = Gpu::new(None) else { return };
        use crate::sheet::{Pixels, Sheet};
        // 8 x 4 pixels, each its own colour: red = x * 30, green = y * 60.
        let (pw, ph) = (8u32, 4u32);
        let mut px = vec![];
        for y in 0..ph {
            for x in 0..pw {
                px.extend([(x * 30) as u8, (y * 60) as u8, 200, 255]);
            }
        }
        let sheet = std::sync::Arc::new(Sheet {
            w: pw,
            h: ph,
            delays: vec![0],
            pixels: Pixels::Rgba(px),
        });
        let text = crate::image::template(
            "T",
            "t.frames.png",
            pw,
            ph,
            crate::picture::Kind::Png,
            1,
            &crate::image::Options {
                layers: 1,
                ..Default::default()
            },
        );
        let lin = |v: u32| v as f32 / 255.0;
        let spacing = (64.0f32 / 8.0).min(36.0 / 4.0);
        // All 32 dots, then a quarter (every 2nd pixel each way), then 30 (a 7 x 4 grid,
        // two left over).
        for (count, gw, gh) in [(32u32, 8u32, 4u32), (8, 4, 2), (30, 7, 4)] {
            let mut ex = crate::export::load(&text, &Default::default()).unwrap();
            ex.count = count;
            ex.sheet = Some(sheet.clone());
            let mut r = Renderer::new(gpu.clone(), ex, 64, 64).unwrap();
            let cam = crate::camera::Camera::new(100.0, 0.0, 1.0);
            let img = r.offscreen(64, 64).unwrap();
            // Face-on for the first 6 s of each turn.
            let p = FrameParams {
                time: 3.0,
                dt: 1.0 / 30.0,
                step_hz: 60.0,
                view_proj: cam.view_proj(),
                gain: 1.0,
                k: 0.0,
            };
            r.frame_offscreen(&img, &p).unwrap();
            let (colors, targets) = r.read_outputs();
            let (sx, sy) = (
                spacing * pw as f32 / gw as f32,
                spacing * ph as f32 / gh as f32,
            );
            for i in 0..count {
                let t = targets[i as usize];
                if i >= gw * gh {
                    assert_eq!(t[3], 0.0, "{}: left-over dot {} is drawn", count, i);
                    continue;
                }
                let (x, y) = (i % gw, i / gw);
                // Its colour: the average of the pixels a quarter and three quarters across
                // its cell of the picture, each way (either neighbour when one falls exactly
                // on the edge between two: the GPU's division isn't exact).
                let avgs = |n: u32, full: u32, grid: u32, step: u32| -> Vec<f32> {
                    let at = |q: f32| {
                        let v = (n as f32 + q) * full as f32 / grid as f32;
                        let mut c = vec![v.floor() as u32];
                        if v.fract() == 0.0 && v > 0.0 {
                            c.push(v as u32 - 1);
                        }
                        c
                    };
                    let mut out = vec![];
                    for a in at(0.25) {
                        for b in at(0.75) {
                            out.push((lin(a * step) + lin(b * step)) / 2.0);
                        }
                    }
                    out
                };
                let c = colors[i as usize];
                let (wr, wg) = (avgs(x, pw, gw, 30), avgs(y, ph, gh, 60));
                let ok = wr.iter().any(|v| (c[0] - v).abs() < 2e-3)
                    && wg.iter().any(|v| (c[1] - v).abs() < 2e-3);
                assert!(ok, "{}: dot {} {:?} want {:?} {:?}", count, i, c, wr, wg);
                let want_x = (x as f32 - (gw - 1) as f32 / 2.0) * sx;
                let want_y = ((gh - 1) as f32 / 2.0 - y as f32) * sy;
                assert!(
                    (t[0] - want_x).abs() < 1e-3 && (t[1] - want_y).abs() < 1e-3,
                    "{}: dot {} at {:?}",
                    count,
                    i,
                    t
                );
                assert!(
                    (t[3] - sx.max(sy) / 0.3).abs() < 1e-3,
                    "{}: dot {} size {}",
                    count,
                    i,
                    t[3]
                );
            }
        }
    }

    #[test]
    fn formations_switch_without_waiting_for_their_shader() {
        let Ok(gpu) = Gpu::new(None) else { return };
        let load = |n: u32, k: u32| {
            let code = format!("// @count {}\ntarget.set(i % {}, 0, 0);\n", n, k);
            crate::export::load(&code, &Default::default()).unwrap()
        };
        let mut r = Renderer::new(gpu, load(1000, 10), 64, 64).unwrap();
        let img = r.offscreen(64, 64).unwrap();
        let cam = crate::camera::Camera::new(100.0, 0.0, 1.0);
        let p = FrameParams { time: 1.0, dt: 1.0 / 30.0, step_hz: 60.0, view_proj: cam.view_proj(), gain: 1.0, k: 0.0 };
        // A switch overtaken by a later one is dropped (its pipeline destroyed once made);
        // frames go on being drawn with the old formation meanwhile.
        let _ = r.switch_export(1, &load(1000, 20));
        let mut done = None;
        for _ in 0..2000 {
            r.frame_offscreen(&img, &p).unwrap();
            if let Switch::Done(ok) = r.switch_export(2, &load(1200, 30)) {
                done = Some(ok);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(done, Some(true));
        assert_eq!(r.export.count, 1200);
        // A renderer dropped mid-compile waits for it.
        let _ = r.switch_export(3, &load(900, 40));
        drop(r);
    }

    #[test]
    fn particle_room_is_given_back_after_a_big_formation() {
        let Ok(gpu) = Gpu::new(None) else { return };
        let code = |n: u32| {
            format!(
                "// @count {}\ntarget.set(i % 100, Math.floor(i / 100) % 100, 0);\n",
                n
            )
        };
        let load = |n: u32| crate::export::load(&code(n), &Default::default()).unwrap();
        let mut r = Renderer::new(gpu, load(1000), 64, 64).unwrap();
        let img = r.offscreen(64, 64).unwrap();
        let cam = crate::camera::Camera::new(100.0, 0.0, 1.0);
        let p = FrameParams {
            time: 1.0,
            dt: 1.0 / 30.0,
            step_hz: 60.0,
            view_proj: cam.view_proj(),
            gain: 1.0,
            k: 0.0,
        };
        // Small differences keep the room (no reallocation going between formations).
        assert!(r.set_export(load(1500)));
        r.set_active(1500);
        assert!(r.set_export(load(1000)));
        assert_eq!(r.capacity, 1500);
        // A big one grows it, and the next small one gives it back, keeping its particles.
        assert!(r.set_export(load(150_000)));
        r.set_active(150_000);
        r.frame_offscreen(&img, &p).unwrap();
        let before = r.read_positions();
        assert!(r.set_export(load(1000)));
        assert_eq!((r.capacity, r.active), (1000, 1000));
        let after = r.read_positions();
        for k in 0..2 {
            assert_eq!(&before[k][..1000], &after[k][..]);
        }
        r.set_active(1000);
        r.frame_offscreen(&img, &p).unwrap();
        r.wait();
        assert_eq!(r.read_outputs().1.len(), 1000);
    }

    #[test]
    fn trails_frames_come_and_go_with_trails() {
        let Ok(gpu) = Gpu::new(None) else { return };
        let code = "// @count 200\nconst a = i / count * 6.2831853 + time * 4;\ntarget.set(Math.cos(a) * 30, Math.sin(a) * 30, 0);\ncolor.setRGB(1, 1, 1);\n";
        let plain = crate::export::load(code, &Default::default()).unwrap();
        let trails =
            crate::export::load(&format!("// @trails 0.9\n{}", code), &Default::default()).unwrap();
        let (w, h) = (320, 200);
        let mut r = Renderer::new(gpu, plain.clone(), w, h).unwrap();
        r.settle();
        let cam = crate::camera::Camera::new(100.0, 0.0, w as f64 / h as f64);
        let history = |r: &Renderer| r.targets.as_ref().unwrap().history[1].extent;
        let mut time = 0.0;
        // Lit pixels after a second of frames.
        let mut lit = |r: &mut Renderer| {
            let mut out = vec![];
            for _ in 0..30 {
                time += 1.0 / 30.0;
                let p = FrameParams {
                    time,
                    dt: 1.0 / 30.0,
                    step_hz: 60.0,
                    view_proj: cam.view_proj(),
                    gain: 1.0,
                    k: 0.0,
                };
                out = r.snapshot(&p).unwrap();
            }
            out.chunks(4)
                .filter(|px| px[..3].iter().any(|&c| c > 40))
                .count()
        };
        assert_eq!(history(&r), (1, 1), "no trails, no full-size trails frames");
        let without = lit(&mut r);
        assert!(r.set_export(trails));
        assert_eq!(history(&r), (w, h));
        let with = lit(&mut r);
        assert!(
            with > without * 3 / 2,
            "trails drawn after switching to them: {} vs {}",
            with,
            without
        );
        assert!(r.set_export(plain));
        assert_eq!(history(&r), (1, 1));
        let again = lit(&mut r);
        assert!(
            again < with * 2 / 3,
            "and gone after switching back: {} vs {}",
            again,
            with
        );
        // Resizing keeps to the formation's needs.
        r.resize(160, 100);
        assert_eq!(history(&r), (1, 1));
    }

    #[test]
    fn draws_one_frame_to_other_shapes() {
        let Ok(gpu) = Gpu::new(None) else { return };
        let text = "// @count 4000\nconst a = i / count * 6.2831853;\ntarget.set(Math.cos(a) * 30, Math.sin(a) * 30, 0);\ncolor.setRGB(1, 1, 1);\n";
        let ex = crate::export::load(text, &Default::default()).unwrap();
        let mut r = Renderer::new(gpu, ex, 960, 600).unwrap();
        r.settle();
        let cam = crate::camera::Camera::new(100.0, 0.0, 960.0 / 600.0);
        let p = FrameParams {
            time: 0.0,
            dt: 1.0 / 30.0,
            step_hz: 60.0,
            view_proj: cam.view_proj(),
            gain: 1.0,
            k: 0.0,
        };
        // One target kept alive for all of them: the GPU is still drawing to it after
        // each call returns.
        let warm = r.offscreen(960, 600).unwrap();
        for _ in 0..30 {
            r.frame_offscreen(&warm, &p).unwrap();
        }
        for (w, h) in [(1280, 400), (400, 640), (960, 600)] {
            let img = r.offscreen(w, h).unwrap();
            r.frame_offscreen(&img, &FrameParams { dt: 0.0, ..p })
                .unwrap();
            r.wait();
            let buf = Buffer::readback(
                &r.gpu,
                (w * h * 4) as u64,
                vk::BufferUsageFlags::TRANSFER_DST,
            )
            .unwrap();
            let d = &r.gpu.device;
            r.gpu
                .one_time(|cmd| unsafe {
                    let region = vk::BufferImageCopy::default()
                        .image_subresource(vk::ImageSubresourceLayers {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            mip_level: 0,
                            base_array_layer: 0,
                            layer_count: 1,
                        })
                        .image_extent(vk::Extent3D {
                            width: w,
                            height: h,
                            depth: 1,
                        });
                    d.cmd_copy_image_to_buffer(
                        cmd,
                        img.image,
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        buf.buf,
                        &[region],
                    );
                })
                .unwrap();
            let px: Vec<u8> = buf
                .read()
                .chunks(4)
                .flat_map(|c| [c[2], c[1], c[0], 255])
                .collect();
            // The ring's lit extent, across and down: equal (round), and centred.
            let lit = |x: u32, y: u32| px[((y * w + x) * 4) as usize] > 60;
            let xs: Vec<u32> = (0..w).filter(|&x| (0..h).any(|y| lit(x, y))).collect();
            let ys: Vec<u32> = (0..h).filter(|&y| (0..w).any(|x| lit(x, y))).collect();
            let (ww, hh) = (xs.last().unwrap() - xs[0], ys.last().unwrap() - ys[0]);
            assert!(
                (ww as f64 / hh as f64 - 1.0).abs() < 0.08,
                "{}x{}: ring {}x{}",
                w,
                h,
                ww,
                hh
            );
            assert!(
                ((xs[0] + xs.last().unwrap()) as i64 - w as i64).abs() <= 4,
                "{}x{} not centred across",
                w,
                h
            );
            assert!(
                ((ys[0] + ys.last().unwrap()) as i64 - h as i64).abs() <= 4,
                "{}x{} not centred down",
                w,
                h
            );
            if let Some(dir) = std::env::var_os("OMASIM_TEST_OUT") {
                let f = std::fs::File::create(
                    std::path::Path::new(&dir).join(format!("crop-{}x{}.png", w, h)),
                )
                .unwrap();
                let mut e = png::Encoder::new(f, w, h);
                e.set_color(png::ColorType::Rgba);
                e.set_depth(png::BitDepth::Eight);
                e.write_header().unwrap().write_image_data(&px).unwrap();
            }
        }
    }

    #[test]
    fn steady_steps_per_frame() {
        // 15 fps on a 59.95 Hz display: every frame is 4 refreshes and takes 4 steps, for
        // ten minutes, with no extra step creeping in.
        let hz = 59.95;
        let rate = physics_rate(hz);
        let dt = (4.0 / hz) as f32;
        let mut debt = 0.0;
        for _ in 0..(15 * 600) {
            assert_eq!(physics_steps(&mut debt, dt, rate), 4);
        }
        // 120 Hz at 120 fps: alternate frames step, one step per 1/60 s.
        assert_eq!(physics_rate(120.0), 60.0);
        let mut debt = 0.0;
        let n: u32 = (0..120)
            .map(|_| physics_steps(&mut debt, 1.0 / 120.0, 60.0))
            .sum();
        assert_eq!(n, 60);
        // 144 Hz keeps 60 steps a second.
        assert_eq!(physics_rate(144.0), 60.0);
        let mut debt = 0.0;
        let n: u32 = (0..144)
            .map(|_| physics_steps(&mut debt, 1.0 / 144.0, 60.0))
            .sum();
        assert!((59..=61).contains(&n), "{}", n);
    }
}
