use std::{env, path::Path, process::Command};

fn main() {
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
