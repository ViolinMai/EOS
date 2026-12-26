use std::process::Command;

fn main() {
    let commit = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string());

    let date = Command::new("date")
        .args(["+%Y-%m-%d %H:%M"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "2026-11-25".to_string());

    println!("cargo:rustc-env=EOS_GIT_COMMIT={}", commit);
    println!("cargo:rustc-env=EOS_BUILD_DATE={}", date);
    println!("cargo:rustc-env=EOS_VERSION=0.2.0-baremetal");
    println!("cargo:rerun-if-changed=../.git/HEAD");
}
