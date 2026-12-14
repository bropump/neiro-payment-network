fn main() {
    println!(
        "cargo:rustc-env=NPN_TARGET={}",
        std::env::var("TARGET").unwrap()
    );
}
