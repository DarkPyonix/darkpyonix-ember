//! The icon of an installed web-screen app (SPEC `FR-L41.2`, #1243): the page's manifest icon,
//! else its favicon, else Ember's, written in the form the OS reads.
//!
//! The bytes come from a page an agent or a CLI made, so they are decoded with limits and written
//! again; the file the OS opens is always one this module encoded.

use std::io::{self, Cursor};
use std::time::Duration;

use ember_platform::os::Os;
use image::codecs::ico::{IcoEncoder, IcoFrame};
use image::imageops::{self, FilterType};
use image::{ExtendedColorType, ImageFormat, ImageReader, Limits, RgbaImage};
use resvg::{tiny_skia, usvg};
use serde_json::Value;

use crate::core::api::Api;
use crate::web_window::page::{get, page_url, resolve};

/// Ember's own icon, for a page with none.
const EMBER: &[u8] = include_bytes!("../../assets/brand/app-icon-512.png");
/// The longest side of a page's icon that is decoded.
const MAX_SIDE: u32 = 4096;
/// The side an OS shows at most: an icon of this size or more needs no stretching.
const WANTED: u32 = 512;
/// How long the page's icon may take before the app gets Ember's.
const TIME: Duration = Duration::from_secs(10);

/// An icon file for the app's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconFile {
    pub name: &'static str,
    pub bytes: Vec<u8>,
}

/// An icon the page names: its address as written, and its side when the page gives one.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Named {
    href: String,
    side: u32,
}

/// What the page's HTML names.
#[derive(Debug, Default, PartialEq, Eq)]
struct Links {
    manifest: Option<String>,
    icons: Vec<Named>,
}

/// The page's own icon, decoded and made square; `None` when it has none that can be used.
pub async fn of_screen(api: &Api, screen: &str) -> Option<RgbaImage> {
    tokio::time::timeout(TIME, find(api, screen)).await.ok().flatten()
}

async fn find(api: &Api, screen: &str) -> Option<RgbaImage> {
    let (base, page) = fetch(api, screen, &page_url(screen)).await?;
    let links = links(&String::from_utf8_lossy(&page));
    if let Some(at) = links.manifest.and_then(|href| resolve(&base, &href))
        && let Some((at, manifest)) = fetch(api, screen, &at).await
        && let Some(icon) = first(api, screen, &at, manifest_icons(&manifest)).await
    {
        return Some(icon);
    }
    if let Some(icon) = first(api, screen, &base, links.icons).await {
        return Some(icon);
    }
    first(api, screen, &base, vec![Named { href: "/favicon.ico".into(), side: 0 }]).await
}

/// The body at `url` and the address it came from. An address outside the screen is refused
/// there and never asked.
async fn fetch(api: &Api, screen: &str, url: &str) -> Option<(String, Vec<u8>)> {
    let (at, answer) = get(api, screen, url).await.ok()?;
    (200..300).contains(&answer.status).then_some((at, answer.body))
}

/// The first of `icons`, best size first, that can be used.
async fn first(api: &Api, screen: &str, base: &str, mut icons: Vec<Named>) -> Option<RgbaImage> {
    icons.sort_by_key(|i| if i.side >= WANTED { (0, i.side) } else { (1, WANTED - i.side) });
    for icon in icons {
        let Some(url) = resolve(base, &icon.href) else { continue };
        if let Some((_, bytes)) = fetch(api, screen, &url).await
            && let Some(image) = decode(&bytes)
        {
            return Some(image);
        }
    }
    None
}

/// The side an icon counts as: an SVG is drawn at any size, so it needs no stretching; another
/// has the largest of its `sizes`.
fn side_of(sizes: &str, kind: &str, href: &str) -> u32 {
    let path = href.split(['?', '#']).next().unwrap_or_default();
    let svg = kind.trim().eq_ignore_ascii_case("image/svg+xml") || path.to_ascii_lowercase().ends_with(".svg");
    if svg { WANTED } else { side(sizes) }
}

/// The largest side of a `sizes` value (`"16x16 512x512"`); 0 for `any` or none.
fn side(sizes: &str) -> u32 {
    sizes
        .split_ascii_whitespace()
        .filter_map(|s| s.split_once(['x', 'X'])?.0.parse().ok())
        .max()
        .unwrap_or(0)
}

/// The icons of a web app manifest. One made only for a mask or a single colour is left out.
fn manifest_icons(json: &[u8]) -> Vec<Named> {
    let manifest: Value = serde_json::from_slice(json).unwrap_or_default();
    let text = |v: &Value, key: &str| v[key].as_str().unwrap_or_default().to_owned();
    manifest["icons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| {
            let purpose = text(i, "purpose");
            purpose.trim().is_empty() || purpose.split_ascii_whitespace().any(|p| p.eq_ignore_ascii_case("any"))
        })
        .map(|i| {
            let href = text(i, "src");
            Named { side: side_of(&text(i, "sizes"), &text(i, "type"), &href), href }
        })
        .filter(|i| !i.href.is_empty())
        .collect()
}

/// The `<link>`s of a page that name its manifest and its icons. Comments are skipped.
fn links(html: &str) -> Links {
    let mut out = Links::default();
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        rest = &rest[at..];
        if let Some(comment) = rest.strip_prefix("<!--") {
            rest = comment.split_once("-->").map_or("", |(_, r)| r);
            continue;
        }
        let is_link = rest.get(1..5).is_some_and(|t| t.eq_ignore_ascii_case("link"))
            && rest[5..].starts_with(|c: char| c.is_ascii_whitespace());
        if !is_link {
            rest = &rest[1..];
            continue;
        }
        let (attributes, after) = attributes(&rest[5..]);
        rest = after;
        let value = |name: &str| attributes.iter().find(|(n, _)| n == name).map_or("", |(_, v)| v.as_str());
        let href = value("href").trim();
        if href.is_empty() {
            continue;
        }
        let rel = value("rel").to_ascii_lowercase();
        let is = |kind: &str| rel.split_ascii_whitespace().any(|r| r == kind);
        if is("manifest") {
            out.manifest.get_or_insert_with(|| href.to_owned());
        } else if is("icon") || is("apple-touch-icon") {
            out.icons.push(Named { href: href.to_owned(), side: side_of(value("sizes"), value("type"), href) });
        }
    }
    out
}

/// The attributes of a tag from after its name, names in lower case, and the text after the tag.
fn attributes(tag: &str) -> (Vec<(String, String)>, &str) {
    let mut out = Vec::new();
    let mut rest = tag;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
        if rest.is_empty() {
            return (out, rest);
        }
        if let Some(after) = rest.strip_prefix('>') {
            return (out, after);
        }
        // A stray `=` is part of the name, so every turn takes at least one character.
        let first = rest.chars().next().map_or(0, char::len_utf8);
        let end = rest[first..]
            .find(|c: char| c.is_ascii_whitespace() || matches!(c, '=' | '>' | '/'))
            .map_or(rest.len(), |i| first + i);
        let name = rest[..end].to_ascii_lowercase();
        rest = rest[end..].trim_start();
        let mut value = "";
        if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start();
            (value, rest) = match after.chars().next() {
                Some(quote @ ('"' | '\'')) => after[1..].split_once(quote).unwrap_or((&after[1..], "")),
                _ => after.split_at(after.find(|c: char| c.is_ascii_whitespace() || c == '>').unwrap_or(after.len())),
            };
        }
        out.push((name, value.replace("&amp;", "&")));
    }
}

/// The bytes of an SVG that is read at all. Its drawing can cost much more than its size.
const MAX_SVG: usize = 1 << 20;

/// An SVG drawn in the middle of a transparent square of [`WANTED`]. A picture it points to is not
/// loaded: the parser would open a path as a file of this computer. Its text is not drawn.
fn draw_svg(bytes: &[u8]) -> Option<RgbaImage> {
    if bytes.len() > MAX_SVG {
        return None;
    }
    let none = usvg::ImageHrefResolver {
        resolve_data: Box::new(|_, _, _, _| None),
        resolve_string: Box::new(|_, _, _| None),
    };
    // The default font resolver holds no font.
    let resolvers = usvg::Resolvers { image_href: none, ..Default::default() };
    // Read as text: from bytes the parser would also unpack a gzip file, past the limit above.
    let text = std::str::from_utf8(bytes).ok()?;
    let tree = usvg::Tree::from_str(text, &usvg::Options::default(), &resolvers).ok()?;
    let (w, h) = (tree.size().width(), tree.size().height());
    let side = WANTED as f32;
    let scale = side / w.max(h);
    let place = tiny_skia::Transform::from_scale(scale, scale)
        .post_translate((side - w * scale) / 2.0, (side - h * scale) / 2.0);
    let mut picture = tiny_skia::Pixmap::new(WANTED, WANTED)?;
    resvg::render(&tree, place, &mut picture.as_mut());
    RgbaImage::from_raw(WANTED, WANTED, picture.take_demultiplied())
}

/// A PNG, an ICO or an SVG as a picture on a transparent square; `None` for anything else, a
/// broken file and a PNG or ICO over [`MAX_SIDE`].
fn decode(bytes: &[u8]) -> Option<RgbaImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    match reader.format() {
        Some(ImageFormat::Png | ImageFormat::Ico) => {}
        Some(_) => return None,
        None => return draw_svg(bytes),
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    reader.limits(limits);
    let picture = reader.decode().ok()?.into_rgba8();
    let (w, h) = picture.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    if w == h {
        return Some(picture);
    }
    let side = w.max(h);
    let mut square = RgbaImage::new(side, side);
    imageops::replace(&mut square, &picture, i64::from((side - w) / 2), i64::from((side - h) / 2));
    Some(square)
}

/// The icon file `os` reads, from the page's picture or, without one, Ember's.
pub fn for_os(page: Option<RgbaImage>, os: Os) -> io::Result<IconFile> {
    let picture = match page {
        Some(p) => p,
        None => decode(EMBER).ok_or_else(|| io::Error::other("Ember's icon does not decode"))?,
    };
    Ok(match os {
        Os::MacOs => IconFile { name: "app.icns", bytes: icns(&picture)? },
        Os::Windows => IconFile { name: "app.ico", bytes: ico(&picture)? },
        _ => IconFile { name: "app.png", bytes: png(&picture, picture.width().min(WANTED))? },
    })
}

fn sized(picture: &RgbaImage, side: u32) -> RgbaImage {
    if picture.width() == side {
        return picture.clone();
    }
    imageops::resize(picture, side, side, FilterType::Lanczos3)
}

fn png(picture: &RgbaImage, side: u32) -> io::Result<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    sized(picture, side).write_to(&mut out, ImageFormat::Png).map_err(io::Error::other)?;
    Ok(out.into_inner())
}

/// An `.icns` of PNG entries. The names are those of the 1x and 2x slots of one size.
fn icns(picture: &RgbaImage) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    for (kind, side) in [(b"ic11", 32), (b"ic12", 64), (b"ic07", 128), (b"ic08", 256), (b"ic09", 512)] {
        let png = png(picture, side)?;
        body.extend_from_slice(kind);
        body.extend_from_slice(&(png.len() as u32 + 8).to_be_bytes());
        body.extend_from_slice(&png);
    }
    let mut out = b"icns".to_vec();
    out.extend_from_slice(&(body.len() as u32 + 8).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

fn ico(picture: &RgbaImage) -> io::Result<Vec<u8>> {
    let frames = [16, 32, 48, 256]
        .into_iter()
        .map(|side| IcoFrame::as_png(sized(picture, side).as_raw(), side, side, ExtendedColorType::Rgba8))
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    let mut out = Vec::new();
    IcoEncoder::new(&mut out).encode_images(&frames).map_err(io::Error::other)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(href: &str, side: u32) -> Named {
        Named { href: href.into(), side }
    }

    /// SPEC FR-L41.2 (2c): the page's links, however the tag is written.
    #[test]
    fn fr_l41_2_the_page_names_its_manifest_and_icons() {
        let html = r#"<!doctype html><!-- <link rel=icon href=old.png> --><html><head>
            <LINK REL='shortcut icon' HREF="a.ico?x=1&amp;y=2"><link rel=icon sizes="16x16 192x192" href=b.png>
            <link href="/m.json" crossorigin rel="manifest"/><link rel="stylesheet" href="s.css">
            <link rel="apple-touch-icon" href="t.png" sizes=180x180><link rel="icon"><linked rel=icon href=no>한글"#;
        assert_eq!(
            links(html),
            Links {
                manifest: Some("/m.json".into()),
                icons: vec![named("a.ico?x=1&y=2", 0), named("b.png", 192), named("t.png", 180)],
            }
        );
        for broken in ["<link", "<link ", "<link rel=icon href=\"x", "<link = = >", "<!-- <link rel=icon href=x>", "<한"] {
            assert!(links(broken).manifest.is_none(), "{broken}");
        }
    }

    /// SPEC FR-L41.2 (2c): an icon made only for a mask is not the app's.
    #[test]
    fn fr_l41_2_manifest_icons_are_for_any_purpose() {
        let json = br#"{"icons":[{"src":"m.png","sizes":"512x512","purpose":"maskable"},
            {"src":"b.png","sizes":"192x192","purpose":"maskable any"},{"src":"v.svg","sizes":"any"},{"sizes":"1x1"}]}"#;
        assert_eq!(manifest_icons(json), vec![named("b.png", 192), named("v.svg", 512)]);
        assert!(manifest_icons(b"{broken").is_empty());
        assert!(manifest_icons(b"[]").is_empty());
    }

    /// SPEC FR-L41.2 (2c): a wide picture is centred on a transparent square, and only a PNG or
    /// an ICO within the size is taken.
    #[test]
    fn fr_l41_2_an_icon_is_a_square_picture() {
        let wide = png_of(40, 20);
        let square = decode(&wide).unwrap();
        assert_eq!(square.dimensions(), (40, 40));
        assert_eq!((square.get_pixel(20, 0).0[3], square.get_pixel(20, 20).0[3]), (0, 255));
        assert!(decode(b"<p>hi").is_none());
        assert!(decode(&wide[..wide.len() / 2]).is_none());
        assert!(decode(&png_of(MAX_SIDE + 1, 1)).is_none());
    }

    /// SPEC FR-L41.2 (2c): an SVG is drawn in the middle of a square, and loads nothing.
    #[test]
    fn fr_l41_2_an_svg_is_drawn_and_loads_nothing() {
        let svg = |inside: &str| {
            format!("<svg xmlns='http://www.w3.org/2000/svg' xmlns:xlink='http://www.w3.org/1999/xlink' viewBox='0 0 20 10'>{inside}</svg>")
        };
        let red = "<rect width='20' height='10' fill='#f00'/>";
        let drawn = decode(svg(red).as_bytes()).unwrap();
        assert_eq!(drawn.dimensions(), (512, 512));
        assert_eq!((drawn.get_pixel(256, 256).0, drawn.get_pixel(256, 20).0[3]), ([255, 0, 0, 255], 0));

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("secret.svg");
        std::fs::write(&file, svg(red)).unwrap();
        for href in [file.to_string_lossy().into_owned(), format!("data:image/svg+xml,{}", svg(red).replace('#', "%23"))] {
            let href = href.replace('\'', "&apos;").replace('<', "&lt;");
            let image = format!("<image width='20' height='10' href='{href}' xlink:href='{href}'/>");
            let drawn = decode(svg(&image).as_bytes()).unwrap();
            assert!(drawn.pixels().all(|p| p.0[3] == 0), "{href}");
        }
        assert!(decode(&[svg(red).as_bytes(), &vec![b' '; MAX_SVG]].concat()).is_none());
    }

    /// SPEC FR-L41.2 (2c): each OS's file holds its sizes, from a small picture and from Ember's.
    #[test]
    fn fr_l41_2_each_os_gets_its_own_icon_file() {
        for page in [decode(&png_of(20, 20)), None] {
            let linux = for_os(page.clone(), Os::Linux).unwrap();
            let side = page.as_ref().map_or(512, |p| p.width());
            assert_eq!((linux.name, decode(&linux.bytes).unwrap().width()), ("app.png", side));

            let windows = for_os(page.clone(), Os::Windows).unwrap();
            assert_eq!((windows.name, decode(&windows.bytes).unwrap().width()), ("app.ico", 256));
            assert_eq!(windows.bytes[..6], [0, 0, 1, 0, 4, 0], "an icon file of four pictures");

            let mac = for_os(page, Os::MacOs).unwrap();
            assert_eq!((mac.name, &mac.bytes[..4]), ("app.icns", &b"icns"[..]));
            let length = |at: usize| u32::from_be_bytes(mac.bytes[at..at + 4].try_into().unwrap()) as usize;
            assert_eq!(length(4), mac.bytes.len());
            let (mut at, mut sides) = (8, Vec::new());
            while at < mac.bytes.len() {
                sides.push(decode(&mac.bytes[at + 8..at + length(at + 4)]).unwrap().width());
                at += length(at + 4);
            }
            assert_eq!(sides, [32, 64, 128, 256, 512]);
        }
    }

    fn png_of(w: u32, h: u32) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        RgbaImage::from_pixel(w, h, image::Rgba([200, 30, 30, 255])).write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }
}
