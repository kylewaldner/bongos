include!("src/release_version_rule.rs");

fn main() {
    println!("cargo:rerun-if-env-changed=BONGOS_RELEASE_VERSION");
    println!("cargo:rerun-if-changed=src/release_version_rule.rs");
    let value = std::env::var("BONGOS_RELEASE_VERSION").ok();
    if let Err(message) = check_release_version(value.as_deref()) {
        panic!("{message}");
    }
}
