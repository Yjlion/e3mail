// SPDX-License-Identifier: MPL-2.0
pub mod hlc;
pub mod paths;
pub mod text;
pub mod time;

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}
