//! Vision analysis: person matte, and the two-fingers-to-forehead gesture.
//!
//! The models dominate the frame time, so each question is a separate call and callers ask only
//! what they need for the current frame.

use crate::msg_send;
use crate::objc::{cls, sel, Id};
use crate::room::{sample, COLS, ROWS};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::time::{Duration, Instant};

pub type CVPixelBufferRef = *mut c_void;

const K_CV_PIXEL_FORMAT_ONE_COMPONENT_8: u32 = 0x4C30_3038; // 'L008'
// Not "fast": that level blends in earlier mattes, so after a pause it reports people who left.
const SEGMENTATION_QUALITY_BALANCED: usize = 1;
const SEGMENTATION_QUALITY_FAST: usize = 2;

/// Outline coverage above this fraction of the picture counts as a person even without a face.
const PERSON_COVERAGE: f32 = 0.002;
/// The same for a zoomed-in corner.
const SLIVER_COVERAGE: f32 = 0.02;
const MIN_JOINT_CONFIDENCE: f32 = 0.3;

/// How long the pose must be held before it fires.
const HOLD: Duration = Duration::from_millis(400);
/// How long detection may flicker without ending the hold.
const DROPOUT: Duration = Duration::from_millis(250);
/// How long the pose must be gone before it can fire again.
const REARM: Duration = Duration::from_millis(500);

extern "C" {
    static VNHumanHandPoseObservationJointNameWrist: Id;
    static VNHumanHandPoseObservationJointNameIndexTip: Id;
    static VNHumanHandPoseObservationJointNameMiddleTip: Id;
    static VNHumanHandPoseObservationJointNameRingTip: Id;
    static VNHumanHandPoseObservationJointNameRingPIP: Id;
    static VNHumanHandPoseObservationJointNameLittleTip: Id;
    static VNHumanHandPoseObservationJointNameLittlePIP: Id;

    fn CVPixelBufferRetain(buf: CVPixelBufferRef) -> CVPixelBufferRef;
    fn CVPixelBufferRelease(buf: CVPixelBufferRef);
    fn CVPixelBufferGetWidth(buf: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetHeight(buf: CVPixelBufferRef) -> usize;
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq)]
struct Point {
    x: f64,
    y: f64,
}

/// `CGRect`. Vision coordinates are normalized with the origin at the bottom left.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// Joints Vision was confident about; `None` when occluded or unsure.
#[derive(Copy, Clone, Default)]
struct Hand {
    wrist: Option<Point>,
    index_tip: Option<Point>,
    middle_tip: Option<Point>,
    ring_tip: Option<Point>,
    ring_pip: Option<Point>,
    little_tip: Option<Point>,
    little_pip: Option<Point>,
}

pub struct VisionEngine {
    handler: Id,
    face_req: Id,
    hand_req: Id,
    seg_req: Id,
    /// Like `seg_req`, for zooming in on part of the picture.
    zoom_req: Id,
    /// Like `seg_req`, but fast and rough.
    rough_req: Id,
    latch: GestureLatch,
}

impl VisionEngine {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        unsafe {
            let handler: Id = msg_send![cls("VNSequenceRequestHandler"), sel("new") => Id];
            let face_req: Id = msg_send![cls("VNDetectFaceRectanglesRequest"), sel("new") => Id];
            let hand_req: Id = msg_send![cls("VNDetectHumanHandPoseRequest"), sel("new") => Id];
            let _: () = msg_send![hand_req, sel("setMaximumHandCount:"), 2usize : usize => ()];

            let [seg_req, zoom_req, rough_req] = [
                SEGMENTATION_QUALITY_BALANCED, SEGMENTATION_QUALITY_BALANCED, SEGMENTATION_QUALITY_FAST,
            ].map(|quality| {
                let req: Id = msg_send![cls("VNGeneratePersonSegmentationRequest"), sel("new") => Id];
                let _: () = msg_send![req, sel("setQualityLevel:"), quality : usize => ()];
                let _: () = msg_send![
                    req, sel("setOutputPixelFormat:"), K_CV_PIXEL_FORMAT_ONE_COMPONENT_8 : u32 => ()
                ];
                req
            });

            Self { handler, face_req, hand_req, seg_req, zoom_req, rough_req, latch: GestureLatch::default() }
        }
    }

    unsafe fn run(&self, request: Id, frame: CVPixelBufferRef) -> bool {
        let list: Id = msg_send![cls("NSArray"), sel("arrayWithObject:"), request : Id => Id];
        let mut err: Id = null_mut();
        msg_send![
            self.handler, sel("performRequests:onCVPixelBuffer:error:"),
            list : Id, frame : CVPixelBufferRef, &mut err : *mut Id => bool
        ]
    }

    unsafe fn find_face(&self, frame: CVPixelBufferRef) -> Option<Rect> {
        if !self.run(self.face_req, frame) {
            return None;
        }
        results(self.face_req)
            .map(|o| msg_send![o, sel("boundingBox") => Rect])
            .max_by(|a, b| (a.w * a.h).total_cmp(&(b.w * b.h)))
    }

    /// Call once per frame while waiting for the gesture. Reports each change once.
    ///
    /// # Safety
    /// `frame` must be a valid `CVPixelBufferRef`.
    pub unsafe fn detect_gesture(&mut self, frame: CVPixelBufferRef) -> Option<Gesture> {
        let hands: Vec<Hand> = if self.run(self.hand_req, frame) {
            results(self.hand_req).map(|o| read_hand(o)).filter(two_fingers_raised).collect()
        } else {
            Vec::new()
        };
        // The face only matters once a hand has the right shape.
        let face = if hands.is_empty() { None } else { self.find_face(frame) };
        let aspect = CVPixelBufferGetWidth(frame) as f64 / CVPixelBufferGetHeight(frame).max(1) as f64;
        let posing = face.is_some_and(|face| hands.iter().any(|h| two_fingers_on_forehead(h, face, aspect)));
        self.latch.update(posing, Instant::now())
    }

    /// Retained 8-bit person matte, released by the caller, or `None` if Vision failed.
    ///
    /// # Safety
    /// `frame` must be a valid `CVPixelBufferRef`.
    pub unsafe fn person_matte(&self, frame: CVPixelBufferRef) -> Option<CVPixelBufferRef> {
        self.matte(self.seg_req, frame)
    }

    /// Like `person_matte`, but faster and rougher.
    ///
    /// # Safety
    /// `frame` must be a valid `CVPixelBufferRef`.
    pub unsafe fn rough_matte(&self, frame: CVPixelBufferRef) -> Option<CVPixelBufferRef> {
        self.matte(self.rough_req, frame)
    }

    unsafe fn matte(&self, request: Id, frame: CVPixelBufferRef) -> Option<CVPixelBufferRef> {
        if !self.run(request, frame) {
            return None;
        }
        let matte = results(request).next()?;
        let mask: CVPixelBufferRef = msg_send![matte, sel("pixelBuffer") => CVPixelBufferRef];
        (!mask.is_null()).then(|| CVPixelBufferRetain(mask))
    }

}

impl VisionEngine {
    /// Whether anyone is in the picture, even partly. `None` if Vision failed.
    ///
    /// # Safety
    /// `frame` must be a valid `CVPixelBufferRef`.
    pub unsafe fn person_present(&self, frame: CVPixelBufferRef) -> Option<bool> {
        Some(coverage(self.person_matte(frame)?) > PERSON_COVERAGE || self.find_face(frame).is_some())
    }

    /// Whether a bit of someone, such as a sleeve, shows at the left or right edge. In the whole
    /// picture the model overlooks such slivers, so this zooms in. Too slow for every frame.
    ///
    /// # Safety
    /// `frame` must be a valid `CVPixelBufferRef`.
    pub unsafe fn sliver_at_edge(&self, frame: CVPixelBufferRef) -> bool {
        [0.0, 0.66].into_iter().any(|x| {
            let corner = Rect { x, y: 0.0, w: 0.34, h: 0.6 };
            let _: () = msg_send![self.zoom_req, sel("setRegionOfInterest:"), corner : Rect => ()];
            self.matte(self.zoom_req, frame).is_some_and(|mask| coverage(mask) > SLIVER_COVERAGE)
        })
    }
}

/// Fraction of the matte that is person. Releases it.
unsafe fn coverage(mask: CVPixelBufferRef) -> f32 {
    let outline = sample::<1>(mask, COLS, ROWS);
    CVPixelBufferRelease(mask);
    outline.iter().filter(|o| o[0] > 127).count() as f32 / outline.len().max(1) as f32
}

impl Drop for VisionEngine {
    fn drop(&mut self) {
        for obj in [self.rough_req, self.zoom_req, self.seg_req, self.hand_req, self.face_req, self.handler] {
            unsafe {
                let _: () = msg_send![obj, sel("release") => ()];
            }
        }
    }
}

unsafe fn results(request: Id) -> impl Iterator<Item = Id> {
    let arr: Id = msg_send![request, sel("results") => Id];
    let count: usize = if arr.is_null() { 0 } else { msg_send![arr, sel("count") => usize] };
    (0..count).map(move |i| msg_send![arr, sel("objectAtIndex:"), i : usize => Id])
}

unsafe fn read_joint(hand: Id, name: Id) -> Option<Point> {
    let mut err: Id = null_mut();
    let pt: Id = msg_send![
        hand, sel("recognizedPointForJointName:error:"), name : Id, &mut err : *mut Id => Id
    ];
    if pt.is_null() {
        return None;
    }
    let confidence: f32 = msg_send![pt, sel("confidence") => f32];
    (confidence >= MIN_JOINT_CONFIDENCE).then(|| msg_send![pt, sel("location") => Point])
}

unsafe fn read_hand(obs: Id) -> Hand {
    Hand {
        wrist: read_joint(obs, VNHumanHandPoseObservationJointNameWrist),
        index_tip: read_joint(obs, VNHumanHandPoseObservationJointNameIndexTip),
        middle_tip: read_joint(obs, VNHumanHandPoseObservationJointNameMiddleTip),
        ring_tip: read_joint(obs, VNHumanHandPoseObservationJointNameRingTip),
        ring_pip: read_joint(obs, VNHumanHandPoseObservationJointNameRingPIP),
        little_tip: read_joint(obs, VNHumanHandPoseObservationJointNameLittleTip),
        little_pip: read_joint(obs, VNHumanHandPoseObservationJointNameLittlePIP),
    }
}

/// The part of the pose that needs no face: index and middle fingertips visible, and the ring and
/// little fingers not both extended.
fn two_fingers_raised(hand: &Hand) -> bool {
    // An extended finger's tip is clearly farther from the wrist than its middle joint. Occluded
    // joints are not held against the pose: curled fingers are often hidden behind the palm.
    let extended = |tip: Option<Point>, pip: Option<Point>| match (hand.wrist, tip, pip) {
        (Some(w), Some(t), Some(p)) => (t.x - w.x).hypot(t.y - w.y) > 1.15 * (p.x - w.x).hypot(p.y - w.y),
        _ => false,
    };
    hand.index_tip.is_some()
        && hand.middle_tip.is_some()
        && !(extended(hand.ring_tip, hand.ring_pip) && extended(hand.little_tip, hand.little_pip))
}

/// Index and middle fingertips together on the forehead or temple, ring and little fingers not extended.
/// `aspect` is frame width / height, needed because Vision normalizes each axis separately.
fn two_fingers_on_forehead(hand: &Hand, face: Rect, aspect: f64) -> bool {
    let (Some(index), Some(middle)) = (hand.index_tip, hand.middle_tip) else { return false };
    let dist = |a: Point, b: Point| ((a.x - b.x) * aspect).hypot(a.y - b.y);

    // The midpoint of the two fingertips, with 0 to 1 spanning the face box. That box runs roughly
    // from the chin to the brow line, so the forehead straddles its top edge.
    let x = ((index.x + middle.x) / 2.0 - face.x) / face.w;
    let y = ((index.y + middle.y) / 2.0 - face.y) / face.h;
    // At the temple one finger hides the other from the camera, and Vision then guesses it too low.
    let lowest = if (0.25..=0.75).contains(&x) { 0.65 } else { 0.45 };
    (-0.25..=1.25).contains(&x)
        && (lowest..=1.45).contains(&y)
        && dist(index, middle) <= 0.35 * face.w * aspect
        && two_fingers_raised(hand)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Gesture {
    /// The pose was just taken up. It fires if it is held.
    Started,
    Fired,
    /// The pose was dropped before it fired.
    Abandoned,
}

/// Turns a noisy per-frame pose signal into one trigger per gesture.
#[derive(Default)]
struct GestureLatch {
    /// When the current pose was taken up, and when it was last seen.
    held: Option<(Instant, Instant)>,
    fired: bool,
}

impl GestureLatch {
    fn update(&mut self, posing: bool, now: Instant) -> Option<Gesture> {
        let Some((since, last)) = self.held else {
            self.held = posing.then_some((now, now));
            return posing.then_some(Gesture::Started);
        };
        let away = now - last;
        if posing {
            // A pause in the frames themselves must not count as holding.
            let since = if !self.fired && away > DROPOUT { now } else { since };
            self.held = Some((since, now));
            if !self.fired && now - since >= HOLD {
                self.fired = true;
                return Some(Gesture::Fired);
            }
        } else if self.fired && away >= REARM {
            *self = Self::default();
        } else if !self.fired && away > DROPOUT {
            self.held = None;
            return Some(Gesture::Abandoned);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FACE: Rect = Rect { x: 0.4, y: 0.4, w: 0.2, h: 0.3 };
    const ASPECT: f64 = 16.0 / 9.0;

    fn p(x: f64, y: f64) -> Option<Point> {
        Some(Point { x, y })
    }

    fn salute() -> Hand {
        Hand {
            wrist: p(0.60, 0.40),
            index_tip: p(0.50, 0.70),
            middle_tip: p(0.52, 0.70),
            ring_tip: p(0.58, 0.48),
            ring_pip: p(0.56, 0.56),
            little_tip: p(0.60, 0.47),
            little_pip: p(0.59, 0.54),
        }
    }

    #[test]
    fn recognizes_two_fingers_on_forehead() {
        assert!(two_fingers_on_forehead(&salute(), FACE, ASPECT));
        let occluded = Hand { wrist: None, ring_tip: None, little_tip: None, ..salute() };
        assert!(two_fingers_on_forehead(&occluded, FACE, ASPECT));
    }

    #[test]
    fn recognizes_the_temple_from_the_side() {
        // As Vision reported it for a turned head, with the middle finger hidden behind the index.
        let at = |x: f64, y: f64| p(FACE.x + x * FACE.w, FACE.y + y * FACE.h);
        let hand = Hand {
            wrist: at(-0.41, -0.31),
            index_tip: at(0.17, 0.64),
            middle_tip: at(0.11, 0.47),
            ring_tip: at(0.03, 0.16),
            ring_pip: at(0.12, 0.41),
            little_tip: at(0.0, -0.01),
            little_pip: at(0.11, 0.25),
        };
        assert!(two_fingers_on_forehead(&hand, FACE, ASPECT));
    }

    #[test]
    fn rejects_other_poses() {
        // Two fingers on the nose, or adjusting glasses.
        let nose = Hand { index_tip: p(0.49, 0.57), middle_tip: p(0.51, 0.57), ..salute() };
        assert!(!two_fingers_on_forehead(&nose, FACE, ASPECT));
        // Resting chin on hand.
        let chin = Hand { index_tip: p(0.50, 0.42), middle_tip: p(0.52, 0.42), ..salute() };
        assert!(!two_fingers_on_forehead(&chin, FACE, ASPECT));
        // One finger only.
        assert!(!two_fingers_on_forehead(&Hand { middle_tip: None, ..salute() }, FACE, ASPECT));
        // Open palm on the forehead.
        let palm = Hand { ring_tip: p(0.54, 0.70), little_tip: p(0.56, 0.68), ..salute() };
        assert!(!two_fingers_on_forehead(&palm, FACE, ASPECT));
        // Hand raised beside the head.
        let beside = Hand { index_tip: p(0.75, 0.70), middle_tip: p(0.77, 0.70), ..salute() };
        assert!(!two_fingers_on_forehead(&beside, FACE, ASPECT));
    }

    #[test]
    fn latch_fires_once_per_gesture() {
        let mut latch = GestureLatch::default();
        let mut now = Instant::now();
        let mut run = |posing: bool, frames: u32| -> Vec<Gesture> {
            (0..frames)
                .filter_map(|_| {
                    now += Duration::from_micros(33_333);
                    latch.update(posing, now)
                })
                .collect()
        };
        use Gesture::*;
        assert_eq!(run(true, 8), [Started]); // too brief
        assert_eq!(run(false, 10), [Abandoned]);
        assert_eq!(run(true, 6), [Started]);
        assert_eq!(run(false, 3), []); // flicker
        assert_eq!(run(true, 60), [Fired]); // then held for two seconds
        assert_eq!(run(false, 10), []); // too short a break to re-arm
        assert_eq!(run(true, 30), []);
        assert_eq!(run(false, 16), []);
        assert_eq!(run(true, 14), [Started, Fired]);
    }
}
