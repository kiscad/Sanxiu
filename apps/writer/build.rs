//! Content IDs cover source, embedded resources, native dependencies and lock
//! file, including local changes. They also work outside a Git checkout.
use sha2::{Digest, Sha256};
use std::{env, fs, path::Path, process::Command};

fn update(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

fn hash_tree(root: &Path, path: &Path, hash: &mut Sha256) {
    let meta = path
        .symlink_metadata()
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    if meta.is_dir() {
        let mut children: Vec<_> = fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        children.sort();
        for child in children {
            hash_tree(root, &child, hash);
        }
    } else if meta.is_file() {
        update(
            hash,
            path.strip_prefix(root)
                .unwrap()
                .as_os_str()
                .as_encoded_bytes(),
        );
        update(hash, &fs::read(path).unwrap());
    } else {
        panic!("unexpected build input {}", path.display());
    }
}

fn main() {
    let here = env::current_dir().unwrap();
    let root = here.parent().unwrap().parent().unwrap();
    let mut source = Sha256::new();
    for input in [
        "Cargo.toml",
        "Cargo.lock",
        "apps/writer/Cargo.toml",
        "apps/writer/build.rs",
        "apps/writer/src",
        "apps/writer/assets",
        "crates",
        "vendor",
    ] {
        let path = root.join(input);
        println!("cargo:rerun-if-changed={}", path.display());
        hash_tree(root, &path, &mut source);
    }
    let source = format!("{:x}", source.finalize());
    let target = env::var("TARGET").unwrap();
    let mode = env::var("PROFILE").unwrap();
    let compiler = Command::new(env::var_os("RUSTC").unwrap())
        .arg("-V")
        .output()
        .unwrap();
    assert!(compiler.status.success(), "cannot identify compiler");
    let compiler = String::from_utf8(compiler.stdout).unwrap();
    let compiler = compiler.trim();
    let mut features: Vec<_> = env::vars_os()
        .filter_map(|(key, _)| key.into_string().ok())
        .filter(|key| key.starts_with("CARGO_FEATURE_"))
        .collect();
    features.sort();
    let mut build = Sha256::new();
    for field in [&source, &target, &mode, compiler, &features.join(",")] {
        update(&mut build, field.as_bytes());
    }
    let build = format!("{:x}", build.finalize());
    println!("cargo:rustc-env=SANXIU_BUILD_ID={}", &build[..20]);
    println!("cargo:rustc-env=SANXIU_SOURCE_ID={source}");
    println!("cargo:rustc-env=SANXIU_TARGET={target}");
    println!("cargo:rustc-env=SANXIU_MODE={mode}");
    println!("cargo:rustc-env=SANXIU_RUSTC={compiler}");
}
