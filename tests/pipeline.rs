//! Exercises the real Metal and Vision paths on synthetic IOSurface frames. No camera needed.

use slipring_core::pool::OutputPool;
use slipring_core::effect::Shot;
use slipring_core::matting::Matting;
use slipring_core::metal::MetalCompositor;
use slipring_core::objc::AutoreleasePool;
use slipring_core::vision::{CVPixelBufferRef, VisionEngine};
use std::ffi::c_void;

const W: usize = 640;
const H: usize = 360;
const LIVE: [u8; 4] = [10, 20, 200, 255]; // BGRA
const ROOM: [u8; 4] = [150, 90, 30, 255];

extern "C" {
    fn CVPixelBufferLockBaseAddress(buf: CVPixelBufferRef, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buf: CVPixelBufferRef, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(buf: CVPixelBufferRef) -> *mut u8;
    fn CVPixelBufferGetBytesPerRow(buf: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetWidth(buf: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetHeight(buf: CVPixelBufferRef) -> usize;
    fn CVPixelBufferRelease(buf: CVPixelBufferRef);
    fn CVPixelBufferCreateWithIOSurface(
        alloc: *const c_void, surface: *mut c_void, attrs: *const c_void, out: *mut CVPixelBufferRef,
    ) -> i32;
    fn IOSurfaceCreate(props: *mut c_void) -> *mut c_void;
}

unsafe fn fill(buf: CVPixelBufferRef, bpp: usize, px: impl Fn(usize, usize) -> [u8; 4]) {
    CVPixelBufferLockBaseAddress(buf, 0);
    let (base, stride) = (CVPixelBufferGetBaseAddress(buf), CVPixelBufferGetBytesPerRow(buf));
    for y in 0..CVPixelBufferGetHeight(buf) {
        for x in 0..CVPixelBufferGetWidth(buf) {
            let p = px(x, y);
            for (i, byte) in p.iter().take(bpp).enumerate() {
                *base.add(y * stride + x * bpp + i) = *byte;
            }
        }
    }
    CVPixelBufferUnlockBaseAddress(buf, 0);
}

/// (Y, U, V) at a pixel of an I420 frame.
fn pixel(frame: &[u8], x: usize, y: usize) -> [u8; 3] {
    let chroma = W * H + y / 2 * (W / 2) + x / 2;
    [frame[y * W + x], frame[chroma], frame[chroma + W * H / 4]]
}

/// BT.709 limited range, from the standard's definition.
fn yuv(bgra: [u8; 4]) -> [u8; 3] {
    let [b, g, r] = [bgra[0], bgra[1], bgra[2]].map(|c| c as f64 / 255.0);
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    [16.0 + 219.0 * y, 128.0 + 224.0 * (b - y) / 1.8556, 128.0 + 224.0 * (r - y) / 1.5748].map(|v| v.round() as u8)
}

/// 8-bit matte: person in the middle third.
unsafe fn make_mask() -> CVPixelBufferRef {
    use slipring_core::msg_send;
    use slipring_core::objc::{cls, nsstring, sel, Id};
    let dict: Id = msg_send![cls("NSMutableDictionary"), sel("dictionary") => Id];
    for (key, value) in [
        ("IOSurfaceWidth", 240u32),
        ("IOSurfaceHeight", 135),
        ("IOSurfaceBytesPerElement", 1),
        ("IOSurfacePixelFormat", 0x4C30_3038),
    ] {
        let num: Id = msg_send![cls("NSNumber"), sel("numberWithUnsignedInt:"), value : u32 => Id];
        let _: () = msg_send![dict, sel("setObject:forKey:"), num : Id, nsstring(key) : Id => ()];
    }
    let surface = IOSurfaceCreate(dict);
    assert!(!surface.is_null());
    let mut buf = std::ptr::null_mut();
    assert_eq!(CVPixelBufferCreateWithIOSurface(std::ptr::null(), surface, std::ptr::null(), &mut buf), 0);
    let _: () = msg_send![surface, sel("release") => ()];
    fill(buf, 1, |x, _| [if (80..160).contains(&x) { 255 } else { 0 }; 4]);
    buf
}

fn close(a: [u8; 3], bgra: [u8; 4]) -> bool {
    a.iter().zip(yuv(bgra)).all(|(a, b)| a.abs_diff(b) <= 1)
}

#[test]
fn draws_every_step_of_the_teleport() {
    let _pool = AutoreleasePool::new();
    unsafe {
        let mut bufs = OutputPool::new(W, H);
        let live = bufs.next_buffer();
        fill(live, 4, |x, _| if (W / 4..W * 3 / 4).contains(&x) { LIVE } else { ROOM });
        let mask = make_mask();
        let compositor = MetalCompositor::new(W, H);
        assert!(compositor.render(live, None, &[], Shot::Room).is_none(), "must refuse to render without a room");
        compositor.set_room(&[ROOM; W * H], W, H);
        assert!(compositor.render(live, None, &[], Shot::White).is_none(), "a flash needs the outline");

        let middle = (W / 2, H / 2);
        let draw = |shot: Shot| compositor.render(live, Some(mask), &[], shot).unwrap();
        let at = |frame: &[u8], (x, y): (usize, usize)| pixel(frame, x, y);
        assert!(close(at(&draw(Shot::Live), middle), LIVE));
        let lit = at(&draw(Shot::Light), middle)[0];
        assert!(lit > yuv(LIVE)[0] + 40 && lit < 200, "the body should glow, not disappear: {lit}");
        assert!(at(&draw(Shot::White), middle)[0] > 225);
        assert!(at(&draw(Shot::White), (4, H / 2))[0] < 120, "the background must not flash");
        // Squeezed: still white in the middle, room again where the body's side was.
        let pinch = draw(Shot::Pinch);
        assert!(at(&pinch, middle)[0] > 225);
        assert!(at(&pinch, (W * 3 / 10, H / 2))[0] < 120);
        let glint = draw(Shot::Glint);
        assert!(glint[..W * H].iter().max() > Some(&225));
        assert!(close(at(&glint, (8, 8)), ROOM));
        for n in 0..10 {
            assert!(close(at(&draw(Shot::Shudder(n)), middle), ROOM));
        }
        // Torn: both the body's strips and the room between them.
        let tear = draw(Shot::Tear);
        let row: Vec<u8> = (W * 2 / 5..W * 3 / 5).map(|x| at(&tear, (x, H / 2))[0]).collect();
        assert!(row.iter().max().unwrap() - row.iter().min().unwrap() > 30, "{row:?}");
        CVPixelBufferRelease(mask);
    }
}

#[test]
fn no_trace_of_you_once_vanished() {
    let _pool = AutoreleasePool::new();
    unsafe {
        let mut bufs = OutputPool::new(W, H);
        let (one, other) = (bufs.next_buffer(), bufs.next_buffer());
        // Same surroundings, different person.
        fill(one, 4, |x, _| if (W / 4..W * 3 / 4).contains(&x) { LIVE } else { ROOM });
        fill(other, 4, |x, y| if (W / 4..W * 3 / 4).contains(&x) { [x as u8, y as u8, 9, 255] } else { ROOM });
        let mask = make_mask();
        let compositor = MetalCompositor::new(W, H);
        compositor.set_room(&[ROOM; W * H], W, H);
        let all = [Shot::Live, Shot::Room, Shot::Light, Shot::Tear, Shot::White, Shot::Pinch, Shot::Glint, Shot::Shudder(0)];
        for shot in all {
            let same = compositor.render(one, Some(mask), &[], shot) == compositor.render(other, Some(mask), &[], shot);
            assert_eq!(same, !shot.shows_you(), "{shot:?}");
        }
        CVPixelBufferRelease(mask);
    }
}

#[test]
fn room_photo_follows_the_light() {
    let _pool = AutoreleasePool::new();
    unsafe {
        let mut bufs = OutputPool::new(W, H);
        let live = bufs.next_buffer();
        // The camera brightened since the photo was taken.
        let now = [60, 120, 180, 255];
        fill(live, 4, |x, _| if (W / 4..W * 3 / 4).contains(&x) { LIVE } else { now });
        let mask = make_mask();
        let compositor = MetalCompositor::new(W, H);
        compositor.set_room(&[[50, 100, 150, 255]; W * H], W, H);
        compositor.render(live, Some(mask), &[], Shot::Light).unwrap();
        let out = compositor.render(live, None, &[], Shot::Room).unwrap();
        assert!(close(pixel(&out, W / 2, H / 2), now), "{:?}", pixel(&out, W / 2, H / 2));
        CVPixelBufferRelease(mask);
    }
}

#[test]
fn the_room_stays_live_around_you() {
    let _pool = AutoreleasePool::new();
    unsafe {
        let mut bufs = OutputPool::new(W, H);
        let live = bufs.next_buffer();
        // The outline covers the middle third only. The arm next to it was missed by the model.
        // Far away on the left, a screen changed since the photo was taken.
        let screen = |x: usize, y: usize| (40..100).contains(&x) && (60..120).contains(&y);
        fill(live, 4, |x, y| if (W / 3..W * 3 / 4).contains(&x) || screen(x, y) { LIVE } else { ROOM });
        let mask = make_mask();
        let compositor = MetalCompositor::new(W, H);
        compositor.set_room(&[ROOM; W * H], W, H);
        let out = compositor.render(live, Some(mask), &[], Shot::Room).unwrap();
        assert!(close(pixel(&out, 70, 90), LIVE), "the screen should be live");
        for x in [W / 3 + 1, W / 2, W * 3 / 4 - 1] {
            assert!(close(pixel(&out, x, H / 2), ROOM), "you show at {x}");
        }
        let blind = compositor.render(live, None, &[], Shot::Room).unwrap();
        assert!(close(pixel(&blind, 70, 90), ROOM), "without an outline only the photo is safe");
        CVPixelBufferRelease(mask);
    }
}

#[test]
fn colors_match_the_video_standard() {
    let _pool = AutoreleasePool::new();
    unsafe {
        let mut bufs = OutputPool::new(W, H);
        let compositor = MetalCompositor::new(W, H);
        for color in [[0, 0, 0, 255], [255; 4], [0, 0, 255, 255], [0, 255, 0, 255], [255, 0, 0, 255], [90, 140, 200, 255]] {
            let live = bufs.next_buffer();
            fill(live, 4, |_, _| color);
            let out = compositor.render(live, None, &[], Shot::Live).unwrap();
            assert_eq!(out.len(), W * H * 3 / 2);
            for (x, y) in [(0, 0), (W / 2, H / 2), (W - 1, H - 1)] {
                assert!(close(pixel(&out, x, y), color), "{color:?} became {:?}", pixel(&out, x, y));
            }
        }
        assert_eq!(yuv([255; 4]), [235, 128, 128]);
        assert_eq!(yuv([0, 0, 255, 255]), [63, 102, 240]);
    }
}

#[test]
fn vision_reports_an_empty_frame_as_empty() {
    let _pool = AutoreleasePool::new();
    unsafe {
        let mut bufs = OutputPool::new(1920, 1080);
        let frame = bufs.next_buffer();
        fill(frame, 4, |x, y| [(x / 12) as u8, (y / 8) as u8, 90, 255]);
        let mut vision = VisionEngine::new();
        assert_eq!(vision.detect_gesture(frame), None);

        assert_eq!(vision.person_present(frame), Some(false));
        assert!(!vision.sliver_at_edge(frame));
        let mask = vision.person_matte(frame).expect("Vision returned no matte");
        // The real matte must be usable by the compositor without a copy.
        let compositor = MetalCompositor::new(1280, 720);
        compositor.set_room(&[ROOM; 1280 * 720], 1280, 720);
        assert!(compositor.render(frame, Some(mask), &[], Shot::Tear).is_some());
        CVPixelBufferRelease(mask);
    }
}

#[test]
fn the_network_sees_things_but_not_light() {
    let _pool = AutoreleasePool::new();
    unsafe {
        let mut matting = Matting::load().unwrap();
        let mut bufs = OutputPool::new(1920, 1080);
        // A wall with a shelf and a door.
        let room = |x: usize, y: usize| match () {
            _ if x > 1500 => [70, 90, 120, 255],
            _ if (300..340).contains(&y) => [60, 80, 110, 255],
            _ => [170 - (x / 40) as u8, 180, 190, 255],
        };
        let frame = bufs.next_buffer();
        fill(frame, 4, |x, y| room(x, y).map(|v| (v as f32 * 0.8) as u8));
        assert!(matting.foreground(frame).is_empty(), "nothing to compare with yet");
        let photo: Vec<[u8; 4]> = (0..1280 * 720).map(|i| room(i % 1280 * 3 / 2, i / 1280 * 3 / 2)).collect();
        matting.set_room(&photo, 1280, 720);
        let seen = |f: Vec<[u8; 1]>| f.iter().filter(|v| v[0] > 127).count() as f32 / f.len() as f32;
        let dimmed = seen(matting.foreground(frame));
        assert!(dimmed < 0.01, "a dimmer light is not a thing: {dimmed}");
        // Something as big as a person.
        fill(frame, 4, |x, y| if (600..1200).contains(&x) && y > 250 { [30, 30, 40, 255] } else { room(x, y) });
        let found = seen(matting.foreground(frame));
        assert!((found - 0.24).abs() < 0.04, "{found}");
    }
}
