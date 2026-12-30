use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-changed=../../.git/refs");
    println!("cargo:rerun-if-changed=src/platform/ocr/macos_helper.swift");

    let commit = std::env::var("GITHUB_SHA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default();
    println!("cargo:rustc-env=HOVERDICT_BUILD_COMMIT={commit}");

    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    println!("cargo:rustc-env=HOVERDICT_BUILD_EPOCH={epoch}");

    // Precompile macOS Vision OCR helper at build time so end users do not need Xcode CLT / swiftc.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR not set"));
        let out_bin = out_dir.join("macos_ocr_helper");
        let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
        let swift_target = match arch.as_str() {
            "aarch64" => Some("arm64-apple-macos12.0"),
            "x86_64" => Some("x86_64-apple-macos12.0"),
            _ => None,
        };
        println!("cargo:rerun-if-changed=src/platform/macos.m");
        let obj = out_dir.join("macos.o");
        let target = swift_target.expect("unsupported macOS architecture");
        assert!(Command::new("clang")
            .args(["-target", target, "-fobjc-arc", "-Wall", "-Werror", "-c", "src/platform/macos.m", "-o"])
            .arg(&obj).status().expect("clang").success());
        println!("cargo:rerun-if-changed=src/platform/hotkeys/events.c");
        let events = out_dir.join("events.o");
        assert!(Command::new("clang")
            .args(["-target", target, "-Wall", "-Werror", "-c", "src/platform/hotkeys/events.c", "-o"])
            .arg(&events).status().expect("clang").success());
        assert!(Command::new("ar").arg("rcs").arg(out_dir.join("libhdapple.a"))
            .arg(obj).arg(events).status().expect("ar").success());
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=hdapple");
        println!("cargo:rustc-link-lib=framework=AppKit");
        println!("cargo:rustc-link-lib=framework=ApplicationServices");
        println!("cargo:rustc-link-lib=framework=QuartzCore");
        println!("cargo:rustc-link-lib=objc");
        let mut cmd = Command::new("swiftc");
        cmd.arg("-O").args(["-target", target]);
        cmd.arg("src/platform/ocr/macos_helper.swift")
            .arg("-o")
            .arg(&out_bin);
        let status = cmd
            .status()
            .expect("failed to invoke swiftc to precompile macos_helper.swift");
        assert!(
            status.success() && out_bin.is_file(),
            "swiftc failed to compile macos_helper.swift (status: {status})"
        );
        // Keep CI independent of Cargo's private build directory layout.
        println!("cargo:rerun-if-env-changed=HOVERDICT_HELPER_AUDIT");
        if let Some(dest) = std::env::var_os("HOVERDICT_HELPER_AUDIT") {
            std::fs::copy(&out_bin, dest).expect("export embedded helper for architecture check");
        }
    }
}
