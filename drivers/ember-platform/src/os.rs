//! The OS this build runs on, as a value (SPEC `FR-D3`).
//!
//! A unit that chooses something by OS (a shortcut label, a window chrome, a path layout, a
//! login-shell flag) asks [`current`] and branches on the answer, so the unit has no
//! `cfg(target_os)` and its choice is testable for every OS by passing an [`Os`].

/// An operating system Ember is built for. `Other` is any target not named here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Os {
    MacOs,
    Ios,
    Windows,
    /// Desktop Linux (not Android).
    Linux,
    Android,
    Other,
}

/// The OS of this build, fixed at compile time.
pub const CURRENT: Os = if cfg!(target_os = "macos") {
    Os::MacOs
} else if cfg!(target_os = "ios") {
    Os::Ios
} else if cfg!(target_os = "windows") {
    Os::Windows
} else if cfg!(target_os = "android") {
    Os::Android
} else if cfg!(target_os = "linux") {
    Os::Linux
} else {
    Os::Other
};

/// The OS of this build ([`CURRENT`]).
pub const fn current() -> Os {
    CURRENT
}

impl Os {
    /// macOS (not iOS).
    pub const fn is_macos(self) -> bool {
        matches!(self, Os::MacOs)
    }

    /// Windows.
    pub const fn is_windows(self) -> bool {
        matches!(self, Os::Windows)
    }

    /// Desktop Linux (not Android).
    pub const fn is_linux(self) -> bool {
        matches!(self, Os::Linux)
    }

    /// Android or iOS: no desktop installer, no OS keychain crate, the window is the screen.
    pub const fn is_mobile(self) -> bool {
        matches!(self, Os::Android | Os::Ios)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_d3_current_is_the_compile_target() {
        assert_eq!(current(), CURRENT);
        assert_eq!(CURRENT.is_macos(), cfg!(target_os = "macos"));
        assert_eq!(CURRENT.is_windows(), cfg!(target_os = "windows"));
        assert_eq!(
            CURRENT.is_linux(),
            cfg!(all(target_os = "linux", not(target_os = "android")))
        );
        assert_eq!(
            CURRENT.is_mobile(),
            cfg!(any(target_os = "android", target_os = "ios"))
        );
    }

    #[test]
    fn fr_d3_each_os_answers_exactly_its_own_questions() {
        let all = [
            Os::MacOs,
            Os::Ios,
            Os::Windows,
            Os::Linux,
            Os::Android,
            Os::Other,
        ];
        assert_eq!(
            all.iter().filter(|o| o.is_macos()).collect::<Vec<_>>(),
            [&Os::MacOs]
        );
        assert_eq!(
            all.iter().filter(|o| o.is_windows()).collect::<Vec<_>>(),
            [&Os::Windows]
        );
        assert_eq!(
            all.iter().filter(|o| o.is_linux()).collect::<Vec<_>>(),
            [&Os::Linux]
        );
        assert_eq!(
            all.iter().filter(|o| o.is_mobile()).collect::<Vec<_>>(),
            [&Os::Ios, &Os::Android]
        );
    }
}
