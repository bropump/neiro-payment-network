use std::{env, path::PathBuf, process::Command};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        _ => panic!("unsupported macOS architecture"),
    };
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let target = format!("{arch}-apple-macosx12.0");

    let auth_obj = out.join("npn_mac_owner_auth.o");
    println!("cargo:rerun-if-changed=macos/OwnerAuth.m");
    let auth_status = Command::new("xcrun")
        .args([
            "clang",
            "-O2",
            "-fobjc-arc",
            "-c",
            "-target",
            &target,
            "macos/OwnerAuth.m",
            "-o",
        ])
        .arg(&auth_obj)
        .status()
        .expect("Launch clang for OwnerAuth.m");
    assert!(
        auth_status.success(),
        "Could not build the macOS LocalAuthentication bridge"
    );

    let archive = out.join("libnpn_owner_auth.a");
    assert!(Command::new("ar")
        .arg("rcs")
        .arg(&archive)
        .arg(&auth_obj)
        .status()
        .unwrap()
        .success());
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=npn_owner_auth");
    println!("cargo:rustc-link-lib=framework=LocalAuthentication");
    println!("cargo:rustc-link-lib=framework=Foundation");

}
