//! Embed the Windows icon + version resource into the executable.
//! Uses `windres` (GNU toolchain) to compile `assets/app.rc` to a COFF object and hands it to the
//! linker. If `windres` is unavailable the build still succeeds, just without the exe icon.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() != "windows" {
        return;
    }
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let assets = manifest_dir.join("assets");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default());
    let obj = out_dir.join("app_res.o");

    // The GNU toolchain's `self-contained` folder ships gcc + the DLLs windres needs.
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(rustc) = std::env::var("RUSTC") {
        if let Ok(out) = Command::new(&rustc).args(["--print", "sysroot"]).output() {
            if out.status.success() {
                let sysroot = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let self_contained = PathBuf::from(&sysroot)
                    .join("lib")
                    .join("rustlib")
                    .join("x86_64-pc-windows-gnu")
                    .join("bin")
                    .join("self-contained");
                if self_contained.is_dir() {
                    dirs.push(self_contained);
                }
            }
        }
    }

    let Some(windres) = find_windres(&manifest_dir, &dirs) else {
        println!("cargo:warning=windres not found; building without the embedded exe icon");
        return;
    };
    if let Some(dir) = windres.parent() {
        dirs.insert(0, dir.to_path_buf());
    }
    // Put our extra dirs first, keep the inherited PATH (gcc is usually on it for GNU targets).
    dirs.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
    let Ok(path) = std::env::join_paths(dirs) else {
        println!("cargo:warning=cannot compose PATH for windres; skipping exe icon");
        return;
    };

    // The GNU toolchain's `self-contained` gcc is only a linker driver (no cc1), so windres
    // cannot preprocess the .rc with it. Compile a tiny pass-through preprocessor instead:
    // our .rc has no macros, windres just needs the text echoed (input path is the last arg).
    let helper = compile_rc_preprocessor(&out_dir);

    let mut cmd = Command::new(&windres);
    cmd.arg("--include-dir").arg(&assets);
    if let Some(h) = &helper {
        cmd.arg(format!("--preprocessor={}", h.display()));
    }
    let status = cmd
        .arg(assets.join("app.rc"))
        .arg("-O")
        .arg("coff")
        .arg("-o")
        .arg(&obj)
        .env("PATH", path)
        .status();
    match status {
        Ok(s) if s.success() => println!("cargo:rustc-link-arg-bins={}", obj.display()),
        Ok(s) => println!("cargo:warning=windres failed ({s}); building without the embedded exe icon"),
        Err(e) => println!("cargo:warning=cannot run windres ({e}); building without the embedded exe icon"),
    }
}

/// Compile a minimal Rust "preprocessor" (copies the input file to stdout) with `rustc`.
/// Returns `None` on any failure; windres then falls back to its default preprocessor.
fn compile_rc_preprocessor(out_dir: &Path) -> Option<PathBuf> {
    const SRC: &str = r#"
use std::io::Write;
fn main() {
    let Some(path) = std::env::args().skip(1).last() else { std::process::exit(2) };
    match std::fs::read(&path) {
        Ok(bytes) => { let _ = std::io::stdout().write_all(&bytes); }
        Err(_) => std::process::exit(1),
    }
}
"#;
    let rustc = std::env::var("RUSTC").ok()?;
    let src = out_dir.join("rc_preproc.rs");
    let exe = out_dir.join("rc_preproc.exe");
    std::fs::write(&src, SRC).ok()?;
    let status = Command::new(rustc)
        .arg("-O")
        .arg(&src)
        .arg("-o")
        .arg(&exe)
        .status()
        .ok()?;
    if status.success() && exe.is_file() {
        Some(exe)
    } else {
        None
    }
}

fn find_windres(manifest_dir: &Path, extra_dirs: &[PathBuf]) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(w) = std::env::var("WINDRES") {
        if !w.trim().is_empty() {
            candidates.push(PathBuf::from(w));
        }
    }
    // Well-known locations next to the workspace (local binutils install).
    let parent = manifest_dir.parent().unwrap_or(manifest_dir);
    for rel in [
        ".tools/binutils/mingw64/bin/windres.exe",
        ".tools/binutils/mingw64/x86_64-w64-mingw32/bin/windres.exe",
    ] {
        candidates.push(parent.join(rel));
    }
    for dir in extra_dirs {
        candidates.push(dir.join("windres.exe"));
    }
    let path_entries = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect::<Vec<_>>();
    for dir in &path_entries {
        candidates.push(dir.join("windres.exe"));
    }
    let path = match std::env::join_paths(
        extra_dirs
            .iter()
            .cloned()
            .chain(path_entries.iter().cloned()),
    ) {
        Ok(p) => p,
        Err(_) => return None,
    };
    candidates.into_iter().find(|c| {
        c.is_file()
            && Command::new(c)
                .arg("--version")
                .env("PATH", &path)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
    })
}
