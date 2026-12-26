use crate::msg_send;
use crate::objc::{
    class_addIvar, class_addMethod, cls, object_getInstanceVariable, object_setInstanceVariable,
    objc_allocateClassPair, objc_registerClassPair, sel, Id, Imp, Sel,
};
use crate::vision::CVPixelBufferRef;
use std::ffi::{c_char, c_void};
use std::ptr::null_mut;
use std::sync::{Condvar, Mutex, Once};
use std::time::Duration;

const K_CV_PIXEL_FORMAT_32_BGRA: u32 = 0x4247_5241; // 'BGRA'

extern "C" {
    static AVMediaTypeVideo: Id;
    static AVCaptureSessionPreset1920x1080: Id;
    static kCVPixelBufferPixelFormatTypeKey: Id;
    static kCVPixelBufferIOSurfacePropertiesKey: Id;
    static kCVPixelBufferMetalCompatibilityKey: Id;

    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> Id;
    fn CMSampleBufferGetImageBuffer(sbuf: *mut c_void) -> CVPixelBufferRef;
    fn CVPixelBufferRetain(buf: CVPixelBufferRef) -> CVPixelBufferRef;
    pub fn CVPixelBufferRelease(buf: CVPixelBufferRef);
}

struct FrameSlot {
    latest: Option<CVPixelBufferRef>,
    seq: u64,
}
unsafe impl Send for FrameSlot {}

struct SharedState {
    slot: Mutex<FrameSlot>,
    cvar: Condvar,
}

static REGISTER_DELEGATE: Once = Once::new();
const IVAR_NAME: &[u8] = b"_rust_ctx\0";

unsafe extern "C" fn did_output_sample_buffer(
    this: Id,
    _cmd: Sel,
    _output: Id,
    sample_buf: *mut c_void,
    _conn: Id,
) {
    let mut raw_ctx: *mut c_void = null_mut();
    object_getInstanceVariable(this, IVAR_NAME.as_ptr() as *const c_char, &mut raw_ctx);
    if raw_ctx.is_null() || sample_buf.is_null() { return; }

    let pix = CMSampleBufferGetImageBuffer(sample_buf);
    if pix.is_null() { return; }
    CVPixelBufferRetain(pix);

    let shared = &*(raw_ctx as *const SharedState);
    if let Ok(mut guard) = shared.slot.lock() {
        if let Some(old) = guard.latest.replace(pix) {
            CVPixelBufferRelease(old);
        }
        guard.seq = guard.seq.wrapping_add(1);
        shared.cvar.notify_one();
    } else {
        CVPixelBufferRelease(pix);
    }
}

fn ensure_delegate_class() {
    REGISTER_DELEGATE.call_once(|| unsafe {
        let sup = cls("NSObject");
        let new_cls = objc_allocateClassPair(sup, b"SlipringCaptureDelegate\0".as_ptr() as _, 0);
        assert!(!new_cls.is_null());
        class_addIvar(
            new_cls,
            IVAR_NAME.as_ptr() as _,
            core::mem::size_of::<*mut c_void>(),
            core::mem::align_of::<*mut c_void>().trailing_zeros() as u8,
            b"^v\0".as_ptr() as _,
        );
        class_addMethod(
            new_cls,
            sel("captureOutput:didOutputSampleBuffer:fromConnection:"),
            did_output_sample_buffer as Imp,
            b"v@:@@@\0".as_ptr() as _,
        );
        objc_registerClassPair(new_cls);
    });
}

pub struct CameraCapture {
    session: Id,
    device: Id,
    _delegate: Id,
    shared: Box<SharedState>,
    last_seq: u64,
}

impl CameraCapture {
    pub unsafe fn start() -> Result<Self, &'static str> {
        ensure_delegate_class();

        let device: Id = msg_send![
            cls("AVCaptureDevice"),
            sel("defaultDeviceWithMediaType:"),
            AVMediaTypeVideo : Id => Id
        ];
        if device.is_null() {
            return Err("No webcam found via AVFoundation");
        }

        let mut err: Id = null_mut();
        let input: Id = msg_send![
            cls("AVCaptureDeviceInput"),
            sel("deviceInputWithDevice:error:"),
            device : Id,
            &mut err : *mut Id => Id
        ];
        if input.is_null() {
            return Err("Camera access denied or camera busy. Allow your terminal app in System Settings -> Privacy & Security -> Camera, then reopen it");
        }

        let session: Id = msg_send![cls("AVCaptureSession"), sel("new") => Id];
        let can_1080: bool = msg_send![
            session, sel("canSetSessionPreset:"), AVCaptureSessionPreset1920x1080 : Id => bool
        ];
        if can_1080 {
            let _: () = msg_send![session, sel("setSessionPreset:"), AVCaptureSessionPreset1920x1080 : Id => ()];
        }
        let _: () = msg_send![session, sel("addInput:"), input : Id => ()];

        let output: Id = msg_send![cls("AVCaptureVideoDataOutput"), sel("new") => Id];
        let _: () = msg_send![output, sel("setAlwaysDiscardsLateVideoFrames:"), true : bool => ()];

        let fmt_num: Id = msg_send![
            cls("NSNumber"), sel("numberWithUnsignedInt:"), K_CV_PIXEL_FORMAT_32_BGRA : u32 => Id
        ];
        let yes_num: Id = msg_send![cls("NSNumber"), sel("numberWithBool:"), true : bool => Id];
        let empty_dict: Id = msg_send![cls("NSDictionary"), sel("dictionary") => Id];

        let keys = [
            kCVPixelBufferPixelFormatTypeKey,
            kCVPixelBufferIOSurfacePropertiesKey,
            kCVPixelBufferMetalCompatibilityKey,
        ];
        let vals = [fmt_num, empty_dict, yes_num];
        let settings: Id = msg_send![
            cls("NSDictionary"),
            sel("dictionaryWithObjects:forKeys:count:"),
            vals.as_ptr() : *const Id,
            keys.as_ptr() : *const Id,
            3usize : usize => Id
        ];
        let _: () = msg_send![output, sel("setVideoSettings:"), settings : Id => ()];

        let shared = Box::new(SharedState {
            slot: Mutex::new(FrameSlot { latest: None, seq: 0 }),
            cvar: Condvar::new(),
        });

        let delegate: Id = msg_send![cls("SlipringCaptureDelegate"), sel("new") => Id];
        object_setInstanceVariable(
            delegate,
            IVAR_NAME.as_ptr() as _,
            (&*shared as *const SharedState) as *mut c_void,
        );

        let queue = dispatch_queue_create(b"com.slipring.camera\0".as_ptr() as _, null_mut());
        let _: () = msg_send![output, sel("setSampleBufferDelegate:queue:"), delegate : Id, queue : Id => ()];
        let _: () = msg_send![session, sel("addOutput:"), output : Id => ()];
        let _: () = msg_send![session, sel("startRunning") => ()];

        Ok(Self { session, device, _delegate: delegate, shared, last_seq: 0 })
    }

    /// Mode 0 = Locked, Mode 2 = ContinuousAuto
    unsafe fn set_camera_locks(&self, mode: isize) {
        let mut err: Id = null_mut();
        let locked: bool = msg_send![self.device, sel("lockForConfiguration:"), &mut err : *mut Id => bool];
        if !locked { return; }

        let exp_ok: bool = msg_send![self.device, sel("isExposureModeSupported:"), mode : isize => bool];
        if exp_ok { let _: () = msg_send![self.device, sel("setExposureMode:"), mode : isize => ()]; }

        let wb_ok: bool = msg_send![self.device, sel("isWhiteBalanceModeSupported:"), mode : isize => bool];
        if wb_ok { let _: () = msg_send![self.device, sel("setWhiteBalanceMode:"), mode : isize => ()]; }

        let foc_ok: bool = msg_send![self.device, sel("isFocusModeSupported:"), mode : isize => bool];
        if foc_ok { let _: () = msg_send![self.device, sel("setFocusMode:"), mode : isize => ()]; }

        let _: () = msg_send![self.device, sel("unlockForConfiguration") => ()];
    }

    pub unsafe fn lock_optics(&self) { self.set_camera_locks(0); }
    pub unsafe fn restore_auto_optics(&self) { self.set_camera_locks(2); }

    /// Returns a retained CVPixelBufferRef; caller releases via CVPixelBufferRelease.
    pub unsafe fn next_frame(&mut self, timeout: Duration) -> Option<CVPixelBufferRef> {
        let guard = self.shared.slot.lock().ok()?;
        let (mut guard, _) = self
            .shared
            .cvar
            .wait_timeout_while(guard, timeout, |s| s.seq == self.last_seq || s.latest.is_none())
            .ok()?;
        let pix = guard.latest.take()?;
        self.last_seq = guard.seq;
        Some(pix)
    }

    pub unsafe fn stop(&self) {
        self.restore_auto_optics();
        let _: () = msg_send![self.session, sel("stopRunning") => ()];
    }
}
