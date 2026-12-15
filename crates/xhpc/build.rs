use std::{env, path::Path, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-check-cfg=cfg(native_tray)");
    let target = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let tray = cfg!(feature = "tray") && matches!(target.as_str(), "macos" | "windows");
    if tray {
        println!("cargo:rustc-cfg=native_tray");
    }
    if tray && target == "macos" {
        let source = "src/tray/Tray.swift";
        println!("cargo:rerun-if-changed={source}");
        assert_eq!(
            env::var("CARGO_CFG_TARGET_ARCH").as_deref(),
            Ok("aarch64"),
            "xhpc for macOS requires Apple Silicon"
        );
        let status = Command::new("xcrun")
            .args([
                "--sdk",
                "macosx",
                "swiftc",
                "-parse-as-library",
                "-O",
                "-target",
            ])
            .arg("arm64-apple-macosx13.0")
            .args([source, "-o"])
            .arg(Path::new(&env::var_os("OUT_DIR").unwrap()).join("xhpc-tray"))
            .status()
            .expect("building the macOS tray requires Xcode Command Line Tools");
        assert!(status.success(), "Swift tray build failed");
    }
    if !cfg!(feature = "dashboard") {
        return;
    }
    let ui = Path::new("../../ui");
    for input in [
        "package.json",
        "pnpm-lock.yaml",
        "tsconfig.json",
        "vite.config.ts",
        "index.html",
        "src",
    ] {
        println!("cargo:rerun-if-changed={}", ui.join(input).display());
    }
    let output = Path::new(&env::var_os("OUT_DIR").unwrap()).join("dashboard");
    for args in [["install", "--frozen-lockfile"], ["run", "build"]] {
        let mut pnpm = if cfg!(windows) {
            let mut cmd = Command::new("cmd");
            cmd.args(["/d", "/c", "pnpm"]);
            cmd
        } else {
            Command::new("pnpm")
        };
        let status = pnpm
            .current_dir(ui)
            .env("XHPC_UI_OUT", &output)
            .args(args)
            .status()
            .expect("building the dashboard requires Node.js and pnpm on PATH");
        assert!(status.success(), "pnpm {} failed", args.join(" "));
    }
}
