//! SPEC FR-W5a (#80): a computer's VS Code on a phone, as this process serves it to the web screen.
//! The relay is an in-memory WebSocket, and a plain HTTP client plays the web view.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ember_client::app::ide::{IdeRelay, VsCodeWindowArgs};
use ember_client::app::phone_screen::{editor_ports, EditorPage, Page, PhoneScreen, Shown};
use ember_client::app::window_port::PORTS;
use ember_client::gateway::{cookie_name, Dial, DialFuture, RelaySocket};
use ember_client::web_window::local::LocalPage;
use ember_client::web_window::page::Source;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::WebSocketStream;

/// The computer's ends of the streams the page opened.
#[derive(Clone, Default)]
struct Relay(Arc<Mutex<Vec<DuplexStream>>>);

impl Relay {
    fn streams(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

impl Dial for Relay {
    fn dial(&self) -> DialFuture {
        let ends = self.0.clone();
        Box::pin(async move {
            let (phone, computer) = tokio::io::duplex(64 * 1024);
            ends.lock().unwrap().push(computer);
            Ok(Box::new(WebSocketStream::from_raw_socket(phone, Role::Client, None).await) as Box<dyn RelaySocket>)
        })
    }
}

fn launch(folder: &str) -> IdeRelay {
    IdeRelay {
        relay: "/api/computers/mac/ide/relay/l1".into(),
        path: "/ide/ose/".into(),
        ticket: "tkt-0123456789abcdef".into(),
        folder: folder.into(),
        server_url: String::new(),
        computer: "mac".into(),
        project: "ember".into(),
    }
}

fn args(folder: &str) -> VsCodeWindowArgs {
    VsCodeWindowArgs::of_relay(launch(folder), "https://ember.example".into()).unwrap()
}

fn scratch() -> tempfile::TempDir {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(root).unwrap()
}

async fn open(dir: &Path, folder: &str, relay: &Relay) -> EditorPage {
    EditorPage::open(relay.clone(), &args(folder), &dir.join("open-windows.json"), &dir.join("apps"), Duration::ZERO).await.unwrap()
}

/// The answer to the page's first address, which is not followed.
async fn first(page: &Page) -> reqwest::Response {
    let view = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    view.get(page.url()).send().await.unwrap()
}

fn clears(answer: &reqwest::Response) -> bool {
    answer.headers().get("clear-site-data").is_some_and(|v| v == "\"storage\"")
}

/// SPEC FR-W5a (2), FR-W5b: the first address names the folder and carries the manager's ticket,
/// and without the token of this opening nothing reaches the computer.
#[tokio::test]
async fn fr_w5a_the_first_address_opens_the_folder_on_the_computer() {
    let (dir, relay) = (scratch(), Relay::default());
    let page = Page::Editor(open(dir.path(), "/w/my app", &relay).await);
    let answer = first(&page).await;
    assert_eq!(answer.status(), 302);
    assert_eq!(answer.headers()["location"], "/ide/ose/?folder=%2Fw%2Fmy%20app&dpx-ticket=tkt-0123456789abcdef");
    assert!(answer.headers()["set-cookie"].to_str().unwrap().starts_with(&format!("{}=", cookie_name(page.port()))));

    let bare = reqwest::Client::builder().no_proxy().build().unwrap();
    assert_eq!(bare.get(format!("http://127.0.0.1:{}/ide/ose/", page.port())).send().await.unwrap().status(), 403);
    assert_eq!(relay.streams(), 0);
}

/// SPEC FR-W5a (4): the text that was not saved is in the storage of the page's port.
#[tokio::test]
async fn fr_w5a_a_window_comes_back_on_its_port_with_its_storage() {
    let (dir, relay) = (scratch(), Relay::default());
    let page = Page::Editor(open(dir.path(), "/w/a", &relay).await);
    let port = page.port();
    assert!(PORTS.contains(&port), "{port}");
    assert!(clears(&first(&page).await), "another page may have had the port");
    assert!(!clears(&first(&page).await), "a view made again finds what the page kept");
    page.close().await;

    let page = Page::Editor(open(dir.path(), "/w/a", &relay).await);
    assert_eq!(page.port(), port);
    assert!(!clears(&first(&page).await));
    let other = open(dir.path(), "/w/b", &relay).await;
    assert!(other.on_own_port());
    let other = Page::Editor(other);
    assert_ne!(other.port(), port);
    page.close().await;
    other.close().await;
    assert_eq!(editor_ports(&dir.path().join("open-windows.json")).len(), 2);

    // Another program has it: the page opens elsewhere this once, and then on its own port again.
    let held = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    let moved = open(dir.path(), "/w/a", &relay).await;
    assert!(!moved.on_own_port());
    let moved = Page::Editor(moved);
    assert_ne!(moved.port(), port);
    assert!(clears(&first(&moved).await));
    moved.close().await;
    drop(held);
    let page = Page::Editor(open(dir.path(), "/w/a", &relay).await);
    assert_eq!(page.port(), port);
    assert!(!clears(&first(&page).await));
}

/// SPEC FR-W5a (3): one page is open at a time, and its port and streams end with it.
#[tokio::test]
async fn fr_w5a_the_web_screen_holds_one_page() {
    let (dir, relay) = (scratch(), Relay::default());
    let opened = AtomicUsize::new(0);
    let editor = |folder: &'static str| {
        opened.fetch_add(1, Ordering::Relaxed);
        let (dir, relay) = (dir.path().to_path_buf(), relay.clone());
        async move { Ok(Page::Editor(open(&dir, folder, &relay).await)) }
    };
    let shown = |folder: &str| Shown::Editor(args(folder).window_key());
    let mut screen = PhoneScreen::default();
    let (url, port) = {
        let page = screen.show(shown("/w/a"), || editor("/w/a")).await.unwrap();
        (page.url(), page.port())
    };
    assert_eq!(screen.show(shown("/w/a"), || editor("/w/a")).await.unwrap().url(), url);
    assert_eq!(opened.load(Ordering::Relaxed), 1, "the open page is brought forward");

    // A joined stream, as the workbench's WebSocket is.
    let token = url.rsplit_once("egw=").unwrap().1;
    let mut tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let head = format!("GET /ide/ose/ HTTP/1.1\r\nHost: x\r\nCookie: {}={token}\r\n\r\n", cookie_name(port));
    tcp.write_all(head.as_bytes()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while relay.streams() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the page's connection reaches the computer");

    let next = screen.show(shown("/w/b"), || editor("/w/b")).await.unwrap().port();
    assert_ne!(next, port);
    let mut rest = Vec::new();
    // The end of the stream, or a reset.
    let ended = tokio::time::timeout(Duration::from_secs(10), tcp.read_to_end(&mut rest)).await;
    assert!(ended.is_ok() && rest.is_empty(), "{rest:?}");
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());

    screen.end().await;
    assert!(TcpStream::connect(("127.0.0.1", next)).await.is_err());
}

/// SPEC FR-W5a (5): a link out that the user pressed opens in the browser, as from a web screen.
#[tokio::test]
async fn fr_w5a_a_pressed_link_out_opens_in_the_browser() {
    let dir = scratch();
    let page = Page::Editor(open(dir.path(), "/w/a", &Relay::default()).await);
    assert!(page.opens_in_browser("https://example.com/docs", true));
    assert!(!page.opens_in_browser("https://example.com/docs", false));
    assert!(!page.opens_in_browser("command:workbench.action.quit", true));
    assert!(!page.opens_in_browser(&format!("http://127.0.0.1:{}/ide/ose/", page.port()), true));
}

/// SPEC FR-W5a (6): VS Code's extension pages open in frames of their own hosts. No port of the
/// phone is named, and a web screen's page has no frame from elsewhere.
#[tokio::test]
async fn fr_w5a_only_vs_code_has_frames_from_elsewhere() {
    let dir = scratch();
    let editor = Page::Editor(open(dir.path(), "/w/a", &Relay::default()).await);
    assert_eq!(editor.frame_origins(), ["https://*.vscode-cdn.net"]);
    let source = Source::Offline { root: dir.path().to_path_buf(), entry: "index.html".into() };
    let web = Page::Web(LocalPage::open(source, "w1").await.unwrap());
    assert!(web.frame_origins().is_empty());
}

/// SPEC FR-W5a (1): the phone checks a launch as the desktop's helper does.
#[test]
fn fr_w5a_a_launch_that_names_no_relay_or_folder_is_refused() {
    let refused = |relay: IdeRelay| VsCodeWindowArgs::of_relay(relay, String::new()).is_err();
    assert!(refused(IdeRelay { relay: "/api/computers/mac".into(), ..launch("/w") }));
    assert!(refused(IdeRelay { relay: "https://elsewhere.example/ide/relay/l1".into(), ..launch("/w") }));
    assert!(refused(IdeRelay { ticket: String::new(), ..launch("/w") }));
    assert!(refused(launch("w/relative")));
    assert!(!refused(launch("/w")));
    assert!(!refused(launch("C:\\w")));
}
