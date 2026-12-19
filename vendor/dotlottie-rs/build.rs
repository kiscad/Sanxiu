//! Local build script for Sanxiu's pinned dotlottie-rs runtime.
//!
//! The upstream crate also contains browser and wgpu-native download paths.
//! Sanxiu embeds the software ThorVG backend, so this build is deliberately
//! deterministic and never performs network access during compilation.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;

fn collect_files(dir: &str) -> Vec<String> {
    fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "cpp"))
        .map(|path| path.to_string_lossy().into_owned())
        .collect()
}

fn emit_rerun_directives(dirs: &[&str]) {
    for dir in dirs {
        println!("cargo:rerun-if-changed={dir}");
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file()
                    && path
                        .extension()
                        .is_some_and(|ext| ext == "h" || ext == "cpp")
                {
                    println!("cargo:rerun-if-changed={}", path.display());
                }
            }
        }
    }
}

fn build_thorvg() -> io::Result<()> {
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is set by Cargo"));
    let target = env::var("TARGET").unwrap_or_default();
    let is_windows_msvc = target.contains("windows-msvc");
    let compiler = env::var("CXX").unwrap_or_else(|_| "c++".to_owned());

    println!("cargo:rerun-if-env-changed=CXX");
    println!("cargo:rerun-if-env-changed=CXXSTDLIB");
    if !is_windows_msvc {
        println!(
            "cargo:rustc-link-lib=dylib={}",
            if target.contains("apple") {
                "c++"
            } else {
                "stdc++"
            }
        );
    }

    let mut src = vec![
        "deps/thorvg/inc",
        "deps/thorvg/src/common",
        "deps/thorvg/src/bindings/capi",
        "deps/thorvg/src/modules/lottie",
        "deps/thorvg/src/modules/raw",
        "deps/thorvg/src/renderer",
    ];

    let mut config = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(out_dir.join("config.h"))?;
    writeln!(config, "#define THORVG_VERSION_STRING \"1.1.4\"")?;
    writeln!(config, "#define THORVG_LOTTIE_LOADER_SUPPORT")?;
    writeln!(config, "#define TVG_STATIC")?;
    writeln!(config, "#define WIN32_LEAN_AND_MEAN")?;
    writeln!(config, "#define THORVG_FILE_IO_SUPPORT 1")?;

    if cfg!(feature = "tvg-threads") {
        writeln!(config, "#define THORVG_THREAD_SUPPORT")?;
    }
    if cfg!(feature = "tvg-cpu") {
        writeln!(config, "#define THORVG_CPU_ENGINE_SUPPORT")?;
        src.push("deps/thorvg/src/renderer/cpu_engine");
    }
    if cfg!(feature = "tvg-png") {
        writeln!(config, "#define THORVG_PNG_LOADER_SUPPORT")?;
        src.push("deps/thorvg/src/modules/png/static");
    }
    if cfg!(feature = "tvg-jpg") {
        writeln!(config, "#define THORVG_JPG_LOADER_SUPPORT")?;
        src.push("deps/thorvg/src/modules/jpg/static");
    }
    if cfg!(feature = "tvg-webp") {
        writeln!(config, "#define THORVG_WEBP_LOADER_SUPPORT")?;
        src.extend([
            "deps/thorvg/src/modules/webp/static",
            "deps/thorvg/src/modules/webp/static/dec",
            "deps/thorvg/src/modules/webp/static/dsp",
            "deps/thorvg/src/modules/webp/static/utils",
            "deps/thorvg/src/modules/webp/static/webp",
        ]);
    }
    if cfg!(feature = "tvg-ttf") {
        writeln!(config, "#define THORVG_SFNT_LOADER_SUPPORT")?;
        writeln!(config, "#define THORVG_TTF_LOADER_SUPPORT")?;
        src.push("deps/thorvg/src/modules/sfnt");
    }
    if cfg!(feature = "tvg-otf") {
        writeln!(config, "#define THORVG_SFNT_LOADER_SUPPORT")?;
        writeln!(config, "#define THORVG_OTF_LOADER_SUPPORT")?;
        src.push("deps/thorvg/src/modules/sfnt");
    }
    if cfg!(feature = "tvg-lottie-expressions") {
        writeln!(config, "#define THORVG_LOTTIE_EXPRESSIONS_SUPPORT")?;
        src.extend([
            "deps/thorvg/src/modules/lottie/jerryscript/jerry-core/api",
            "deps/thorvg/src/modules/lottie/jerryscript/jerry-core/ecma/base",
            "deps/thorvg/src/modules/lottie/jerryscript/jerry-core/ecma/builtin-objects",
            "deps/thorvg/src/modules/lottie/jerryscript/jerry-core/ecma/builtin-objects/typedarray",
            "deps/thorvg/src/modules/lottie/jerryscript/jerry-core/ecma/operations",
            "deps/thorvg/src/modules/lottie/jerryscript/jerry-core/include",
            "deps/thorvg/src/modules/lottie/jerryscript/jerry-core/jcontext",
            "deps/thorvg/src/modules/lottie/jerryscript/jerry-core/jmem",
            "deps/thorvg/src/modules/lottie/jerryscript/jerry-core/jrt",
            "deps/thorvg/src/modules/lottie/jerryscript/jerry-core/lit",
            "deps/thorvg/src/modules/lottie/jerryscript/jerry-core/parser/js",
            "deps/thorvg/src/modules/lottie/jerryscript/jerry-core/parser/regexp",
            "deps/thorvg/src/modules/lottie/jerryscript/jerry-core/vm",
            "deps/thorvg/src/modules/lottie/jerryscript/jerry-port/common",
        ]);
    }
    config.flush()?;

    emit_rerun_directives(&src);
    let mut cc_build = cc::Build::new();
    cc_build
        .compiler(&compiler)
        .std("c++14")
        .cpp(true)
        .include(&out_dir)
        .includes(&src)
        .warnings(false);
    if is_windows_msvc {
        cc_build.define("NOMINMAX", None);
    }
    if cfg!(feature = "tvg-threads") && !target.contains("windows") {
        cc_build.flag("-pthread");
        println!("cargo:rustc-link-lib=pthread");
    }

    let files = src
        .iter()
        .flat_map(|dir| collect_files(dir))
        .collect::<Vec<_>>();
    cc_build.files(files).compile("thorvg");
    println!("cargo:root={}", out_dir.display());

    let gcc_include = std::process::Command::new(&compiler)
        .args(["-print-file-name=include"])
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|path| path.trim().to_owned())
        .filter(|path| !path.is_empty());
    let mut bindgen_builder = bindgen::Builder::default()
        .header("deps/thorvg/src/bindings/capi/thorvg_capi.h")
        .clang_arg(format!("-I{}", out_dir.display()));
    if let Some(path) = gcc_include {
        bindgen_builder = bindgen_builder.clang_arg(format!("-I{path}"));
    }
    let bindings = bindgen_builder
        .generate()
        .expect("failed to generate ThorVG bindings");
    bindings.write_to_file(out_dir.join("bindings.rs"))?;
    Ok(())
}

fn main() -> io::Result<()> {
    if cfg!(feature = "tvg") {
        build_thorvg()?;
    }
    Ok(())
}
