//! The native parts of the standalone IDE window (feature `webview`, SPEC `FR-D3`, `FR-E8`):
//! the title bar the integrated chrome asks for, and the parent a webview is built into
//! (`tao` 0.33, `wry` 0.51). Only ember-client's `ide-webview` feature turns this on; the
//! launcher links no webview (SPEC `NFR-L2`).

use tao::window::{Window, WindowBuilder};
use wry::{WebView, WebViewBuilder};

/// The window with its content under a transparent, hidden title bar, where the OS has one to
/// hide (macOS: the traffic lights stay, the page draws the rest). Unchanged elsewhere, where
/// the integrated chrome keeps the OS title bar.
pub fn integrated_title_bar(wb: WindowBuilder) -> WindowBuilder {
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::WindowBuilderExtMacOS;
        wb.with_titlebar_transparent(true)
            .with_fullsize_content_view(true)
            .with_title_hidden(true)
    }
    #[cfg(not(target_os = "macos"))]
    {
        wb
    }
}

/// Build `builder` into `window`: into the GTK window's default box on Linux (wry's webview is
/// a GTK widget there), onto the window itself elsewhere.
pub fn build(builder: WebViewBuilder<'_>, window: &Window) -> Result<WebView, String> {
    #[cfg(target_os = "linux")]
    {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window
            .default_vbox()
            .ok_or_else(|| "GTK window has no default vbox".to_owned())?;
        builder
            .build_gtk(vbox)
            .map_err(|e| format!("failed to create GTK webview: {e}"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        builder
            .build(window)
            .map_err(|e| format!("failed to create webview: {e}"))
    }
}
