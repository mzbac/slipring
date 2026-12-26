//! Minimal Objective-C runtime bindings: just enough to message classes, define new ones and
//! manage autorelease pools.

use std::ffi::{c_char, c_void, CString};

pub type Id = *mut c_void;
pub type Class = *mut c_void;
pub type Sel = *const c_void;
pub type Imp = *const c_void;

extern "C" {
    fn objc_getClass(name: *const c_char) -> Class;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
    fn objc_msgSend();
    #[cfg(target_arch = "x86_64")]
    fn objc_msgSend_stret();

    pub fn objc_allocateClassPair(superclass: Class, name: *const c_char, extra: usize) -> Class;
    pub fn objc_registerClassPair(cls: Class);
    pub fn class_addMethod(cls: Class, name: Sel, imp: Imp, types: *const c_char) -> bool;
    pub fn class_addIvar(
        cls: Class, name: *const c_char, size: usize, log2_align: u8, types: *const c_char,
    ) -> bool;
    pub fn object_getInstanceVariable(obj: Id, name: *const c_char, out: *mut *mut c_void) -> *mut c_void;
    pub fn object_setInstanceVariable(obj: Id, name: *const c_char, value: *mut c_void) -> *mut c_void;
}

/// Entry point for a message returning `R`. x86_64 returns structs over 16 bytes through a
/// separate trampoline; arm64 uses one entry point for everything.
#[doc(hidden)]
#[inline(always)]
pub fn msg_send_entry<R>() -> *const c_void {
    #[cfg(target_arch = "x86_64")]
    if core::mem::size_of::<R>() > 16 {
        return objc_msgSend_stret as *const c_void;
    }
    objc_msgSend as *const c_void
}

/// Looks up a class, panicking if it does not exist: messaging a missing class is a silent no-op
/// that would otherwise surface much later as a mysterious nil.
pub fn cls(name: &str) -> Class {
    let c = CString::new(name).expect("class name contains NUL");
    let class = unsafe { objc_getClass(c.as_ptr()) };
    assert!(!class.is_null(), "Objective-C class {name} not found");
    class
}

pub fn sel(name: &str) -> Sel {
    let c = CString::new(name).expect("selector contains NUL");
    unsafe { sel_registerName(c.as_ptr()) }
}

/// Autoreleased `NSString`.
pub fn nsstring(s: &str) -> Id {
    const NS_UTF8: usize = 4;
    unsafe {
        let raw: Id = crate::msg_send![cls("NSString"), sel("alloc") => Id];
        let raw: Id = crate::msg_send![
            raw, sel("initWithBytes:length:encoding:"),
            s.as_ptr() : *const u8, s.len() : usize, NS_UTF8 : usize => Id
        ];
        crate::msg_send![raw, sel("autorelease") => Id]
    }
}

/// Drains on drop. Must be dropped on the thread that created it, in LIFO order.
pub struct AutoreleasePool(*mut c_void);

impl AutoreleasePool {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}

impl Drop for AutoreleasePool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}

/// `msg_send![receiver, selector, arg : Type, ... => ReturnType]`
///
/// Every argument carries its C type because the call goes through a function pointer cast to the
/// method's real signature. Arguments are munched token by token since `macro_rules!` does not
/// allow `:` directly after an `expr` fragment.
#[macro_export]
macro_rules! msg_send {
    ($obj:expr, $sel:expr => $ret:ty) => {{
        let f: unsafe extern "C" fn($crate::objc::Id, $crate::objc::Sel) -> $ret =
            ::core::mem::transmute($crate::objc::msg_send_entry::<$ret>());
        f($obj, $sel)
    }};
    ($obj:expr, $sel:expr, $($args:tt)+) => {
        $crate::__msg_send_args!([$obj, $sel] [] [] $($args)+)
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __msg_send_args {
    // Final argument.
    ([$obj:expr, $sel:expr] [$({$($e:tt)+} {$t:ty})*] [$($cur:tt)+] : $last:ty => $ret:ty) => {{
        let f: unsafe extern "C" fn($crate::objc::Id, $crate::objc::Sel, $($t,)* $last) -> $ret =
            ::core::mem::transmute($crate::objc::msg_send_entry::<$ret>());
        f($obj, $sel, $($($e)+,)* $($cur)+)
    }};
    // Argument followed by more arguments.
    ([$($head:tt)+] [$($done:tt)*] [$($cur:tt)+] : $t:ty, $($rest:tt)+) => {
        $crate::__msg_send_args!([$($head)+] [$($done)* {$($cur)+} {$t}] [] $($rest)+)
    };
    // Shift one token of the current argument's expression.
    ([$($head:tt)+] [$($done:tt)*] [$($cur:tt)*] $next:tt $($rest:tt)*) => {
        $crate::__msg_send_args!([$($head)+] [$($done)*] [$($cur)* $next] $($rest)*)
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C)]
    #[derive(Copy, Clone, Debug, PartialEq)]
    struct Rect([f64; 4]);

    #[test]
    fn messages_round_trip() {
        let _pool = AutoreleasePool::new();
        unsafe {
            let s = nsstring("vanished ●");
            let len: usize = crate::msg_send![s, sel("length") => usize];
            assert_eq!(len, 10);

            let objs = [nsstring("a"), nsstring("b")];
            let arr: Id = crate::msg_send![
                cls("NSArray"), sel("arrayWithObjects:count:"),
                objs.as_ptr() : *const Id, objs.len() : usize => Id
            ];
            let n: usize = crate::msg_send![arr, sel("count") => usize];
            assert_eq!(n, 2);

            // Struct passed by value and returned by value.
            let r = Rect([1.0, 2.0, 3.0, 4.0]);
            let v: Id = crate::msg_send![cls("NSValue"), sel("valueWithRect:"), r : Rect => Id];
            let back: Rect = crate::msg_send![v, sel("rectValue") => Rect];
            assert_eq!(back, r);
        }
    }
}
