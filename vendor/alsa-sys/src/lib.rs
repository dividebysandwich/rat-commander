//! alsa-sys 0.4.0's bindings, with libasound opened at run time.
//!
//! Upstream declares every ALSA function in an `extern` block and links
//! `libasound`, so a program using it will not even start where the library is
//! missing. Here each function is a small wrapper instead: on its first call it
//! looks its symbol up in `libasound.so.2` (opened with `dlopen` on first use)
//! and keeps the address for later calls. Types, constants and function
//! signatures are upstream's, so the `alsa` crate builds against this unchanged.
//!
//! Call [`library_available`] before anything that reaches ALSA. If a wrapper
//! runs without the library (or the library lacks its symbol) it panics, as
//! there is no value of the function's return type that could stand for
//! "not there".

#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(non_upper_case_globals)]
#![allow(clippy::all)]
#![no_std]

use libc::{pid_t, pollfd, timespec, timeval, FILE};

pub const SND_PCM_NONBLOCK: core::ffi::c_int = 0x1;
pub const SND_PCM_ASYNC: core::ffi::c_int = 0x2;

pub const SND_SEQ_OPEN_OUTPUT: i32 = 1;
pub const SND_SEQ_OPEN_INPUT: i32 = 2;
pub const SND_SEQ_OPEN_DUPLEX: i32 = SND_SEQ_OPEN_OUTPUT | SND_SEQ_OPEN_INPUT;
pub const SND_SEQ_NONBLOCK: i32 = 0x0001;
pub const SND_SEQ_ADDRESS_BROADCAST: u8 = 255;
pub const SND_SEQ_ADDRESS_SUBSCRIBERS: u8 = 254;
pub const SND_SEQ_ADDRESS_UNKNOWN: u8 = 253;
pub const SND_SEQ_QUEUE_DIRECT: u8 = 253;
pub const SND_SEQ_TIME_MODE_MASK: u8 = 1 << 1;
pub const SND_SEQ_TIME_STAMP_MASK: u8 = 1 << 0;
pub const SND_SEQ_TIME_MODE_REL: u8 = 1 << 1;
pub const SND_SEQ_TIME_STAMP_REAL: u8 = 1 << 0;
pub const SND_SEQ_TIME_STAMP_TICK: u8 = 0 << 0;
pub const SND_SEQ_TIME_MODE_ABS: u8 = 0 << 1;
pub const SND_SEQ_CLIENT_SYSTEM: u8 = 0;
pub const SND_SEQ_PORT_SYSTEM_TIMER: u8 = 0;
pub const SND_SEQ_PORT_SYSTEM_ANNOUNCE: u8 = 1;
pub const SND_SEQ_PRIORITY_HIGH: u8 = 1 << 4;
pub const SND_SEQ_EVENT_LENGTH_FIXED: u8 = 0 << 2;
pub const SND_SEQ_EVENT_LENGTH_MASK: u8 = 3 << 2;
pub const SND_SEQ_EVENT_LENGTH_VARIABLE: u8 = 1 << 2;
pub const SND_SEQ_EVENT_LENGTH_VARUSR: u8 = 2 << 2;

/// The library loader behind the wrappers.
mod dl {
    use core::ffi::{c_char, c_void};
    use core::ptr::null_mut;
    use core::sync::atomic::{AtomicPtr, AtomicU8, Ordering};

    /// The sonames tried, in order: the runtime library every distribution
    /// ships, then the development symlink.
    const NAMES: [&[u8]; 2] = [b"libasound.so.2\0", b"libasound.so\0"];

    const UNTRIED: u8 = 0;
    const LOADED: u8 = 1;
    const MISSING: u8 = 2;

    static STATE: AtomicU8 = AtomicU8::new(UNTRIED);
    static HANDLE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

    /// The library's handle, opening it on first use; null when it is not
    /// installed. Two threads racing here both `dlopen` it, which is harmless:
    /// the loader counts references and hands back the same handle.
    pub fn handle() -> *mut c_void {
        match STATE.load(Ordering::Acquire) {
            LOADED => return HANDLE.load(Ordering::Acquire),
            MISSING => return null_mut(),
            _ => {}
        }
        let mut found = null_mut();
        for name in NAMES {
            // SAFETY: `name` is NUL-terminated.
            found = unsafe {
                libc::dlopen(name.as_ptr().cast::<c_char>(), libc::RTLD_NOW | libc::RTLD_LOCAL)
            };
            if !found.is_null() {
                break;
            }
        }
        HANDLE.store(found, Ordering::Release);
        STATE.store(if found.is_null() { MISSING } else { LOADED }, Ordering::Release);
        found
    }

    /// The address of `name` (NUL-terminated), cached in `slot`.
    pub fn symbol(slot: &AtomicPtr<c_void>, name: &str) -> *mut c_void {
        let cached = slot.load(Ordering::Relaxed);
        if !cached.is_null() {
            return cached;
        }
        let lib = handle();
        let bare = name.trim_end_matches('\0');
        if lib.is_null() {
            panic!("{bare}: the ALSA library (libasound.so.2) is not installed");
        }
        // SAFETY: `lib` is a live handle (never closed) and `name` is
        // NUL-terminated.
        let found = unsafe { libc::dlsym(lib, name.as_ptr().cast::<c_char>()) };
        if found.is_null() {
            panic!("{bare}: not found in the installed ALSA library");
        }
        slot.store(found, Ordering::Relaxed);
        found
    }
}

/// Whether the ALSA library can be loaded. Opens it if that has not happened
/// yet; the answer is remembered, so this is cheap to call again.
pub fn library_available() -> bool {
    !dl::handle().is_null()
}

/// Define each declared function as a wrapper that calls the library's own,
/// looked up on first use.
macro_rules! dynamic {
    ($(
        $(#[$meta:meta])*
        pub fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)?;
    )*) => {$(
        $(#[$meta])*
        #[inline]
        pub unsafe fn $name($($arg: $ty),*) $(-> $ret)? {
            static SYMBOL: core::sync::atomic::AtomicPtr<core::ffi::c_void> =
                core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());
            let address = dl::symbol(&SYMBOL, concat!(stringify!($name), "\0"));
            // SAFETY: the symbol is the C function this signature declares,
            // as upstream's bindgen output had it.
            let function: unsafe extern "C" fn($($ty),*) $(-> $ret)? =
                core::mem::transmute(address);
            function($($arg),*)
        }
    )*};
}

include!("generated.rs");
