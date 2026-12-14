use std::{env, path::Path, process::Command};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let source = "src/tray/Tray.swift";
        println!("cargo:rerun-if-changed={source}");
        let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
            "aarch64" => "arm64",
            "x86_64" => "x86_64",
            arch => panic!("unsupported macOS architecture: {arch}"),
        };
        let status = Command::new("xcrun")
            .args([
                "--sdk",
                "macosx",
                "swiftc",
                "-parse-as-library",
                "-O",
                "-target",
            ])
            .arg(format!("{arch}-apple-macosx13.0"))
            .args([source, "-o"])
            .arg(Path::new(&env::var_os("OUT_DIR").unwrap()).join("xhpc-tray"))
            .status()
            .expect("building the macOS tray requires Xcode Command Line Tools");
        assert!(status.success(), "Swift tray build failed");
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
