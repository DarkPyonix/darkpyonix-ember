//! Images the app bundles: what kind each is, its natural size, and `data:` URLs.

use std::collections::BTreeMap;

use base64::Engine;

/// The image kinds the renderer registers (compose-rust `AssetKind::Png`, `Jpeg`, `Svg`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageKind {
    Png,
    Jpeg,
    Svg,
}

impl ImageKind {
    /// The `AssetKind` variant the generated app registers the bytes as.
    pub(crate) fn asset_kind(self) -> &'static str {
        match self {
            Self::Png => "Png",
            Self::Jpeg => "Jpeg",
            Self::Svg => "Svg",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Svg => "svg",
        }
    }
}

/// One bundled image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Asset {
    pub(crate) kind: ImageKind,
    pub(crate) bytes: Vec<u8>,
    /// The natural size in CSS pixels, when the bytes say it.
    pub(crate) size: Option<(u32, u32)>,
}

/// The images the page names, keyed by the URL the page and stylesheets carry after
/// translation: the image's path in the snapshot, or a generated `ember-inline/` name for an
/// inline `<svg>` or a `data:` URL.
#[derive(Default)]
pub(crate) struct Assets {
    pub(crate) by_url: BTreeMap<String, Asset>,
    inline: usize,
}

/// The folder generated names go in. A snapshot file of the same name keeps its name, and
/// the generated one takes the next number.
const INLINE: &str = "ember-inline";

impl Assets {
    /// Bundles `bytes` under `url`, or says it is not an image the renderer takes.
    pub(crate) fn add(&mut self, url: &str, bytes: &[u8]) -> bool {
        if self.by_url.contains_key(url) {
            return true;
        }
        let Some(kind) = sniff(bytes) else { return false };
        self.by_url.insert(url.to_string(), Asset { kind, bytes: bytes.to_vec(), size: size(kind, bytes) });
        true
    }

    /// Bundles image bytes with no path of their own (an inline `<svg>`, a `data:` URL) under
    /// a generated name, which it returns; `None` when they are not an image the renderer
    /// takes. `taken` says whether a name is already a snapshot path.
    pub(crate) fn add_inline(&mut self, stem: &str, bytes: &[u8], taken: impl Fn(&str) -> bool) -> Option<String> {
        let kind = sniff(bytes)?;
        let url = loop {
            self.inline += 1;
            let url = format!("{INLINE}/{stem}-{}.{}", self.inline, kind.extension());
            if !taken(&url) && !self.by_url.contains_key(&url) {
                break url;
            }
        };
        self.by_url.insert(url.clone(), Asset { kind, bytes: bytes.to_vec(), size: size(kind, bytes) });
        Some(url)
    }
}

/// What the bytes are, by their content rather than a file name.
pub(crate) fn sniff(bytes: &[u8]) -> Option<ImageKind> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(ImageKind::Png);
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(ImageKind::Jpeg);
    }
    let text = std::str::from_utf8(bytes).ok()?;
    svg_tag(text).map(|_| ImageKind::Svg)
}

fn size(kind: ImageKind, bytes: &[u8]) -> Option<(u32, u32)> {
    match kind {
        ImageKind::Png => {
            // The IHDR chunk follows the signature: width and height, big-endian.
            let w = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
            let h = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
            Some((w, h))
        }
        ImageKind::Jpeg => jpeg_size(bytes),
        ImageKind::Svg => svg_size(std::str::from_utf8(bytes).ok()?),
    }
}

/// The frame header's size: the first SOF marker (C0 to CF, but not C4, C8 or CC, which are
/// tables and an extension).
fn jpeg_size(b: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    while i + 4 <= b.len() {
        if b[i] != 0xFF {
            return None;
        }
        let marker = b[i + 1];
        if marker == 0xFF {
            i += 1;
            continue;
        }
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let h = u16::from_be_bytes([*b.get(i + 5)?, *b.get(i + 6)?]) as u32;
            let w = u16::from_be_bytes([*b.get(i + 7)?, *b.get(i + 8)?]) as u32;
            return Some((w, h));
        }
        i += 2 + len;
    }
    None
}

/// The opening `<svg ...>` tag, after any XML declaration, doctype and comments.
fn svg_tag(text: &str) -> Option<&str> {
    let mut rest = text.trim_start_matches('\u{feff}').trim_start();
    loop {
        if let Some(r) = rest.strip_prefix("<?") {
            rest = r.split_once("?>")?.1.trim_start();
        } else if let Some(r) = rest.strip_prefix("<!--") {
            rest = r.split_once("-->")?.1.trim_start();
        } else if let Some(r) = rest.strip_prefix("<!") {
            rest = r.split_once('>')?.1.trim_start();
        } else {
            break;
        }
    }
    let after = rest.strip_prefix("<svg")?;
    if !after.starts_with(|c: char| c.is_whitespace() || c == '>' || c == '/') {
        return None;
    }
    Some(&rest[..rest.find('>')? + 1])
}

/// An SVG's natural size: its `width` and `height` in pixels, else its `viewBox`.
fn svg_size(text: &str) -> Option<(u32, u32)> {
    let tag = svg_tag(text)?;
    let px = |v: &str| {
        let v = v.trim();
        let v = v.strip_suffix("px").unwrap_or(v);
        v.parse::<f64>().ok().filter(|n| n.is_finite() && *n > 0.0)
    };
    if let (Some(w), Some(h)) = (attr(tag, "width").and_then(px), attr(tag, "height").and_then(px)) {
        return Some((w.round() as u32, h.round() as u32));
    }
    let view: Vec<f64> = attr(tag, "viewBox")?
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect();
    match view.as_slice() {
        [_, _, w, h] if *w > 0.0 && *h > 0.0 => Some((w.round() as u32, h.round() as u32)),
        _ => None,
    }
}

/// The value of attribute `name` in one tag's text, quoted with `"` or `'`.
fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(at) = tag[from..].find(name) {
        let start = from + at;
        let end = start + name.len();
        from = end;
        let before = tag[..start].chars().next_back();
        if !before.is_some_and(char::is_whitespace) {
            continue;
        }
        let rest = tag[end..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else { continue };
        let rest = rest.trim_start();
        let quote = rest.chars().next()?;
        if quote != '"' && quote != '\'' {
            continue;
        }
        let value = &rest[1..];
        return value.find(quote).map(|e| &value[..e]);
    }
    None
}

/// The bytes of a `data:` URL (`data:<type>[;base64],<payload>`). What they are is
/// [`sniff`]'s to say, not the declared type's.
pub(crate) fn decode_data_url(url: &str) -> Option<Vec<u8>> {
    let rest = url.get(5..)?;
    let (meta, payload) = rest.split_once(',')?;
    let meta = meta.to_ascii_lowercase();
    if meta.ends_with(";base64") {
        let clean: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
        let clean = crate::snapshot::percent_decode(&clean)?;
        let padded = &base64::engine::general_purpose::STANDARD;
        let unpadded = &base64::engine::general_purpose::STANDARD_NO_PAD;
        padded.decode(&clean).ok().or_else(|| unpadded.decode(clean.trim_end_matches('=')).ok())
    } else {
        crate::snapshot::percent_decode_bytes(payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l41_1_images_are_sniffed_and_sized() {
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 0, 0, 0xFF, 0xC0, 0, 11, 8, 0, 30, 0, 40, 3];
        assert_eq!(sniff(&jpeg), Some(ImageKind::Jpeg));
        assert_eq!(jpeg_size(&jpeg), Some((40, 30)));
        let svg = "<?xml version=\"1.0\"?>\n<!-- c --><svg xmlns=\"http://www.w3.org/2000/svg\" stroke-width=\"9\" viewBox=\"0 0 24 16\"></svg>";
        assert_eq!(sniff(svg.as_bytes()), Some(ImageKind::Svg));
        assert_eq!(svg_size(svg), Some((24, 16)));
        assert_eq!(svg_size("<svg width='10px' height=\"20\"/>"), Some((10, 20)));
        assert_eq!(sniff(b"GIF89a"), None);
        assert_eq!(sniff(b"<svgfoo>"), None);
        assert_eq!(decode_data_url("data:image/svg+xml,%3Csvg%3E%3C/svg%3E").unwrap(), b"<svg></svg>");
        assert_eq!(decode_data_url("data:image/png;base64,iVBORw0KGgo=").unwrap(), b"\x89PNG\r\n\x1a\n");
    }
}
