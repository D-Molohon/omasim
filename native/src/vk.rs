//! A minimal Vulkan context: one device and queue, buffers and images with their memory,
//! and Wayland swapchains. Talking to Vulkan directly (through ash) rather than through a
//! portable layer keeps a frame's CPU cost to the few commands it records: there's no
//! per-frame resource tracking or validation, which cost more than the drawing itself.

use ash::{khr, vk};
use std::ffi::{CString, c_void};
use std::rc::Rc;

/// VK_EXT_present_timing, which ash 0.38 predates: only what presenting at a time needs
/// (no timing queries). Layouts and values from vulkan_core.h 1.4.
pub mod present_timing {
    use ash::vk;
    use std::ffi::{CStr, c_void};

    pub const NAME: &CStr = c"VK_EXT_present_timing";
    /// The extensions it requires.
    pub const DEPS: [&CStr; 2] = [c"VK_KHR_present_id2", c"VK_KHR_calibrated_timestamps"];
    pub const CREATE_BIT: vk::SwapchainCreateFlagsKHR = vk::SwapchainCreateFlagsKHR::from_raw(0x200);
    const FEATURES: i32 = 1000208000;
    const TIME_DOMAIN_PROPERTIES: i32 = 1000208002;
    const TIMINGS_INFO: i32 = 1000208003;
    const TIMING_INFO: i32 = 1000208004;
    const CLOCK_MONOTONIC: i32 = 1;
    const PRESENT_STAGE_LOCAL: i32 = 1000208000;
    const CALIBRATED_INFO: i32 = 1000208009;
    /// VK_PRESENT_STAGE_IMAGE_FIRST_PIXEL_OUT_BIT_EXT.
    const FIRST_PIXEL_OUT: u32 = 4;

    #[repr(C)]
    pub struct Features {
        s_type: vk::StructureType,
        pub p_next: *mut c_void,
        pub present_timing: vk::Bool32,
        pub present_at_absolute_time: vk::Bool32,
        pub present_at_relative_time: vk::Bool32,
    }
    impl Default for Features {
        fn default() -> Self {
            Features {
                s_type: vk::StructureType::from_raw(FEATURES),
                p_next: std::ptr::null_mut(),
                present_timing: vk::FALSE,
                present_at_absolute_time: vk::FALSE,
                present_at_relative_time: vk::FALSE,
            }
        }
    }

    #[repr(C)]
    struct TimeDomainProperties {
        s_type: vk::StructureType,
        p_next: *mut c_void,
        time_domain_count: u32,
        p_time_domains: *mut i32,
        p_time_domain_ids: *mut u64,
    }

    #[repr(C)]
    pub struct TimingInfo {
        s_type: vk::StructureType,
        p_next: *const c_void,
        flags: u32,
        target_time: u64,
        time_domain_id: u64,
        present_stage_queries: u32,
        target_time_domain_present_stage: u32,
    }
    impl TimingInfo {
        /// Shown no earlier than `at` in the domain (0: no constraint).
        pub fn at(at: u64, domain: u64) -> Self {
            TimingInfo {
                s_type: vk::StructureType::from_raw(TIMING_INFO),
                p_next: std::ptr::null(),
                flags: 0,
                target_time: at,
                time_domain_id: domain,
                present_stage_queries: 0,
                target_time_domain_present_stage: FIRST_PIXEL_OUT,
            }
        }
    }

    #[repr(C)]
    pub struct TimingsInfo {
        s_type: vk::StructureType,
        p_next: *const c_void,
        swapchain_count: u32,
        p_timing_infos: *const TimingInfo,
    }
    impl TimingsInfo {
        pub fn new(infos: &[TimingInfo]) -> Self {
            TimingsInfo {
                s_type: vk::StructureType::from_raw(TIMINGS_INFO),
                p_next: std::ptr::null(),
                swapchain_count: infos.len() as u32,
                p_timing_infos: infos.as_ptr(),
            }
        }
    }

    pub type GetTimeDomainProperties = unsafe extern "system" fn(
        vk::Device,
        vk::SwapchainKHR,
        *mut c_void,
        *mut u64,
    ) -> vk::Result;

    /// The swapchain's time domain for present times, converted from CLOCK_MONOTONIC (the
    /// presentation clock), if it has one.
    pub fn domain(f: Fns, device: vk::Device, sc: vk::SwapchainKHR) -> Option<Domain> {
        let mut props = TimeDomainProperties {
            s_type: vk::StructureType::from_raw(TIME_DOMAIN_PROPERTIES),
            p_next: std::ptr::null_mut(),
            time_domain_count: 0,
            p_time_domains: std::ptr::null_mut(),
            p_time_domain_ids: std::ptr::null_mut(),
        };
        let mut counter = 0u64;
        // SAFETY: the count query takes null arrays; the second call gets arrays of that count.
        unsafe {
            if f.domains(device, sc, &mut props as *mut _ as *mut c_void, &mut counter) != vk::Result::SUCCESS {
                return None;
            }
            let n = props.time_domain_count as usize;
            let (mut domains, mut ids) = (vec![0i32; n], vec![0u64; n]);
            props.p_time_domains = domains.as_mut_ptr();
            props.p_time_domain_ids = ids.as_mut_ptr();
            let r = f.domains(device, sc, &mut props as *mut _ as *mut c_void, &mut counter);
            if r != vk::Result::SUCCESS && r != vk::Result::INCOMPLETE {
                return None;
            }
            let n = (props.time_domain_count as usize).min(n);
            if let Some(k) = domains[..n].iter().position(|&d| d == CLOCK_MONOTONIC) {
                return Some(Domain { id: ids[k], offset: 0 });
            }
            // Mesa's Wayland swapchains have only their own clock: read it together with
            // CLOCK_MONOTONIC to convert.
            let k = domains[..n].iter().position(|&d| d == PRESENT_STAGE_LOCAL)?;
            let link = SwapchainCalibratedTimestampInfo {
                s_type: vk::StructureType::from_raw(CALIBRATED_INFO),
                p_next: std::ptr::null(),
                swapchain: sc,
                present_stage: FIRST_PIXEL_OUT,
                time_domain_id: ids[k],
            };
            let infos = [
                vk::CalibratedTimestampInfoKHR::default().time_domain(vk::TimeDomainKHR::CLOCK_MONOTONIC),
                vk::CalibratedTimestampInfoKHR {
                    p_next: &link as *const _ as *const c_void,
                    time_domain: vk::TimeDomainKHR::from_raw(PRESENT_STAGE_LOCAL),
                    ..Default::default()
                },
            ];
            let (mut t, mut dev) = ([0u64; 2], 0u64);
            if (f.calibrated)(device, 2, infos.as_ptr(), t.as_mut_ptr(), &mut dev) != vk::Result::SUCCESS {
                return None;
            }
            Some(Domain { id: ids[k], offset: t[1] as i64 - t[0] as i64 })
        }
    }

    /// A swapchain's time domain for present times, and how far its clock is ahead of
    /// CLOCK_MONOTONIC (ns).
    #[derive(Clone, Copy, Debug)]
    pub struct Domain {
        pub id: u64,
        pub offset: i64,
    }
    impl Domain {
        /// A CLOCK_MONOTONIC time in this domain.
        pub fn time(&self, monotonic: u64) -> u64 {
            (monotonic as i64 + self.offset).max(1) as u64
        }
    }

    #[repr(C)]
    struct SwapchainCalibratedTimestampInfo {
        s_type: vk::StructureType,
        p_next: *const c_void,
        swapchain: vk::SwapchainKHR,
        present_stage: u32,
        time_domain_id: u64,
    }

    pub type GetCalibratedTimestamps = unsafe extern "system" fn(
        vk::Device,
        u32,
        *const vk::CalibratedTimestampInfoKHR<'static>,
        *mut u64,
        *mut u64,
    ) -> vk::Result;

    /// The extension's functions this needs, and vkGetCalibratedTimestampsKHR.
    #[derive(Clone, Copy)]
    pub struct Fns {
        pub domains: GetTimeDomainProperties,
        pub calibrated: GetCalibratedTimestamps,
    }
    impl Fns {
        unsafe fn domains(&self, d: vk::Device, sc: vk::SwapchainKHR, p: *mut c_void, c: *mut u64) -> vk::Result {
            unsafe { (self.domains)(d, sc, p, c) }
        }
    }
}

pub type Result<T> = std::result::Result<T, String>;

/// Ids that stay unique for the process's lifetime (Vulkan handles get reused).
pub fn next_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// What to do when no GPU can be used: almost always a missing Vulkan driver.
pub const DRIVER_HINT: &str =
    "install your GPU's Vulkan driver: vulkan-radeon for AMD, vulkan-intel for Intel, nvidia-utils for NVIDIA";

fn err(what: &str) -> impl Fn(vk::Result) -> String + '_ {
    move |e| format!("{}: {}", what, e)
}

/// A GPU Omasim can draw with, as `omasim gpu` and the panel list it.
#[derive(Clone, Debug, PartialEq)]
pub struct GpuInfo {
    /// What `gpu = "..."` names it by, the same from one start to the next: its PCI
    /// address ("0000:01:00.0", as /dev/dri/by-path has it) where the driver gives one,
    /// else its vendor and device ("10de:2c02").
    pub id: String,
    pub name: String,
    /// "integrated", "discrete", "virtual" or "other".
    pub kind: &'static str,
    /// Vendor and device ("10de:2c02"): `gpu` takes this too.
    pub model: String,
    /// A monitor is plugged into it.
    pub displays: bool,
}

/// The `gpu` setting's value for "pick one".
pub const AUTO: &str = "auto";

/// Which of `gpus` to draw with for the `gpu` setting: the one it names (by id or by
/// vendor:device), else, and for "auto", the one the monitors are plugged into, because a
/// frame drawn on one GPU and shown by another is copied between them every frame, and
/// on some pairs (an Intel iGPU drawing for an NVIDIA card's screens) it arrives black.
/// Among those, or without knowing where the monitors are, an integrated GPU first: it
/// draws a wallpaper for a fraction of a discrete one's power.
pub fn choose(gpus: &[GpuInfo], choice: &str) -> Option<usize> {
    if choice != AUTO
        && let Some(i) = gpus.iter().position(|g| g.id == choice || g.model == choice)
    {
        return Some(i);
    }
    let rank = |g: &GpuInfo| {
        let kind = match g.kind {
            "integrated" => 3,
            "discrete" => 2,
            "virtual" => 1,
            _ => 0,
        };
        (g.displays as i32, kind)
    };
    // The first of the best, in the driver's order.
    (0..gpus.len()).fold(None, |best: Option<usize>, i| match best {
        Some(b) if rank(&gpus[b]) >= rank(&gpus[i]) => Some(b),
        _ => Some(i),
    })
}

/// The PCI addresses of GPUs with a monitor plugged in, from /sys/class/drm: each
/// connector ("card1-DP-2") has a status, and its card a PCI device.
fn gpus_with_displays() -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    let Ok(dir) = std::fs::read_dir("/sys/class/drm") else {
        return out;
    };
    for e in dir.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some((card, _connector)) = name.split_once('-') else {
            continue;
        };
        if !card.starts_with("card") {
            continue;
        }
        let connected = std::fs::read_to_string(e.path().join("status"))
            .is_ok_and(|s| s.trim() == "connected");
        if !connected {
            continue;
        }
        if let Some(pci) = std::fs::canonicalize(format!("/sys/class/drm/{}/device", card))
            .ok()
            .and_then(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()))
        {
            out.insert(pci);
        }
    }
    out
}

/// Every GPU that can run Omasim, without opening one (`omasim gpu` with no daemon to ask).
/// Whether each can present to the desktop isn't checked: that needs its Wayland display.
pub fn list() -> Result<Vec<GpuInfo>> {
    unsafe {
        let entry = ash::Entry::load().map_err(|e| format!("can't load Vulkan: {} ({})", e, DRIVER_HINT))?;
        let app = vk::ApplicationInfo::default()
            .application_name(c"omasim")
            .api_version(vk::API_VERSION_1_3);
        let instance = entry
            .create_instance(&vk::InstanceCreateInfo::default().application_info(&app), None)
            .map_err(|e| format!("vkCreateInstance: {} ({})", e, DRIVER_HINT))?;
        let found = candidates(&instance, None, None);
        instance.destroy_instance(None);
        Ok(found?.into_iter().map(|(g, _, _)| g).collect())
    }
}

/// Every device that can run Omasim (Vulkan 1.3, a graphics and compute queue that can
/// present to `display` when there is one), in the driver's order, with that queue.
unsafe fn candidates(
    instance: &ash::Instance,
    display: Option<*mut c_void>,
    wayland_i: Option<&khr::wayland_surface::Instance>,
) -> Result<Vec<(GpuInfo, vk::PhysicalDevice, u32)>> {
    let shown = gpus_with_displays();
    let mut out = vec![];
    unsafe {
        for pdev in instance
            .enumerate_physical_devices()
            .map_err(err("vkEnumeratePhysicalDevices"))?
        {
            let props = instance.get_physical_device_properties(pdev);
            if props.api_version < vk::API_VERSION_1_3 {
                continue;
            }
            let fams = instance.get_physical_device_queue_family_properties(pdev);
            let Some(q) = fams.iter().enumerate().position(|(i, f)| {
                f.queue_flags
                    .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
                    && match (display, wayland_i) {
                        (Some(d), Some(w)) => w.get_physical_device_wayland_presentation_support(
                            pdev,
                            i as u32,
                            &mut *(d as *mut vk::wl_display),
                        ),
                        _ => true,
                    }
            }) else {
                continue;
            };
            let model = format!("{:04x}:{:04x}", props.vendor_id, props.device_id);
            let has_pci = instance
                .enumerate_device_extension_properties(pdev)
                .unwrap_or_default()
                .iter()
                .any(|e| e.extension_name_as_c_str() == Ok(ash::ext::pci_bus_info::NAME));
            let pci = has_pci.then(|| {
                let mut bus = vk::PhysicalDevicePCIBusInfoPropertiesEXT::default();
                let mut p2 = vk::PhysicalDeviceProperties2::default().push_next(&mut bus);
                instance.get_physical_device_properties2(pdev, &mut p2);
                format!(
                    "{:04x}:{:02x}:{:02x}.{:x}",
                    bus.pci_domain, bus.pci_bus, bus.pci_device, bus.pci_function
                )
            });
            let info = GpuInfo {
                displays: pci.as_ref().is_some_and(|p| shown.contains(p)),
                id: pci.unwrap_or_else(|| model.clone()),
                name: props
                    .device_name_as_c_str()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| model.clone()),
                kind: match props.device_type {
                    vk::PhysicalDeviceType::INTEGRATED_GPU => "integrated",
                    vk::PhysicalDeviceType::DISCRETE_GPU => "discrete",
                    vk::PhysicalDeviceType::VIRTUAL_GPU => "virtual",
                    _ => "other",
                },
                model,
            };
            out.push((info, pdev, q as u32));
        }
    }
    Ok(out)
}

/// How long one wait for the GPU may take before the formation drawing is taken out of
/// the rotation, and before the GPU counts as stuck.
pub const SLOW_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
pub const STUCK_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Waits that took over `SLOW_WAIT` (read and cleared by the daemon before each frame).
pub static SLOW: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// What the daemon does when the GPU is stuck. Work in flight can't be abandoned safely
/// (its buffers can't be freed while the GPU may still use them), so the daemon records
/// what it was drawing and ends; the kernel frees the GPU work and the service restarts.
/// Called with whether the formation being drawn is to blame: yes when the GPU stayed
/// stuck, or was lost after a slow wait; no when it was lost at once (a reset something
/// else caused).
pub static ON_STUCK: std::sync::OnceLock<Box<dyn Fn(bool) + Send + Sync>> = std::sync::OnceLock::new();

/// Waits for a fence, a second at a time: never forever on a GPU that has stopped.
pub fn wait_fence(d: &ash::Device, fence: vk::Fence) {
    let start = std::time::Instant::now();
    loop {
        match unsafe { d.wait_for_fences(&[fence], true, 1_000_000_000) } {
            Err(vk::Result::TIMEOUT) if start.elapsed() < STUCK_WAIT => {}
            // Stuck, or the driver gave up on the GPU (a hang on Intel and AMD ends in a
            // lost device, which nothing can draw with again).
            Err(vk::Result::TIMEOUT) | Err(vk::Result::ERROR_DEVICE_LOST) => {
                if let Some(f) = ON_STUCK.get() {
                    f(start.elapsed() >= SLOW_WAIT);
                }
                if start.elapsed() >= STUCK_WAIT {
                    break;
                }
            }
            _ => break,
        }
    }
    if start.elapsed() >= SLOW_WAIT {
        SLOW.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Runs `f` (a wait with no time limit of its own, like vkDeviceWaitIdle) with a watchdog:
/// if it hasn't returned in `STUCK_WAIT`, the GPU counts as stuck (`ON_STUCK`).
pub fn watched<T>(f: impl FnOnce() -> T) -> T {
    let (done, wait) = std::sync::mpsc::channel::<()>();
    let _ = std::thread::Builder::new().name("omasim-gpu-watch".into()).spawn(move || {
        if wait.recv_timeout(STUCK_WAIT) == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            && let Some(f) = ON_STUCK.get()
        {
            f(true);
        }
    });
    let r = f();
    let _ = done.send(());
    r
}

pub struct Gpu {
    _entry: ash::Entry,
    pub instance: ash::Instance,
    pub pdev: vk::PhysicalDevice,
    pub device: ash::Device,
    pub queue: vk::Queue,
    mem: vk::PhysicalDeviceMemoryProperties,
    /// The HDR format for the scene and bloom: 11/11/10-bit floats halve the memory
    /// traffic of RGBA16F, which matters most on an integrated GPU.
    pub hdr: vk::Format,
    pub surface_i: Option<khr::surface::Instance>,
    wayland_i: Option<khr::wayland_surface::Instance>,
    pub swapchain_d: Option<khr::swapchain::Device>,
    pub pool: vk::CommandPool,
    /// The largest storage buffer a shader may read (an image formation's frames must fit).
    pub max_storage: u64,
    /// The most workgroups one dispatch may have along x: the particles' passes run 64 a
    /// group in one row, so at most 64 times this many (only Uncapped reaches it).
    pub max_groups: u64,
    /// Nanoseconds per GPU timestamp tick (for `omasim bench`'s pass timings).
    pub ts_period: f64,
    /// VK_EXT_present_timing is on: presents can say the earliest time to show them.
    pub present_timing: Option<present_timing::Fns>,
    /// The device this is, and every one that could have been chosen.
    pub info: GpuInfo,
    pub all: Vec<GpuInfo>,
}

impl Gpu {
    /// With a Wayland display, the device must be able to present to it; without one
    /// (screenshots, benchmarks) any device will do.
    pub fn new(display: Option<*mut c_void>) -> Result<Rc<Gpu>> {
        Gpu::with_choice(display, AUTO)
    }

    /// The device the `gpu` setting names (see `choose`); one that isn't there any more
    /// (unplugged, its driver gone) falls back to "auto", with a warning.
    pub fn with_choice(display: Option<*mut c_void>, choice: &str) -> Result<Rc<Gpu>> {
        unsafe {
            let entry = ash::Entry::load().map_err(|e| format!("can't load Vulkan: {} ({})", e, DRIVER_HINT))?;
            let app = vk::ApplicationInfo::default()
                .application_name(c"omasim")
                .api_version(vk::API_VERSION_1_3);
            let mut exts: Vec<*const i8> = vec![];
            if display.is_some() {
                exts.push(khr::surface::NAME.as_ptr());
                exts.push(khr::wayland_surface::NAME.as_ptr());
            }
            let instance = entry
                .create_instance(
                    &vk::InstanceCreateInfo::default()
                        .application_info(&app)
                        .enabled_extension_names(&exts),
                    None,
                )
                .map_err(|e| format!("vkCreateInstance: {} ({})", e, DRIVER_HINT))?;
            let surface_i = display.map(|_| khr::surface::Instance::new(&entry, &instance));
            let wayland_i = display.map(|_| khr::wayland_surface::Instance::new(&entry, &instance));

            let found = candidates(&instance, display, wayland_i.as_ref())?;
            let all: Vec<GpuInfo> = found.iter().map(|(g, _, _)| g.clone()).collect();
            if choice != AUTO && !all.iter().any(|g| g.id == choice || g.model == choice) {
                eprintln!("omasim: no GPU {} here; choosing one automatically", choice);
            }
            let k = choose(&all, choice).ok_or_else(|| format!("no Vulkan 1.3 GPU that can draw to this display ({})", DRIVER_HINT))?;
            let (info, pdev, qfam) = found[k].clone();

            let mut f13 = vk::PhysicalDeviceVulkan13Features::default()
                .dynamic_rendering(true)
                .synchronization2(true);
            let prio = [1.0f32];
            let qci = [vk::DeviceQueueCreateInfo::default()
                .queue_family_index(qfam)
                .queue_priorities(&prio)];
            // Present timing (frames held for the refresh they're meant for), if the driver
            // has it: Mesa carries the time to the compositor as a commit timestamp.
            let available = instance.enumerate_device_extension_properties(pdev).unwrap_or_default();
            let has = |n: &std::ffi::CStr| available.iter().any(|e| e.extension_name_as_c_str() == Ok(n));
            let mut timing_features = present_timing::Features::default();
            let timing = display.is_some()
                && has(present_timing::NAME)
                && present_timing::DEPS.iter().all(|d| has(d))
                && {
                    let mut f2 = vk::PhysicalDeviceFeatures2 {
                        p_next: &mut timing_features as *mut _ as *mut c_void,
                        ..Default::default()
                    };
                    instance.get_physical_device_features2(pdev, &mut f2);
                    timing_features.present_timing == vk::TRUE
                        && timing_features.present_at_absolute_time == vk::TRUE
                };
            let mut dexts: Vec<*const i8> = if display.is_some() {
                vec![khr::swapchain::NAME.as_ptr()]
            } else {
                vec![]
            };
            let mut timing_enable = present_timing::Features::default();
            timing_enable.present_timing = vk::TRUE;
            timing_enable.present_at_absolute_time = vk::TRUE;
            if timing {
                dexts.push(present_timing::NAME.as_ptr());
                dexts.extend(present_timing::DEPS.iter().map(|d| d.as_ptr()));
                f13.p_next = &mut timing_enable as *mut _ as *mut c_void;
            }
            let device = instance
                .create_device(
                    pdev,
                    &vk::DeviceCreateInfo::default()
                        .queue_create_infos(&qci)
                        .enabled_extension_names(&dexts)
                        .push_next(&mut f13),
                    None,
                )
                .map_err(err("vkCreateDevice"))?;
            let queue = device.get_device_queue(qfam, 0);
            let swapchain_d = display.map(|_| khr::swapchain::Device::new(&instance, &device));
            let pool = device
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default()
                        .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
                        .queue_family_index(qfam),
                    None,
                )
                .map_err(err("vkCreateCommandPool"))?;
            let mem = instance.get_physical_device_memory_properties(pdev);

            let need = vk::FormatFeatureFlags::COLOR_ATTACHMENT
                | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR
                | vk::FormatFeatureFlags::TRANSFER_DST;
            let small = instance
                .get_physical_device_format_properties(pdev, vk::Format::B10G11R11_UFLOAT_PACK32)
                .optimal_tiling_features
                .contains(need);
            let hdr = if small {
                vk::Format::B10G11R11_UFLOAT_PACK32
            } else {
                vk::Format::R16G16B16A16_SFLOAT
            };

            let limits = instance.get_physical_device_properties(pdev).limits;
            let max_storage = limits.max_storage_buffer_range as u64;
            Ok(Rc::new(Gpu {
                max_storage,
                max_groups: limits.max_compute_work_group_count[0] as u64,
                ts_period: limits.timestamp_period as f64,
                present_timing: timing
                    .then(|| {
                        let get = |n: &std::ffi::CStr| instance.get_device_proc_addr(device.handle(), n.as_ptr());
                        // SAFETY: the functions the extensions define under these names.
                        Some(present_timing::Fns {
                            domains: std::mem::transmute::<unsafe extern "system" fn(), present_timing::GetTimeDomainProperties>(
                                get(c"vkGetSwapchainTimeDomainPropertiesEXT")?,
                            ),
                            calibrated: std::mem::transmute::<unsafe extern "system" fn(), present_timing::GetCalibratedTimestamps>(
                                get(c"vkGetCalibratedTimestampsKHR")?,
                            ),
                        })
                    })
                    .flatten(),
                info,
                all,
                _entry: entry,
                instance,
                pdev,
                device,
                queue,
                mem,
                hdr,
                surface_i,
                wayland_i,
                swapchain_d,
                pool,
            }))
        }
    }

    fn memory_type(&self, bits: u32, want: vk::MemoryPropertyFlags) -> Option<u32> {
        (0..self.mem.memory_type_count).find(|&i| {
            bits & (1 << i) != 0
                && self.mem.memory_types[i as usize]
                    .property_flags
                    .contains(want)
        })
    }

    fn allocate(
        &self,
        req: vk::MemoryRequirements,
        prefs: &[vk::MemoryPropertyFlags],
    ) -> Result<(vk::DeviceMemory, vk::MemoryPropertyFlags)> {
        let (ty, flags) = prefs
            .iter()
            .find_map(|&p| self.memory_type(req.memory_type_bits, p).map(|t| (t, p)))
            .ok_or("no suitable GPU memory")?;
        let mem = unsafe {
            self.device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(ty),
                None,
            )
        }
        .map_err(err("vkAllocateMemory"))?;
        Ok((mem, flags))
    }

    /// Records and runs a command buffer, waiting for it (setup work only).
    pub fn one_time(&self, f: impl FnOnce(vk::CommandBuffer)) -> Result<()> {
        unsafe {
            let d = &self.device;
            let cmd = d
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(self.pool)
                        .command_buffer_count(1),
                )
                .map_err(err("vkAllocateCommandBuffers"))?[0];
            d.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(err("begin"))?;
            f(cmd);
            d.end_command_buffer(cmd).map_err(err("end"))?;
            let fence = d
                .create_fence(&vk::FenceCreateInfo::default(), None)
                .map_err(err("vkCreateFence"))?;
            let cbs = [cmd];
            let r = d
                .queue_submit(
                    self.queue,
                    &[vk::SubmitInfo::default().command_buffers(&cbs)],
                    fence,
                )
                .map_err(err("vkQueueSubmit"));
            if r.is_ok() {
                wait_fence(d, fence);
            }
            d.destroy_fence(fence, None);
            d.free_command_buffers(self.pool, &cbs);
            r
        }
    }

    /// SPIR-V for a WGSL source, with every entry point. Matches wgpu's conventions (no
    /// coordinate flip in the shader; the viewport is flipped instead) so the shaders
    /// behave exactly as they did under wgpu.
    pub fn spirv(src: &str) -> Result<Vec<u32>> {
        let module = naga::front::wgsl::parse_str(src).map_err(|e| e.emit_to_string(src))?;
        let info = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::default(),
        )
        .validate(&module)
        .map_err(|e| e.emit_to_string(src))?;
        let restrict = naga::proc::BoundsCheckPolicy::Restrict;
        let opts = naga::back::spv::Options {
            lang_version: (1, 3),
            flags: naga::back::spv::WriterFlags::empty(),
            bounds_check_policies: naga::proc::BoundsCheckPolicies {
                index: restrict,
                buffer: restrict,
                image_load: restrict,
                binding_array: restrict,
            },
            ..Default::default()
        };
        naga::back::spv::write_vec(&module, &info, &opts, None).map_err(|e| e.to_string())
    }

    pub fn shader_module(&self, words: &[u32]) -> Result<vk::ShaderModule> {
        unsafe {
            self.device
                .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(words), None)
        }
        .map_err(err("vkCreateShaderModule"))
    }

    pub fn wait_idle(&self) {
        watched(|| unsafe {
            let _ = self.device.device_wait_idle();
        });
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        self.wait_idle();
        unsafe {
            self.device.destroy_command_pool(self.pool, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

pub struct Buffer {
    gpu: Rc<Gpu>,
    pub buf: vk::Buffer,
    mem: vk::DeviceMemory,
    pub size: u64,
    /// Persistently mapped (host-visible buffers only).
    ptr: *mut u8,
}

impl Buffer {
    fn raw(
        gpu: &Rc<Gpu>,
        size: u64,
        usage: vk::BufferUsageFlags,
        prefs: &[vk::MemoryPropertyFlags],
    ) -> Result<(Buffer, vk::MemoryPropertyFlags)> {
        unsafe {
            let d = &gpu.device;
            let buf = d
                .create_buffer(
                    &vk::BufferCreateInfo::default().size(size).usage(usage),
                    None,
                )
                .map_err(err("vkCreateBuffer"))?;
            let req = d.get_buffer_memory_requirements(buf);
            let (mem, flags) = gpu
                .allocate(req, prefs)
                .inspect_err(|_| d.destroy_buffer(buf, None))?;
            d.bind_buffer_memory(buf, mem, 0)
                .map_err(err("vkBindBufferMemory"))?;
            let ptr = if flags.contains(vk::MemoryPropertyFlags::HOST_VISIBLE) {
                d.map_memory(mem, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
                    .map_err(err("vkMapMemory"))? as *mut u8
            } else {
                std::ptr::null_mut()
            };
            Ok((
                Buffer {
                    gpu: gpu.clone(),
                    buf,
                    mem,
                    size,
                    ptr,
                },
                flags,
            ))
        }
    }

    /// A host-visible buffer the CPU writes directly (uniforms, readback).
    pub fn mapped(gpu: &Rc<Gpu>, size: u64, usage: vk::BufferUsageFlags) -> Result<Buffer> {
        let hv = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        Ok(Self::raw(
            gpu,
            size,
            usage,
            &[hv | vk::MemoryPropertyFlags::DEVICE_LOCAL, hv],
        )?
        .0)
    }

    /// A buffer the GPU writes and the CPU reads back (the probe, screenshots): in cached
    /// system memory where the GPU offers it. `mapped` puts it in the GPU's own memory
    /// when that's host-visible, which on a discrete card (an NVIDIA one with Resizable
    /// BAR) is VRAM read across PCIe, uncached: the probe's 320 pixels wide took about
    /// 100 ms to read there, a stalled frame each time. Integrated GPUs' memory is cached
    /// system memory either way.
    pub fn readback(gpu: &Rc<Gpu>, size: u64, usage: vk::BufferUsageFlags) -> Result<Buffer> {
        let hv = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let cached = hv | vk::MemoryPropertyFlags::HOST_CACHED;
        Ok(Self::raw(gpu, size, usage, &[cached, hv])?.0)
    }

    /// A GPU buffer filled with `data`: written directly when the GPU's memory is
    /// host-visible (integrated GPUs), through a staging copy otherwise.
    pub fn with_data(gpu: &Rc<Gpu>, usage: vk::BufferUsageFlags, data: &[u8]) -> Result<Buffer> {
        let dl = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        let hv = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let size = data.len() as u64;
        let (b, flags) = Self::raw(
            gpu,
            size,
            usage | vk::BufferUsageFlags::TRANSFER_DST,
            &[dl | hv, dl, hv],
        )?;
        if flags.contains(vk::MemoryPropertyFlags::HOST_VISIBLE) {
            b.write(0, data);
        } else {
            let staging = Self::mapped(gpu, size, vk::BufferUsageFlags::TRANSFER_SRC)?;
            staging.write(0, data);
            gpu.one_time(|cmd| unsafe {
                gpu.device.cmd_copy_buffer(
                    cmd,
                    staging.buf,
                    b.buf,
                    &[vk::BufferCopy {
                        src_offset: 0,
                        dst_offset: 0,
                        size,
                    }],
                )
            })?;
        }
        Ok(b)
    }

    pub fn write(&self, offset: usize, data: &[u8]) {
        assert!(!self.ptr.is_null() && offset + data.len() <= self.size as usize);
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), self.ptr.add(offset), data.len()) };
    }

    pub fn read(&self) -> &[u8] {
        assert!(!self.ptr.is_null());
        unsafe { std::slice::from_raw_parts(self.ptr, self.size as usize) }
    }

    pub fn info(&self) -> vk::DescriptorBufferInfo {
        vk::DescriptorBufferInfo {
            buffer: self.buf,
            offset: 0,
            range: vk::WHOLE_SIZE,
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe {
            self.gpu.device.destroy_buffer(self.buf, None);
            self.gpu.device.free_memory(self.mem, None);
        }
    }
}

pub struct Image {
    gpu: Rc<Gpu>,
    pub image: vk::Image,
    mem: vk::DeviceMemory,
    pub view: vk::ImageView,
    pub extent: (u32, u32),
    pub id: u64,
}

impl Image {
    pub fn new(
        gpu: &Rc<Gpu>,
        (w, h): (u32, u32),
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        aspect: vk::ImageAspectFlags,
    ) -> Result<Image> {
        let (w, h) = (w.max(1), h.max(1));
        unsafe {
            let d = &gpu.device;
            let image = d
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(format)
                        .extent(vk::Extent3D {
                            width: w,
                            height: h,
                            depth: 1,
                        })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(usage)
                        .initial_layout(vk::ImageLayout::UNDEFINED),
                    None,
                )
                .map_err(err("vkCreateImage"))?;
            let req = d.get_image_memory_requirements(image);
            let (mem, _) = gpu
                .allocate(
                    req,
                    &[
                        vk::MemoryPropertyFlags::DEVICE_LOCAL,
                        vk::MemoryPropertyFlags::empty(),
                    ],
                )
                .inspect_err(|_| d.destroy_image(image, None))?;
            d.bind_image_memory(image, mem, 0)
                .map_err(err("vkBindImageMemory"))?;
            let view = d
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(format)
                        .subresource_range(range(aspect)),
                    None,
                )
                .map_err(err("vkCreateImageView"))?;
            Ok(Image {
                gpu: gpu.clone(),
                image,
                mem,
                view,
                extent: (w, h),
                id: next_id(),
            })
        }
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        unsafe {
            self.gpu.device.destroy_image_view(self.view, None);
            self.gpu.device.destroy_image(self.image, None);
            self.gpu.device.free_memory(self.mem, None);
        }
    }
}

pub fn range(aspect: vk::ImageAspectFlags) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: aspect,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    }
}

/// The output format for every surface and screenshot: written as-is, no sRGB encoding
/// (the export template doesn't encode its output either).
pub const OUT_FORMAT: vk::Format = vk::Format::B8G8R8A8_UNORM;

/// A Wayland surface's swapchain. The images are created on `configure`.
/// The wallpaper darkened behind windows: how much (0 to 1), Hyprland's corner rounding,
/// and the windows' rectangles (x0, y0, x1, y1), all in the surface's logical size.
#[derive(Clone, Default, PartialEq)]
pub struct Shade {
    pub amount: f32,
    pub radius: f32,
    pub logical: (f32, f32),
    pub rects: Vec<[f32; 4]>,
}

pub struct Swapchain {
    /// Set by the caller before each frame.
    pub shade: Shade,
    gpu: Rc<Gpu>,
    surface: vk::SurfaceKHR,
    swapchain: vk::SwapchainKHR,
    pub images: Vec<vk::Image>,
    pub views: Vec<vk::ImageView>,
    pub ids: Vec<u64>,
    pub extent: (u32, u32),
    /// Signalled by the acquire; one per swapchain is enough with one frame in flight.
    pub acquired: vk::Semaphore,
    /// Signalled when an image's frame is drawn; presenting waits on it.
    pub drawn: Vec<vk::Semaphore>,
    premultiplied: bool,
    /// Needs recreating before the next frame (out of date or suboptimal).
    pub stale: bool,
    /// The swapchain's time domain, when it takes present times.
    pub timing_domain: Option<present_timing::Domain>,
}

impl Swapchain {
    pub fn new(
        gpu: &Rc<Gpu>,
        display: *mut c_void,
        surface: *mut c_void,
        premultiplied: bool,
    ) -> Result<Swapchain> {
        let w = gpu.wayland_i.as_ref().ok_or("no Wayland display")?;
        let surface = unsafe {
            w.create_wayland_surface(
                &vk::WaylandSurfaceCreateInfoKHR::default()
                    .display(display as *mut vk::wl_display)
                    .surface(surface as *mut vk::wl_surface),
                None,
            )
        }
        .map_err(err("vkCreateWaylandSurfaceKHR"))?;
        let acquired = unsafe {
            gpu.device
                .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
        }
        .map_err(err("vkCreateSemaphore"))?;
        Ok(Swapchain {
            gpu: gpu.clone(),
            surface,
            swapchain: vk::SwapchainKHR::null(),
            images: vec![],
            views: vec![],
            ids: vec![],
            extent: (0, 0),
            acquired,
            drawn: vec![],
            premultiplied,
            stale: false,
            timing_domain: None,
            shade: Shade::default(),
        })
    }

    fn release_images(&mut self) {
        unsafe {
            for v in self.views.drain(..) {
                self.gpu.device.destroy_image_view(v, None);
            }
            for s in self.drawn.drain(..) {
                self.gpu.device.destroy_semaphore(s, None);
            }
        }
        self.images.clear();
        self.ids.clear();
    }

    /// (Re)creates the images at this size.
    pub fn configure(&mut self, (w, h): (u32, u32)) -> Result<()> {
        let gpu = self.gpu.clone();
        let (si, sd) = (
            gpu.surface_i.as_ref().ok_or("no surface support")?,
            gpu.swapchain_d.as_ref().ok_or("no swapchain support")?,
        );
        gpu.wait_idle();
        unsafe {
            let caps = si
                .get_physical_device_surface_capabilities(gpu.pdev, self.surface)
                .map_err(err("surface capabilities"))?;
            let formats = si
                .get_physical_device_surface_formats(gpu.pdev, self.surface)
                .map_err(err("surface formats"))?;
            let fmt = formats
                .iter()
                .find(|f| f.format == OUT_FORMAT)
                .ok_or("the display doesn't take BGRA8 images")?;
            // Omasim paces itself. With present timing, FIFO: Mesa sends present times only
            // there, over the fifo and commit-timing protocols (no frame callbacks of its own).
            // Without, MAILBOX: FIFO would have the driver wait on a frame callback of its
            // own for every frame too.
            let modes = si
                .get_physical_device_surface_present_modes(gpu.pdev, self.surface)
                .map_err(err("present modes"))?;
            let timing = gpu.present_timing.is_some();
            let mode = if timing {
                vk::PresentModeKHR::FIFO
            } else {
                [vk::PresentModeKHR::MAILBOX, vk::PresentModeKHR::IMMEDIATE]
                    .into_iter()
                    .find(|m| modes.contains(m))
                    .unwrap_or(vk::PresentModeKHR::FIFO)
            };
            // The screensaver blends over the desktop; the wallpaper is opaque.
            let want = if self.premultiplied {
                vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED
            } else {
                vk::CompositeAlphaFlagsKHR::OPAQUE
            };
            let alpha = if caps.supported_composite_alpha.contains(want) {
                want
            } else {
                vk::CompositeAlphaFlagsKHR::INHERIT
            };
            let extent = if caps.current_extent.width != u32::MAX {
                caps.current_extent
            } else {
                vk::Extent2D {
                    width: w.max(1),
                    height: h.max(1),
                }
            };
            let mut count = caps.min_image_count.max(2) + 1;
            if caps.max_image_count > 0 {
                count = count.min(caps.max_image_count);
            }
            let old = self.swapchain;
            let mut ci = vk::SwapchainCreateInfoKHR::default()
                .surface(self.surface)
                .min_image_count(count)
                .image_format(fmt.format)
                .image_color_space(fmt.color_space)
                .image_extent(extent)
                .image_array_layers(1)
                .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
                .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
                .pre_transform(vk::SurfaceTransformFlagsKHR::IDENTITY)
                .composite_alpha(alpha)
                .present_mode(mode)
                .clipped(true)
                .old_swapchain(old);
            if timing {
                ci = ci.flags(present_timing::CREATE_BIT);
            }
            // With present timing if the compositor allows it, without if not.
            let (sc, timing) = match sd.create_swapchain(&ci, None) {
                Ok(sc) => (sc, timing),
                Err(_) if timing => (
                    sd.create_swapchain(&ci.flags(vk::SwapchainCreateFlagsKHR::empty()), None)
                        .map_err(err("vkCreateSwapchainKHR"))?,
                    false,
                ),
                Err(e) => return Err(err("vkCreateSwapchainKHR")(e)),
            };
            self.timing_domain = gpu
                .present_timing
                .filter(|_| timing)
                .and_then(|f| present_timing::domain(f, gpu.device.handle(), sc));
            if std::env::var_os("OMASIM_TRACE_FRAMES").is_some() {
                eprintln!("swapchain present timing: {:?}", self.timing_domain);
            }
            self.release_images();
            if old != vk::SwapchainKHR::null() {
                sd.destroy_swapchain(old, None);
            }
            self.swapchain = sc;
            self.images = sd
                .get_swapchain_images(sc)
                .map_err(err("swapchain images"))?;
            for &img in &self.images {
                let v = gpu
                    .device
                    .create_image_view(
                        &vk::ImageViewCreateInfo::default()
                            .image(img)
                            .view_type(vk::ImageViewType::TYPE_2D)
                            .format(fmt.format)
                            .subresource_range(range(vk::ImageAspectFlags::COLOR)),
                        None,
                    )
                    .map_err(err("vkCreateImageView"))?;
                self.views.push(v);
                self.ids.push(next_id());
                self.drawn.push(
                    gpu.device
                        .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                        .map_err(err("vkCreateSemaphore"))?,
                );
            }
            self.extent = (extent.width, extent.height);
            self.stale = false;
        }
        Ok(())
    }

    /// The next image to draw into, or None to skip this frame.
    pub fn acquire(&mut self) -> Option<u32> {
        if self.swapchain == vk::SwapchainKHR::null() {
            return None;
        }
        if self.stale {
            let e = self.extent;
            if let Err(e) = self.configure(e) {
                eprintln!("omasim: {}", e);
                return None;
            }
        }
        let sd = self.gpu.swapchain_d.as_ref()?;
        match unsafe {
            sd.acquire_next_image(
                self.swapchain,
                100_000_000,
                self.acquired,
                vk::Fence::null(),
            )
        } {
            Ok((i, suboptimal)) => {
                self.stale |= suboptimal;
                Some(i)
            }
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.stale = true;
                None
            }
            Err(_) => None,
        }
    }

    pub fn handle(&self) -> vk::SwapchainKHR {
        self.swapchain
    }
}

impl Drop for Swapchain {
    fn drop(&mut self) {
        self.gpu.wait_idle();
        self.release_images();
        unsafe {
            self.gpu.device.destroy_semaphore(self.acquired, None);
            if let Some(sd) = &self.gpu.swapchain_d
                && self.swapchain != vk::SwapchainKHR::null()
            {
                sd.destroy_swapchain(self.swapchain, None);
            }
            if let Some(si) = &self.gpu.surface_i {
                si.destroy_surface(self.surface, None);
            }
        }
    }
}

pub fn cstring(s: &str) -> CString {
    CString::new(s).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(id: &str, kind: &'static str, displays: bool) -> GpuInfo {
        GpuInfo {
            id: id.into(),
            name: id.into(),
            kind,
            model: format!("m-{}", id),
            displays,
        }
    }

    #[test]
    fn auto_prefers_the_gpu_with_the_monitors() {
        // This machine: monitors on the discrete card, an idle iGPU listed second.
        let g = [gpu("nv", "discrete", true), gpu("intel", "integrated", false)];
        assert_eq!(choose(&g, AUTO), Some(0));
    }

    #[test]
    fn auto_prefers_integrated_otherwise() {
        // A laptop with screens on both, or no monitor information at all.
        let both = [gpu("nv", "discrete", true), gpu("intel", "integrated", true)];
        assert_eq!(choose(&both, AUTO), Some(1));
        let none = [gpu("nv", "discrete", false), gpu("intel", "integrated", false)];
        assert_eq!(choose(&none, AUTO), Some(1));
        // Ties keep the driver's order.
        let two = [gpu("a", "discrete", false), gpu("b", "discrete", false)];
        assert_eq!(choose(&two, AUTO), Some(0));
        assert_eq!(choose(&[], AUTO), None);
    }

    #[test]
    fn a_named_gpu_wins_and_a_missing_one_falls_back() {
        let g = [gpu("nv", "discrete", true), gpu("intel", "integrated", false)];
        assert_eq!(choose(&g, "intel"), Some(1));
        assert_eq!(choose(&g, "m-intel"), Some(1));
        assert_eq!(choose(&g, "gone"), Some(0));
    }
}
