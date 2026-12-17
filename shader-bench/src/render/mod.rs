//! Headless shader renderer.
//!
//! A shader here is one GLSL ES 3.00 fragment shader that defines
//!
//! ```glsl
//! void mainImage(out vec4 fragColor, in vec2 fragCoord)
//! ```
//!
//! and may read the uniforms declared in [`FRAGMENT_PRELUDE`]. The browser's
//! live view wraps the source with the same prelude and epilogue (served from
//! `/api/shader/wrapper`), so both compile the same text.
//!
//! Rendering needs no window system: it opens an EGL display on a DRM device
//! (or Mesa's surfaceless platform), draws one frame into an offscreen
//! framebuffer and reads it back.

use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context as _, Result, anyhow, bail};
use glow::HasContext;
use khronos_egl as egl;
use serde::{Deserialize, Serialize};

pub const VERTEX_SHADER: &str = "#version 300 es
void main() {
    // One triangle that covers the whole viewport.
    vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
";

/// Goes before the user's source. Ends with `#line 1` so compile errors carry
/// line numbers of the user's own text.
pub const FRAGMENT_PRELUDE: &str = "#version 300 es
precision highp float;
precision highp int;
uniform vec3 iResolution;
uniform float iTime;
uniform float iTimeDelta;
uniform float iFrameRate;
uniform int iFrame;
uniform vec4 iMouse;
uniform vec4 iDate;
out vec4 shaderbench_fragColor;
#line 1
";

/// Goes after the user's source.
pub const FRAGMENT_EPILOGUE: &str = "
void main() {
    vec4 color = vec4(0.0, 0.0, 0.0, 1.0);
    mainImage(color, gl_FragCoord.xy);
    shaderbench_fragColor = vec4(color.rgb, 1.0);
}
";

pub fn wrap_fragment(source: &str) -> String {
    format!("{FRAGMENT_PRELUDE}{source}\n{FRAGMENT_EPILOGUE}")
}

#[derive(Debug, Clone)]
pub struct RenderRequest {
    pub source: String,
    pub time: f32,
    /// More than one moment makes a filmstrip: each is drawn at
    /// `width` x `height` and they are laid out on one labelled sheet.
    /// Empty means the single frame at `time`.
    pub times: Vec<f32>,
    pub width: u32,
    pub height: u32,
    /// A DRM node (`/dev/dri/renderD128`, `/dev/dri/card1`, or a symlink to
    /// one) naming the GPU to render on. None lets Mesa choose.
    pub device: Option<PathBuf>,
    /// The EGL library to load. None searches for one, see
    /// [`find_egl_library`].
    pub egl_library: Option<PathBuf>,
}

/// What a render produced, as printed by `shader-bench render` on stdout.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RenderReport {
    Ok(FrameStats),
    /// The shader did not compile or link. `log` is the driver's message.
    ShaderError { log: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrameStats {
    pub width: u32,
    pub height: u32,
    pub time: f32,
    /// GL_RENDERER of the context that drew the frame.
    pub renderer: String,
    /// Compile and link.
    pub compile_ms: f64,
    /// Draw, including waiting for the GPU to finish.
    pub draw_ms: f64,
    /// Mean of each channel, 0..1.
    pub mean_rgb: [f32; 3],
    /// Share of pixels whose brightest channel is below 4/255.
    pub black_fraction: f32,
    /// Share of pixels whose darkest channel is above 251/255.
    pub white_fraction: f32,
    /// Standard deviation of luma, 0..1. Near zero means a flat image.
    pub luma_stddev: f32,
    /// Filmstrip only: the moment of each frame, in reading order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub times: Vec<f32>,
    /// Filmstrip only: how much each frame differs from the one before,
    /// as the mean absolute difference of the colour channels, 0..1.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub motion: Vec<f32>,
}

pub struct Frame {
    pub stats: FrameStats,
    /// RGBA8, top row first.
    pub rgba: Vec<u8>,
}

pub enum RenderOutcome {
    Frame(Frame),
    ShaderError(String),
}

const EGL_PLATFORM_DEVICE_EXT: egl::Enum = 0x313F;
const EGL_PLATFORM_SURFACELESS_MESA: egl::Enum = 0x31DD;
const EGL_DRM_DEVICE_FILE_EXT: egl::Int = 0x3233;
const EGL_DRM_RENDER_NODE_FILE_EXT: egl::Int = 0x3377;

type QueryDevicesFn =
    unsafe extern "system" fn(egl::Int, *mut *mut c_void, *mut egl::Int) -> egl::Boolean;
type QueryDeviceStringFn = unsafe extern "system" fn(*mut c_void, egl::Int) -> *const c_char;

type Egl = egl::DynamicInstance<egl::EGL1_5>;

/// Finds an EGL library (libglvnd's `libEGL.so.1`) that this process can
/// load, and returns the name or path to load it by.
///
/// `explicit` is used as given and nothing else is tried. Otherwise the
/// dynamic linker's own search comes first, which is all most systems need.
/// On NixOS that search finds nothing unless the environment was prepared
/// (`nix-shell`, a wrapper), because libraries live in the store and not in
/// a system directory; there, every libglvnd in /nix/store is tried, newest
/// first. Any of them works: libglvnd only dispatches to the vendor library
/// the system registers under /run/opengl-driver.
pub fn find_egl_library(explicit: Option<&Path>) -> Result<PathBuf> {
    // SAFETY: loading libEGL runs its initialisers, which have no
    // preconditions; the library is dropped again right away.
    let loads = |candidate: &Path| unsafe { libloading::Library::new(candidate) }.is_ok();

    if let Some(path) = explicit {
        // SAFETY: as above.
        return match unsafe { libloading::Library::new(path) } {
            Ok(_) => Ok(path.to_path_buf()),
            Err(e) => Err(anyhow!("could not load the EGL library {}: {e}", path.display())),
        };
    }

    for name in ["libEGL.so.1", "libEGL.so"] {
        if loads(Path::new(name)) {
            return Ok(PathBuf::from(name));
        }
    }

    let mut in_store: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir("/nix/store")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().contains("-libglvnd-"))
        .map(|entry| entry.path().join("lib/libEGL.so.1"))
        .filter(|lib| lib.is_file())
        .map(|lib| {
            let modified = lib.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            (modified, lib)
        })
        .collect();
    // Store paths all carry the same timestamp, so the path decides ties
    // and the order is the same on every run.
    in_store.sort_by(|a, b| b.cmp(a));
    if let Some((_, lib)) = in_store.into_iter().find(|(_, lib)| loads(lib)) {
        return Ok(lib);
    }

    bail!(
        "no EGL library found: libEGL.so.1 is not on the library search path. Install libglvnd \
         (or Mesa's EGL), or name the file with --egl-library / SHADER_BENCH_EGL_LIBRARY"
    )
}

/// Finds the EGL device backed by the DRM node at `wanted`.
fn find_device(egl: &Egl, wanted: &Path) -> Result<*mut c_void> {
    let wanted_real = std::fs::canonicalize(wanted)
        .with_context(|| format!("render device {} not found", wanted.display()))?;

    let query_devices = egl
        .get_proc_address("eglQueryDevicesEXT")
        .ok_or_else(|| anyhow!("EGL has no eglQueryDevicesEXT (EGL_EXT_device_enumeration)"))?;
    let query_string = egl
        .get_proc_address("eglQueryDeviceStringEXT")
        .ok_or_else(|| anyhow!("EGL has no eglQueryDeviceStringEXT (EGL_EXT_device_query)"))?;
    // SAFETY: these are the documented signatures of the two extension
    // functions just looked up by name.
    let (query_devices, query_string): (QueryDevicesFn, QueryDeviceStringFn) = unsafe {
        (
            std::mem::transmute::<extern "system" fn(), QueryDevicesFn>(query_devices),
            std::mem::transmute::<extern "system" fn(), QueryDeviceStringFn>(query_string),
        )
    };

    let mut devices = vec![std::ptr::null_mut::<c_void>(); 16];
    let mut count: egl::Int = 0;
    // SAFETY: `devices` has room for the 16 entries the call is told about.
    let ok = unsafe { query_devices(devices.len() as egl::Int, devices.as_mut_ptr(), &mut count) };
    if ok != egl::TRUE {
        bail!("eglQueryDevicesEXT failed");
    }
    devices.truncate(count.max(0) as usize);

    let mut seen = Vec::new();
    for device in devices {
        for name in [EGL_DRM_RENDER_NODE_FILE_EXT, EGL_DRM_DEVICE_FILE_EXT] {
            // SAFETY: `device` came from eglQueryDevicesEXT; the result is
            // either null or a NUL-terminated string owned by EGL.
            let ptr = unsafe { query_string(device, name) };
            if ptr.is_null() {
                continue;
            }
            // SAFETY: non-null, NUL-terminated, see above.
            let node = PathBuf::from(unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned());
            if std::fs::canonicalize(&node).ok().as_deref() == Some(wanted_real.as_path()) {
                return Ok(device);
            }
            seen.push(node.display().to_string());
        }
    }
    bail!(
        "no EGL device for {} (EGL offers: {})",
        wanted.display(),
        if seen.is_empty() { "none".to_string() } else { seen.join(", ") }
    )
}

struct GlContext {
    egl: Egl,
    display: egl::Display,
    context: egl::Context,
    gl: glow::Context,
}

impl GlContext {
    fn new(device: Option<&Path>, egl_library: Option<&Path>) -> Result<Self> {
        let library = find_egl_library(egl_library)?;
        // SAFETY: loads libEGL and reads its entry points; nothing else in
        // this process uses EGL.
        let egl = unsafe {
            let lib = libloading::Library::new(&library)
                .map_err(|e| anyhow!("could not load {}: {e}", library.display()))?;
            Egl::load_required_from(lib)
        }
        .map_err(|e| anyhow!("{} does not provide EGL 1.5: {e}", library.display()))?;

        let display = match device {
            Some(path) => {
                let dev = find_device(&egl, path)?;
                // SAFETY: `dev` is a live EGLDeviceEXT, which is what this
                // platform takes as its native display.
                unsafe { egl.get_platform_display(EGL_PLATFORM_DEVICE_EXT, dev, &[egl::ATTRIB_NONE]) }
            }
            // SAFETY: the surfaceless platform takes EGL_DEFAULT_DISPLAY.
            None => unsafe {
                egl.get_platform_display(
                    EGL_PLATFORM_SURFACELESS_MESA,
                    egl::DEFAULT_DISPLAY,
                    &[egl::ATTRIB_NONE],
                )
            },
        }
        .context("could not open an EGL display")?;

        egl.initialize(display).context("eglInitialize failed")?;
        egl.bind_api(egl::OPENGL_ES_API).context("OpenGL ES is not available")?;

        let config = egl
            .choose_first_config(
                display,
                &[
                    egl::SURFACE_TYPE,
                    egl::PBUFFER_BIT,
                    egl::RENDERABLE_TYPE,
                    egl::OPENGL_ES3_BIT,
                    egl::RED_SIZE,
                    8,
                    egl::GREEN_SIZE,
                    8,
                    egl::BLUE_SIZE,
                    8,
                    egl::NONE,
                ],
            )
            .context("eglChooseConfig failed")?
            .ok_or_else(|| anyhow!("no OpenGL ES 3 config on this device"))?;

        let context = egl
            .create_context(
                display,
                config,
                None,
                &[egl::CONTEXT_MAJOR_VERSION, 3, egl::CONTEXT_MINOR_VERSION, 0, egl::NONE],
            )
            .context("could not create an OpenGL ES 3.0 context")?;

        // No surface: everything is drawn into a framebuffer object.
        egl.make_current(display, None, None, Some(context))
            .context("eglMakeCurrent without a surface failed (EGL_KHR_surfaceless_context)")?;

        // SAFETY: the context made current above stays current on this thread
        // for as long as `gl` is used.
        let gl = unsafe {
            glow::Context::from_loader_function(|name| {
                egl.get_proc_address(name).map_or(std::ptr::null(), |f| f as *const c_void)
            })
        };

        Ok(Self { egl, display, context, gl })
    }
}

impl Drop for GlContext {
    fn drop(&mut self) {
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_context(self.display, self.context);
        let _ = self.egl.terminate(self.display);
    }
}

/// Compiles one stage. Err carries the driver's info log.
unsafe fn compile(gl: &glow::Context, kind: u32, source: &str) -> Result<glow::Shader, String> {
    unsafe {
        let shader = gl.create_shader(kind)?;
        gl.shader_source(shader, source);
        gl.compile_shader(shader);
        if gl.get_shader_compile_status(shader) {
            Ok(shader)
        } else {
            let log = gl.get_shader_info_log(shader);
            gl.delete_shader(shader);
            Err(log)
        }
    }
}

/// What drawing reports besides the frames themselves.
struct Drawn {
    renderer: String,
    compile_ms: f64,
    draw_ms: f64,
}

/// Compiles the shader once and draws it at each of `times`, handing every
/// frame (RGBA, top row first) to `sink`. The inner Err is the compiler's
/// log for a shader that does not compile.
fn draw(
    req: &RenderRequest,
    times: &mut dyn Iterator<Item = f32>,
    sink: &mut dyn FnMut(Vec<u8>) -> Result<()>,
) -> Result<std::result::Result<Drawn, String>> {
    if req.width == 0 || req.height == 0 || req.width > 4096 || req.height > 4096 {
        bail!("size must be between 1x1 and 4096x4096");
    }
    let ctx = GlContext::new(req.device.as_deref(), req.egl_library.as_deref())?;
    let gl = &ctx.gl;
    let (w, h) = (req.width as i32, req.height as i32);

    // SAFETY: plain GL calls on the context that is current on this thread.
    unsafe {
        let renderer = gl.get_parameter_string(glow::RENDERER);

        let compile_start = Instant::now();
        let vs = compile(gl, glow::VERTEX_SHADER, VERTEX_SHADER)
            .map_err(|log| anyhow!("built-in vertex shader failed: {log}"))?;
        let fs = match compile(gl, glow::FRAGMENT_SHADER, &wrap_fragment(&req.source)) {
            Ok(fs) => fs,
            Err(log) => return Ok(Err(log)),
        };
        let program = gl.create_program().map_err(|e| anyhow!(e))?;
        gl.attach_shader(program, vs);
        gl.attach_shader(program, fs);
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Ok(Err(gl.get_program_info_log(program)));
        }
        let compile_ms = compile_start.elapsed().as_secs_f64() * 1000.0;

        let texture = gl.create_texture().map_err(|e| anyhow!(e))?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, w, h);
        let fbo = gl.create_framebuffer().map_err(|e| anyhow!(e))?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
            bail!("offscreen framebuffer is incomplete");
        }

        let vao = gl.create_vertex_array().map_err(|e| anyhow!(e))?;
        gl.bind_vertex_array(Some(vao));
        gl.viewport(0, 0, w, h);
        gl.use_program(Some(program));

        let loc = |name: &str| gl.get_uniform_location(program, name);
        gl.uniform_3_f32(loc("iResolution").as_ref(), w as f32, h as f32, 1.0);
        gl.uniform_1_f32(loc("iTimeDelta").as_ref(), 1.0 / 60.0);
        gl.uniform_1_f32(loc("iFrameRate").as_ref(), 60.0);
        gl.uniform_4_f32(loc("iMouse").as_ref(), 0.0, 0.0, 0.0, 0.0);

        let stride = (req.width * 4) as usize;
        let mut draw_ms = 0.0;
        for time in times {
            gl.uniform_1_f32(loc("iTime").as_ref(), time);
            gl.uniform_1_i32(loc("iFrame").as_ref(), (time * 60.0).round() as i32);
            gl.uniform_4_f32(loc("iDate").as_ref(), 2026.0, 0.0, 1.0, time);

            let draw_start = Instant::now();
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.finish();
            draw_ms += draw_start.elapsed().as_secs_f64() * 1000.0;

            let mut bottom_up = vec![0u8; (req.width * req.height * 4) as usize];
            gl.read_pixels(
                0,
                0,
                w,
                h,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut bottom_up)),
            );
            let err = gl.get_error();
            if err != glow::NO_ERROR {
                bail!("OpenGL error 0x{err:04x} while rendering");
            }
            // GL's first row is the bottom of the image.
            let mut rgba = Vec::with_capacity(bottom_up.len());
            for row in bottom_up.chunks_exact(stride).rev() {
                rgba.extend_from_slice(row);
            }
            sink(rgba)?;
        }

        Ok(Ok(Drawn { renderer, compile_ms, draw_ms }))
    }
}

/// Renders one frame, or a filmstrip. A shader that fails to compile is an
/// outcome, not an error: Err means the renderer itself could not run.
pub fn render(req: &RenderRequest) -> Result<RenderOutcome> {
    let times: Vec<f32> = if req.times.is_empty() { vec![req.time] } else { req.times.clone() };
    if times.len() > 16 {
        bail!("a filmstrip holds at most 16 frames");
    }
    let mut frames: Vec<Vec<u8>> = Vec::with_capacity(times.len());
    let drawn = match draw(req, &mut times.iter().copied(), &mut |frame| {
        frames.push(frame);
        Ok(())
    })? {
        Ok(drawn) => drawn,
        Err(log) => return Ok(RenderOutcome::ShaderError(log)),
    };
    let Drawn { renderer, compile_ms, draw_ms } = drawn;
    {
        // Stats describe the shader's own pixels, not the sheet's labels.
        let mut stats = measure(&frames.concat());
        stats.time = times[0];
        stats.renderer = renderer;
        stats.compile_ms = compile_ms;
        stats.draw_ms = draw_ms;
        let rgba = if frames.len() == 1 {
            stats.width = req.width;
            stats.height = req.height;
            frames.remove(0)
        } else {
            stats.motion = frames.windows(2).map(|pair| difference(&pair[0], &pair[1])).collect();
            stats.times = times.clone();
            let (sheet, sheet_w, sheet_h) = filmstrip(&frames, &times, req.width, req.height);
            stats.width = sheet_w;
            stats.height = sheet_h;
            sheet
        };
        Ok(RenderOutcome::Frame(Frame { stats, rgba }))
    }
}

/// Draws `frames` frames at `fps` from iTime 0 and hands each to `sink`,
/// for encoding. The stats describe the last frame.
pub fn render_sequence(
    req: &RenderRequest,
    fps: u32,
    frames: u32,
    sink: &mut dyn FnMut(&[u8]) -> Result<()>,
) -> Result<std::result::Result<FrameStats, String>> {
    let mut last: Vec<u8> = Vec::new();
    let mut times = (0..frames).map(|i| i as f32 / fps as f32);
    let drawn = match draw(req, &mut times, &mut |frame| {
        sink(&frame)?;
        last = frame;
        Ok(())
    })? {
        Ok(drawn) => drawn,
        Err(log) => return Ok(Err(log)),
    };
    let mut stats = measure(&last);
    stats.width = req.width;
    stats.height = req.height;
    stats.time = frames.saturating_sub(1) as f32 / fps as f32;
    stats.renderer = drawn.renderer;
    stats.compile_ms = drawn.compile_ms;
    stats.draw_ms = drawn.draw_ms;
    Ok(Ok(stats))
}

/// Mean absolute difference of the colour channels of two frames, 0..1.
fn difference(a: &[u8], b: &[u8]) -> f32 {
    let mut sum = 0u64;
    for (pa, pb) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        for c in 0..3 {
            sum += pa[c].abs_diff(pb[c]) as u64;
        }
    }
    let n = (a.len() / 4 * 3).max(1) as f64;
    (sum as f64 / n / 255.0) as f32
}

/// 3x5 glyphs for the time labels, one row per entry, high bit on the left.
fn glyph(c: char) -> [u8; 5] {
    match c {
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b001, 0b001, 0b001],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        '.' => [0b000, 0b000, 0b000, 0b000, 0b010],
        's' => [0b011, 0b100, 0b010, 0b001, 0b110],
        _ => [0; 5],
    }
}

const STRIP_GAP: u32 = 4;
const STRIP_GLYPH_SCALE: u32 = 3;
const STRIP_LABEL_HEIGHT: u32 = 5 * STRIP_GLYPH_SCALE + 6;

/// How many columns a filmstrip of `n` frames has: one row up to four
/// frames, two rows beyond that.
fn strip_columns(n: usize) -> usize {
    if n <= 4 { n } else { n.div_ceil(2) }
}

/// Lays frames out left to right, top to bottom, on a dark sheet, each
/// under a label giving its time. Returns the sheet and its size.
fn filmstrip(frames: &[Vec<u8>], times: &[f32], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
    let cols = strip_columns(frames.len()) as u32;
    let rows = (frames.len() as u32).div_ceil(cols);
    let sheet_w = cols * w + (cols + 1) * STRIP_GAP;
    let sheet_h = rows * (STRIP_LABEL_HEIGHT + h) + (rows + 1) * STRIP_GAP;
    let mut sheet = [24u8, 24, 24, 255].repeat((sheet_w * sheet_h) as usize);
    fn put(sheet: &mut [u8], sheet_w: u32, x: u32, y: u32, px: [u8; 4]) {
        let at = ((y * sheet_w + x) * 4) as usize;
        if x < sheet_w && at + 4 <= sheet.len() {
            sheet[at..at + 4].copy_from_slice(&px);
        }
    }

    for (i, (frame, time)) in frames.iter().zip(times).enumerate() {
        let (col, row) = (i as u32 % cols, i as u32 / cols);
        let x0 = STRIP_GAP + col * (w + STRIP_GAP);
        let y0 = STRIP_GAP + row * (STRIP_LABEL_HEIGHT + h + STRIP_GAP);

        for (n, c) in format!("{time:.2}s").chars().enumerate() {
            let gx = x0 + 2 + n as u32 * 4 * STRIP_GLYPH_SCALE;
            for (gy, bits) in glyph(c).iter().enumerate() {
                for bit in 0..3u32 {
                    if bits & (0b100 >> bit) == 0 {
                        continue;
                    }
                    for dy in 0..STRIP_GLYPH_SCALE {
                        for dx in 0..STRIP_GLYPH_SCALE {
                            put(
                                &mut sheet,
                                sheet_w,
                                gx + bit * STRIP_GLYPH_SCALE + dx,
                                y0 + 3 + gy as u32 * STRIP_GLYPH_SCALE + dy,
                                [235, 235, 235, 255],
                            );
                        }
                    }
                }
            }
        }

        for y in 0..h {
            let from = (y * w * 4) as usize;
            let to = (((y0 + STRIP_LABEL_HEIGHT + y) * sheet_w + x0) * 4) as usize;
            sheet[to..to + (w * 4) as usize].copy_from_slice(&frame[from..from + (w * 4) as usize]);
        }
    }
    (sheet, sheet_w, sheet_h)
}

/// Fills in the stats that come from the pixels alone.
fn measure(rgba: &[u8]) -> FrameStats {
    let n = (rgba.len() / 4).max(1) as f64;
    let (mut sum, mut black, mut white) = ([0f64; 3], 0u64, 0u64);
    let (mut luma_sum, mut luma_sq) = (0f64, 0f64);
    for px in rgba.chunks_exact(4) {
        let (r, g, b) = (px[0], px[1], px[2]);
        sum[0] += r as f64;
        sum[1] += g as f64;
        sum[2] += b as f64;
        if r.max(g).max(b) < 4 {
            black += 1;
        }
        if r.min(g).min(b) > 251 {
            white += 1;
        }
        let luma = (0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64) / 255.0;
        luma_sum += luma;
        luma_sq += luma * luma;
    }
    let mean_luma = luma_sum / n;
    FrameStats {
        width: 0,
        height: 0,
        time: 0.0,
        renderer: String::new(),
        compile_ms: 0.0,
        draw_ms: 0.0,
        mean_rgb: [
            (sum[0] / n / 255.0) as f32,
            (sum[1] / n / 255.0) as f32,
            (sum[2] / n / 255.0) as f32,
        ],
        black_fraction: (black as f64 / n) as f32,
        white_fraction: (white as f64 / n) as f32,
        luma_stddev: (luma_sq / n - mean_luma * mean_luma).max(0.0).sqrt() as f32,
        times: Vec::new(),
        motion: Vec::new(),
    }
}

pub fn write_png(path: &Path, frame: &Frame) -> Result<()> {
    let file = std::fs::File::create(path)
        .with_context(|| format!("could not create {}", path.display()))?;
    let mut encoder =
        png::Encoder::new(std::io::BufWriter::new(file), frame.stats.width, frame.stats.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&frame.rgba)?;
    writer.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flat_black_image_is_reported_as_black_and_flat() {
        let stats = measure(&[0, 0, 0, 255].repeat(64));
        assert_eq!(stats.black_fraction, 1.0);
        assert_eq!(stats.white_fraction, 0.0);
        assert_eq!(stats.luma_stddev, 0.0);
    }

    #[test]
    fn half_white_half_black_has_high_contrast() {
        let mut px = [255, 255, 255, 255].repeat(32);
        px.extend([0, 0, 0, 255].repeat(32));
        let stats = measure(&px);
        assert_eq!(stats.black_fraction, 0.5);
        assert_eq!(stats.white_fraction, 0.5);
        assert!((stats.luma_stddev - 0.5).abs() < 1e-3);
        assert!((stats.mean_rgb[0] - 0.5).abs() < 1e-3);
    }

    #[test]
    fn a_filmstrip_sheet_holds_every_frame_under_a_label() {
        let red = [200u8, 0, 0, 255].repeat(8 * 4);
        let blue = [0u8, 0, 200, 255].repeat(8 * 4);
        let frames = vec![red.clone(), blue.clone(), red.clone(), blue.clone(), red.clone()];
        let times = [0.0, 1.5, 3.0, 4.5, 6.0];
        let (sheet, w, h) = filmstrip(&frames, &times, 8, 4);
        // Five frames: three columns, two rows.
        assert_eq!(w, 3 * 8 + 4 * STRIP_GAP);
        assert_eq!(h, 2 * (STRIP_LABEL_HEIGHT + 4) + 3 * STRIP_GAP);
        assert_eq!(sheet.len(), (w * h * 4) as usize);
        let at = |x: u32, y: u32| &sheet[((y * w + x) * 4) as usize..][..4];
        // First pixel of the second frame, and of the fourth (second row).
        assert_eq!(at(STRIP_GAP + 8 + STRIP_GAP, STRIP_GAP + STRIP_LABEL_HEIGHT), [0, 0, 200, 255]);
        assert_eq!(at(STRIP_GAP, 2 * STRIP_GAP + 2 * STRIP_LABEL_HEIGHT + 4), [0, 0, 200, 255]);
        // The label band has lit pixels.
        assert!((0..8).any(|x| at(STRIP_GAP + x, STRIP_GAP + 3)[0] > 200));
    }

    #[test]
    fn difference_is_zero_for_identical_frames_and_one_for_opposites() {
        let black = [0u8, 0, 0, 255].repeat(16);
        let white = [255u8, 255, 255, 255].repeat(16);
        assert_eq!(difference(&black, &black), 0.0);
        assert_eq!(difference(&black, &white), 1.0);
    }

    #[test]
    fn user_source_starts_at_line_one() {
        let wrapped = wrap_fragment("void mainImage(out vec4 c, in vec2 p) { c = vec4(1.0); }");
        let line_directive = wrapped.find("#line 1\n").expect("prelude sets the line number");
        assert!(wrapped[line_directive..].starts_with("#line 1\nvoid mainImage"));
    }
}
