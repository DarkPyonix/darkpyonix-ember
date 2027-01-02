//! What a phone's one web screen shows (SPEC `FR-W5a`, `FR-L41.6`, #80, #1243): the page of a web
//! screen, or a computer's VS Code.
//!
//! The toolkit's web screen runs in a process of its own and shows an address of this device, so
//! this process serves the page on a loopback port. Both pages have the same kind of port, token
//! and cookie ([`crate::gateway`]). They differ in the answers: a web screen's come from
//! [`crate::web_window::page`], and VS Code's from the computer, one relay stream for each
//! connection, because the workbench speaks WebSocket.

use std::collections::HashSet;
use std::fs::File;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use ember_platform::app_install::list_apps;

use crate::app::ide::{vscode_page_url, VsCodeWindowArgs};
use crate::app::open_windows::{hold_window_in, WindowKey, WINDOW_LOCKS_DIR};
use crate::app::window_port::{kept, kept_in, listen, listen_anywhere, Listen};
use crate::gateway::{Dial, Gateway};
use crate::web_window::local::{opens_in_browser, LocalPage};

/// The ports the VS Code pages beside the record at `record` keep.
pub fn editor_ports(record: &Path) -> HashSet<u16> {
    kept_in(&record.with_file_name(WINDOW_LOCKS_DIR))
}

/// Where VS Code puts its extension pages and its extension host for the browser: a host of its
/// own for each, which it makes up (`FR-W5a` (6)).
const EDITOR_FRAMES: &[&str] = &["https://*.vscode-cdn.net"];

/// A computer's VS Code on a loopback port of this phone. Dropping it closes the port and every
/// relay stream.
pub struct EditorPage {
    gateway: Gateway,
    url: String,
    own_port: bool,
    /// Keeps the window's port, and keeps another page off it.
    _lock: File,
}

impl EditorPage {
    /// The workbench of `args`, with a stream of `dial` for each connection. It opens on the port
    /// it had, where the web view keeps its unsaved text (`FR-P8` (3)); the port is in the
    /// window's file beside `record`. A window without one gets a port that no VS Code page and no
    /// app under `apps` keeps. While another program holds its port for longer than `wait`, it
    /// opens on any port and keeps its own for the next time.
    pub async fn open(dial: impl Dial, args: &VsCodeWindowArgs, record: &Path, apps: &Path, wait: Duration) -> io::Result<EditorPage> {
        let (record, apps, key) = (record.to_path_buf(), apps.to_path_buf(), args.window_key());
        let (lock, others) = tokio::task::spawn_blocking(move || {
            let mut others = editor_ports(&record);
            others.extend(list_apps(&apps).into_iter().filter_map(|app| app.port));
            hold_window_in(&record, &key).map(|lock| (lock, others))
        })
        .await
        .map_err(io::Error::other)??;
        let lock = lock.ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "this VS Code page is already open"))?;
        let had = kept(&lock).is_some();
        let (listener, own_port) = match listen(&lock, &others, wait).await? {
            Listen::Open(listener) => (listener, true),
            Listen::Taken(port) => {
                tracing::warn!(port, "another program holds the port of this VS Code page; it opens on another one this time");
                (listen_anywhere().await?, false)
            }
        };
        let gateway = Gateway::start_at(listener, !(had && own_port), dial)?;
        let url = vscode_page_url(gateway.addr(), gateway.token(), args);
        Ok(EditorPage { gateway, url, own_port, _lock: lock })
    }

    /// Whether the page is on its own port, so text that was not saved is there again.
    pub fn on_own_port(&self) -> bool {
        self.own_port
    }
}

/// What the web screen shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shown {
    /// A web screen of a conversation.
    Web(String),
    /// An installed app.
    App(String),
    /// A computer's VS Code.
    Editor(WindowKey),
}

/// The page this process serves for it.
pub enum Page {
    Web(LocalPage),
    Editor(EditorPage),
}

impl Page {
    fn addr(&self) -> SocketAddr {
        match self {
            Page::Web(page) => page.addr(),
            Page::Editor(page) => page.gateway.addr(),
        }
    }

    pub fn port(&self) -> u16 {
        self.addr().port()
    }

    /// The address the web screen opens first. It carries the token.
    pub fn url(&self) -> String {
        match self {
            Page::Web(page) => page.url(),
            Page::Editor(page) => page.url.clone(),
        }
    }

    /// The origins a frame inside the page may be at besides the page's own, for the toolkit's
    /// `WebScreen::allow_frame_origin`.
    pub fn frame_origins(&self) -> &'static [&'static str] {
        match self {
            Page::Web(_) => &[],
            Page::Editor(_) => EDITOR_FRAMES,
        }
    }

    /// Whether an address the web screen stopped opens in the browser.
    pub fn opens_in_browser(&self, url: &str, by_user: bool) -> bool {
        opens_in_browser(self.addr(), url, by_user)
    }

    /// Closes the port and its connections. After it, another page can have the port.
    pub async fn close(self) {
        match self {
            Page::Web(page) => page.close().await,
            Page::Editor(page) => page.gateway.close().await,
        }
    }
}

/// The page of the one web screen.
#[derive(Default)]
pub struct PhoneScreen {
    held: Option<(Shown, Page)>,
}

impl PhoneScreen {
    /// The page of `what`: the one that is open already, or the one `open` makes after the page
    /// before it is closed.
    pub async fn show<F>(&mut self, what: Shown, open: impl FnOnce() -> F) -> io::Result<&Page>
    where
        F: Future<Output = io::Result<Page>>,
    {
        let page = match self.held.take() {
            Some((shown, page)) if shown == what => page,
            before => {
                if let Some((_, page)) = before {
                    page.close().await;
                }
                open().await?
            }
        };
        Ok(&self.held.insert((what, page)).1)
    }

    /// The web screen closed, whatever closed it: its page goes with it.
    pub async fn end(&mut self) {
        if let Some((_, page)) = self.held.take() {
            page.close().await;
        }
    }
}
