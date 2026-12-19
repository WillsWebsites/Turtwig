#[cfg(all(target_os = "macos", debug_assertions))]
#[test]
fn leaving_a_browser_page_restores_native_input_focus_even_with_a_stale_cache() {
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_agent-box"))
        .arg("--check-browser-focus")
        .output()
        .expect("run the native AppKit focus check");
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
}
