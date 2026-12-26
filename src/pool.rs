//! Picture buffers that the graphics card and the models can read.

use crate::vision::CVPixelBufferRef;
use std::ffi::c_void;
use std::ptr::{null, null_mut};

const K_CV_BGRA: u32 = 0x4247_5241;

extern "C" {
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    static kCFBooleanTrue: *const c_void;
    static kCVPixelBufferIOSurfacePropertiesKey: *const c_void;
    static kCVPixelBufferMetalCompatibilityKey: *const c_void;

    fn CFDictionaryCreate(
        alloc: *const c_void,
        keys: *const *const c_void,
        vals: *const *const c_void,
        count: isize,
        kcb: *const c_void,
        vcb: *const c_void,
    ) -> *const c_void;
    fn CFRelease(cf: *const c_void);

    fn CVPixelBufferCreate(
        alloc: *const c_void, w: usize, h: usize, fmt: u32, attrs: *const c_void, out: *mut CVPixelBufferRef,
    ) -> i32;
    fn CVPixelBufferRelease(buf: CVPixelBufferRef);
    fn CVPixelBufferLockBaseAddress(buf: CVPixelBufferRef, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buf: CVPixelBufferRef, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(buf: CVPixelBufferRef) -> *mut u8;
    fn CVPixelBufferGetBytesPerRow(buf: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetHeight(buf: CVPixelBufferRef) -> usize;
}

pub struct OutputPool {
    width: usize,
    buffers: [CVPixelBufferRef; 4],
    cursor: usize,
}

impl OutputPool {
    pub unsafe fn new(width: usize, height: usize) -> Self {
        let empty_iosurf = CFDictionaryCreate(
            null(), null(), null(), 0,
            &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks,
        );
        let keys = [kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey];
        let vals = [empty_iosurf, kCFBooleanTrue];
        let attrs = CFDictionaryCreate(
            null(), keys.as_ptr(), vals.as_ptr(), 2,
            &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks,
        );

        let mut buffers = [null_mut(); 4];
        for slot in &mut buffers {
            let status = CVPixelBufferCreate(null(), width, height, K_CV_BGRA, attrs, slot);
            assert_eq!(status, 0, "IOSurface CVPixelBufferCreate failed");
        }
        CFRelease(attrs);
        CFRelease(empty_iosurf);
        Self { width, buffers, cursor: 0 }
    }

    /// `next_buffer` with a picture in it.
    pub fn filled(&mut self, pixels: &[[u8; 4]]) -> CVPixelBufferRef {
        let buffer = self.next_buffer();
        unsafe {
            assert_eq!(pixels.len(), self.width * CVPixelBufferGetHeight(buffer));
            CVPixelBufferLockBaseAddress(buffer, 0);
            let (base, stride) = (CVPixelBufferGetBaseAddress(buffer), CVPixelBufferGetBytesPerRow(buffer));
            for (y, row) in pixels.chunks_exact(self.width).enumerate() {
                std::ptr::copy_nonoverlapping(row.as_ptr().cast(), base.add(y * stride), row.len() * 4);
            }
            CVPixelBufferUnlockBaseAddress(buffer, 0);
        }
        buffer
    }

    /// The buffer `next_buffer` returned last.
    pub fn latest(&self) -> CVPixelBufferRef {
        self.buffers[(self.cursor + self.buffers.len() - 1) % self.buffers.len()]
    }

    pub fn next_buffer(&mut self) -> CVPixelBufferRef {
        let b = self.buffers[self.cursor];
        self.cursor = (self.cursor + 1) % self.buffers.len();
        b
    }
}

impl Drop for OutputPool {
    fn drop(&mut self) {
        unsafe {
            for b in self.buffers {
                if !b.is_null() { CVPixelBufferRelease(b); }
            }
        }
    }
}
