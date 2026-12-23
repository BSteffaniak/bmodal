//! The world outside the terminal. Tests stay inside.

/// Put `text` on the clipboard.
pub fn copy(text: &str) -> Result<(), String> {
    if cfg!(test) {
        return Ok(());
    }
    bmux_clipboard::copy_text(text).map_err(|e| e.to_string())
}

/// Open `url` in the browser.
pub fn open(url: &str) -> Result<(), String> {
    if cfg!(test) {
        return Ok(());
    }
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut child = std::process::Command::new(program)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    // Reap it whenever it finishes.
    std::thread::spawn(move || child.wait());
    Ok(())
}
