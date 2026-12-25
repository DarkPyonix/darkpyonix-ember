//! A webview host with no webview for the tests (FR-E8, #1386): it records the calls it receives
//! and lets a test play the page. It lives here, not in the product.
#![allow(dead_code)]

use std::collections::HashMap;

use ember_client::editor::webview::host::{FindOptions, HostEvent, HostSink, HostWebview, WebviewHost};
use ember_client::editor::webview::resource::{ResourceBase, ResourceResponse};
use ember_client::editor_conn::webview::{WebviewHandle, WebviewMessage};

/// One call the [`FakeHost`] received.
#[derive(Debug, Clone, PartialEq)]
pub enum HostCall {
    Create(HostWebview),
    SetHtml { handle: WebviewHandle, html: String, init_script: String },
    Post { handle: WebviewHandle, message: WebviewMessage },
    SetVisible { handle: WebviewHandle, visible: bool },
    SetCssVars { handle: WebviewHandle, vars: Vec<(String, String)> },
    Focus { handle: WebviewHandle },
    Dispose { handle: WebviewHandle },
    AnswerResource { handle: WebviewHandle, request: u64, response: ResourceResponse },
    Find { handle: WebviewHandle, query: String, options: FindOptions },
    FindNext { handle: WebviewHandle },
    FindPrev { handle: WebviewHandle },
    FindStop { handle: WebviewHandle },
    OpenDevtools { handle: WebviewHandle },
}

/// A page of the [`FakeHost`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FakePage {
    pub origin: String,
    pub html: Option<String>,
    pub init_script: String,
    pub visible: bool,
    pub css_vars: Vec<(String, String)>,
    /// Messages delivered to the page, in order.
    pub received: Vec<WebviewMessage>,
}

/// A host with no webview: it records calls and lets a test play the page.
pub struct FakeHost {
    pub calls: Vec<HostCall>,
    pub pages: HashMap<WebviewHandle, FakePage>,
    /// The resource form it reports (custom scheme like WKWebView, or https like WebView2).
    pub base: ResourceBase,
    sink: Option<HostSink>,
    next_origin: u64,
}

impl Default for FakeHost {
    fn default() -> Self {
        Self::custom_scheme()
    }
}

impl FakeHost {
    /// Like the macOS and Linux hosts: `vscode-webview://...` origins, `vscode-resource://` resources.
    pub fn custom_scheme() -> Self {
        Self { calls: Vec::new(), pages: HashMap::new(), base: ResourceBase::custom_scheme(), sink: None, next_origin: 0 }
    }

    /// Like the Windows and Android hosts: `https://` origins and resources.
    pub fn https() -> Self {
        Self { base: ResourceBase::code_oss(), ..Self::custom_scheme() }
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Play a page callback.
    pub fn emit(&mut self, event: HostEvent) {
        if let Some(sink) = self.sink.as_mut() {
            sink(event);
        }
    }

    pub fn page(&self, handle: &str) -> Option<&FakePage> {
        self.pages.get(handle)
    }
}

impl WebviewHost for FakeHost {
    fn set_sink(&mut self, sink: HostSink) {
        self.sink = Some(sink);
    }

    fn origin(&mut self, _handle: &str) -> String {
        self.next_origin += 1;
        match self.base {
            ResourceBase::Scheme { .. } => format!("vscode-webview://fake-{}", self.next_origin),
            ResourceBase::Https { .. } => format!("https://fake-{}.vscode-webview.net", self.next_origin),
        }
    }

    fn resource_base(&self, _handle: &str) -> ResourceBase {
        self.base.clone()
    }

    fn create(&mut self, webview: HostWebview) {
        self.pages.insert(
            webview.handle.clone(),
            FakePage {
                origin: webview.origin.clone(),
                html: webview.html.clone(),
                init_script: webview.init_script.clone(),
                visible: webview.visible,
                css_vars: webview.css_vars.clone(),
                received: Vec::new(),
            },
        );
        self.calls.push(HostCall::Create(webview));
    }

    fn set_html(&mut self, handle: &str, html: &str, init_script: &str) {
        if let Some(p) = self.pages.get_mut(handle) {
            p.html = Some(html.to_owned());
            p.init_script = init_script.to_owned();
        }
        self.calls.push(HostCall::SetHtml { handle: handle.to_owned(), html: html.to_owned(), init_script: init_script.to_owned() });
    }

    fn post(&mut self, handle: &str, message: &WebviewMessage) {
        if let Some(p) = self.pages.get_mut(handle) {
            p.received.push(message.clone());
        }
        self.calls.push(HostCall::Post { handle: handle.to_owned(), message: message.clone() });
    }

    fn set_visible(&mut self, handle: &str, visible: bool) {
        if let Some(p) = self.pages.get_mut(handle) {
            p.visible = visible;
        }
        self.calls.push(HostCall::SetVisible { handle: handle.to_owned(), visible });
    }

    fn set_css_vars(&mut self, handle: &str, vars: &[(String, String)], _update_script: &str) {
        if let Some(p) = self.pages.get_mut(handle) {
            p.css_vars = vars.to_vec();
        }
        self.calls.push(HostCall::SetCssVars { handle: handle.to_owned(), vars: vars.to_vec() });
    }

    fn focus(&mut self, handle: &str) {
        self.calls.push(HostCall::Focus { handle: handle.to_owned() });
    }

    fn dispose(&mut self, handle: &str) {
        self.pages.remove(handle);
        self.calls.push(HostCall::Dispose { handle: handle.to_owned() });
    }

    fn answer_resource(&mut self, handle: &str, request: u64, response: &ResourceResponse) {
        self.calls.push(HostCall::AnswerResource { handle: handle.to_owned(), request, response: response.clone() });
    }

    fn find(&mut self, handle: &str, query: &str, options: FindOptions) {
        self.calls.push(HostCall::Find { handle: handle.to_owned(), query: query.to_owned(), options });
    }

    fn find_next(&mut self, handle: &str) {
        self.calls.push(HostCall::FindNext { handle: handle.to_owned() });
    }

    fn find_prev(&mut self, handle: &str) {
        self.calls.push(HostCall::FindPrev { handle: handle.to_owned() });
    }

    fn find_stop(&mut self, handle: &str) {
        self.calls.push(HostCall::FindStop { handle: handle.to_owned() });
    }

    fn open_devtools(&mut self, handle: &str) {
        self.calls.push(HostCall::OpenDevtools { handle: handle.to_owned() });
    }
}
