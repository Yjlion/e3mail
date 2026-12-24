// SPDX-License-Identifier: MPL-2.0
//! The engine and its runtime. They belong to the GUI thread, where every
//! object of the app lives.
//!
//! The engine is borrowed only while the closure given to `engine` or
//! `account` runs. No signal is emitted in there: QML's handlers call back
//! into the objects, which borrow it again.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use cxx_qt::{CxxQtThread, Threading};
use e3core::engine::{Account, Engine, Staged};
use e3core::mail;
use tokio::runtime::{Handle, Runtime};
use tokio::task::AbortHandle;

use crate::words;

struct Core {
    engine: Engine,
    runtime: Runtime,
}

/// What one object tells the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Note {
    /// An account is new, or was set up again.
    Configured,
    /// Another account is shown, or its backups changed.
    Backups,
}

type Listener = Box<dyn Fn(Note) -> bool>;

thread_local! {
    static CORE: RefCell<Option<Core>> = const { RefCell::new(None) };
    static LISTENERS: RefCell<Vec<Listener>> = const { RefCell::new(Vec::new()) };
    // Beside CORE, so that they can be asked while the engine is borrowed.
    static OFFLINE: Cell<bool> = const { Cell::new(false) };
    static DATA_DIR: RefCell<PathBuf> = const { RefCell::new(PathBuf::new()) };
}

pub fn runtime() -> std::io::Result<Runtime> {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().thread_name("e3mail").build()
}

/// `offline`: no account connects (screenshots, `--offline`).
pub fn set(engine: Engine, runtime: Runtime, data_dir: PathBuf, offline: bool) {
    OFFLINE.set(offline);
    DATA_DIR.set(data_dir);
    CORE.set(Some(Core { engine, runtime }));
}

/// Ends every connection and the runtime.
pub fn close() {
    LISTENERS.take();
    if let Some(mut core) = CORE.take() {
        core.runtime.block_on(core.engine.stop_all());
        drop(core.engine);
        // Tasks that hang on a dead network do not keep the app open.
        core.runtime.shutdown_timeout(Duration::from_secs(2));
    }
}

/// None before `set` and after `close`.
pub fn engine<T>(f: impl FnOnce(&mut Engine) -> T) -> Option<T> {
    CORE.with_borrow_mut(|c| c.as_mut().map(|c| f(&mut c.engine)))
}

/// The engine with a way to wait for what it does.
pub fn engine_and_runtime<T>(f: impl FnOnce(&mut Engine, &Handle) -> T) -> Option<T> {
    CORE.with_borrow_mut(|c| c.as_mut().map(|c| f(&mut c.engine, c.runtime.handle())))
}

pub fn data_dir() -> PathBuf {
    DATA_DIR.with_borrow(Clone::clone)
}

/// Connects it, unless the app runs offline.
pub fn start(a: &mut Account) -> mail::Result<()> {
    if OFFLINE.get() { Ok(()) } else { a.start() }
}

/// Fetches and sends now, unless the app runs offline.
pub fn sync(a: &mut Account) -> mail::Result<()> {
    if OFFLINE.get() { Ok(()) } else { a.sync_now() }
}

/// The selected account, if there is one.
pub fn account<T>(f: impl FnOnce(&mut Account) -> mail::Result<T>) -> Option<mail::Result<T>> {
    engine(|e| {
        let id = e.selected();
        e.account_mut(id).map(f)
    })
    .flatten()
}

/// Takes in an account that was copied or restored, and starts it. Its id, or
/// what stopped it.
pub fn take_in(staged: Staged) -> Result<i32, String> {
    let taken = engine(|e| {
        let a = e.take_in(staged).map_err(|e| words::engine_error(&e))?;
        // It is there, whether or not it connects now.
        if let Err(e) = start(a) {
            tracing::error!("the new account does not start: {e}");
        }
        Ok(a.id())
    });
    taken.unwrap_or_else(|| Err(String::new()))
}

/// Reads from it. Nothing where there is no account, or the database does
/// not answer.
pub fn read<T: Default>(f: impl FnOnce(&mut Account) -> mail::Result<T>) -> T {
    match account(f) {
        Some(Ok(v)) => v,
        Some(Err(e)) => {
            tracing::error!("reading the mailbox: {e}");
            T::default()
        }
        None => T::default(),
    }
}

/// Runs in the background, unless the app is closing.
pub fn spawn(f: impl Future<Output = ()> + Send + 'static) -> Option<AbortHandle> {
    CORE.with_borrow(|c| c.as_ref().map(|c| c.runtime.spawn(f).abort_handle()))
}

pub fn block_on<T>(f: impl Future<Output = T>) -> Option<T> {
    let handle = CORE.with_borrow(|c| c.as_ref().map(|c| c.runtime.handle().clone()))?;
    Some(handle.block_on(f))
}

/// `f` is asked at every `announce` until it returns false.
pub fn listen(f: impl Fn(Note) -> bool + 'static) {
    LISTENERS.with_borrow_mut(|l| l.push(Box::new(f)));
}

pub fn announce(note: Note) {
    LISTENERS.with_borrow_mut(|l| l.retain(|f| f(note)));
}

/// A task that ends with the object that holds it.
#[derive(Default)]
pub struct Task(Option<AbortHandle>);

impl Task {
    pub fn spawn(&mut self, f: impl Future<Output = ()> + Send + 'static) {
        self.stop();
        self.0 = spawn(f);
    }

    pub fn stop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Something that happens once, later; starting it again puts it off.
#[derive(Default)]
pub struct Timer(Task);

impl Timer {
    pub fn start<T: Threading + 'static>(
        &mut self,
        after: Duration,
        object: CxxQtThread<T>,
        f: impl FnOnce(Pin<&mut T>) + Send + 'static,
    ) {
        self.0.spawn(async move {
            tokio::time::sleep(after).await;
            // It fails only when the object is gone.
            let _ = object.queue(f);
        });
    }

    pub fn stop(&mut self) {
        self.0.stop();
    }
}
