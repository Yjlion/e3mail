// SPDX-License-Identifier: MPL-2.0
use std::path::{Path, PathBuf};

/// Where e3mail keeps its data. Resolved in this order:
///   1. `explicit`: the CLI's `--data-dir`, or a test's directory;
///   2. the `E3MAIL_DATA_DIR` environment variable;
///   3. portable mode: a `portable.txt` file or a `data/` directory beside the
///      executable, in which case `data/` beside the executable is used, so an
///      unzipped copy leaves nothing behind on the machine;
///   4. the platform's application data location.
///
/// On Android there is no platform location to find from here; the app passes
/// its files directory as `explicit`.
pub fn data_dir(explicit: Option<&Path>) -> std::io::Result<PathBuf> {
    let env = std::env::var_os("E3MAIL_DATA_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    let dir = resolve(explicit, env, exe_dir.as_deref(), dirs::data_dir()).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "no application data directory on this platform")
    })?;
    std::fs::create_dir_all(&dir)?;
    std::path::absolute(dir)
}

/// The accounts of the Rust version. Not `accounts`, where v0.4 and older keep
/// theirs in formats this version does not read (ADR 0028): the two can share
/// a data directory without touching each other's files.
pub fn accounts_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("accounts-2")
}

/// First-launch disclosure acknowledgement lives beside the accounts, not in
/// any one account: it must exist before an account does and outlive them.
pub fn first_run_marker(data_dir: &Path) -> PathBuf {
    data_dir.join("first-run-acknowledged")
}

pub fn is_portable(exe_dir: &Path) -> bool {
    exe_dir.join("portable.txt").exists() || exe_dir.join("data").is_dir()
}

fn resolve(
    explicit: Option<&Path>,
    env: Option<PathBuf>,
    exe_dir: Option<&Path>,
    platform: Option<PathBuf>,
) -> Option<PathBuf> {
    explicit
        .map(Path::to_path_buf)
        .or(env)
        .or_else(|| exe_dir.filter(|d| is_portable(d)).map(|d| d.join("data")))
        .or_else(|| platform.map(|d| d.join("e3mail")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_of_resolution() {
        let exe = tempfile::tempdir().unwrap();
        let platform = Some(PathBuf::from("/platform"));
        let r = |explicit, env: Option<&str>| {
            resolve(explicit, env.map(PathBuf::from), Some(exe.path()), platform.clone()).unwrap()
        };
        assert_eq!(r(None, None), Path::new("/platform/e3mail"));
        std::fs::write(exe.path().join("portable.txt"), "").unwrap();
        assert_eq!(r(None, None), exe.path().join("data"));
        assert_eq!(r(None, Some("/env")), Path::new("/env"));
        assert_eq!(r(Some(Path::new("/given")), Some("/env")), Path::new("/given"));
    }
}
