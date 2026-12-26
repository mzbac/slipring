//! The sounds Slipring plays to you. It never opens the microphone.

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

const BUF_FRAMES: usize = 512;
const BUF_BYTES: u32 = (BUF_FRAMES * 2 * 4) as u32;

const SFX_NONE: u8 = 0;
const SFX_TELEPORT: u8 = 1;
const SFX_BEEP: u8 = 2;
const SFX_HUM: u8 = 3;

#[repr(C)]
struct AudioStreamBasicDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct AudioQueueBuffer {
    audio_data_bytes_capacity: u32,
    audio_data: *mut c_void,
    audio_data_byte_size: u32,
    user_data: *mut c_void,
    packet_description_capacity: u32,
    packet_descriptions: *mut c_void,
    packet_description_count: u32,
}

type AudioQueueRef = *mut c_void;
type AudioQueueBufferRef = *mut AudioQueueBuffer;
type AQOutputCallback = unsafe extern "C" fn(*mut c_void, AudioQueueRef, AudioQueueBufferRef);

extern "C" {
    fn AudioQueueNewOutput(
        fmt: *const AudioStreamBasicDescription, cb: AQOutputCallback, user_data: *mut c_void,
        run_loop: *const c_void, mode: *const c_void, flags: u32, out_q: *mut AudioQueueRef,
    ) -> i32;
    fn AudioQueueAllocateBuffer(q: AudioQueueRef, cap: u32, out_buf: *mut AudioQueueBufferRef) -> i32;
    fn AudioQueueEnqueueBuffer(q: AudioQueueRef, buf: AudioQueueBufferRef, npkts: u32, pkts: *const c_void) -> i32;
    fn AudioQueueStart(q: AudioQueueRef, start_time: *const c_void) -> i32;
    fn AudioQueueStop(q: AudioQueueRef, immediate: u8) -> i32;
    fn AudioQueueDispose(q: AudioQueueRef, immediate: u8) -> i32;
}

struct Shared {
    /// Finished samples of each sound, in the order of the constants above.
    sounds: [Vec<f32>; 3],
    kind: AtomicU8,
    pos: AtomicUsize,
}

const SAMPLE_RATE: f32 = 48_000.0;

/// Renders `seconds` of a sound, faded at both ends and scaled to `peak`.
fn synth(seconds: f32, peak: f32, mut wave: impl FnMut(f32) -> f32) -> Vec<f32> {
    let n = (seconds * SAMPLE_RATE) as usize;
    let mut out: Vec<f32> = (0..n)
        .map(|i| {
            let t = i as f32 / SAMPLE_RATE;
            wave(t) * (t / 0.002).min(1.0) * ((seconds - t) / 0.02).min(1.0)
        })
        .collect();
    let loudest = out.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    out.iter_mut().for_each(|v| *v *= peak / loudest);
    out
}

fn turn(phase: f32) -> f32 {
    (core::f32::consts::TAU * phase).sin()
}

/// The "zwip": a crack of noise and a metallic tone that whips up, stutters once and hangs.
fn teleport_sound() -> Vec<f32> {
    let (mut phase, mut seed, mut last) = (0.0f32, 0x2545_F491u32, 0.0f32);
    synth(0.24, 0.5, |t| {
        let bump = |at: f32, width: f32| (-((t - at) / width).powi(2)).exp();
        let pitch = 1690.0 - 950.0 * (-t / 0.02).exp() - 330.0 * bump(0.085, 0.015);
        phase = (phase + pitch / SAMPLE_RATE).fract();
        // Xorshift noise with its low end removed.
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let raw = seed as f32 / u32::MAX as f32 * 2.0 - 1.0;
        let noise = raw - last;
        last = raw;
        let metal = (-t / 0.06).exp();
        let tone = turn(phase + 0.35 * metal * turn(2.0 * phase)) + 0.5 * metal * turn(phase) * turn(5.0 * phase);
        tone * (-t / 0.09).exp() * (1.0 + 0.5 * bump(0.085, 0.012))
            + 0.45 * noise * ((-t / 0.01).exp() + 0.5 * bump(0.085, 0.008))
    })
}

/// Two rising notes, loud enough to hear from beside the desk.
fn beep_sound() -> Vec<f32> {
    synth(0.45, 0.5, |t| {
        let (hz, since) = if t < 0.15 { (880.0, t) } else { (1320.0, t - 0.15) };
        turn(hz * t) * (-since / 0.12).exp()
    })
}

/// A little longer than the hold, so it never ends before the flash.
fn hum_sound() -> Vec<f32> {
    synth(0.5, 0.18, |t| (turn(110.0 * t) + 0.5 * turn(165.5 * t) + 0.3 * turn(331.0 * t)) * (t / 0.4).powi(2).min(1.0))
}

unsafe extern "C" fn fill(ctx: *mut c_void, q: AudioQueueRef, buf: AudioQueueBufferRef) {
    let shared = &*(ctx as *const Shared);
    let dst = (*buf).audio_data as *mut f32;
    let kind = shared.kind.load(Ordering::Acquire);
    let mut pos = shared.pos.load(Ordering::Relaxed);

    for f in 0..BUF_FRAMES {
        let mut sample = 0.0;
        if kind != SFX_NONE {
            if let Some(&v) = shared.sounds[usize::from(kind) - 1].get(pos) {
                sample = v;
                pos += 1;
            } else {
                // Over, unless a new sound was started meanwhile.
                let _ = shared.kind.compare_exchange(kind, SFX_NONE, Ordering::AcqRel, Ordering::Relaxed);
            }
        }
        *dst.add(f * 2) = sample;
        *dst.add(f * 2 + 1) = sample;
    }
    shared.pos.store(pos, Ordering::Relaxed);
    (*buf).audio_data_byte_size = BUF_BYTES;
    let _ = AudioQueueEnqueueBuffer(q, buf, 0, null());
}

pub struct Sounds {
    queue: AudioQueueRef,
    shared: Box<Shared>,
}

impl Sounds {
    /// Silent until one of the `play` methods is called, and for good if there is no speaker.
    pub fn start() -> Self {
        let fmt = AudioStreamBasicDescription {
            sample_rate: SAMPLE_RATE.into(),
            format_id: 0x6C70_636D, // 'lpcm'
            format_flags: 1 | 8,    // float, packed
            bytes_per_packet: 8,
            frames_per_packet: 1,
            bytes_per_frame: 8,
            channels_per_frame: 2,
            bits_per_channel: 32,
            reserved: 0,
        };
        let shared = Box::new(Shared {
            sounds: [teleport_sound(), beep_sound(), hum_sound()],
            kind: AtomicU8::new(SFX_NONE),
            pos: AtomicUsize::new(0),
        });
        let ctx = (&*shared as *const Shared) as *mut c_void;
        let mut queue: AudioQueueRef = null_mut();
        unsafe {
            AudioQueueNewOutput(&fmt, fill, ctx, null(), null(), 0, &mut queue);
            if !queue.is_null() {
                for _ in 0..3 {
                    let mut buf: AudioQueueBufferRef = null_mut();
                    if AudioQueueAllocateBuffer(queue, BUF_BYTES, &mut buf) == 0 {
                        fill(ctx, queue, buf);
                    }
                }
                AudioQueueStart(queue, null());
            }
        }
        Self { queue, shared }
    }

    fn trigger(&self, kind: u8) {
        self.shared.pos.store(0, Ordering::Relaxed);
        self.shared.kind.store(kind, Ordering::Release);
    }

    pub fn play_teleport(&self) {
        self.trigger(SFX_TELEPORT);
    }

    /// Rises while the gesture is held.
    pub fn play_hum(&self) {
        self.trigger(SFX_HUM);
    }

    pub fn stop_hum(&self) {
        let _ = self.shared.kind.compare_exchange(SFX_HUM, SFX_NONE, Ordering::AcqRel, Ordering::Relaxed);
    }

    pub fn play_beep(&self) {
        self.trigger(SFX_BEEP);
    }
}

impl Drop for Sounds {
    fn drop(&mut self) {
        if !self.queue.is_null() {
            unsafe {
                AudioQueueStop(self.queue, 1);
                AudioQueueDispose(self.queue, 1);
            }
        }
    }
}
