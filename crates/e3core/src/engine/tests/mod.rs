// SPDX-License-Identifier: MPL-2.0
//! Accounts against mail servers in memory.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tempfile::TempDir;
use tokio::runtime::Handle;
use tokio::time::timeout;

use super::*;
use crate::mail::mailbox::Query;
use crate::net::Trust;

mod accounts;
mod at_rest;
mod devices;
mod worker;

/// A keyring in memory, which can be locked.
#[derive(Clone, Default)]
pub struct FakeKeyring(Arc<Mutex<(HashMap<String, String>, bool)>>);

impl FakeKeyring {
    pub fn lock(&self, locked: bool) {
        self.0.lock().unwrap().1 = locked;
    }

    pub fn names(&self) -> Vec<String> {
        self.0.lock().unwrap().0.keys().cloned().collect()
    }

    pub fn holds(&self, value: &str) -> bool {
        self.0.lock().unwrap().0.values().any(|v| v == value)
    }
}

impl SecretStore for FakeKeyring {
    fn write(&self, name: &str, value: &str) -> bool {
        let mut s = self.0.lock().unwrap();
        if !s.1 {
            s.0.insert(name.into(), value.into());
        }
        !s.1
    }

    fn read(&self, name: &str) -> Option<String> {
        let s = self.0.lock().unwrap();
        s.0.get(name).filter(|_| !s.1).cloned()
    }

    fn remove(&self, name: &str) {
        let mut s = self.0.lock().unwrap();
        if !s.1 {
            s.0.remove(name);
        }
    }
}

pub fn engine(dir: &Path, secrets: Secrets) -> Engine {
    Engine::open(dir, AtRest::new(secrets), Handle::current()).unwrap()
}

pub fn settings(addr: &str, protocol: Incoming, port: u16, smtp_port: u16) -> Settings {
    let at = |port| Endpoint {
        host: "127.0.0.1".into(),
        port,
        security: crate::net::Security::Plain,
        user: String::new(),
        trust: Trust::System,
    };
    Settings {
        addr: addr.into(),
        display_name: "Me".into(),
        protocol,
        incoming: at(port),
        smtp: at(smtp_port),
        auth: Auth::Password { incoming: "pw".into(), smtp: String::new() },
    }
}

/// Every byte under `dir`.
pub fn everything(dir: &Path) -> Vec<u8> {
    let mut all = Vec::new();
    let mut dirs: Vec<PathBuf> = vec![dir.into()];
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() { dirs.push(path) } else { all.extend(std::fs::read(path).unwrap()) }
        }
    }
    all
}

pub fn contains(all: &[u8], what: &str) -> bool {
    all.windows(what.len()).any(|w| w == what.as_bytes())
}

pub async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let wait = async {
        while !f() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(Duration::from_secs(20), wait).await.unwrap_or_else(|_| panic!("never happened: {what}"));
}

pub fn number(a: &Account, sql: &str) -> i64 {
    a.mailbox.db.one(sql, []).unwrap().unwrap()
}

pub fn dir() -> TempDir {
    tempfile::tempdir().unwrap()
}
