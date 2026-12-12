//! Title-bar safe area (FR-L33, #213): how far the top strip of the window is covered by the
//! window controls, so a screen can draw its own header in that strip instead of leaving an
//! empty band above it.
//!
//! Every desktop window is `Chrome::FullSize`: content starts at the top edge of the window and
//! the system's controls float over it. The toolkit reports the controls' footprint as
//! `WindowSafeArea { top, leading, trailing }` on every system (compose-rust v0.0.11, #847), and
//! Ember reserves exactly that, never assuming a side: macOS reports the traffic lights at the
//! leading edge, Windows its 46x32 caption group at the trailing edge, Linux the desktop's own
//! set. Nothing else reserves that strip: with the toolkit's default chrome the renderer moves
//! the page down by the caption as well, which doubled the strip on Windows (#1448).
//! Everything but [`safe_area`] is pure.

use crate::app::ui::shell::ShellMode;

/// The window controls' footprint along the top edge, in dp. `top` is the height of the strip
/// they occupy, `leading` the width at the left and `trailing` the width at the right.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SafeArea {
    pub top: f32,
    pub leading: f32,
    pub trailing: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Windows,
    Linux,
    /// Mobile and anything else: the toolkit's default window, no chrome asked for.
    Other,
}

/// The window platform of the OS the platform driver reports.
pub fn current_platform() -> Platform {
    platform_of(ember_platform::os::current())
}

/// The window platform of `os`: desktop Linux is `Linux`; Android, iOS and the rest are `Other`.
pub fn platform_of(os: ember_platform::os::Os) -> Platform {
    use ember_platform::os::Os;
    match os {
        Os::MacOs => Platform::MacOs,
        Os::Windows => Platform::Windows,
        Os::Linux => Platform::Linux,
        Os::Ios | Os::Android | Os::Other => Platform::Other,
    }
}

/// The window chrome every Ember window asks for on `platform` (FR-L33), `None` for the
/// toolkit's default. Every desktop takes `FullSize`: content starts at the top of the window,
/// the renderer keeps drawing the platform's own controls over it (traffic lights on macOS, the
/// caption buttons on Windows and Linux) and the empty part of the top strip drags the window.
/// A phone has no window chrome to ask for.
pub fn chrome_for(platform: Platform) -> Option<compose_rust::schema::Chrome> {
    match platform {
        Platform::MacOs | Platform::Windows | Platform::Linux => Some(compose_rust::schema::Chrome::FullSize),
        Platform::Other => None,
    }
}

/// Whether Ember gives its windows an icon on `platform` (FR-L40): every desktop, where a window
/// has a taskbar or dock entry. A phone shows the package's icon.
pub fn has_window_icon(platform: Platform) -> bool {
    matches!(platform, Platform::MacOs | Platform::Windows | Platform::Linux)
}

/// The safe area for a toolkit report: the report itself, on every system. Kept as a function
/// of the platform so a caller states which system a fixture stands for.
pub fn safe_area_for(_platform: Platform, toolkit: SafeArea) -> SafeArea {
    toolkit
}

/// The toolkit's window safe area, read through the composition's own state so a screen
/// recomposes when the renderer reports it. Zero until the first report.
pub fn toolkit_safe_area() -> SafeArea {
    let a = compose_rust::runtime::current_window_size().safe_area;
    SafeArea { top: a.top, leading: a.leading, trailing: a.trailing }
}

/// The safe area of the window the caller is composed in.
pub fn safe_area() -> SafeArea {
    let a = toolkit_safe_area();
    safe_area_from_toolkit(a.top, a.leading, a.trailing)
}

/// The safe area for a toolkit report. The editor page (dioxus) reads the report through
/// `dioxus_compose::use_window_safe_area`, which renders the page again when it changes
/// (FR-L33.1, #875); a compose-rust screen reads it through [`safe_area`].
pub fn safe_area_from_toolkit(top: f32, leading: f32, trailing: f32) -> SafeArea {
    safe_area_for(current_platform(), SafeArea { top, leading, trailing })
}

/// Height of the empty strip a content column adds on top so its first row clears the window
/// controls. A column that touches the window's left edge (the shell without a sidebar or rail)
/// clears a leading set; every content column touches the right edge, so it clears a trailing
/// set. With a sidebar a leading set floats over the sidebar instead.
pub fn title_strip_height(area: SafeArea, at_leading_edge: bool) -> f32 {
    if (at_leading_edge && area.leading > 0.0) || area.trailing > 0.0 { area.top } else { 0.0 }
}

/// Extra height a left-edge column (the sidebar) adds above its first row so it starts below a
/// leading set of controls.
pub fn sidebar_top_inset(area: SafeArea) -> f32 {
    if area.leading > 0.0 { area.top } else { 0.0 }
}

/// What each layout reserves at the top for the window controls.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TopReservation {
    /// Added above the first sidebar or rail row.
    pub sidebar_inset: f32,
    /// A strip above the content column.
    pub content_strip: f32,
    /// The width kept clear at the right end of that strip.
    pub trailing: f32,
}

/// The reservation for `mode`: with a sidebar or rail a leading set floats over it; with bottom
/// tabs the whole content column starts below it. A trailing set always takes a strip above the
/// content column, with its width kept clear at the right.
pub fn top_reservation(area: SafeArea, mode: ShellMode) -> TopReservation {
    let bottom_tabs = mode == ShellMode::BottomTabs;
    let content_strip = title_strip_height(area, bottom_tabs);
    TopReservation {
        sidebar_inset: if bottom_tabs { 0.0 } else { sidebar_top_inset(area) },
        content_strip,
        trailing: if content_strip > 0.0 { area.trailing } else { 0.0 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::ui::editor::editor_strip_padding;

    const LIGHTS: SafeArea = SafeArea { top: 28.0, leading: 72.0, trailing: 0.0 };
    /// One report per system, as compose-rust v0.0.11 (#847) sends it.
    const MACOS: SafeArea = SafeArea { top: 28.0, leading: 70.0, trailing: 0.0 };
    const WINDOWS: SafeArea = SafeArea { top: 32.0, leading: 0.0, trailing: 138.0 };
    const LINUX_KN: SafeArea = SafeArea { top: 0.0, leading: 0.0, trailing: 0.0 };
    const LINUX_X11: SafeArea = SafeArea { top: 32.0, leading: 0.0, trailing: 96.0 };
    const MODES: [ShellMode; 3] = [ShellMode::Sidebar, ShellMode::Rail, ShellMode::BottomTabs];

    #[test]
    fn fr_d3_the_window_platform_follows_the_driver_os() {
        use ember_platform::os::Os;
        assert_eq!(platform_of(Os::MacOs), Platform::MacOs);
        assert_eq!(platform_of(Os::Windows), Platform::Windows);
        assert_eq!(platform_of(Os::Linux), Platform::Linux);
        for mobile_or_other in [Os::Android, Os::Ios, Os::Other] {
            assert_eq!(platform_of(mobile_or_other), Platform::Other);
        }
        assert_eq!(current_platform(), platform_of(ember_platform::os::current()));
    }

    #[test]
    fn fr_l33_each_system_gets_its_chrome_from_one_helper() {
        use compose_rust::schema::Chrome;
        // Every desktop: the default chrome moves the page down by the caption on top of the
        // strip Ember reserves from the safe area (64 dp above the header on Windows, #1448).
        for desktop in [Platform::MacOs, Platform::Windows, Platform::Linux] {
            assert_eq!(chrome_for(desktop), Some(Chrome::FullSize), "{desktop:?}");
        }
        assert_eq!(chrome_for(Platform::Other), None);
    }

    #[test]
    fn fr_l40_every_desktop_window_has_the_app_icon() {
        for desktop in [Platform::MacOs, Platform::Windows, Platform::Linux] {
            assert!(has_window_icon(desktop), "{desktop:?}");
        }
        assert!(!has_window_icon(Platform::Other));
    }

    #[test]
    fn fr_l33_every_system_takes_the_report_as_it_is() {
        for (p, r) in [
            (Platform::MacOs, MACOS),
            (Platform::Windows, WINDOWS),
            (Platform::Linux, LINUX_KN),
            (Platform::Linux, LINUX_X11),
            (Platform::Other, LIGHTS),
        ] {
            assert_eq!(safe_area_for(p, r), r, "{p:?}");
        }
    }

    #[test]
    fn fr_l33_macos_report_reserves_the_leading_lights_only() {
        let a = safe_area_for(Platform::MacOs, MACOS);
        assert_eq!(top_reservation(a, ShellMode::Sidebar), TopReservation { sidebar_inset: 28.0, content_strip: 0.0, trailing: 0.0 });
        assert_eq!(top_reservation(a, ShellMode::Rail), TopReservation { sidebar_inset: 28.0, content_strip: 0.0, trailing: 0.0 });
        assert_eq!(top_reservation(a, ShellMode::BottomTabs), TopReservation { sidebar_inset: 0.0, content_strip: 28.0, trailing: 0.0 });
        assert_eq!(editor_strip_padding(a.leading, a.trailing), "padding-left:70px;");
    }

    #[test]
    fn fr_l33_windows_report_reserves_the_trailing_caption_and_no_leading_inset() {
        let a = safe_area_for(Platform::Windows, WINDOWS);
        for mode in MODES {
            assert_eq!(top_reservation(a, mode), TopReservation { sidebar_inset: 0.0, content_strip: 32.0, trailing: 138.0 }, "{mode:?}");
        }
        assert_eq!(sidebar_top_inset(a), 0.0);
        assert_eq!(editor_strip_padding(a.leading, a.trailing), "padding-right:138px;");
    }

    #[test]
    fn fr_l33_linux_reports_reserve_what_they_say() {
        let kn = safe_area_for(Platform::Linux, LINUX_KN);
        for mode in MODES {
            assert_eq!(top_reservation(kn, mode), TopReservation::default(), "{mode:?}");
        }
        assert_eq!(editor_strip_padding(kn.leading, kn.trailing), "");
        let x11 = safe_area_for(Platform::Linux, LINUX_X11);
        for mode in MODES {
            assert_eq!(top_reservation(x11, mode), TopReservation { sidebar_inset: 0.0, content_strip: 32.0, trailing: 96.0 }, "{mode:?}");
        }
        assert_eq!(editor_strip_padding(x11.leading, x11.trailing), "padding-right:96px;");
    }

    #[test]
    fn fr_l33_a_left_edge_column_clears_the_strip_and_a_sidebar_column_does_not() {
        assert_eq!(title_strip_height(LIGHTS, true), 28.0);
        assert_eq!(title_strip_height(LIGHTS, false), 0.0);
        assert_eq!(title_strip_height(WINDOWS, false), 32.0);
    }

    #[test]
    fn fr_l33_2_full_screen_reserves_nothing_in_any_layout() {
        // In macOS full screen the lights are hidden and the toolkit reports zeros (#409).
        let full_screen = SafeArea::default();
        for mode in MODES {
            assert_eq!(top_reservation(full_screen, mode), TopReservation::default(), "{mode:?} in full screen");
        }
        assert_eq!(sidebar_top_inset(full_screen), 0.0);
        assert_eq!(title_strip_height(full_screen, true), 0.0);
        // A strip height with no buttons beside it reserves nothing either.
        let top_only = SafeArea { top: 28.0, leading: 0.0, trailing: 0.0 };
        for mode in MODES {
            assert_eq!(top_reservation(top_only, mode), TopReservation::default(), "{mode:?}");
        }
    }
}
