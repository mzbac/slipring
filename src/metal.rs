//! Metal compositor: draws one frame of the teleport and writes video-ready I420 in the same GPU
//! pass. The shader is compiled at start-up, so no Metal toolchain is needed.

use crate::cloak::{Cloak, FINE, LIGHT_COLS, LIGHT_ROWS};
use crate::effect::Shot;
use crate::msg_send;
use crate::objc::{cls, nsstring, sel, AutoreleasePool, Id};
use crate::room::{sample, Pixel, COLS, ROWS};
use crate::vision::CVPixelBufferRef;
use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void, CStr};
use std::ptr::null_mut;

const MTL_FORMAT_R8_UNORM: usize = 10;
const MTL_FORMAT_BGRA8_UNORM: usize = 80;
const MTL_FORMAT_RGBA16_UNORM: usize = 110;
const MTL_USAGE_SHADER_READ: usize = 1;
// MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked. One pass at a time writes
// the buffer and the CPU reads it only after that pass completes, so there is nothing to track.
const MTL_BUFFER_OPTIONS: usize = 1 << 8;
const MTL_DATA_TYPE_UINT: usize = 33;
const MTL_COMMAND_BUFFER_COMPLETED: usize = 4;

#[link(name = "Metal", kind = "framework")]
extern "C" {
    fn MTLCreateSystemDefaultDevice() -> Id;
}

extern "C" {
    fn CVPixelBufferGetIOSurface(buf: CVPixelBufferRef) -> *mut c_void;
    fn CVPixelBufferGetWidth(buf: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetHeight(buf: CVPixelBufferRef) -> usize;
}

/// Must match `Params` in `SHADER`.
#[repr(C)]
struct Params {
    width: u32,
    height: u32,
    centre: [f32; 2],
    pinch: [f32; 2],
    /// How far the vertical streaks reach, as a fraction of the body's height.
    streak: f32,
    zoom: f32,
    shift: f32,
    /// Deviation of the noise given to the room picture, and what makes it differ between frames.
    grain: f32,
    seed: u32,
}

/// The light is stored as a fraction of this. Must match `LIGHT_RANGE` in `SHADER`.
const LIGHT_RANGE: f32 = 4.0;

/// Values of `look` in `SHADER`, each compiled into its own pipeline so that ordinary frames carry
/// no trace of the effect's cost.
#[derive(Copy, Clone)]
enum Look {
    Live,
    Room,
    Light,
    Tear,
    Silhouette,
    Glint,
}
const LOOKS: [Look; 6] = [Look::Live, Look::Room, Look::Light, Look::Tear, Look::Silhouette, Look::Glint];

// Each thread handles one 2x2 block: four luma samples and the chroma they share. Positions inside
// the effect are in camera-image coordinates (0 to 1), lengths in image heights.
const SHADER: &str = r#"
#include <metal_stdlib>
using namespace metal;

constant uint look [[function_constant(0)]];
constant bool untouched = look == 0, still = look == 1, light = look == 2, tear = look == 3, silhouette = look == 4;
constant bool outlined = light || tear || silhouette, cloaked = !untouched && !light;
constant float LIGHT_RANGE = 4.0f;

struct Params {
    uint width, height;
    packed_float2 centre, pinch;
    float streak, zoom, shift, grain;
    uint seed;
};
constexpr sampler smp(filter::linear, address::clamp_to_edge);
constant float3 WHITE = float3(1.0f, 0.985f, 0.97f), CORAL = float3(1.0f, 0.5f, 0.55f);

// Center-crops the camera image to the output aspect ratio instead of stretching it.
static float2 fill_uv(float2 uv, float2 src, float2 dst) {
    float k = (src.x * dst.y) / (src.y * dst.x);
    float2 scale = k > 1.0f ? float2(1.0f / k, 1.0f) : float2(1.0f, k);
    return (uv - 0.5f) * scale + 0.5f;
}

static float hash(float n) { return fract(sin(n * 127.1f) * 43758.5453f); }

// Undoes the squeeze toward the bottom centre: where in the outline does this position come from?
static float2 unpinch(float2 uv, constant Params &p) {
    return float2(p.centre[0] + (uv.x - p.centre[0]) / p.pinch[0], 1.0f + (uv.y - 1.0f) / p.pinch[1]);
}

static float body(texture2d<float> mask, float2 q) {
    if (any(q < 0.0f) || any(q > 1.0f)) return 0.0f;
    return smoothstep(0.1f, 0.85f, mask.sample(smp, q).r);
}

// One set of vertical strips `width` wide. Every strip is stretched by its own random amount and
// narrows to a point. Returns the position the strip shows here, and a random number per strip.
static float3 strip(float2 q, float width, float reach, float aspect, constant Params &p) {
    float at = q.x * aspect / width, id = floor(at), across = 2.0f * fract(at) - 1.0f;
    float r = hash(id + width * 9176.0f);
    float stretch = 1.0f + reach * r * r * (1.0f - across * across);
    float slide = 0.35f * reach * (hash(id + 71.0f) - 0.5f);
    return float3(q.x, p.centre[1] + (q.y - p.centre[1]) / stretch + slide, hash(id + 193.0f));
}

// Soft light around the outline, from points spread evenly over a disc with a Gaussian falloff.
static float glow(texture2d<float> mask, float2 uv, float sigma, float aspect, constant Params &p) {
    const int COUNT = 48;
    float sum = 0.0f, total = 0.0f;
    for (int i = 0; i < COUNT; i++) {
        float r = 2.2f * sqrt((float(i) + 0.5f) / COUNT), a = float(i) * 2.39996f, w = exp(-0.5f * r * r);
        float2 q = unpinch(uv + sigma * r * float2(cos(a) / aspect, sin(a)), p);
        sum += w * (any(q < 0.0f) || q.x > 1.0f ? 0.0f : mask.sample(smp, q).r);
        total += w;
    }
    return sum / total;
}

// Even noise from -1.7 to 1.7, whose deviation is 1.
static float noise(uint2 at, uint seed) {
    uint n = (at.x * 1973u) ^ (at.y * 9277u) ^ (seed * 26699u);
    n = (n ^ 61u) ^ (n >> 16);
    n *= 9u;
    n ^= n >> 4;
    n *= 0x27d4eb2du;
    n ^= n >> 15;
    return (float(n & 0xffffu) / 65535.0f - 0.5f) * 3.4641f;
}

// `room`, `cover` and `glare` make the room without you: the room picture, in the light of now,
// where `cover` says so, and the live picture everywhere else.
kernel void composite(texture2d<float> live [[texture(0)]],
                      texture2d<float> room [[texture(1), function_constant(cloaked)]],
                      texture2d<float> mask [[texture(2), function_constant(outlined)]],
                      texture2d<float> cover [[texture(3), function_constant(cloaked)]],
                      texture2d<float> glare [[texture(4), function_constant(cloaked)]],
                      device uchar *out [[buffer(0)]],
                      constant Params &p [[buffer(1)]],
                      uint2 gid [[thread_position_in_grid]]) {
    float2 dst = float2(p.width, p.height);
    float2 src = float2(live.get_width(), live.get_height());
    float aspect = src.x / src.y;
    float2 centre = p.centre;

    float shine = 0.0f;
    if (outlined) {
        float2 middle = fill_uv((float2(gid) * 2.0f + 1.0f) / dst, src, dst);
        shine = glow(mask, middle, light ? 0.02f : 0.05f, aspect, p);
    }

    float3 sum = 0.0f;
    for (uint i = 0; i < 4; i++) {
        uint2 at = gid * 2 + uint2(i & 1, i >> 1);
        float2 uv = fill_uv((float2(at) + 0.5f) / dst, src, dst);
        float3 c, empty = 0.0f;
        if (cloaked) {
            float2 q = still ? centre + (uv - centre) * p.zoom + float2(0.0f, p.shift) : uv;
            float3 lit = room.sample(smp, q).rgb * glare.sample(smp, q).rgb * LIGHT_RANGE;
            empty = mix(live.sample(smp, q).rgb, saturate(lit + p.grain * noise(at, p.seed)), cover.sample(smp, q).r);
        }
        if (untouched) {
            c = live.sample(smp, uv).rgb;
        } else if (still) {
            c = empty;
        } else if (light) {
            float a = mask.sample(smp, uv).r;
            c = mix(live.sample(smp, uv).rgb, WHITE, 0.55f * a) + 1.3f * max(shine - a, 0.0f) * CORAL;
        } else if (tear) {
            // Where the body was, the room shows. Strips of the body, bright at their tips, go on top.
            c = empty + 0.45f * shine * CORAL;
            for (int layer = 0; layer < 2; layer++) {
                float3 s = strip(uv, layer == 0 ? 0.016f : 0.007f, p.streak * (1.0f + layer), aspect, p);
                float a = body(mask, s.xy) * step(layer == 0 ? 0.22f : 0.45f, s.z);
                float moved = saturate(abs(s.y - uv.y) * 9.0f);
                c = mix(c, mix(live.sample(smp, s.xy).rgb, WHITE, 0.25f + 0.6f * moved), a);
            }
        } else if (silhouette) {
            float2 q = unpinch(uv, p);
            float squeeze = p.pinch[0];
            float a = body(mask, q);
            if (squeeze < 1.0f) {
                // Falls apart into strips from the outside in.
                float side = abs(uv.x - centre.x) * aspect / 0.16f;
                float keep = strip(uv, 0.008f, 0.0f, aspect, p).z;
                a *= step(side, 0.35f + 1.1f * keep);
            }
            for (int layer = 0; layer < 2; layer++) {
                float3 s = strip(uv, layer == 0 ? 0.013f : 0.006f, p.streak * (1.0f + layer), aspect, p);
                a = max(a, body(mask, unpinch(s.xy, p)) * step(0.4f, s.z));
            }
            c = mix(empty, WHITE, a) + 0.7f * shine * CORAL;
        } else {
            float2 d = abs(uv - centre) * float2(aspect, 1.0f);
            float line = exp(-d.x / 0.0035f) * exp(-d.y * d.y / 0.09f);
            float arm = exp(-d.y / 0.0037f - d.x / 0.085f) + exp(-d.x / 0.0046f - d.y / 0.16f);
            float core = exp(-dot(d, d) / 0.0008f);
            c = empty + (0.7f * line + arm + core) * (0.8f * WHITE + 0.3f * CORAL);
        }
        c = saturate(c);
        sum += c;
        // BT.709, limited range.
        out[at.y * p.width + at.x] = uchar(round(16.0f + 219.0f * dot(c, float3(0.2126f, 0.7152f, 0.0722f))));
    }
    float3 rgb = sum / 4.0f;
    float y = dot(rgb, float3(0.2126f, 0.7152f, 0.0722f));
    uint luma = p.width * p.height, cell = gid.y * (p.width / 2) + gid.x;
    out[luma + cell] = uchar(round(128.0f + 224.0f * (rgb.b - y) / 1.8556f));
    out[luma + luma / 4 + cell] = uchar(round(128.0f + 224.0f * (rgb.r - y) / 1.5748f));
}
"#;

/// Where the body collapses to, from 0 to 1: under the head, and a bit above the middle of the
/// visible body. `None` if the outline is empty.
fn body_centre(outline: &[[u8; 1]]) -> Option<[f32; 2]> {
    let people = |row: usize| (0..COLS).filter(move |col| outline[row * COLS + col][0] > 127);
    if outline.is_empty() {
        return None;
    }
    let top = (0..ROWS).find(|&row| people(row).count() > 2)?;
    let head: Vec<usize> = (top..top + (ROWS - top).div_ceil(3)).flat_map(people).collect();
    let x = head.iter().sum::<usize>() as f32 / head.len() as f32;
    let top = top as f32 / ROWS as f32;
    Some([(x + 0.5) / COLS as f32, top + (1.0 - top) * 0.42])
}

#[repr(C)]
#[derive(Copy, Clone)]
struct MTLSize {
    width: usize,
    height: usize,
    depth: usize,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct MTLRegion {
    origin: [usize; 3],
    size: MTLSize,
}

pub struct MetalCompositor {
    device: Id,
    queue: Id,
    /// One per `Look`, in order.
    pipelines: [Id; LOOKS.len()],
    /// I420 output in memory shared by the CPU and GPU.
    out: Id,
    width: usize,
    height: usize,
    /// Picture of the empty room, null until there is one.
    room: Cell<Id>,
    cloak: RefCell<Option<Cloak>>,
    /// `Cloak::cover` and `Cloak::light` for the GPU.
    cover: Id,
    light: Id,
    centre: Cell<[f32; 2]>,
    seed: Cell<u32>,
}

unsafe fn release(obj: Id) {
    if !obj.is_null() {
        let _: () = msg_send![obj, sel("release") => ()];
    }
}

unsafe fn describe(err: Id) -> String {
    if err.is_null() {
        return "unknown error".into();
    }
    let text: Id = msg_send![err, sel("localizedDescription") => Id];
    let utf8: *const c_char = msg_send![text, sel("UTF8String") => *const c_char];
    if utf8.is_null() { "unknown error".into() } else { CStr::from_ptr(utf8).to_string_lossy().into_owned() }
}

impl MetalCompositor {
    /// `width` and `height` must be even. Panics if there is no Metal device or the built-in shader
    /// fails to compile.
    pub fn new(width: usize, height: usize) -> Self {
        assert!(width % 2 == 0 && height % 2 == 0, "I420 needs even dimensions");
        let _pool = AutoreleasePool::new();
        unsafe {
            let device = MTLCreateSystemDefaultDevice();
            assert!(!device.is_null(), "no Metal device available");
            let queue: Id = msg_send![device, sel("newCommandQueue") => Id];

            let mut err: Id = null_mut();
            let library: Id = msg_send![
                device, sel("newLibraryWithSource:options:error:"),
                nsstring(SHADER) : Id, null_mut() : Id, &mut err : *mut Id => Id
            ];
            assert!(!library.is_null(), "shader compilation failed: {}", describe(err));
            let pipelines = LOOKS.map(|look| Self::pipeline(device, library, look));
            release(library);

            let out: Id = msg_send![
                device, sel("newBufferWithLength:options:"),
                (width * height * 3 / 2) : usize, MTL_BUFFER_OPTIONS : usize => Id
            ];
            assert!(!out.is_null(), "could not allocate the output buffer");
            let texture = |format, w, h| -> Id {
                let desc = Self::descriptor(format, w, h, MTL_USAGE_SHADER_READ);
                let texture: Id = msg_send![device, sel("newTextureWithDescriptor:"), desc : Id => Id];
                assert!(!texture.is_null(), "could not allocate a texture");
                texture
            };
            Self {
                device,
                queue,
                pipelines,
                out,
                width,
                height,
                room: Cell::new(null_mut()),
                cloak: RefCell::new(None),
                cover: texture(MTL_FORMAT_R8_UNORM, COLS, ROWS),
                light: texture(MTL_FORMAT_RGBA16_UNORM, LIGHT_COLS, LIGHT_ROWS),
                centre: Cell::new([0.5, 0.42]),
                seed: Cell::new(0),
            }
        }
    }

    unsafe fn pipeline(device: Id, library: Id, look: Look) -> Id {
        let look = look as u32;
        let mut err: Id = null_mut();
        let constants: Id = msg_send![cls("MTLFunctionConstantValues"), sel("new") => Id];
        let _: () = msg_send![
            constants, sel("setConstantValue:type:atIndex:"),
            &look : *const u32, MTL_DATA_TYPE_UINT : usize, 0usize : usize => ()
        ];
        let func: Id = msg_send![
            library, sel("newFunctionWithName:constantValues:error:"),
            nsstring("composite") : Id, constants : Id, &mut err : *mut Id => Id
        ];
        assert!(!func.is_null(), "shader specialization failed: {}", describe(err));
        let pipeline: Id = msg_send![
            device, sel("newComputePipelineStateWithFunction:error:"), func : Id, &mut err : *mut Id => Id
        ];
        assert!(!pipeline.is_null(), "compute pipeline creation failed: {}", describe(err));
        release(func);
        release(constants);
        pipeline
    }

    unsafe fn descriptor(format: usize, width: usize, height: usize, usage: usize) -> Id {
        let desc: Id = msg_send![
            cls("MTLTextureDescriptor"),
            sel("texture2DDescriptorWithPixelFormat:width:height:mipmapped:"),
            format : usize, width : usize, height : usize, false : bool => Id
        ];
        let _: () = msg_send![desc, sel("setUsage:"), usage : usize => ()];
        desc
    }

    /// Zero-copy texture over the buffer's IOSurface, or null if it has none. Caller releases.
    unsafe fn wrap(&self, buf: CVPixelBufferRef, format: usize, usage: usize) -> Id {
        let surface = if buf.is_null() { null_mut() } else { CVPixelBufferGetIOSurface(buf) };
        if surface.is_null() {
            return null_mut();
        }
        let desc = Self::descriptor(format, CVPixelBufferGetWidth(buf), CVPixelBufferGetHeight(buf), usage);
        msg_send![
            self.device, sel("newTextureWithDescriptor:iosurface:plane:"),
            desc : Id, surface : *mut c_void, 0usize : usize => Id
        ]
    }

    /// Commits and blocks until the GPU is done. Returns whether it succeeded.
    unsafe fn finish(cmd: Id) -> bool {
        let _: () = msg_send![cmd, sel("commit") => ()];
        let _: () = msg_send![cmd, sel("waitUntilCompleted") => ()];
        let status: usize = msg_send![cmd, sel("status") => usize];
        if status != MTL_COMMAND_BUFFER_COMPLETED {
            let err: Id = msg_send![cmd, sel("error") => Id];
            eprintln!("[metal] command buffer failed: {}", describe(err));
            return false;
        }
        true
    }

    /// Replaces the picture of the empty room with `pixels`, BGRA.
    pub fn set_room(&self, pixels: &[Pixel], width: usize, height: usize) {
        assert_eq!(pixels.len(), width * height);
        let _pool = AutoreleasePool::new();
        unsafe {
            let desc = Self::descriptor(MTL_FORMAT_BGRA8_UNORM, width, height, MTL_USAGE_SHADER_READ);
            let texture: Id = msg_send![self.device, sel("newTextureWithDescriptor:"), desc : Id => Id];
            assert!(!texture.is_null(), "could not allocate the room texture");
            Self::upload(texture, pixels, width);
            release(self.room.replace(texture));
        }
        let mut cloak = self.cloak.borrow_mut();
        match cloak.as_mut() {
            Some(cloak) => cloak.set_room(pixels, width, height),
            None => *cloak = Some(Cloak::new(pixels, width, height)),
        }
    }

    /// Percentage of the room around you that was live in the last picture without you.
    pub fn live_percent(&self) -> usize {
        self.cloak.borrow().as_ref().map_or(0, Cloak::live_percent)
    }

    /// Fills a texture that the GPU is not using.
    unsafe fn upload<T: Copy>(texture: Id, texels: &[T], width: usize) {
        let all = MTLRegion { origin: [0; 3], size: MTLSize { width, height: texels.len() / width, depth: 1 } };
        let _: () = msg_send![
            texture, sel("replaceRegion:mipmapLevel:withBytes:bytesPerRow:"),
            all : MTLRegion, 0usize : usize, texels.as_ptr() : *const T, (width * size_of::<T>()) : usize => ()
        ];
    }

    /// Renders one I420 frame. Every shot but `Live` needs `mask`, the outline of the person, and a
    /// room picture. `Room` and `Shudder` do without the outline by showing only the room picture.
    /// `foreground` is what `Matting` found, or empty.
    /// Returns `None` if an input is missing or the GPU failed.
    ///
    /// # Safety
    /// Buffers must be valid and IOSurface-backed: `live` BGRA, `mask` 8-bit.
    pub unsafe fn render(&self, live: CVPixelBufferRef, mask: Option<CVPixelBufferRef>, foreground: &[[u8; 1]], shot: Shot) -> Option<Vec<u8>> {
        let _pool = AutoreleasePool::new();
        let mask = mask.unwrap_or(null_mut());
        let mut grain = 0.0;
        if shot != Shot::Live {
            let mut cloak = self.cloak.borrow_mut();
            let cloak = cloak.as_mut()?;
            let outline = sample::<1>(mask, COLS, ROWS);
            cloak.update(&outline, foreground, &sample::<4>(live, COLS * FINE, ROWS * FINE));
            Self::upload(self.cover, &cloak.cover, COLS);
            let texel = |l: &[f32; 3]| [l[0], l[1], l[2], 0.0].map(|v| (v / LIGHT_RANGE * 65535.0) as u16);
            Self::upload(self.light, &cloak.light.iter().map(texel).collect::<Vec<_>>(), LIGHT_COLS);
            // Scaling the camera image down to the output takes away some of its noise.
            grain = 0.7 * cloak.noise / 255.0;
            if shot.is_flash() {
                self.centre.set(body_centre(&outline).unwrap_or([0.5, 0.42]));
            }
        } else if let Some(cloak) = self.cloak.borrow_mut().as_mut() {
            cloak.rest();
        }

        self.seed.set(self.seed.get().wrapping_add(1));
        let mut params = Params {
            width: self.width as u32,
            height: self.height as u32,
            centre: self.centre.get(),
            pinch: [1.0; 2],
            streak: 0.0,
            zoom: 1.0,
            shift: 0.0,
            grain,
            seed: self.seed.get(),
        };
        let look = match shot {
            Shot::Live => Look::Live,
            Shot::Room => Look::Room,
            Shot::Shudder(n) => {
                let swing = (-f32::from(n) / 2.6).exp() * (1.5 * f32::from(n)).cos();
                params.zoom = 1.0 + 0.011 * swing;
                params.shift = 0.003 * swing;
                Look::Room
            }
            Shot::Light => Look::Light,
            Shot::Tear => {
                params.streak = 0.45;
                Look::Tear
            }
            Shot::White => {
                params.streak = 0.22;
                Look::Silhouette
            }
            Shot::Pinch => {
                params.streak = 0.4;
                params.pinch = [0.34, 0.86];
                Look::Silhouette
            }
            Shot::Glint => Look::Glint,
        };

        let live_tex = self.wrap(live, MTL_FORMAT_BGRA8_UNORM, MTL_USAGE_SHADER_READ);
        let mask_tex = self.wrap(mask, MTL_FORMAT_R8_UNORM, MTL_USAGE_SHADER_READ);
        let mut textures = vec![(0, live_tex)];
        if matches!(look, Look::Light | Look::Tear | Look::Silhouette) {
            textures.push((2, mask_tex));
        }
        if !matches!(look, Look::Live | Look::Light) {
            textures.extend([(1, self.room.get()), (3, self.cover), (4, self.light)]);
        }
        let frame = textures.iter().all(|(_, t)| !t.is_null()).then(|| self.dispatch(look, &textures, &params)).flatten();
        release(live_tex);
        release(mask_tex);
        frame
    }

    unsafe fn dispatch(&self, look: Look, textures: &[(usize, Id)], params: &Params) -> Option<Vec<u8>> {
        let pipeline = self.pipelines[look as usize];
        // Everything bound here stays alive until `finish` returns, so Metal need not retain it.
        let cmd: Id = msg_send![self.queue, sel("commandBufferWithUnretainedReferences") => Id];
        let enc: Id = msg_send![cmd, sel("computeCommandEncoder") => Id];
        let _: () = msg_send![enc, sel("setComputePipelineState:"), pipeline : Id => ()];
        for &(slot, tex) in textures {
            let _: () = msg_send![enc, sel("setTexture:atIndex:"), tex : Id, slot : usize => ()];
        }
        let _: () = msg_send![
            enc, sel("setBuffer:offset:atIndex:"), self.out : Id, 0usize : usize, 0usize : usize => ()
        ];
        let _: () = msg_send![
            enc, sel("setBytes:length:atIndex:"),
            params : *const Params, core::mem::size_of::<Params>() : usize, 1usize : usize => ()
        ];
        let grid = MTLSize { width: self.width / 2, height: self.height / 2, depth: 1 };
        let tw: usize = msg_send![pipeline, sel("threadExecutionWidth") => usize];
        let max: usize = msg_send![pipeline, sel("maxTotalThreadsPerThreadgroup") => usize];
        let group = MTLSize { width: tw, height: (max / tw).max(1), depth: 1 };
        let _: () = msg_send![
            enc, sel("dispatchThreads:threadsPerThreadgroup:"), grid : MTLSize, group : MTLSize => ()
        ];
        let _: () = msg_send![enc, sel("endEncoding") => ()];
        if !Self::finish(cmd) {
            return None;
        }
        let pixels: *const u8 = msg_send![self.out, sel("contents") => *const u8];
        Some(std::slice::from_raw_parts(pixels, self.width * self.height * 3 / 2).to_vec())
    }
}

impl Drop for MetalCompositor {
    fn drop(&mut self) {
        unsafe {
            self.pipelines.into_iter().for_each(|p| release(p));
            for obj in [self.room.get(), self.cover, self.light, self.out, self.queue, self.device] {
                release(obj);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_body_centre_under_the_head() {
        // Head in columns 30..40 from row 18 down, a wide arm lower on the right.
        let outline: Vec<[u8; 1]> = (0..ROWS * COLS)
            .map(|i| (i / COLS, i % COLS))
            .map(|(r, c)| [if r >= 18 && ((30..40).contains(&c) || (r > 50 && c >= 30)) { 255 } else { 0 }])
            .collect();
        let [x, y] = body_centre(&outline).unwrap();
        assert!((x - 35.0 / COLS as f32).abs() < 0.01, "{x}");
        assert!((y - (0.25 + 0.75 * 0.42)).abs() < 0.01, "{y}");
        assert_eq!(body_centre(&vec![[0]; ROWS * COLS]), None);
    }
}
