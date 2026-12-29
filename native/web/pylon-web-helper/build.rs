//! Where the binary finds the browser engine's library: beside itself. And for the link, where that
//! library's own libraries are (`CEF_RUNTIME_LIBS`, set by the dev shell).

fn main() {
    println!("cargo:rerun-if-env-changed=CEF_RUNTIME_LIBS");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    println!("cargo:rustc-link-arg-bins=-Wl,-rpath,$ORIGIN");
    if let Ok(libs) = std::env::var("CEF_RUNTIME_LIBS") {
        println!("cargo:rustc-link-arg=-Wl,-rpath-link,{libs}");
    }
}
