// SPDX-License-Identifier: MPL-2.0
//! What the engine logs goes where Qt's own messages do: to standard error,
//! or Android's log. RUST_LOG chooses what; without it, errors, and what the
//! engine itself did.

use std::io::Write;

use tracing::{Level, Metadata};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

use crate::shim::ffi;

struct ToQt;

/// One event, written when it is dropped.
struct Line {
    level: i32,
    text: Vec<u8>,
}

impl<'a> MakeWriter<'a> for ToQt {
    type Writer = Line;

    fn make_writer(&'a self) -> Line {
        Line { level: 0, text: Vec::new() }
    }

    fn make_writer_for(&'a self, meta: &Metadata<'_>) -> Line {
        let level = match *meta.level() {
            Level::ERROR => 3,
            Level::WARN => 2,
            Level::INFO => 1,
            _ => 0,
        };
        Line { level, text: Vec::new() }
    }
}

impl Write for Line {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.text.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        ffi::log(self.level, String::from_utf8_lossy(&self.text).trim_end());
    }
}

/// Later calls do nothing.
pub fn install() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("error,e3core=info,e3qt=info"));
    let format = tracing_subscriber::fmt().with_env_filter(filter).with_writer(ToQt);
    let _ = format.with_ansi(false).without_time().with_level(false).try_init();
}
