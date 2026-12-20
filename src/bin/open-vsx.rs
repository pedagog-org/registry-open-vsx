//! The Open VSX registry interface: one call on stdin and stdout, or
//! `open-vsx listen` over HTTP. `OPEN_VSX_URL` says which Open VSX to ask.

use registry_open_vsx::OpenVsx;

fn main() {
    match OpenVsx::from_env() {
        Ok(registry) => pedagog_registry::v1::serve(registry),
        Err(why) => {
            eprintln!("open-vsx: {why}");
            std::process::exit(2)
        }
    }
}
