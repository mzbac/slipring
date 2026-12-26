//! Finds whatever is in front of the empty room, with the Background Matting V2 network
//! (MIT, see `models/`). Core ML runs it on the Neural Engine, which leaves the GPU to the rest.
//!
//! The network compares the live picture with the picture of the empty room. It ignores changes in
//! the light, but cannot tell a person from a thing that was not there before.

use crate::pool::OutputPool;
use crate::msg_send;
use crate::objc::{cls, nsstring, sel, AutoreleasePool, Id};
use crate::room::{sample, shrink, Pixel, COLS, ROWS};
use crate::vision::CVPixelBufferRef;
use std::ffi::{c_char, CStr};
use std::path::Path;
use std::ptr::null_mut;

/// Size of the pictures the network was converted for, by `scripts/convert_model.py`.
const W: usize = 512;
const H: usize = 288;

const FILES: [(&str, &[u8]); 3] = [
    ("Manifest.json", include_bytes!("../models/bgmv2.mlpackage/Manifest.json")),
    ("Data/com.apple.CoreML/model.mlmodel", include_bytes!("../models/bgmv2.mlpackage/Data/com.apple.CoreML/model.mlmodel")),
    ("Data/com.apple.CoreML/weights/weight.bin", include_bytes!("../models/bgmv2.mlpackage/Data/com.apple.CoreML/weights/weight.bin")),
];
const ML_COMPUTE_UNITS_CPU_AND_NEURAL_ENGINE: isize = 3;

#[link(name = "CoreML", kind = "framework")]
extern "C" {}

pub struct Matting {
    model: Id,
    live: OutputPool,
    room: OutputPool,
    has_room: bool,
}

// Core ML models and pixel buffers may move between threads, and `&mut self` keeps it to one.
unsafe impl Send for Matting {}

impl Matting {
    /// Takes a moment: macOS prepares the network for this Mac's Neural Engine.
    pub fn load() -> Result<Self, String> {
        let dir = std::env::temp_dir().join(format!("slipring-model-{}", std::process::id()));
        let model = unpack(&dir).map_err(|e| e.to_string()).and_then(|()| unsafe { compile(&dir) });
        let _ = std::fs::remove_dir_all(&dir);
        let (live, room) = unsafe { (OutputPool::new(W, H), OutputPool::new(W, H)) };
        Ok(Self { model: model?, live, room, has_room: false })
    }

    /// `pixels` is the picture of the empty room, `w` by `h`.
    pub fn set_room(&mut self, pixels: &[Pixel], w: usize, h: usize) {
        self.room.filled(&shrink(pixels, (w, h), (W, H)));
        self.has_room = true;
    }

    /// How surely something is in front of the room, from 0 to 255 per cell of the grid. Empty if
    /// that is not known.
    ///
    /// # Safety
    /// `frame` must be a valid BGRA `CVPixelBufferRef`.
    pub unsafe fn foreground(&mut self, frame: CVPixelBufferRef) -> Vec<[u8; 1]> {
        let picture = sample::<4>(frame, W, H);
        if !self.has_room || picture.is_empty() {
            return Vec::new();
        }
        let _pool = AutoreleasePool::new();
        let live = self.live.filled(&picture);

        let inputs: Id = msg_send![cls("NSMutableDictionary"), sel("dictionary") => Id];
        for (name, buffer) in [("src", live), ("bgr", self.room.latest())] {
            let value: Id = msg_send![cls("MLFeatureValue"), sel("featureValueWithPixelBuffer:"), buffer : CVPixelBufferRef => Id];
            let _: () = msg_send![inputs, sel("setObject:forKey:"), value : Id, nsstring(name) : Id => ()];
        }
        let mut err: Id = null_mut();
        let provider: Id = msg_send![cls("MLDictionaryFeatureProvider"), sel("alloc") => Id];
        let provider: Id = msg_send![provider, sel("initWithDictionary:error:"), inputs : Id, &mut err : *mut Id => Id];
        if provider.is_null() {
            return Vec::new();
        }
        let output: Id = msg_send![self.model, sel("predictionFromFeatures:error:"), provider : Id, &mut err : *mut Id => Id];
        let _: () = msg_send![provider, sel("release") => ()];
        if output.is_null() {
            return Vec::new();
        }
        let alpha: Id = msg_send![output, sel("featureValueForName:"), nsstring("pha") : Id => Id];
        let alpha: CVPixelBufferRef = msg_send![alpha, sel("imageBufferValue") => CVPixelBufferRef];
        sample::<1>(alpha, COLS, ROWS)
    }
}

impl Drop for Matting {
    fn drop(&mut self) {
        unsafe {
            let _: () = msg_send![self.model, sel("release") => ()];
        }
    }
}

fn unpack(dir: &Path) -> std::io::Result<()> {
    for (name, bytes) in FILES {
        let path = dir.join("bgmv2.mlpackage").join(name);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, bytes)?;
    }
    Ok(())
}

/// Compiles and loads the network unpacked in `dir`. Retained.
unsafe fn compile(dir: &Path) -> Result<Id, String> {
    let _pool = AutoreleasePool::new();
    let mut err: Id = null_mut();
    let path = nsstring(&dir.join("bgmv2.mlpackage").to_string_lossy());
    let source: Id = msg_send![cls("NSURL"), sel("fileURLWithPath:"), path : Id => Id];
    let compiled: Id = msg_send![cls("MLModel"), sel("compileModelAtURL:error:"), source : Id, &mut err : *mut Id => Id];
    if compiled.is_null() {
        return Err(describe(err));
    }
    let config: Id = msg_send![cls("MLModelConfiguration"), sel("new") => Id];
    let _: () = msg_send![config, sel("setComputeUnits:"), ML_COMPUTE_UNITS_CPU_AND_NEURAL_ENGINE : isize => ()];
    let model: Id = msg_send![
        cls("MLModel"), sel("modelWithContentsOfURL:configuration:error:"),
        compiled : Id, config : Id, &mut err : *mut Id => Id
    ];
    let _: () = msg_send![config, sel("release") => ()];
    let result = if model.is_null() { Err(describe(err)) } else { Ok(msg_send![model, sel("retain") => Id]) };
    let files: Id = msg_send![cls("NSFileManager"), sel("defaultManager") => Id];
    let _: bool = msg_send![files, sel("removeItemAtURL:error:"), compiled : Id, null_mut() : *mut Id => bool];
    result
}

unsafe fn describe(err: Id) -> String {
    if err.is_null() {
        return "unknown error".into();
    }
    let text: Id = msg_send![err, sel("localizedDescription") => Id];
    let utf8: *const c_char = msg_send![text, sel("UTF8String") => *const c_char];
    if utf8.is_null() { "unknown error".into() } else { CStr::from_ptr(utf8).to_string_lossy().into_owned() }
}
