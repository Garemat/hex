//! Embeds a build id so the GUI can tell when the running hexd comes from a
//! different build than itself.
//!
//! - Release builds: version + git commit (`0.2.0+1a2b3c4d5e`).
//! - Dev builds: version + a fingerprint of this crate's source
//!   (`0.2.0-dev.9f8e7d6c`). It changes only when the protocol does, which
//!   is when an old hexd and a new app stop understanding each other, so
//!   ordinary commits don't force rebuilds of everything above this crate.

use std::{path::Path, process::Command};

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// FNV-1a over every file under `dir`, in name order (stable across
/// toolchains, unlike `DefaultHasher`).
fn fingerprint(dir: &Path, hash: &mut u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            fingerprint(&path, hash);
        } else if let Ok(bytes) = std::fs::read(&path) {
            for b in path
                .file_name()
                .unwrap()
                .as_encoded_bytes()
                .iter()
                .chain(&bytes)
            {
                *hash ^= u64::from(*b);
                *hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
        }
    }
}

fn main() {
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let id = if std::env::var("PROFILE").as_deref() == Ok("release") {
        if let Some(dir) = git(&["rev-parse", "--git-dir"]) {
            println!("cargo:rerun-if-changed={dir}/HEAD");
            println!("cargo:rerun-if-changed={dir}/logs/HEAD");
        }
        let commit = git(&["rev-parse", "--short=10", "HEAD"]).unwrap_or_else(|| "unknown".into());
        format!("{version}+{commit}")
    } else {
        let mut hash = 0xcbf2_9ce4_8422_2325;
        fingerprint(Path::new("src"), &mut hash);
        println!("cargo:rerun-if-changed=src");
        format!("{version}-dev.{:08x}", hash as u32)
    };
    println!("cargo:rustc-env=HEX_BUILD={id}");
    println!("cargo:rerun-if-changed=build.rs");
}
