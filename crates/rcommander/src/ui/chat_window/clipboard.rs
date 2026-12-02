//! One-shot native clipboard access for the chat widget.

pub(super) enum ClipboardSnapshot {
    Text(String),
    Empty,
    Unavailable,
}

pub(super) fn read_text() -> ClipboardSnapshot {
    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
    {
        let Ok(mut clipboard) = arboard::Clipboard::new() else {
            return ClipboardSnapshot::Unavailable;
        };
        match clipboard.get_text() {
            Ok(text) if !text.trim().is_empty() => ClipboardSnapshot::Text(text),
            Ok(_) | Err(arboard::Error::ContentNotAvailable) => ClipboardSnapshot::Empty,
            Err(_) => ClipboardSnapshot::Unavailable,
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    ClipboardSnapshot::Unavailable
}
