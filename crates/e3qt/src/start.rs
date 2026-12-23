// SPDX-License-Identifier: MPL-2.0
//! What main.cpp does with the engine: opening it, the passphrase, closing.
#![allow(unsafe_code)]

use std::path::Path;

use cxx_qt_lib::QString;
use e3core::engine::{AtRest, Engine, Secrets};
use e3core::util::paths;

use crate::{log, session};

#[cxx_qt::bridge(namespace = "e3qt")]
mod ffi {
    #[namespace = ""]
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    extern "Rust" {
        /// First of all: what the engine logs goes to Qt's log.
        fn log_to_qt();
        /// Android only, before `open`: the process's JavaVM, and a global
        /// reference to the application's Context, as addresses.
        fn android_context(vm: usize, context: usize);
        /// Where everything is kept, made if it is not there. Empty if it
        /// cannot be.
        fn data_directory(given: &QString) -> QString;
        /// Opens the accounts. What stopped it, or empty.
        fn open(data_dir: &QString, offline: bool) -> QString;
        /// Whether they wait for a passphrase (ADR 0023).
        fn is_locked() -> bool;
        fn unlock(passphrase: &QString) -> bool;
        /// Connects every account, unless opened offline.
        fn start_all();
        /// Before the application ends.
        fn close();
    }
}

fn log_to_qt() {
    log::install();
}

#[cfg(target_os = "android")]
fn android_context(vm: usize, context: usize) {
    // Safe: main.cpp passes what the declaration asks for.
    if let Err(e) = unsafe { e3core::android::init(vm as *mut _, context as *mut _) } {
        tracing::error!("the engine cannot reach Android: {e}");
    }
}

#[cfg(not(target_os = "android"))]
fn android_context(_: usize, _: usize) {}

fn data_directory(given: &QString) -> QString {
    let given = given.to_string();
    match paths::data_dir((!given.is_empty()).then(|| Path::new(&given))) {
        Ok(dir) => QString::from(&dir.to_string_lossy().into_owned()),
        Err(e) => {
            tracing::error!("no data directory: {e}");
            QString::default()
        }
    }
}

fn open(data_dir: &QString, offline: bool) -> QString {
    let dir = data_dir.to_string();
    match open_engine(Path::new(&dir), offline) {
        Ok(()) => QString::default(),
        Err(e) => QString::from(&e),
    }
}

fn open_engine(dir: &Path, offline: bool) -> Result<(), String> {
    let runtime = session::runtime().map_err(|e| e.to_string())?;
    let engine =
        Engine::open(dir, AtRest::new(Secrets::system()), runtime.handle().clone()).map_err(|e| e.to_string())?;
    session::set(engine, runtime, dir.to_path_buf(), offline);
    Ok(())
}

fn is_locked() -> bool {
    session::engine(|e| e.is_locked()).unwrap_or(false)
}

fn unlock(passphrase: &QString) -> bool {
    match session::engine(|e| e.unlock(&passphrase.to_string())) {
        Some(Ok(opened)) => opened,
        Some(Err(e)) => {
            tracing::error!("unlocking: {e}");
            false
        }
        None => false,
    }
}

fn start_all() {
    session::engine(|e| {
        for a in e.accounts_mut() {
            if let Err(e) = session::start(a) {
                tracing::error!("an account does not start: {e}");
            }
        }
    });
}

fn close() {
    session::close();
}
