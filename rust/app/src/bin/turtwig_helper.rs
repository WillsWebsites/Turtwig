//! Chromium's helper process (renderers, the GPU process, network and the rest): the app bundle carries it
//! as "<App> Helper.app" (and its GPU / Renderer / Plugin / Alerts copies), and Chromium starts it as needed.

use cef::{args::Args, *};

fn main() {
    let args = Args::new();
    let Ok(exe) = std::env::current_exe() else { return };
    let loader = library_loader::LibraryLoader::new(&exe, true);
    if !loader.load() {
        eprintln!("turtwig helper: Chromium's framework isn't in this app bundle");
        std::process::exit(1);
    }
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    let code = execute_process(Some(args.as_main_args()), None::<&mut App>, std::ptr::null_mut());
    drop(loader);
    std::process::exit(code);
}
