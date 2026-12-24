// SPDX-License-Identifier: MPL-2.0
//! What Android wants to be told before the engine starts.
#![allow(unsafe_code)]

use std::ffi::c_void;

/// Before `Engine::open`, once. After it Iroh's resolver can ask for the
/// network's nameservers (it panics otherwise), and the Keystore and the
/// system's trust in certificates can be asked for.
///
/// # Safety
/// `vm` is the process's JavaVM, and `context` a global reference to the
/// application's Context that is never deleted.
pub unsafe fn init(vm: *mut c_void, context: *mut c_void) -> Result<(), String> {
    unsafe {
        iroh::dns::install_android_jni_context(vm, context);
        e3android::init(vm, context)
    }
}
