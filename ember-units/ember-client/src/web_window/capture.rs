//! The page as it stands in the window, for a native app (SPEC `FR-L41.1` (4)): the script that
//! reads it, which the window runs only when the person presses the native install, and its answer.

use serde::Deserialize;

use super::page::page_path;
use crate::core::api::{CapturedPage, decode_web_path};

/// An expression whose value is the JSON text of `{base, html}`. It leaves out what a person can
/// have typed and reads neither cookies nor storage (`tests/js/web-capture.test.js`).
pub const SCRIPT: &str = include_str!("../../assets/web-window/capture.js");

/// Why there is no capture.
pub const NOT_CAPTURED: &str = "창에 보이는 페이지를 담지 못했습니다. 새로 고침한 뒤 다시 시도하세요.";

#[derive(Deserialize)]
struct Answer {
    base: String,
    html: String,
}

/// The captured page of `answer`, the web view's JSON of the script's value; `None` when the
/// script failed or the page's addresses resolve outside `screen`.
pub fn read(answer: &str, screen: &str) -> Option<CapturedPage> {
    let value: String = serde_json::from_str(answer).ok()?;
    let Answer { base, html } = serde_json::from_str(&value).ok()?;
    let path = page_path(&base, screen)?;
    let mut base = decode_web_path(path.split_once('?').map_or(path, |(p, _)| p))?;
    // A folder's page: the server resolves against the folder of a file.
    if base.ends_with('/') {
        base.push_str("index.html");
    }
    Some(CapturedPage { base, html })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SPEC FR-L41.1 (4): the page's place inside the screen goes with it, and a page of another
    /// place is no capture.
    #[test]
    fn fr_l41_1_a_capture_names_its_place_in_the_screen() {
        let answer = |base: &str| {
            let value = serde_json::json!({ "base": base, "html": "<html>서울</html>" }).to_string();
            serde_json::to_string(&value).unwrap()
        };
        for (base, want) in [
            ("ember-web://w1/", ""),
            ("ember-web://w1/sub%20dir/a.html?x=1#top", "sub dir/a.html"),
            ("ember-web://w1/sub/", "sub/index.html"),
        ] {
            let page = read(&answer(base), "w1").unwrap();
            assert_eq!((page.base.as_str(), page.html.as_str()), (want, "<html>서울</html>"), "{base}");
        }
        for bad in [answer("https://example.com/"), answer("ember-web://w2/"), "null".into(), "{}".into()] {
            assert_eq!(read(&bad, "w1"), None, "{bad}");
        }
    }
}
