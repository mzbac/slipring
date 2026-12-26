//! Takes the picture of the empty room: once nobody is in view and nothing moves.
//!
//! A picture with anyone in it would make vanishing pointless, so there is no way past that check.

use crate::vision::CVPixelBufferRef;
use std::time::{Duration, Instant};

/// BGRA.
pub type Pixel = [u8; 4];

extern "C" {
    fn CVPixelBufferLockBaseAddress(buf: CVPixelBufferRef, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buf: CVPixelBufferRef, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(buf: CVPixelBufferRef) -> *mut u8;
    fn CVPixelBufferGetBytesPerRow(buf: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetWidth(buf: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetHeight(buf: CVPixelBufferRef) -> usize;
}

/// Coarse grid on which pictures and outlines are compared.
pub const COLS: usize = 128;
pub const ROWS: usize = 72;

/// How long the room must be empty and still.
const STILL: Duration = Duration::from_secs(1);
/// How long to insist on stillness before accepting a room where something always moves.
const PATIENCE: Duration = Duration::from_secs(30);

/// Brightness is compared in tiles, so that camera noise does not look like movement.
const TILE_COLS: usize = 48;
const TILE_ROWS: usize = 27;
const TILES: usize = TILE_COLS * TILE_ROWS;
/// Change in brightness, of 255, that counts as movement in a tile.
const MOVED: u8 = 9;
/// Moving tiles to put up with, such as a blinking lamp.
const RESTLESS: usize = TILES / 130;

/// Averages the pixels of a BGRA or 8-bit buffer around each point of a `w` by `h` grid. Empty if
/// the buffer cannot be read.
///
/// # Safety
/// `buf` must be null or a valid `CVPixelBufferRef` with `N` bytes per pixel.
pub unsafe fn sample<const N: usize>(buf: CVPixelBufferRef, w: usize, h: usize) -> Vec<[u8; N]> {
    if buf.is_null() || CVPixelBufferLockBaseAddress(buf, 1) != 0 {
        return Vec::new();
    }
    let base = CVPixelBufferGetBaseAddress(buf).cast_const();
    let stride = CVPixelBufferGetBytesPerRow(buf);
    let (bw, bh) = (CVPixelBufferGetWidth(buf), CVPixelBufferGetHeight(buf));
    let mut out = Vec::new();
    if !base.is_null() {
        out.reserve(w * h);
        let columns: Vec<(usize, usize)> = (0..w).map(|x| ((4 * x + 1) * bw / (4 * w) * N, (4 * x + 3) * bw / (4 * w) * N)).collect();
        for y in 0..h {
            let row = |quarter: usize| base.add((4 * y + quarter) * bh / (4 * h) * stride);
            let (above, below) = (row(1), row(3));
            out.extend(columns.iter().map(|&(left, right)| -> [u8; N] {
                std::array::from_fn(|c| {
                    let at = |row: *const u8, x: usize| u16::from(*row.add(x + c));
                    ((at(above, left) + at(above, right) + at(below, left) + at(below, right)) / 4) as u8
                })
            }));
        }
    }
    CVPixelBufferUnlockBaseAddress(buf, 1);
    out
}

/// Averages a picture down to a smaller size, given as width and height.
pub fn shrink(pixels: &[Pixel], (w, h): (usize, usize), (to_w, to_h): (usize, usize)) -> Vec<Pixel> {
    assert!(pixels.len() == w * h && w >= to_w && h >= to_h);
    (0..to_w * to_h)
        .map(|i| {
            let (x, y) = (i % to_w, i / to_w);
            let mut sum = [0u32; 4];
            let mut n = 0;
            for row in y * h / to_h..(y + 1) * h / to_h {
                for p in &pixels[row * w + x * w / to_w..row * w + (x + 1) * w / to_w] {
                    (0..4).for_each(|c| sum[c] += u32::from(p[c]));
                    n += 1;
                }
            }
            sum.map(|s| ((s + n / 2) / n) as u8)
        })
        .collect()
}

/// How much brighter `now` is than `before`, per color (BGR), over the usable points of two grids.
/// `None` if there are too few of them.
pub fn light_change(now: &[Pixel], before: &[Pixel], usable: impl Fn(usize) -> bool) -> Option<[f32; 3]> {
    let mut gain = [1.0; 3];
    for (c, gain) in gain.iter_mut().enumerate() {
        let mut ratios: Vec<f32> = (0..now.len().min(before.len()))
            .filter(|&i| usable(i) && (16..240).contains(&now[i][c]) && (16..240).contains(&before[i][c]))
            .map(|i| f32::from(now[i][c]) / f32::from(before[i][c]))
            .collect();
        if ratios.len() < COLS * ROWS / 20 {
            return None;
        }
        // The median ignores things that moved in the meantime.
        let middle = ratios.len() / 2;
        *gain = ratios.select_nth_unstable_by(middle, f32::total_cmp).1.clamp(0.5, 2.0);
    }
    Some(gain)
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    /// The empty room, averaged over the last second to remove the camera's noise.
    Ready(Vec<Pixel>),
    /// Empty so far, but not for long enough.
    Wait,
    Person,
    Moving,
}

pub struct RoomCapture {
    w: usize,
    h: usize,
    started: Instant,
    empty_since: Option<Instant>,
    /// When the room last came to rest, and how it looked then.
    still: Option<(Instant, [u8; TILES])>,
    /// Everything seen since then, added up.
    sums: Vec<[u32; 3]>,
    frames: u32,
}

impl RoomCapture {
    /// Expects and returns pictures of `w` by `h` pixels.
    pub fn new(w: usize, h: usize, now: Instant) -> Self {
        Self { w, h, started: now, empty_since: None, still: None, sums: vec![[0; 3]; w * h], frames: 0 }
    }

    pub fn waiting(&self, now: Instant) -> Duration {
        now - self.started
    }

    /// Feed every frame.
    pub fn update(&mut self, person: bool, picture: &[Pixel], now: Instant) -> Verdict {
        assert_eq!(picture.len(), self.w * self.h);
        if person {
            self.empty_since = None;
            self.still = None;
            return Verdict::Person;
        }
        let empty_for = now - *self.empty_since.get_or_insert(now);
        let tiles = self.tiles(picture);
        let first = self.still.is_none();
        let resting = self.still.filter(|(_, before)| moving_tiles(before, &tiles) <= RESTLESS);
        if resting.is_none() {
            self.still = Some((now, tiles));
            self.sums.fill([0; 3]);
            self.frames = 0;
        }
        for (sum, pixel) in self.sums.iter_mut().zip(picture) {
            (0..3).for_each(|c| sum[c] += u32::from(pixel[c]));
        }
        self.frames += 1;

        let rested = resting.is_some_and(|(since, _)| now - since >= STILL);
        if rested || (self.waiting(now) >= PATIENCE && empty_for >= STILL) {
            let n = self.frames;
            let average = |s: &[u32; 3]| [s[0], s[1], s[2], 255 * n].map(|v| ((v + n / 2) / n) as u8);
            return Verdict::Ready(self.sums.iter().map(average).collect());
        }
        if resting.is_some() || first { Verdict::Wait } else { Verdict::Moving }
    }

    fn tiles(&self, picture: &[Pixel]) -> [u8; TILES] {
        const N: usize = 8;
        std::array::from_fn(|i| {
            let mut sum = 0;
            for j in 0..N * N {
                let x = (i % TILE_COLS * N + j % N) * self.w / (TILE_COLS * N);
                let y = (i / TILE_COLS * N + j / N) * self.h / (TILE_ROWS * N);
                let [b, g, r, _] = picture[y * self.w + x].map(u32::from);
                sum += b * 29 + g * 150 + r * 77;
            }
            (sum / (N * N) as u32 / 256) as u8
        })
    }
}

fn moving_tiles(a: &[u8; TILES], b: &[u8; TILES]) -> usize {
    a.iter().zip(b).filter(|(a, b)| a.abs_diff(**b) > MOVED).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 192;
    const H: usize = 108;

    struct Rig {
        capture: RoomCapture,
        now: Instant,
    }

    impl Rig {
        fn new() -> Self {
            let now = Instant::now();
            Self { capture: RoomCapture::new(W, H, now), now }
        }

        /// Feeds `seconds` of video at 30 fps and returns the last verdict.
        fn run(&mut self, seconds: f32, person: bool, brightness: impl Fn(usize, usize) -> u8) -> Verdict {
            let mut last = Verdict::Wait;
            for frame in 0..(seconds * 30.0) as usize {
                self.now += Duration::from_micros(33_334);
                let picture: Vec<Pixel> = (0..W * H).map(|i| [brightness(frame, i), 100, 50, 255]).collect();
                last = self.capture.update(person, &picture, self.now);
            }
            last
        }
    }

    #[test]
    fn never_takes_the_picture_with_someone_in_it() {
        let mut rig = Rig::new();
        assert_eq!(rig.run(60.0, true, |_, _| 90), Verdict::Person);
        // Not in the instant they leave either, however long it took.
        assert_eq!(rig.run(0.9, false, |_, _| 90), Verdict::Wait);
        assert_eq!(rig.run(0.3, false, |_, _| 90), Verdict::Ready(vec![[90, 100, 50, 255]; W * H]));
        // Walking back in too early starts it over.
        let mut rig = Rig::new();
        rig.run(0.9, false, |_, _| 90);
        rig.run(0.1, true, |_, _| 90);
        assert_eq!(rig.run(0.9, false, |_, _| 90), Verdict::Wait);
    }

    #[test]
    fn averages_out_camera_noise() {
        let mut rig = Rig::new();
        let noise = |frame: usize, i: usize| 90 + ((frame * 7919 + i * 104_729) % 41) as u8;
        let Verdict::Ready(picture) = rig.run(1.2, false, noise) else { panic!("noise must not count as movement") };
        assert!(picture.iter().all(|p| p[0].abs_diff(110) <= 8), "still noisy");
    }

    #[test]
    fn waits_for_stillness_but_not_forever() {
        let mut rig = Rig::new();
        let flicker = |frame: usize, _: usize| if frame % 2 == 0 { 0 } else { 255 };
        assert_eq!(rig.run(29.0, false, flicker), Verdict::Moving);
        assert!(matches!(rig.run(2.0, false, flicker), Verdict::Ready(_)));
    }

    #[test]
    fn light_change_ignores_the_person() {
        let n = COLS * ROWS;
        let before = vec![[100, 100, 100, 255]; n];
        let now: Vec<Pixel> = (0..n).map(|i| if i % COLS < 50 { [20, 20, 230, 255] } else { [90, 100, 120, 255] }).collect();
        let gain = light_change(&now, &before, |i| i % COLS >= 50).unwrap();
        assert!((gain[0] - 0.9).abs() < 0.01 && (gain[1] - 1.0).abs() < 0.01 && (gain[2] - 1.2).abs() < 0.01, "{gain:?}");
        assert_eq!(light_change(&now, &before, |_| false), None);
    }
}
