//! Notices when the camera has moved since the picture of the empty room was taken, as when the
//! lid of a laptop is touched, and bends the picture to fit again.

use crate::room::{shrink, Pixel, COLS, ROWS};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};

/// Size of the pictures to compare. Three times halved it must still be whole.
pub const W: usize = 640;
pub const H: usize = 360;

/// Farthest move to look for, in pixels of the smallest pictures, 80 by 45.
const FARTHEST: isize = 10;
/// Cells around the person that say nothing about the room.
const MARGIN: usize = 5;
/// How alike the room must look, from 0 to 1, to believe that it is the same one.
const ALIKE: f32 = 0.5;
/// Moves below this many pixels of a `W` by `H` picture are not worth it.
const NOTICEABLE: f32 = 0.6;

/// Where each point of the live picture is found in the room picture: a perspective transform, less
/// the identity. Coordinates are from the centre, in half widths.
pub type Warp = [f32; 8];

fn apply(p: &Warp, x: f32, y: f32) -> (f32, f32, f32) {
    let d = 1.0 + p[6] * x + p[7] * y;
    (((1.0 + p[0]) * x + p[1] * y + p[2]) / d, (p[3] * x + (1.0 + p[4]) * y + p[5]) / d, d)
}

/// The most any corner moves between two warps, in pixels of a `W` by `H` picture.
fn distance(a: &Warp, b: &Warp) -> f32 {
    let y = H as f32 / W as f32;
    [(-1.0, -y), (1.0, -y), (-1.0, y), (1.0, y)]
        .map(|(x, y)| {
            let ((ax, ay, _), (bx, by, _)) = (apply(a, x, y), apply(b, x, y));
            (ax - bx).hypot(ay - by) * (W / 2) as f32
        })
        .into_iter()
        .fold(0.0, f32::max)
}

/// A picture reduced to its fine structure, which the light does not change.
struct Plane {
    w: usize,
    h: usize,
    v: Vec<f32>,
}

impl Plane {
    /// The picture at full size and halved up to three times, largest first.
    fn pyramid(pixels: &[Pixel]) -> Vec<Plane> {
        let log = |p: &Pixel| (0.11 * f32::from(p[0]) + 0.59 * f32::from(p[1]) + 0.3 * f32::from(p[2]) + 10.0).ln();
        let mut level = Plane { w: W, h: H, v: pixels.iter().map(log).collect() };
        let mut out = Vec::new();
        for _ in 0..4 {
            let half = level.halved();
            out.push(level.without_light());
            level = half;
        }
        out
    }

    fn halved(&self) -> Plane {
        let (w, h) = (self.w / 2, self.h / 2);
        let at = |x: usize, y: usize| self.v[y * self.w + x];
        let v = (0..w * h).map(|i| (2 * (i % w), 2 * (i / w))).map(|(x, y)| (at(x, y) + at(x + 1, y) + at(x, y + 1) + at(x + 1, y + 1)) / 4.0);
        Plane { w, h, v: v.collect() }
    }

    /// Subtracts the average of the surroundings.
    fn without_light(self) -> Plane {
        const R: usize = 5;
        let line = |v: &[f32], n: usize, step: usize, start: usize, out: &mut [f32]| {
            let mut sums = vec![0.0f32; n + 1];
            for i in 0..n {
                sums[i + 1] = sums[i] + v[start + i * step];
            }
            for i in 0..n {
                let (a, b) = (i.saturating_sub(R), (i + R + 1).min(n));
                out[start + i * step] = (sums[b] - sums[a]) / (b - a) as f32;
            }
        };
        let (mut across, mut both) = (vec![0.0; self.v.len()], vec![0.0; self.v.len()]);
        (0..self.h).for_each(|y| line(&self.v, self.w, 1, y * self.w, &mut across));
        (0..self.w).for_each(|x| line(&across, self.h, self.w, x, &mut both));
        Plane { w: self.w, h: self.h, v: self.v.iter().zip(&both).map(|(v, b)| v - b).collect() }
    }

    /// Value and slope at a point given in pixels, or `None` outside.
    fn at(&self, x: f32, y: f32) -> Option<(f32, f32, f32)> {
        if !(x >= 0.0 && y >= 0.0 && x < (self.w - 1) as f32 && y < (self.h - 1) as f32) {
            return None;
        }
        let (i, fx, fy) = (y as usize * self.w + x as usize, x.fract(), y.fract());
        let (a, b, c, d) = (self.v[i], self.v[i + 1], self.v[i + self.w], self.v[i + self.w + 1]);
        let (top, bottom) = (a + fx * (b - a), c + fx * (d - c));
        Some((top + fy * (bottom - top), (b - a) * (1.0 - fy) + (d - c) * fy, bottom - top))
    }

    /// Calls `f` with the position and value of every usable point, the value and slope of `room`
    /// where `warp` puts it, and that place.
    fn compare(&self, room: &Plane, usable: &[bool], warp: &Warp, mut f: impl FnMut([f32; 2], f32, (f32, f32, f32), [f32; 3])) {
        let half = self.w as f32 / 2.0;
        let middle = self.h as f32 / 2.0;
        for y in 0..self.h {
            for x in 0..self.w {
                if !usable[y * ROWS / self.h * COLS + x * COLS / self.w] {
                    continue;
                }
                let (px, py) = ((x as f32 + 0.5 - half) / half, (y as f32 + 0.5 - middle) / half);
                let (u, v, d) = apply(warp, px, py);
                if let Some(there) = room.at(u * half + half - 0.5, v * half + middle - 0.5) {
                    f([px, py], self.v[y * self.w + x], there, [u, v, d]);
                }
            }
        }
    }

    /// From 0, nothing in common, to 1. Also 0 if too little of the pictures overlaps.
    fn likeness(&self, room: &Plane, usable: &[bool], warp: &Warp) -> f32 {
        let (mut n, mut ab, mut aa, mut bb) = (0, 0.0f32, 1e-6f32, 1e-6f32);
        self.compare(room, usable, warp, |_, a, (b, ..), _| {
            // Edges of things that came or went must not outweigh the rest.
            let (a, b) = (a.clamp(-0.3, 0.3), b.clamp(-0.3, 0.3));
            n += 1;
            ab += a * b;
            aa += a * a;
            bb += b * b;
        });
        if n < self.v.len() / 8 { 0.0 } else { (ab / (aa * bb).sqrt()).max(0.0) }
    }

    /// Improves the first `free` groups of `warp`: only the shift, or everything.
    fn refine(&self, room: &Plane, usable: &[bool], warp: &mut Warp, only_shift: bool) {
        let free: &[usize] = if only_shift { &[2, 5] } else { &[0, 1, 2, 3, 4, 5, 6, 7] };
        let half = self.w as f32 / 2.0;
        let mut scale = 0.1f32;
        for _ in 0..12 {
            let mut m = [[0.0f64; 9]; 8];
            let (mut n, mut off) = (0, 0.0f32);
            self.compare(room, usable, warp, |[x, y], here, (there, gx, gy), [u, v, d]| {
                let r = there - here;
                n += 1;
                off += r.abs();
                // What does not fit, such as a chair that turned, hardly counts.
                let weight = 1.0 / (1.0 + (r / scale).powi(2)).powi(2);
                let (gx, gy) = (gx * half / d, gy * half / d);
                let slope = gx * u + gy * v;
                let j = [gx * x, gx * y, gx, gy * x, gy * y, gy, -slope * x, -slope * y];
                for (row, &a) in free.iter().enumerate() {
                    for (col, &b) in free.iter().enumerate().skip(row) {
                        m[row][col] += f64::from(weight * j[a] * j[b]);
                    }
                    m[row][8] -= f64::from(weight * j[a] * r);
                }
            });
            if n == 0 {
                return;
            }
            scale = (1.5 * off / n as f32).max(0.01);
            let Some(step) = solve(&mut m, free.len()) else { return };
            let before = *warp;
            free.iter().zip(step).for_each(|(&i, s)| warp[i] += s as f32);
            if distance(&before, warp) < 0.02 {
                return;
            }
        }
    }
}

/// Solves the symmetric system whose upper half is in `m`, with the right side in column 8.
fn solve(m: &mut [[f64; 9]; 8], n: usize) -> Option<[f64; 8]> {
    let trace: f64 = (0..n).map(|i| m[i][i]).sum();
    for i in 0..n {
        (0..i).for_each(|j| m[i][j] = m[j][i]);
        // Keeps directions about which the picture says nothing where they are.
        m[i][i] += 1e-4 * trace / n as f64 + 1e-9;
    }
    for i in 0..n {
        let pivot = m[i][i];
        if pivot.abs() < 1e-12 {
            return None;
        }
        for row in i + 1..n {
            let k = m[row][i] / pivot;
            (i..9).for_each(|c| m[row][c] -= k * m[i][c]);
        }
    }
    let mut out = [0.0; 8];
    for i in (0..n).rev() {
        out[i] = (m[i][8] - (i + 1..n).map(|c| m[i][c] * out[c]).sum::<f64>()) / m[i][i];
    }
    out.iter().all(|v| v.is_finite()).then_some(out)
}

/// The picture of the empty room, ready to compare with.
pub struct Reference {
    pixels: Vec<Pixel>,
    w: usize,
    h: usize,
    planes: Vec<Plane>,
    warp: Warp,
}

impl Reference {
    pub fn new(pixels: Vec<Pixel>, w: usize, h: usize) -> Self {
        let planes = Plane::pyramid(&shrink(&pixels, (w, h), (W, H)));
        Self { pixels, w, h, planes, warp: [0.0; 8] }
    }

    /// Finds how the camera moved, given the live picture, `W` by `H`, and the outline of the person
    /// per cell of the grid. Returns the room picture bent to fit if that has changed noticeably.
    pub fn follow(&mut self, live: &[Pixel], person: &[[u8; 1]]) -> Option<Vec<Pixel>> {
        let usable: Vec<bool> = (0..COLS * ROWS)
            .map(|i| {
                let (x, y) = (i % COLS, i / COLS);
                let rows = y.saturating_sub(MARGIN)..(y + MARGIN + 1).min(ROWS);
                !rows.into_iter().any(|y| person[y * COLS + x.saturating_sub(MARGIN)..y * COLS + (x + MARGIN + 1).min(COLS)].iter().any(|p| p[0] > 25))
            })
            .collect();
        let live = Plane::pyramid(live);
        let now = live[1].likeness(&self.planes[1], &usable, &self.warp);

        // From where it was, and from the best place anywhere.
        let mut far = [0.0; 8];
        let mut best = 0.0;
        for dy in -FARTHEST..=FARTHEST {
            for dx in -FARTHEST..=FARTHEST {
                let mut warp = [0.0; 8];
                (warp[2], warp[5]) = (dx as f32 / 40.0, dy as f32 / 40.0);
                let likeness = live[3].likeness(&self.planes[3], &usable, &warp);
                if likeness > best {
                    (best, far) = (likeness, warp);
                }
            }
        }
        let (likeness, warp) = [self.warp, far]
            .map(|mut warp| {
                live[2].refine(&self.planes[2], &usable, &mut warp, true);
                live[1].refine(&self.planes[1], &usable, &mut warp, false);
                live[0].refine(&self.planes[0], &usable, &mut warp, false);
                (live[1].likeness(&self.planes[1], &usable, &warp), warp)
            })
            .into_iter()
            .max_by(|a, b| a.0.total_cmp(&b.0))?;
        if likeness < ALIKE || likeness < now + 0.002 || distance(&warp, &self.warp) < NOTICEABLE {
            return None;
        }
        self.warp = warp;
        Some(self.bent())
    }

    /// The room picture as the camera would see it now. Beyond its border, the border goes on.
    fn bent(&self) -> Vec<Pixel> {
        let (half, middle) = (self.w as f32 / 2.0, self.h as f32 / 2.0);
        (0..self.w * self.h)
            .map(|i| {
                let (x, y) = ((i % self.w) as f32 + 0.5, (i / self.w) as f32 + 0.5);
                let (u, v, _) = apply(&self.warp, (x - half) / half, (y - middle) / half);
                let x = (u * half + half - 0.5).clamp(0.0, (self.w - 1) as f32);
                let y = (v * half + middle - 0.5).clamp(0.0, (self.h - 1) as f32);
                let (x0, y0) = (x as usize, y as usize);
                let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
                let at = |x: usize, y: usize, c: usize| f32::from(self.pixels[y * self.w + x][c]);
                std::array::from_fn(|c| {
                    let row = |y: usize| at(x0, y, c) + x.fract() * (at(x1, y, c) - at(x0, y, c));
                    (row(y0) + y.fract() * (row(y1) - row(y0)) + 0.5) as u8
                })
            })
            .collect()
    }
}

type Look = (Vec<Pixel>, Vec<[u8; 1]>);

/// `Reference::follow` on a thread of its own, as it takes longer than a frame.
pub struct Aligner {
    looks: SyncSender<Look>,
    pictures: Receiver<Vec<Pixel>>,
}

impl Aligner {
    pub fn start(room: Vec<Pixel>, w: usize, h: usize) -> Self {
        let (looks, jobs) = sync_channel::<Look>(1);
        let (results, pictures) = sync_channel(1);
        std::thread::spawn(move || {
            let mut reference = Reference::new(room, w, h);
            for (live, person) in jobs {
                if live.len() == W * H && person.len() == COLS * ROWS {
                    if let Some(picture) = reference.follow(&live, &person) {
                        if results.send(picture).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        Self { looks, pictures }
    }

    /// Hands over a live picture, `W` by `H`, and the outline of the person. Skipped when busy.
    pub fn look(&self, live: Vec<Pixel>, person: Vec<[u8; 1]>) {
        let _ = self.looks.try_send((live, person));
    }

    /// The room picture bent to fit, if the camera has moved.
    pub fn take(&self) -> Option<Vec<Pixel>> {
        self.pictures.try_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BW: usize = 1280;
    const BH: usize = 720;

    /// A room with furniture of random sizes and colors, soft enough to have slopes.
    fn room(seed: u32) -> Vec<Pixel> {
        let mut s = seed;
        let mut next = move |n: u32| {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            s % n
        };
        let mut out = vec![[150, 160, 170, 255]; BW * BH];
        for _ in 0..70 {
            let (x, y, w, h) = (next(1200) as usize, next(680) as usize, 20 + next(200) as usize, 20 + next(200) as usize);
            let color = [40 + next(180) as u8, 40 + next(180) as u8, 40 + next(180) as u8, 255];
            for y in y..(y + h).min(BH) {
                out[y * BW + x..y * BW + (x + w).min(BW)].fill(color);
            }
        }
        out
    }

    /// What the camera sees after moving, in other light, with a person in the way.
    fn moved(room: &[Pixel], warp: Warp) -> (Vec<Pixel>, Vec<[u8; 1]>) {
        let mut reference = Reference::new(room.to_vec(), BW, BH);
        reference.warp = warp;
        let person = |x: usize, y: usize| (45..80).contains(&x) && y > 15;
        let mut live = shrink(&reference.bent(), (BW, BH), (W, H));
        for (i, p) in live.iter_mut().enumerate() {
            let cell = (i % W * COLS / W, i / W * ROWS / H);
            *p = if person(cell.0, cell.1) { [30, 30, (i % 90) as u8, 255] } else { p.map(|v| (f32::from(v) * 0.7) as u8) };
        }
        (live, (0..COLS * ROWS).map(|i| [if person(i % COLS, i / COLS) { 255 } else { 0 }]).collect())
    }

    #[test]
    fn follows_a_touched_laptop_lid() {
        let room = room(7);
        // Tilted, so that everything moves by 40 pixels, a bit turned, and with some perspective.
        for truth in [[0.0, 0.0, 0.0, 0.0, 0.0, 0.0625, 0.0, 0.03], [0.004, -0.02, 0.05, 0.02, 0.004, -0.1, 0.01, -0.02]] {
            let (live, person) = moved(&room, truth);
            let mut reference = Reference::new(room.clone(), BW, BH);
            assert!(reference.follow(&live, &person).is_some());
            assert!(distance(&reference.warp, &truth) < 0.7, "{:?} instead of {truth:?}", reference.warp);
            assert!(reference.follow(&live, &person).is_none(), "nothing moved since");
        }
    }

    #[test]
    fn stays_put_if_nothing_moved_or_nothing_fits() {
        let room = room(7);
        let (live, person) = moved(&room, [0.0; 8]);
        let mut reference = Reference::new(room, BW, BH);
        assert!(reference.follow(&live, &person).is_none());
        let (live, person) = moved(&self::room(99), [0.0; 8]);
        assert!(reference.follow(&live, &person).is_none(), "another room");
    }
}
