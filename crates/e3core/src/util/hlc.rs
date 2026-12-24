// SPDX-License-Identifier: MPL-2.0
use super::now_ms;

/// Hybrid logical clock: physical milliseconds in the high 48 bits, a logical
/// counter in the low 16. Monotonic on one device even if the wall clock steps
/// back, and causally ordered across devices once they have exchanged ops.
/// Every op-log entry is stamped with one, so last-writer-wins is decided the
/// same way on every replica.
#[derive(Debug, Default, Clone, Copy)]
pub struct Hlc {
    last: i64,
}

impl Hlc {
    pub fn new(last: i64) -> Self {
        Self { last }
    }

    pub fn now(&mut self) -> i64 {
        self.now_at(now_ms())
    }

    /// Advance past a timestamp received from another device.
    pub fn observe(&mut self, remote: i64) -> i64 {
        self.observe_at(remote, now_ms())
    }

    pub fn last(&self) -> i64 {
        self.last
    }

    pub fn physical_ms(hlc: i64) -> i64 {
        hlc >> 16
    }

    fn now_at(&mut self, wall_ms: i64) -> i64 {
        self.last = (wall_ms << 16).max(self.last.saturating_add(1));
        self.last
    }

    fn observe_at(&mut self, remote: i64, wall_ms: i64) -> i64 {
        self.last = self.last.max(remote);
        self.now_at(wall_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_when_the_wall_clock_steps_back() {
        let mut c = Hlc::default();
        let a = c.now_at(1000);
        let b = c.now_at(500);
        assert_eq!(b, a + 1);
        assert_eq!(Hlc::physical_ms(b), 1000);
    }

    #[test]
    fn outranks_what_it_observed() {
        let mut c = Hlc::new(5);
        let remote = 9_000 << 16;
        assert_eq!(c.observe_at(remote, 10), remote + 1);
        assert!(c.now_at(10) > remote + 1);
        // A clock ahead of the remote stays ahead.
        assert_eq!(c.observe_at(1, 20_000), 20_000 << 16);
    }

    #[test]
    fn a_hostile_timestamp_does_not_overflow() {
        let mut c = Hlc::default();
        assert_eq!(c.observe_at(i64::MAX, 1), i64::MAX);
    }
}
