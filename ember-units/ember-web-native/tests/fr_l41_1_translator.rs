//! SPEC FR-L41.1: the native translator turns a web screen's snapshot into a dioxus-compose
//! app's Cargo project and a coverage report.
//!
//! Acceptance (1) (box positions against Chromium) needs the generated project built and laid
//! out, and (5) (a CLI screen offers 네이티브 disabled) is the client's and the server's; neither
//! is in this crate, see the report of #1243.

use std::collections::BTreeMap;
use std::path::PathBuf;

use ember_web_native::{
    Captured, DIOXUS_COMPOSE_GIT, DIOXUS_COMPOSE_REV, Error, Kind, Options, Snapshot, Translation, Verdict,
    translate, translate_dir, translate_tar,
};

/// A tar as the server writes it: one entry per file, folders before what they hold.
fn tar_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (path, data) in files {
        let mut header = tar::Header::new_ustar();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        builder.append_data(&mut header, path, *data).unwrap();
    }
    builder.into_inner().unwrap()
}

fn text(t: &Translation, path: &str) -> String {
    String::from_utf8(t.files.get(path).unwrap_or_else(|| panic!("{path} not generated")).clone()).unwrap()
}

/// Every stylesheet the project embeds, in order.
fn styles(t: &Translation) -> String {
    t.files
        .iter()
        .filter(|(p, _)| p.starts_with("styles/"))
        .map(|(_, b)| String::from_utf8(b.clone()).unwrap())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A 2 x 3 PNG: the signature and an IHDR chunk are all the translator reads.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    b.extend_from_slice(&width.to_be_bytes());
    b.extend_from_slice(&height.to_be_bytes());
    b.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    b
}

const STATIC_PAGE: &str = r#"<!doctype html>
<html lang="en"><head>
<title>Sales {board}</title>
<link rel="stylesheet" href="css/site.css">
<style>.grid { display: grid; grid-template-columns: 1fr 1fr; }</style>
</head><body>
<main class="grid">
  <section id="a"><h1>Total {n}</h1><p>12 "units"</p><img src="img/logo.png" alt="logo"></section>
  <form><label for="q">Query</label><input id="q" type="text" disabled><select><option selected>One</option></select></form>
</main>
</body></html>"#;

const SITE_CSS: &str = "/* the site */\nbody { margin: 0; }\n.hero { background: url(../img/logo.png) no-repeat; }\n";

fn static_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("index.html", STATIC_PAGE.as_bytes().to_vec()),
        ("css/site.css", SITE_CSS.as_bytes().to_vec()),
        ("img/logo.png", png(2, 3)),
    ]
}

fn static_tar() -> Vec<u8> {
    let files = static_files();
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(p, b)| (*p, b.as_slice())).collect();
    tar_of(&refs)
}

#[test]
fn fr_l41_1_translation_is_deterministic() {
    let tar = static_tar();
    let first = translate_tar(&tar, &Options::default()).unwrap();
    let second = translate_tar(&tar, &Options::default()).unwrap();
    assert_eq!(first.files, second.files);
    assert_eq!(first.report, second.report);
    assert_eq!(first.report.to_json(), second.report.to_json());

    // The same folder unpacked gives the same project byte for byte.
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("fr_l41_1_deterministic");
    let _ = std::fs::remove_dir_all(&dir);
    for (path, data) in static_files() {
        let at = dir.join(path);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, data).unwrap();
    }
    let from_dir = translate_dir(&dir, &Options::default()).unwrap();
    assert_eq!(first.files, from_dir.files);

    // The static page loses nothing.
    assert_eq!(first.report.verdict, Verdict::Full, "{}", first.report.to_json());
    let main = text(&first, "src/main.rs");
    assert!(main.contains("main {"), "{main}");
    assert!(main.contains("\"class\": \"grid\""), "{main}");
    // rsx! reads braces in text as formatting, so the translator doubles them.
    assert!(main.contains("Total {{n}}"), "{main}");
    // The window title is a plain constant, not rsx.
    assert!(main.contains(r#"const TITLE: &str = "Sales {board}";"#), "{main}");
    assert!(main.contains(r#""12 \"units\"""#), "{main}");
    // A boolean attribute keeps its presence.
    assert!(main.contains("\"disabled\": \"disabled\""), "{main}");
    assert!(main.contains("\"selected\": \"selected\""), "{main}");
    // The image is bundled and answered by the resolver under its snapshot path.
    assert_eq!(first.files.get("assets/img/logo.png"), Some(&png(2, 3)));
    assert!(main.contains("\"src\": \"img/logo.png\""), "{main}");
    assert!(main.contains("Some((2, 3))"), "{main}");
    // Stylesheets are carried as written, in document order, with url() made snapshot paths.
    let css = styles(&first);
    let site = css.find("margin: 0").unwrap();
    let inline = css.find("grid-template-columns").unwrap();
    assert!(site < inline, "{css}");
    assert!(css.contains("url(\"img/logo.png\")"), "{css}");
    // The project stands alone and pins the toolkit.
    let manifest = text(&first, "Cargo.toml");
    assert!(manifest.contains("name = \"ember-web-app\""), "{manifest}");
    assert!(manifest.contains(DIOXUS_COMPOSE_GIT) && manifest.contains(DIOXUS_COMPOSE_REV), "{manifest}");
    assert!(manifest.contains("\n[workspace]\n"), "{manifest}");
    assert!(manifest.contains("rust-version = \"1.96\""), "{manifest}");
}

#[test]
fn fr_l41_1_report_lists_unsupported() {
    let page = r#"<html><head><script src="app.js"></script></head><body>
<div class="fx" style="filter: blur(2px)" onclick="go()">Hello</div>
<canvas id="c"></canvas>
<iframe src="https://example.com/"></iframe>
<a href="javascript:void(0)">x</a>
<img src="https://cdn.example.com/a.png">
<script>document.title = 'x'</script>
</body></html>"#;
    let css = ".fx { backdrop-filter: blur(4px); clip-path: circle(50%); filter: none; }";
    let tar = tar_of(&[("index.html", page.as_bytes()), ("app.js", b"go()"), ("index.css", css.as_bytes())]);
    // The stylesheet above is not linked; link it through a second page.
    let linked = page.replace("<head>", "<head><link rel=stylesheet href=index.css>");
    let tar_linked = tar_of(&[("index.html", linked.as_bytes()), ("index.css", css.as_bytes())]);
    for (tar, linked) in [(tar, false), (tar_linked, true)] {
        let t = translate_tar(&tar, &Options::default()).unwrap();
        let r = &t.report;
        assert_eq!(r.verdict, Verdict::Partial, "{}", r.to_json());
        let dropped = r.item(Kind::DroppedElement).unwrap();
        assert!(dropped.first.iter().any(|f| f.contains("<canvas")), "{dropped:?}");
        assert!(dropped.first.iter().any(|f| f.contains("<iframe")), "{dropped:?}");
        let scripts = r.item(Kind::ScriptLost).unwrap();
        assert!(scripts.count >= 4, "{scripts:?}");
        assert!(scripts.first.iter().any(|f| f.contains("onclick")), "{scripts:?}");
        assert!(scripts.first.iter().any(|f| f.contains("javascript:")), "{scripts:?}");
        let css_items = r.item(Kind::UnsupportedCss).unwrap();
        assert!(css_items.first.iter().any(|f| f.starts_with("filter")), "{css_items:?}");
        if linked {
            assert!(css_items.first.iter().any(|f| f.starts_with("backdrop-filter")), "{css_items:?}");
            assert!(css_items.first.iter().any(|f| f.starts_with("clip-path")), "{css_items:?}");
            // `filter: none` draws nothing to lose.
            assert!(!css_items.first.iter().any(|f| f == "filter: none"), "{css_items:?}");
        }
        let missing = r.item(Kind::MissingUrl).unwrap();
        assert!(missing.first.iter().any(|f| f.contains("cdn.example.com")), "{missing:?}");

        // The app holds none of them.
        let main = text(&t, "src/main.rs");
        for gone in ["canvas", "iframe", "script", "onclick", "javascript:", "go()", "app.js"] {
            assert!(!main.contains(gone), "{gone} in {main}");
        }
        assert!(!t.files.keys().any(|p| p.ends_with(".js")), "{:?}", t.files.keys());
        assert!(main.contains("\"Hello\""), "{main}");
    }
}

#[test]
fn fr_l41_1_report_keeps_the_first_ten_and_counts_all() {
    let body: String = (0..25).map(|i| format!("<video id=v{i}></video>")).collect();
    let page = format!("<html><body><p>kept</p>{body}</body></html>");
    let t = translate_tar(&tar_of(&[("index.html", page.as_bytes())]), &Options::default()).unwrap();
    let item = t.report.item(Kind::DroppedElement).unwrap();
    assert_eq!(item.count, 25);
    assert_eq!(item.first.len(), 10);
    assert!(item.first[0].contains("v0"), "{item:?}");
}

#[test]
fn fr_l41_1_scripts_only_is_static() {
    let page = "<html><body><p>Hi</p><script>tick()</script></body></html>";
    let t = translate_tar(&tar_of(&[("index.html", page.as_bytes())]), &Options::default()).unwrap();
    assert_eq!(t.report.verdict, Verdict::Static, "{}", t.report.to_json());
    let json: serde_json::Value = serde_json::from_str(&t.report.to_json()).unwrap();
    assert_eq!(json["verdict"], "static");
    assert_eq!(json["items"][0]["kind"], "script_lost");
}

/// The translator's half of acceptance (4) (the capture itself is `web-capture.test.js`): a
/// settled dashboard, its table filled and its chart drawn as `<svg>`, translates with that data
/// and needs no network.
#[test]
fn fr_l41_1_captures_settled_dom() {
    let settled = r#"<html><head><title>Dash</title></head><body>
<table id="t"><tbody><tr><td>Seoul</td><td>42</td></tr><tr><td>Busan</td><td>17</td></tr></tbody></table>
<svg class="chart" width="120" height="40" viewBox="0 0 120 40"><rect x="0" y="0" width="42" height="40" fill="currentColor"/></svg>
<details><summary>More</summary><p>Opens with CSS alone</p></details>
</body></html>"#;
    let raw = "<body><script>render()</script></body>";
    let options = Options { captured: Some(Captured { base: String::new(), html: settled.into() }), ..Options::default() };
    let t = translate_tar(&tar_of(&[("index.html", raw.as_bytes())]), &options).unwrap();
    assert_eq!(t.report.verdict, Verdict::Full, "{}", t.report.to_json());
    assert_eq!((t.contents.title.as_str(), t.contents.images), ("Dash", 1));
    assert_eq!(t.contents.text, "Seoul 42\nBusan 17\nMore\nOpens with CSS alone");
    let main = text(&t, "src/main.rs");
    for data in ["\"Seoul\"", "\"42\"", "\"Busan\"", "\"17\"", "details {", "summary {"] {
        assert!(main.contains(data), "{data} not in {main}");
    }
    // The chart is an SVG asset drawn as an image, with its size, and keeps its class.
    let svg_files: Vec<&String> = t.files.keys().filter(|p| p.starts_with("assets/") && p.ends_with(".svg")).collect();
    assert_eq!(svg_files.len(), 1, "{:?}", t.files.keys());
    let svg = text(&t, svg_files[0]);
    assert!(svg.contains("xmlns=\"http://www.w3.org/2000/svg\""), "{svg}");
    assert!(svg.contains("<rect"), "{svg}");
    assert!(main.contains("img {"), "{main}");
    assert!(main.contains("\"class\": \"chart\""), "{main}");
    assert!(main.contains("Some((120, 40))"), "{main}");
    // Nothing in the app reaches the network.
    for net in ["http://", "https://", "reqwest", "fetch"] {
        assert!(!main.contains(net), "{net} in {main}");
    }
}

#[test]
fn fr_l41_1_generated_app_links_no_webview() {
    let t = translate_tar(&static_tar(), &Options::default()).unwrap();
    let manifest = text(&t, "Cargo.toml");
    let deps: Vec<&str> = manifest
        .split("\n[dependencies]\n")
        .nth(1)
        .unwrap()
        .lines()
        .take_while(|l| !l.starts_with('['))
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| l.split('=').next().unwrap().trim())
        .collect();
    assert_eq!(deps, ["dioxus-compose"], "{manifest}");
    let webview = ["wry", "tao", "tauri", "webview2", "webkit2gtk", "dioxus-desktop", "dioxus-mobile", "cef", "objc2-web-kit"];
    for name in webview {
        assert!(!manifest.contains(&format!("\n{name} ")), "{name} in {manifest}");
    }
    let main = text(&t, "src/main.rs");
    for api in ["WKWebView", "WebView2", "webkit", "wry::", "tauri::", "dioxus_desktop"] {
        assert!(!main.contains(api), "{api} in {main}");
    }
}

/// The generated project pins the dioxus-compose the client links, so an app built from it
/// draws as Ember's own screens do.
#[test]
fn fr_l41_1_pins_the_clients_dioxus_compose() {
    let client = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../ember-client/Cargo.toml")).unwrap();
    let line = client.lines().find(|l| l.starts_with("dioxus-compose = ")).unwrap();
    assert!(line.contains(DIOXUS_COMPOSE_GIT), "{line}");
    assert!(line.contains(DIOXUS_COMPOSE_REV), "{line}");
}

/// FR-L41.1 (2): the project carries its lock file, at the same dioxus-compose and with crate
/// versions ember-client is built with, so a build fetches nothing newer.
#[test]
fn fr_l41_1_the_project_locks_the_crates_the_client_uses() {
    let crates = |lock: &str| -> std::collections::BTreeSet<(String, String)> {
        let value = |l: &str, key: &str| l.strip_prefix(key).map(|v| v.trim_matches('"').to_string());
        let lines: Vec<&str> = lock.lines().collect();
        lines.windows(2).filter_map(|w| Some((value(w[0], "name = ")?, value(w[1], "version = ")?))).collect()
    };
    let options = Options { package: "sales-board".into(), ..Options::default() };
    let t = translate_tar(&static_tar(), &options).unwrap();
    let lock = text(&t, "Cargo.lock");
    assert!(lock.contains(&format!("git+{DIOXUS_COMPOSE_GIT}?rev={DIOXUS_COMPOSE_REV}#{DIOXUS_COMPOSE_REV}")), "another dioxus-compose");
    let client = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../ember-client/Cargo.lock")).unwrap();
    let client = crates(&client);
    let other: Vec<_> = crates(&lock).into_iter().filter(|c| !client.contains(c)).collect();
    assert_eq!(other, [("sales-board".to_string(), "0.1.0".to_string())]);
}

/// (4): a captured page's references resolve against the page the window was at, and nothing a
/// person typed is carried. An uncaptured page keeps the values its author wrote.
#[test]
fn fr_l41_1_a_captured_page_carries_nothing_typed() {
    let html = r#"<body><p>Form</p><img src="logo.png">
<input value="typed-text"><input type="PASSWORD" value="typed-password"><input type="hidden" value="typed-hidden">
<input type="submit" value="Send"><input type="checkbox" value="weekly">
<textarea>typed-memo</textarea><div contenteditable><p>typed-note</p></div><div contenteditable="false">Kept</div></body>"#;
    let logo = png(2, 3);
    let files = tar_of(&[("sub/page.html", html.as_bytes()), ("sub/logo.png", &logo)]);
    let captured = Some(Captured { base: "sub/page.html".into(), html: html.into() });
    let t = translate_tar(&files, &Options { captured, ..Options::default() }).unwrap();
    let main = text(&t, "src/main.rs");
    assert!(!main.contains("typed-"), "{main}");
    for kept in ["\"Send\"", "\"weekly\"", "Kept"] {
        assert!(main.contains(kept), "{kept} not in {main}");
    }
    assert_eq!((t.contents.text.as_str(), t.contents.images), ("Form\nKept", 1));
    assert!(t.report.item(Kind::MissingUrl).is_none(), "{}", t.report.to_json());

    let written = translate_tar(&files, &Options { entry: Some("sub/page.html".into()), ..Options::default() }).unwrap();
    assert!(text(&written, "src/main.rs").contains("typed-text"));
    let out = Some(Captured { base: "../x.html".into(), html: html.into() });
    assert!(matches!(translate_tar(&files, &Options { captured: out, ..Options::default() }), Err(Error::UnsafePath(_))));
}

/// (5): what a shadow root draws is not in the app, and the report says so.
#[test]
fn fr_l41_1_a_shadow_root_is_reported() {
    let page = r#"<body><p>Kept</p><div><template shadowrootmode="open"><p>inside</p></template></div><template><p>inert</p></template></body>"#;
    let t = translate_tar(&tar_of(&[("index.html", page.as_bytes())]), &Options::default()).unwrap();
    assert_eq!(t.report.item(Kind::DroppedElement).unwrap().first, ["shadow root of <div>"]);
    assert_eq!((t.report.verdict, t.contents.text.as_str()), (Verdict::Partial, "Kept"));
}

#[test]
fn fr_l41_1_refuses_an_empty_body() {
    let page = "<html><head><title>x</title></head><body>  <script>render()</script>\n</body></html>";
    let err = translate_tar(&tar_of(&[("index.html", page.as_bytes())]), &Options::default()).unwrap_err();
    assert!(matches!(err, Error::EmptyBody), "{err}");
}

#[test]
fn fr_l41_1_refuses_a_bad_snapshot() {
    // No entry page.
    let err = translate_tar(&tar_of(&[("page.html", b"<p>x</p>")]), &Options::default()).unwrap_err();
    assert!(matches!(err, Error::NoEntry(ref e) if e == "index.html"), "{err}");
    // A named entry is used.
    let options = Options { entry: Some("page.html".into()), ..Options::default() };
    assert!(translate_tar(&tar_of(&[("page.html", b"<p>x</p>")]), &options).is_ok());
    // A path that leaves the snapshot.
    let mut header = tar::Header::new_gnu();
    let data = b"<p>x</p>";
    header.set_size(data.len() as u64);
    header.set_entry_type(tar::EntryType::Regular);
    {
        let name = b"../evil.html";
        let gnu = header.as_gnu_mut().unwrap();
        gnu.name[..name.len()].copy_from_slice(name);
    }
    header.set_cksum();
    let mut builder = tar::Builder::new(Vec::new());
    builder.append(&header, &data[..]).unwrap();
    let err = Snapshot::from_tar(&builder.into_inner().unwrap()).unwrap_err();
    assert!(matches!(err, Error::UnsafePath(_)), "{err}");
    // A package name cargo would refuse.
    let options = Options { package: "Bad Name".into(), ..Options::default() };
    let err = translate_tar(&static_tar(), &options).unwrap_err();
    assert!(matches!(err, Error::PackageName(_)), "{err}");
    // Not a tar.
    assert!(Snapshot::from_tar(&[b'x'; 1024]).is_err());
}

#[test]
fn fr_l41_1_css_urls_and_imports_resolve_inside_the_snapshot() {
    let page = r#"<html><head><link rel="stylesheet" href="css/a.css"></head><body><div class="x">x</div></body></html>"#;
    let a = "@import url(\"parts/b.css\") screen;\n@import \"https://fonts.example.com/f.css\";\n.x { background-image: url('../img/p.png'); }\n";
    let b = ".y { background: url(data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB) }\n@font-face { font-family: Brand; src: url(../../fonts/brand.woff2); }\n";
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("index.html", page.as_bytes().to_vec()),
        ("css/a.css", a.as_bytes().to_vec()),
        ("css/parts/b.css", b.as_bytes().to_vec()),
        ("img/p.png", png(4, 4)),
        ("fonts/brand.woff2", b"wOF2".to_vec()),
    ];
    let snapshot = Snapshot::from_files(files.into_iter().map(|(p, b)| (p.to_string(), b)).collect::<BTreeMap<_, _>>()).unwrap();
    let t = translate(&snapshot, &Options::default()).unwrap();
    let css = styles(&t);
    // The local import is carried in place under its media, the external one is reported.
    let imported = css.find(".y").unwrap();
    let own = css.find(".x").unwrap();
    assert!(imported < own, "{css}");
    assert!(css.contains("@media screen {"), "{css}");
    assert!(!css.contains("@import"), "{css}");
    assert!(css.contains("url(\"img/p.png\")"), "{css}");
    assert!(t.files.contains_key("assets/img/p.png"));
    // The data: image became an asset of its own.
    let inline: Vec<&String> = t.files.keys().filter(|p| p.starts_with("assets/ember-inline/data-")).collect();
    assert_eq!(inline.len(), 1, "{:?}", t.files.keys());
    // Web fonts are reported, not bundled.
    assert!(!t.files.keys().any(|p| p.ends_with(".woff2")));
    let r = &t.report;
    assert!(r.item(Kind::MissingUrl).unwrap().first.iter().any(|f| f.contains("fonts.example.com")), "{}", r.to_json());
    assert!(r.item(Kind::UnsupportedCss).unwrap().first.iter().any(|f| f.contains("@font-face") && f.contains("Brand")), "{}", r.to_json());
}
