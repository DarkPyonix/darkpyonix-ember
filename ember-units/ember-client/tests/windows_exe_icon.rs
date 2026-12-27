//! FR-L40 (#1448): the Windows program file carries the app icon, so Explorer, the installer's
//! shortcuts and the taskbar show it. The build script writes it (`build/windows_icon.rs`); CI
//! reads it back from the built program (`.github/scripts/checks/pe-icon.py`).

#[path = "../build/windows_icon.rs"]
mod windows_icon;

const ICO: &[u8] = include_bytes!("../assets/brand/app-icon.ico");

fn u16_at(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(data[at..at + 2].try_into().unwrap())
}

fn u32_at(data: &[u8], at: usize) -> usize {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize
}

/// The entries of a `.res` file: type, number and data.
fn entries(res: &[u8]) -> Vec<(u16, u16, &[u8])> {
    let (mut at, mut found) = (0, Vec::new());
    while at < res.len() {
        assert_eq!(at % 4, 0, "every entry starts on four bytes");
        let (size, header) = (u32_at(res, at), u32_at(res, at + 4));
        assert_eq!((u16_at(res, at + 8), u16_at(res, at + 12)), (0xFFFF, 0xFFFF));
        found.push((u16_at(res, at + 10), u16_at(res, at + 14), &res[at + header..at + header + size]));
        at = (at + header + size).next_multiple_of(4);
    }
    found
}

#[test]
fn fr_l40_the_windows_program_carries_every_size_of_the_app_icon() {
    let res = windows_icon::icon_resource(ICO).expect("app-icon.ico is an icon file");
    let entries = entries(&res);
    assert_eq!(entries[0], (0, 0, &[][..]), "a resource file starts with an empty entry");

    let count = usize::from(u16_at(ICO, 4));
    let (kind, number, group) = *entries.last().unwrap();
    assert_eq!((kind, number), (14, 1), "one icon, number 1");
    assert_eq!(group.len(), 6 + 14 * count);
    assert_eq!(entries.len(), count + 2);
    let mut sizes = Vec::new();
    for i in 0..count {
        let (file, line) = (&ICO[6 + 16 * i..], &group[6 + 14 * i..]);
        assert_eq!(line[..12], file[..12], "picture {i} keeps its size and depth");
        let picture = entries.iter().find(|e| (e.0, e.1) == (3, u16_at(line, 12))).expect("the picture is there").2;
        let offset = u32_at(file, 12);
        assert_eq!(picture, &ICO[offset..offset + u32_at(file, 8)]);
        sizes.push(if file[0] == 0 { 256 } else { u32::from(file[0]) });
    }
    // The taskbar's sizes at 100% and 200%, and Explorer's large one.
    for wanted in [16, 32, 48, 64, 256] {
        assert!(sizes.contains(&wanted), "{wanted} px is missing from {sizes:?}");
    }
}

#[test]
fn fr_l40_a_file_that_is_no_icon_or_is_cut_short_is_refused() {
    assert!(windows_icon::icon_resource(b"").is_none());
    assert!(windows_icon::icon_resource(include_bytes!("../assets/brand/app-icon.png")).is_none());
    assert!(windows_icon::icon_resource(&ICO[..ICO.len() - 1]).is_none());
}
