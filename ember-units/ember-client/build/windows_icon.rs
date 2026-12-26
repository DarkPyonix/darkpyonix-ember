// The icon of a Windows program as a compiled resource file.
//
// Explorer, a shortcut and the taskbar take a program's icon from the executable, and the installer
// gives its shortcuts the first icon of the executable it installs. An executable without one shows
// the generic program icon.
//
// The file is written here rather than compiled with rc.exe: a `.res` file is a short fixed format,
// and writing it needs no Windows SDK, so a cross build works the same. compose-rust writes the
// application manifest this way.
//
// Included from build.rs and from tests/windows_exe_icon.rs.

/// `RT_ICON`: one picture.
const RT_ICON: u16 = 3;
/// `RT_GROUP_ICON`: the list of the pictures of one icon.
const RT_GROUP_ICON: u16 = 14;
/// The icon's own number. Windows shows the group with the lowest one.
const GROUP_ID: u16 = 1;
/// What rc.exe writes: MOVEABLE | DISCARDABLE for a picture, with PURE for a group.
const ICON_FLAGS: u16 = 0x1010;
const GROUP_FLAGS: u16 = 0x1030;
/// English (United States), what rc.exe writes when the script names no language.
const LANGUAGE: u16 = 0x0409;

fn entry(out: &mut Vec<u8>, kind: u16, name: u16, flags: u16, language: u16, data: &[u8]) {
    let header_size: u32 = 32;
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&header_size.to_le_bytes());
    // Type and name as ordinals: 0xFFFF followed by the number.
    for ordinal in [kind, name] {
        out.extend_from_slice(&0xFFFFu16.to_le_bytes());
        out.extend_from_slice(&ordinal.to_le_bytes());
    }
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&language.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

/// A `.res` file holding every picture of `ico` (the bytes of an `.ico` file) as one icon. `None` when
/// the bytes are not an icon file.
pub fn icon_resource(ico: &[u8]) -> Option<Vec<u8>> {
    let u16_at = |at: usize| Some(u16::from_le_bytes(ico.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(ico.get(at..at + 4)?.try_into().ok()?) as usize);
    let count = u16_at(4)?;
    if (u16_at(0)?, u16_at(2)?) != (0, 1) || count == 0 {
        return None;
    }
    let mut out = Vec::with_capacity(ico.len() + 1024);
    // The empty entry every `.res` file starts with; the linker recognises the file by it.
    entry(&mut out, 0, 0, 0, 0, &[]);
    let mut group = ico[..6].to_vec();
    for id in 1..=count {
        let at = 6 + usize::from(id - 1) * 16;
        let (size, offset) = (u32_at(at + 8)?, u32_at(at + 12)?);
        entry(&mut out, RT_ICON, id, ICON_FLAGS, LANGUAGE, ico.get(offset..offset.checked_add(size)?)?);
        // A group's line is the file's, with the picture's number in place of its offset.
        group.extend_from_slice(ico.get(at..at + 12)?);
        group.extend_from_slice(&id.to_le_bytes());
    }
    entry(&mut out, RT_GROUP_ICON, GROUP_ID, GROUP_FLAGS, LANGUAGE, &group);
    Some(out)
}
