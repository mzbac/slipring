//! The teleport, as pure logic: which picture each video frame shows. One step is one frame.

use std::collections::VecDeque;

const SHUDDER_FRAMES: u8 = 10;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Shot {
    /// The camera, untouched.
    Live,
    /// The room without you.
    Room,
    /// The body lights up, with a halo.
    Light,
    /// The body is torn into vertical strips, with the room showing through.
    Tear,
    /// A solid white silhouette over the room.
    White,
    /// The silhouette squeezed into a column of streaks.
    Pinch,
    /// One thin line with a star on it.
    Glint,
    /// The room, shaking less and less.
    Shudder(u8),
}

impl Shot {
    /// Whether you may appear in this frame.
    pub fn shows_you(self) -> bool {
        matches!(self, Shot::Live | Shot::Light | Shot::Tear)
    }

    /// Whether this frame is part of the flash, which must not be interrupted.
    pub fn is_flash(self) -> bool {
        !matches!(self, Shot::Live | Shot::Room | Shot::Shudder(_))
    }
}

pub struct Teleport {
    vanished: bool,
    queue: VecDeque<Shot>,
}

impl Teleport {
    pub fn new(vanished: bool) -> Self {
        Self { vanished, queue: VecDeque::new() }
    }

    /// The state being shown, or being moved to.
    pub fn vanished(&self) -> bool {
        self.vanished
    }

    /// False during the flash itself. The shudder afterwards does not count.
    pub fn ready(&self) -> bool {
        !self.queue.iter().any(|s| s.is_flash())
    }

    /// Starts vanishing or appearing. Returns false, changing nothing, in the middle of a flash.
    pub fn toggle(&mut self) -> bool {
        if !self.ready() {
            return false;
        }
        self.vanished = !self.vanished;
        self.queue = [Shot::Light, Shot::Tear, Shot::White, Shot::Pinch, Shot::Glint].into();
        if self.vanished {
            self.queue.extend((0..SHUDDER_FRAMES).map(Shot::Shudder));
        } else {
            self.queue.make_contiguous().reverse();
        }
        true
    }

    /// The picture for the next frame, and whether the sound starts with it. The sound takes about
    /// a frame to come out, so starting it on the second frame lands it on the white one.
    pub fn step(&mut self) -> (Shot, bool) {
        let cue = if self.vanished { Shot::Tear } else { Shot::Pinch };
        let shot = self.queue.pop_front().unwrap_or(self.rest());
        (shot, shot == cue)
    }

    /// Drops the rest of the flash and returns the picture it would have ended on.
    pub fn cut(&mut self) -> Shot {
        self.queue.clear();
        self.rest()
    }

    fn rest(&self) -> Shot {
        if self.vanished { Shot::Room } else { Shot::Live }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vanishing_and_appearing_mirror_each_other() {
        let mut t = Teleport::new(false);
        assert_eq!(t.step(), (Shot::Live, false));
        assert!(t.toggle());
        let mut out: Vec<Shot> = (0..5).map(|_| t.step().0).collect();
        assert_eq!(out, [Shot::Light, Shot::Tear, Shot::White, Shot::Pinch, Shot::Glint]);
        assert_eq!(t.step().0, Shot::Shudder(0));
        assert!(t.toggle(), "the shudder must not block coming back");
        let back: Vec<Shot> = (0..5).map(|_| t.step().0).collect();
        out.reverse();
        assert_eq!(back, out);
        assert_eq!(t.step().0, Shot::Live);
    }

    #[test]
    fn a_flash_cannot_be_interrupted_and_plays_one_sound() {
        for start in [false, true] {
            let mut t = Teleport::new(start);
            t.toggle();
            assert_eq!((0..5).filter(|_| { assert!(!t.toggle()); t.step().1 }).count(), 1);
            assert_eq!(t.vanished(), !start);
        }
    }

    #[test]
    fn no_trace_of_you_once_the_silhouette_is_white() {
        let mut t = Teleport::new(false);
        t.toggle();
        let shots: Vec<Shot> = (0..30).map(|_| t.step().0).collect();
        assert!(shots[2..].iter().all(|s| !s.shows_you()));
        t.toggle();
        t.step();
        assert_eq!(t.cut(), Shot::Live);
        assert!(t.ready());
    }
}
