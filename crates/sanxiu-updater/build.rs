fn main() {
    println!("cargo:rustc-env=SANXIU_TARGET={}", std::env::var("TARGET").unwrap());
    println!("cargo:rerun-if-env-changed=TARGET");
}
