//! Decides, for every frame, which parts of the live picture to replace with the empty room.
//!
//! The person's outline alone is not enough: the model misses sleeves at the edge, and knows
//! nothing of the chair that turned or the cup in a hand. But the empty room is known, so whatever
//! is new in it and touches the person goes too. Everything else stays live, new or not.

use crate::room::{light_change, shrink, Pixel, COLS, ROWS};

const CELLS: usize = COLS * ROWS;
/// The live picture is sampled this many times finer than the grid, to average out noise.
pub const FINE: usize = 2;
/// Light is matched per block of this many cells squared.
const BLOCK: usize = 4;
pub const LIGHT_COLS: usize = COLS / BLOCK;
pub const LIGHT_ROWS: usize = ROWS / BLOCK;

/// Outline strength, of 255, that already counts as person: better too much than a floating hand.
const FAINT: u8 = 25;
/// Cells to hide around the person, for hair and blurred edges, and around their things.
const PERSON_MARGIN: usize = 3;
const THING_MARGIN: usize = 2;
/// Something new this many cells from the person still belongs to them.
const REACH: usize = 6;
/// Differences in color count up to this many cells from the person, mostly for their shadow.
/// Farther off they mean little: the light changes, and the camera moves.
const SHADOW: usize = 10;
/// Difference in color, of 255, that noise and slightly shifted edges do not reach.
const TOLERANCE: f32 = 16.0;
/// What was hidden fades back to live by this much of 255 per frame.
const FADE: u8 = 32;

pub struct Cloak {
    room: Vec<Pixel>,
    /// How much an edge that moves by a fraction of a cell can change each cell.
    contrast: Vec<f32>,
    gain: [f32; 3],
    hidden: Vec<bool>,
    /// Number of cells the person takes up.
    taken: usize,
    /// Whether the next frame has nothing on screen to blend with.
    fresh: bool,
    last: Vec<Pixel>,
    /// 255 where the room picture replaces the live one.
    pub cover: Vec<u8>,
    /// How much brighter the light is now than in the room picture, red first.
    pub light: Vec<[f32; 3]>,
    /// Noise of the camera, in brightness of 255, so that the room picture can be given the same.
    pub noise: f32,
}

impl Cloak {
    /// `pixels` is the picture of the empty room, `w` by `h`.
    pub fn new(pixels: &[Pixel], w: usize, h: usize) -> Self {
        let mut cloak = Self {
            room: Vec::new(),
            contrast: Vec::new(),
            gain: [1.0; 3],
            hidden: vec![false; CELLS],
            taken: 0,
            fresh: true,
            last: Vec::new(),
            cover: vec![255; CELLS],
            light: vec![[1.0; 3]; LIGHT_COLS * LIGHT_ROWS],
            noise: 0.0,
        };
        cloak.set_room(pixels, w, h);
        cloak
    }

    /// Goes on with another picture of the room.
    pub fn set_room(&mut self, pixels: &[Pixel], w: usize, h: usize) {
        let room = shrink(pixels, (w, h), (COLS, ROWS));
        self.contrast = (0..CELLS)
            .map(|i| {
                let around = || square(i, 1).map(|j| room[j]);
                (0..3).map(|c| around().map(|p| p[c]).max().unwrap() - around().map(|p| p[c]).min().unwrap()).max().unwrap()
            })
            .map(|range| f32::from(range) / 4.0)
            .collect();
        self.room = room;
    }

    /// Percentage of the room around the person that is live.
    pub fn live_percent(&self) -> usize {
        self.cover.iter().filter(|&&c| c == 0).count() * 100 / (CELLS - self.taken).max(1)
    }

    /// Shows nothing but the room picture, for when the outline is not known.
    pub fn cover_all(&mut self) {
        self.cover.fill(255);
    }

    /// To be called while the person is on camera: the next `update` then starts over.
    pub fn rest(&mut self) {
        self.fresh = true;
    }

    /// `person` is the outline of people, `foreground` that of all things not in the room picture,
    /// or empty if that is not known. Both have one value per cell, `live` has `FINE` times as many
    /// in both directions.
    pub fn update(&mut self, person: &[[u8; 1]], foreground: &[[u8; 1]], live: &[Pixel]) {
        if person.len() != CELLS || live.len() != CELLS * FINE * FINE {
            return self.cover_all();
        }
        let person: Vec<bool> = person.iter().map(|o| o[0] > FAINT).collect();
        let near = grow(&person, REACH);
        let now = shrink(live, (COLS * FINE, ROWS * FINE), (COLS, ROWS));
        if let Some(gain) = light_change(&now, &self.room, |i| !near[i] && !self.hidden[i]) {
            self.gain = gain;
        }
        let changed: Vec<bool> = (0..CELLS)
            .map(|i| {
                let off = |c: usize| (f32::from(now[i][c]) - (f32::from(self.room[i][c]) * self.gain[c]).min(255.0)).abs();
                off(0).max(off(1)).max(off(2)) > TOLERANCE + self.contrast[i]
            })
            .collect();

        // Without the foreground, color is all there is to go by.
        let shadow = grow(&person, SHADOW);
        let new: Vec<bool> = (0..CELLS)
            .map(|i| foreground.get(i).map_or(changed[i], |f| f[0] > FAINT || (changed[i] && shadow[i])))
            .collect();

        // Theirs is what they touch, what they touched before, and what reaches in from outside.
        let edge = |i: usize| i % COLS == 0 || i % COLS == COLS - 1 || i / COLS == ROWS - 1;
        let mut hidden: Vec<bool> = (0..CELLS).map(|i| new[i] && (near[i] || edge(i) || self.hidden[i])).collect();
        let mut queue: Vec<usize> = (0..CELLS).filter(|&i| hidden[i]).collect();
        while let Some(i) = queue.pop() {
            for j in square(i, 1) {
                if new[j] && !hidden[j] {
                    hidden[j] = true;
                    queue.push(j);
                }
            }
        }

        let (body, things) = (grow(&person, PERSON_MARGIN), grow(&hidden, THING_MARGIN));
        self.taken = body.iter().filter(|&&b| b).count();
        for (i, cover) in self.cover.iter_mut().enumerate() {
            *cover = if body[i] || things[i] { 255 } else if self.fresh { 0 } else { cover.saturating_sub(FADE) };
        }
        self.match_light(&now, &changed);
        self.measure_noise(live);
        self.hidden = hidden;
        self.fresh = false;
    }

    /// Compares the light where the room is in plain view, and carries it over to where it is not.
    fn match_light(&mut self, now: &[Pixel], changed: &[bool]) {
        let mut sums = vec![([0.0f32; 3], [0.0f32; 3]); LIGHT_COLS * LIGHT_ROWS];
        for i in (0..CELLS).filter(|&i| self.cover[i] == 0 && !changed[i]) {
            let (was, is) = &mut sums[i / COLS / BLOCK * LIGHT_COLS + i % COLS / BLOCK];
            for c in 0..3 {
                let (a, b) = (self.room[i][2 - c], now[i][2 - c]);
                // Too dark or too bright to tell.
                if a.min(b) > 12 && a.max(b) < 245 {
                    was[c] += f32::from(a);
                    is[c] += f32::from(b);
                }
            }
        }
        // Half a block of medium gray is as good as it gets.
        let full = (BLOCK * BLOCK / 2) as f32 * 100.0;
        let known: Vec<_> = sums
            .iter()
            .map(|(was, is)| {
                let ratio = std::array::from_fn(|c| if was[c] > 0.0 { (is[c] / was[c]).clamp(0.4, 2.5) } else { 1.0 });
                (ratio, was.map(|w| (w / full).min(1.0)))
            })
            .collect();
        let [b, g, r] = self.gain;
        for (light, new) in self.light.iter_mut().zip(spread(&known, LIGHT_COLS, LIGHT_ROWS, [r, g, b])) {
            // Half the way per frame hides flicker and still follows a light switch.
            let way = if self.fresh { 1.0 } else { 0.5 };
            (0..3).for_each(|c| light[c] += way * (new[c] - light[c]));
        }
    }

    fn measure_noise(&mut self, live: &[Pixel]) {
        if self.last.len() == live.len() {
            let uncovered = |i: usize| self.cover[i / (COLS * FINE) / FINE * COLS + i % (COLS * FINE) / FINE] == 0;
            // Larger changes are movement.
            let steps: Vec<u8> =
                (0..live.len()).filter(|&i| uncovered(i)).map(|i| live[i][1].abs_diff(self.last[i][1])).filter(|&d| d < 12).collect();
            if steps.len() > live.len() / 20 {
                let mean = steps.iter().map(|&d| f32::from(d)).sum::<f32>() / steps.len() as f32;
                // From the difference of two averages of four pixels to the deviation of one pixel.
                self.noise += 0.1 * (2.0 * mean / 1.128 - self.noise);
            }
        }
        self.last.clear();
        self.last.extend_from_slice(live);
    }
}

/// The cells at most `by` away from cell `i`, itself included.
fn square(i: usize, by: usize) -> impl Iterator<Item = usize> {
    let (x, y) = (i % COLS, i / COLS);
    let columns = x.saturating_sub(by)..(x + by + 1).min(COLS);
    (y.saturating_sub(by)..(y + by + 1).min(ROWS)).flat_map(move |y| columns.clone().map(move |x| y * COLS + x))
}

fn grow(cells: &[bool], by: usize) -> Vec<bool> {
    let mut out = cells.to_vec();
    for i in (0..CELLS).filter(|&i| cells[i]) {
        // Inside a filled area there is nothing to add.
        if square(i, 1).any(|j| !cells[j]) {
            square(i, by).for_each(|j| out[j] = true);
        }
    }
    out
}

type Weighted = ([f32; 3], [f32; 3]);

/// Fills in the values with little weight from their surroundings, near ones first, smoothly.
fn spread(known: &[Weighted], w: usize, h: usize, fallback: [f32; 3]) -> Vec<[f32; 3]> {
    let blend = |(value, weight): Weighted, other: [f32; 3]| std::array::from_fn(|c| other[c] + weight[c] * (value[c] - other[c]));
    if w * h == 1 {
        return vec![blend(known[0], fallback)];
    }
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut coarse = vec![([0.0; 3], [0.0; 3]); cw * ch];
    for (i, (value, weight)) in known.iter().enumerate() {
        let (sum, total) = &mut coarse[i / w / 2 * cw + i % w / 2];
        for c in 0..3 {
            sum[c] += value[c] * weight[c];
            total[c] += weight[c];
        }
    }
    for (sum, total) in &mut coarse {
        for c in 0..3 {
            sum[c] = if total[c] > 0.0 { sum[c] / total[c] } else { 1.0 };
            total[c] = total[c].min(1.0);
        }
    }
    let coarse = spread(&coarse, cw, ch, fallback);
    let axis = |i: usize, n: usize| {
        let at = ((i as f32 + 0.5) / 2.0 - 0.5).clamp(0.0, (n - 1) as f32);
        (at as usize, (at as usize + 1).min(n - 1), at.fract())
    };
    (0..w * h)
        .map(|i| {
            let ((x0, x1, fx), (y0, y1, fy)) = (axis(i % w, cw), axis(i / w, ch));
            let between = std::array::from_fn(|c| {
                let row = |y: usize| coarse[y * cw + x0][c] * (1.0 - fx) + coarse[y * cw + x1][c] * fx;
                row(y0) * (1.0 - fy) + row(y1) * fy
            });
            blend(known[i], between)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WALL: Pixel = [150, 130, 110, 255];
    const SHIRT: Pixel = [30, 30, 30, 255];

    fn cloak() -> Cloak {
        Cloak::new(&vec![WALL; CELLS], COLS, ROWS)
    }

    /// A frame in which `paint` gives the color of a cell, if it is not wall.
    fn frame(paint: impl Fn(usize, usize) -> Option<Pixel>) -> Vec<Pixel> {
        let w = COLS * FINE;
        (0..CELLS * FINE * FINE).map(|i| paint(i % w / FINE, i / w / FINE).unwrap_or(WALL)).collect()
    }

    fn outline(person: impl Fn(usize, usize) -> bool) -> Vec<[u8; 1]> {
        (0..CELLS).map(|i| [if person(i % COLS, i / COLS) { 255 } else { 0 }]).collect()
    }

    fn body(x: usize, y: usize) -> bool {
        (50..70).contains(&x) && y >= 30
    }

    #[test]
    fn hides_the_person_and_their_things_but_nothing_else() {
        let mut cloak = cloak();
        let chair = |x: usize, y: usize| (70..85).contains(&x) && y >= 50;
        let screen = |x: usize, y: usize| (100..110).contains(&x) && (10..20).contains(&y);
        let live = frame(|x, y| (body(x, y) || chair(x, y) || screen(x, y)).then_some(SHIRT));
        (0..10).for_each(|_| cloak.update(&outline(body), &[], &live));
        for i in 0..CELLS {
            let (x, y) = (i % COLS, i / COLS);
            if body(x, y) || chair(x, y) {
                assert_eq!(cloak.cover[i], 255, "{x},{y} shows");
            } else if x > 90 || x < 40 {
                assert_eq!(cloak.cover[i], 0, "{x},{y} is not live");
            }
        }
        // They leave, the turned chair stays: it must not pop up out of nowhere.
        let live = frame(|x, y| chair(x, y).then_some(SHIRT));
        (0..30).for_each(|_| cloak.update(&outline(|_, _| false), &[], &live));
        assert_eq!(cloak.cover[60 * COLS + 77], 255);
        assert_eq!(cloak.cover[40 * COLS + 60], 0, "the room behind them should be live again");
    }

    #[test]
    fn hides_a_sleeve_the_model_missed() {
        let mut cloak = cloak();
        let sleeve = |x: usize, y: usize| x < 5 && y > 40;
        let live = frame(|x, y| sleeve(x, y).then_some(SHIRT));
        (0..10).for_each(|_| cloak.update(&outline(|_, _| false), &[], &live));
        assert!((0..CELLS).all(|i| !sleeve(i % COLS, i / COLS) || cloak.cover[i] == 255));
        assert_eq!(cloak.cover[60 * COLS + 60], 0);
    }

    #[test]
    fn hides_what_only_the_foreground_shows_if_it_belongs_to_the_person() {
        let mut cloak = cloak();
        // They hold a sheet as pale as the wall. A lamp far away is new too, but not theirs.
        let sheet = |x: usize, y: usize| (70..90).contains(&x) && (40..60).contains(&y);
        let lamp = |x: usize, y: usize| (105..112).contains(&x) && (10..20).contains(&y);
        let live = frame(|x, y| body(x, y).then_some(SHIRT));
        let new = outline(|x, y| body(x, y) || sheet(x, y) || lamp(x, y));
        (0..10).for_each(|_| cloak.update(&outline(body), &new, &live));
        assert!((0..CELLS).all(|i| !sheet(i % COLS, i / COLS) || cloak.cover[i] == 255));
        assert_eq!(cloak.cover[15 * COLS + 108], 0, "the lamp should stay live");
    }

    #[test]
    fn follows_uneven_light_behind_the_person() {
        let mut cloak = cloak();
        // Now brighter on the left and darker on the right than in the picture.
        let gain = |x: usize| 1.1 - 0.2 * x as f32 / COLS as f32;
        let live = frame(|x, y| Some(if body(x, y) { SHIRT } else { WALL.map(|v| (f32::from(v) * gain(x)).round() as u8) }));
        (0..20).for_each(|_| cloak.update(&outline(body), &[], &live));
        assert_eq!(cloak.cover[10 * COLS + 10], 0, "light alone must not hide the room");
        for x in [8, 40, 60, 80, 120] {
            let got = cloak.light[15 * LIGHT_COLS + x / BLOCK][1];
            assert!((got - gain(x)).abs() < 0.04, "at {x}: {got} instead of {}", gain(x));
        }
    }

    #[test]
    fn shows_only_the_picture_when_blind() {
        let mut cloak = cloak();
        (0..10).for_each(|_| cloak.update(&outline(|_, _| false), &[], &frame(|_, _| None)));
        assert!(cloak.cover.iter().all(|&c| c == 0));
        cloak.update(&[], &[], &[]);
        assert!(cloak.cover.iter().all(|&c| c == 255));
    }
}
