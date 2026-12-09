//! Pictures for A2UI `Image` components.
//!
//! compose-rust's `Image` draws only a registered asset, never a URL, so an A2UI image goes
//! through three steps here:
//!
//! 1. The view asks [`asset_state`] (or [`asset_for`]) for a URL. The first ask starts the
//!    fetch on the services runtime and answers [`AssetState::Loading`]. The UI thread never
//!    does network or decoding work.
//! 2. The worker fetches (`http`, `https`) or decodes (`data:`) the bytes, refuses anything
//!    over [`MAX_IMAGE_BYTES`], sniffs the format by its magic bytes and keeps the bytes. It
//!    then asks the renderer for a frame, so the view asks again.
//! 3. That next ask, on the UI thread, registers the bytes with
//!    `compose_rust::asset::register_owned`, which keeps its registry per thread and so must run
//!    there, and answers [`AssetState::Ready`].
//!
//! Only PNG, JPEG and SVG are asset kinds the renderer draws. Any other format is recorded as
//! [`AssetState::Unsupported`] with its name, so the view shows a labelled placeholder.
//!
//! Every URL remembers which surfaces asked for it. A surface is named by its surface key,
//! `"<session id>\u{1f}<surface id>"`, because two conversations can use the same surface id.
//! [`release_surface`] forgets a deleted surface, and a picture no surface uses any more is
//! released from the renderer.
//!
//! Only ids this module got from `register_owned` are ever released. `register_owned` gives
//! bytes that are already registered their existing id, so a picture byte-identical to one
//! another part of the client registered would share that id; compose-rust at this pin has no
//! way to ask whether an id was new. The other registrations in the client are generated
//! glyph SVGs and compiled-in assets, which a fetched or `data:` picture does not match in
//! practice.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use compose_rust::AssetId;
use compose_rust::schema::AssetKind;

/// The largest picture an A2UI surface may load, in bytes. A bigger one is a failure, so a
/// surface cannot make the client hold an arbitrary amount of memory.
pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

/// What the view can draw for an image URL right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssetState {
    /// The fetch is running; draw an empty placeholder box.
    Loading,
    /// Registered and drawable with `Image`.
    Ready(AssetId),
    /// The bytes arrived but are a format the renderer cannot draw; the string names it.
    Unsupported(String),
    /// The URL was refused or the fetch failed; the string says why.
    Failed(String),
}

/// One URL's progress, shared between the UI thread and the worker.
enum Slot {
    Loading,
    /// Fetched and sniffed on the worker, waiting for the UI thread to register it.
    Fetched(AssetKind, Vec<u8>),
    Ready(AssetId, AssetKind),
    Unsupported(String),
    Failed(String),
}

struct Entry {
    slot: Slot,
    surfaces: HashSet<String>,
}

static ENTRIES: Mutex<Option<HashMap<String, Entry>>> = Mutex::new(None);

fn with_entries<R>(f: impl FnOnce(&mut HashMap<String, Entry>) -> R) -> R {
    let mut guard = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(HashMap::new))
}

/// The registered asset for `url` once it can be drawn, else `None`. The first call for a
/// URL starts its fetch. `surface_key` (`"<session id>\u{1f}<surface id>"`) is the surface
/// drawing it, so [`release_surface`] can let it go.
pub fn asset_for(surface_key: &str, url: &str) -> Option<AssetId> {
    match asset_state(surface_key, url) {
        AssetState::Ready(id) => Some(id),
        _ => None,
    }
}

/// The state of `url` for `surface_key`, starting the fetch on the first call. Call it on the
/// UI thread: a picture that has arrived is registered here.
pub fn asset_state(surface_key: &str, url: &str) -> AssetState {
    let start = with_entries(|entries| {
        if let Some(entry) = entries.get_mut(url) {
            entry.surfaces.insert(surface_key.to_string());
            return None;
        }
        let slot = match check_url(url) {
            Ok(()) => Slot::Loading,
            Err(why) => Slot::Failed(why),
        };
        let start = matches!(slot, Slot::Loading);
        let surfaces = HashSet::from([surface_key.to_string()]);
        entries.insert(url.to_string(), Entry { slot, surfaces });
        start.then(|| url.to_string())
    });
    if let Some(url) = start {
        start_fetch(url);
    }
    with_entries(|entries| {
        let Some(entry) = entries.get_mut(url) else {
            return AssetState::Loading;
        };
        if let Slot::Fetched(..) = entry.slot {
            let Slot::Fetched(kind, bytes) = std::mem::replace(&mut entry.slot, Slot::Loading)
            else {
                unreachable!()
            };
            entry.slot = Slot::Ready(compose_rust::asset::register_owned(kind, bytes), kind);
        }
        match &entry.slot {
            Slot::Loading | Slot::Fetched(..) => AssetState::Loading,
            Slot::Ready(id, _) => AssetState::Ready(*id),
            Slot::Unsupported(what) => AssetState::Unsupported(what.clone()),
            Slot::Failed(why) => AssetState::Failed(why.clone()),
        }
    })
}

/// Forget every picture the surface `surface_key` (`"<session id>\u{1f}<surface id>"`) asked
/// for (the surface was deleted). A picture no other surface uses is released from the
/// renderer. Call it on the UI thread.
pub fn release_surface(surface_key: &str) {
    let released = with_entries(|entries| {
        let mut released = Vec::new();
        entries.retain(|_, entry| {
            entry.surfaces.remove(surface_key);
            if !entry.surfaces.is_empty() {
                return true;
            }
            if let Slot::Ready(id, kind) = entry.slot {
                released.push((id, kind));
            }
            false
        });
        // `register_owned` gives identical bytes one id, so two URLs serving the same picture
        // share it. Keep an id another URL still draws.
        released.retain(|(id, _)| {
            !entries
                .values()
                .any(|entry| matches!(entry.slot, Slot::Ready(other, _) if other == *id))
        });
        released
    });
    for (id, kind) in released {
        compose_rust::asset::release_owned(id, kind);
    }
}

/// Accept `http`, `https` and `data:` URLs only. Everything else (`file:`, `javascript:`,
/// `blob:`, `content:`, `ftp:` and the rest) is refused, so a surface cannot read local
/// files or run script.
fn check_url(url: &str) -> Result<(), String> {
    let scheme = url.split_once(':').map(|(s, _)| s.to_ascii_lowercase()).unwrap_or_default();
    match scheme.as_str() {
        "http" | "https" | "data" => Ok(()),
        "" => Err("the image URL has no scheme".to_string()),
        other => Err(format!("images load only from http, https and data URLs, not {other}:")),
    }
}

/// Run the fetch on the services runtime and wake the UI when it is done. Without services
/// (isolated unit tests) a `data:` URL is decoded in place and a network URL fails.
fn start_fetch(url: String) {
    let Some(s) = crate::app::services::try_services() else {
        let slot = if url.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) {
            settle(decode_data_url(&url))
        } else {
            Slot::Failed("no network runtime is running".to_string())
        };
        store(&url, slot);
        return;
    };
    s.spawn(async move {
        let got = if url.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) {
            decode_data_url(&url)
        } else {
            fetch(&url).await
        };
        store(&url, settle(got));
        compose_rust::request_frame_from_worker();
    });
}

fn store(url: &str, slot: Slot) {
    with_entries(|entries| {
        // A surface deleted while the fetch ran took its entry with it; drop the bytes.
        if let Some(entry) = entries.get_mut(url) {
            entry.slot = slot;
        }
    });
}

fn settle(got: Result<Vec<u8>, String>) -> Slot {
    match got {
        Err(why) => Slot::Failed(why),
        Ok(bytes) => match sniff(&bytes) {
            Sniffed::Drawable(kind) => Slot::Fetched(kind, bytes),
            Sniffed::Other(name) => Slot::Unsupported(unsupported(name)),
        },
    }
}

/// What the first bytes of a picture say it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sniffed {
    /// A format the renderer draws.
    Drawable(AssetKind),
    /// Anything else, named for the placeholder.
    Other(&'static str),
}

/// The placeholder text for a format the renderer cannot draw. compose-rust registers PNG,
/// JPEG and SVG only (compose-rust#1167 tracks the rest), and Ember does not transcode.
fn unsupported(name: &str) -> String {
    format!("{name} images cannot be drawn yet; only PNG, JPEG and SVG can")
}

fn sniff(bytes: &[u8]) -> Sniffed {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    if bytes.starts_with(PNG) {
        return Sniffed::Drawable(AssetKind::Png);
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Sniffed::Drawable(AssetKind::Jpeg);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Sniffed::Other("GIF");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && bytes[8..12] == *b"WEBP" {
        return Sniffed::Other("WebP");
    }
    if bytes.len() >= 12
        && bytes[4..8] == *b"ftyp"
        && (bytes[8..12] == *b"avif" || bytes[8..12] == *b"avis")
    {
        return Sniffed::Other("AVIF");
    }
    if bytes.starts_with(b"BM") {
        return Sniffed::Other("BMP");
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(256)]).to_ascii_lowercase();
    let head = head.trim_start();
    if head.starts_with("<svg") || (head.starts_with("<?xml") && head.contains("<svg")) {
        return Sniffed::Drawable(AssetKind::Svg);
    }
    Sniffed::Other("an unknown format")
}

/// The bytes of a `data:` URL, base64 or percent-encoded, within [`MAX_IMAGE_BYTES`].
fn decode_data_url(url: &str) -> Result<Vec<u8>, String> {
    let rest = url
        .get(5..)
        .filter(|_| url[..5].eq_ignore_ascii_case("data:"))
        .ok_or("not a data URL")?;
    let (meta, payload) =
        rest.split_once(',').ok_or("the data URL has no comma before its data")?;
    let base64 = meta.split(';').any(|p| p.eq_ignore_ascii_case("base64"));
    // Refuse before decoding: base64 decodes to three bytes per four characters, and
    // percent-encoding never grows the data.
    let ceiling = if base64 { payload.len() / 4 * 3 } else { payload.len() };
    if ceiling > MAX_IMAGE_BYTES + 3 {
        return Err(too_big());
    }
    let bytes = if base64 {
        use base64::Engine;
        let clean: String = payload.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        base64::engine::general_purpose::STANDARD
            .decode(clean.as_bytes())
            .map_err(|e| format!("the data URL is not valid base64: {e}"))?
    } else {
        percent_decode(payload)?
    };
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(too_big());
    }
    Ok(bytes)
}

fn percent_decode(s: &str) -> Result<Vec<u8>, String> {
    let raw = s.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' {
            let hex = raw.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
            let byte = hex
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .ok_or("the data URL has a broken % escape")?;
            out.push(byte);
            i += 3;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    Ok(out)
}

fn too_big() -> String {
    format!("the image is larger than {} MB", MAX_IMAGE_BYTES / (1024 * 1024))
}

/// Fetch `url` with the size cap applied while the body streams in, so an oversized
/// response is cut off rather than read whole.
async fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let mut response = reqwest::Client::new()
        .get(url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("the image could not be fetched: {e}"))?;
    if response.content_length().is_some_and(|n| n > MAX_IMAGE_BYTES as u64) {
        return Err(too_big());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) =
        response.chunk().await.map_err(|e| format!("the image download broke off: {e}"))?
    {
        if bytes.len() + chunk.len() > MAX_IMAGE_BYTES {
            return Err(too_big());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG_HEAD: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

    #[test]
    fn fr_l43_a2_image_sniffs_png_jpeg_and_svg_by_magic_bytes() {
        assert_eq!(sniff(PNG_HEAD), Sniffed::Drawable(AssetKind::Png));
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10]), Sniffed::Drawable(AssetKind::Jpeg));
    }

    #[test]
    fn fr_l43_a2_image_names_formats_it_cannot_draw() {
        assert_eq!(sniff(b"GIF89a\x01\0"), Sniffed::Other("GIF"));
        assert_eq!(sniff(b"RIFF\x10\0\0\0WEBPVP8 "), Sniffed::Other("WebP"));
        assert_eq!(sniff(b"\0\0\0\x1cftypavif\0\0"), Sniffed::Other("AVIF"));
        assert_eq!(
            sniff(b"<svg xmlns='http://www.w3.org/2000/svg'/>"),
            Sniffed::Drawable(AssetKind::Svg)
        );
        assert_eq!(sniff(b"hello"), Sniffed::Other("an unknown format"));
        // A file named .png is still judged by its bytes.
        assert_eq!(sniff(b"PNG but not really"), Sniffed::Other("an unknown format"));
    }

    #[test]
    fn fr_l43_a2_image_decodes_base64_data_urls() {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD.encode(PNG_HEAD);
        assert_eq!(decode_data_url(&format!("data:image/png;base64,{b64}")).unwrap(), PNG_HEAD);
        assert_eq!(decode_data_url(&format!("DATA:image/png;BASE64,{b64}")).unwrap(), PNG_HEAD);
        assert!(decode_data_url("data:image/png;base64,@@@").is_err());
        assert!(decode_data_url("data:image/png;base64").is_err());
    }

    #[test]
    fn fr_l43_a2_image_decodes_percent_encoded_data_urls() {
        assert_eq!(decode_data_url("data:,%FF%D8%FFab").unwrap(), [0xFF, 0xD8, 0xFF, b'a', b'b']);
        assert!(decode_data_url("data:,%G1").is_err());
        assert!(decode_data_url("data:,%F").is_err());
    }

    #[test]
    fn fr_l43_a2_image_refuses_data_over_the_size_cap() {
        let at_cap = format!("data:;base64,{}", "A".repeat(MAX_IMAGE_BYTES / 3 * 4));
        assert_eq!(decode_data_url(&at_cap).unwrap().len(), MAX_IMAGE_BYTES / 3 * 3);
        let over = format!("data:;base64,{}", "A".repeat((MAX_IMAGE_BYTES + 3) / 3 * 4 + 8));
        assert_eq!(decode_data_url(&over), Err(too_big()));
        let over_plain = format!("data:,{}", "a".repeat(MAX_IMAGE_BYTES + 4));
        assert_eq!(decode_data_url(&over_plain), Err(too_big()));
    }

    #[test]
    fn fr_l43_a2_image_accepts_only_http_https_and_data() {
        assert!(check_url("https://example.com/a.png").is_ok());
        assert!(check_url("HTTP://example.com/a.png").is_ok());
        assert!(check_url("data:image/png;base64,AAAA").is_ok());
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "blob:x",
            "content://x",
            "ftp://x/a.png",
            "a.png",
        ] {
            assert!(check_url(bad).is_err(), "{bad} should be refused");
        }
    }

    #[test]
    fn fr_l43_a2_image_state_reports_refused_and_unsupported_without_network() {
        let state = asset_state("s-refuse", "file:///tmp/x.png");
        assert!(matches!(state, AssetState::Failed(_)), "{state:?}");
        assert_eq!(asset_for("s-refuse", "javascript:alert(1)"), None);

        use base64::Engine;
        let gif = base64::engine::general_purpose::STANDARD.encode(b"GIF89a\x01\0\x01\0");
        let url = format!("data:image/gif;base64,{gif}");
        assert_eq!(asset_state("s-gif", &url), AssetState::Unsupported(unsupported("GIF")));

        release_surface("s-refuse");
        release_surface("s-gif");
        assert!(with_entries(|e| !e.contains_key(&url)));
    }

    #[test]
    fn fr_l43_a2_image_keeps_a_url_while_another_surface_uses_it() {
        let url = "data:,not-an-image-shared";
        assert!(matches!(asset_state("s-one", url), AssetState::Unsupported(_)));
        assert!(matches!(asset_state("s-two", url), AssetState::Unsupported(_)));
        release_surface("s-one");
        assert!(with_entries(|e| e.contains_key(url)));
        release_surface("s-two");
        assert!(with_entries(|e| !e.contains_key(url)));
    }

    #[test]
    fn fr_l43_a2_image_keeps_a_picture_another_url_with_the_same_bytes_draws() {
        use base64::Engine;
        let bytes = [PNG_HEAD, b"same-bytes-two-urls"].concat();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let first = format!("data:image/png;base64,{b64}");
        let second = format!("DATA:image/png;base64,{b64}");
        let Some(id) = asset_for("s-first", &first) else { panic!("the first URL is not ready") };
        // The renderer registry gives identical bytes one id.
        assert_eq!(asset_for("s-second", &second), Some(id));
        release_surface("s-first");
        assert_eq!(asset_for("s-second", &second), Some(id));
        release_surface("s-second");
        // Released once, by the last URL: a second release finds nothing.
        assert!(!compose_rust::asset::release_owned(id, AssetKind::Png));
    }

    #[test]
    fn fr_l43_a2_image_keys_surfaces_by_conversation_and_surface_id() {
        let url = "data:,two-conversations-one-surface-id";
        let (first, second) = ("conv-a\u{1f}form", "conv-b\u{1f}form");
        assert!(matches!(asset_state(first, url), AssetState::Unsupported(_)));
        assert!(matches!(asset_state(second, url), AssetState::Unsupported(_)));
        // Deleting `form` in one conversation leaves the other conversation's `form` drawing.
        release_surface(first);
        assert!(with_entries(|e| e.get(url).is_some_and(|entry| entry.surfaces.contains(second))));
        release_surface(second);
        assert!(with_entries(|e| !e.contains_key(url)));
    }
}
