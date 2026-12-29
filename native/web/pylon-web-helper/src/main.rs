//! The helper as a program of its own: on Linux. On Windows `bootstrap.exe` loads the library
//! instead, and this refuses to start, as nothing it could run would be confined.

fn main() {
    let args = cef::args::Args::new();
    let code = pylon_web_helper::run(args.as_main_args(), std::ptr::null_mut());
    std::process::exit(code);
}
