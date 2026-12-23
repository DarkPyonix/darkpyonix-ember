//! FR-L31.14a (#1483): the market list of the Ember 에디터 extensions panel. The Microsoft
//! Marketplace check, the address rule, the test request made when a market is added, and the
//! stored list. No real gallery is contacted: a fake probe answers what the test sets.

use std::sync::{Arc, Mutex};

use ember_server::api::ide_markets::{
    marketplace_host, market_url, probe_verdict, Market, Markets, Probe, Refusal, Resolve, OPEN_VSX_ID,
};
use ember_server::store::Store;

struct FakeProbe {
    answer: (u16, Option<String>, Vec<u8>),
    asked: Mutex<Vec<String>>,
}

impl FakeProbe {
    fn gallery() -> Arc<FakeProbe> {
        FakeProbe::answering(200, None, br#"{"offset":0,"totalSize":0,"extensions":[]}"#)
    }

    fn answering(status: u16, location: Option<&str>, body: &[u8]) -> Arc<FakeProbe> {
        Arc::new(FakeProbe { answer: (status, location.map(str::to_string), body.to_vec()), asked: Mutex::new(Vec::new()) })
    }
}

#[async_trait::async_trait]
impl Probe for FakeProbe {
    async fn probe(&self, search_url: &str) -> anyhow::Result<(u16, Option<String>, Vec<u8>)> {
        self.asked.lock().unwrap().push(search_url.to_string());
        Ok(self.answer.clone())
    }

    async fn download(&self, url: &str) -> anyhow::Result<(u16, Option<String>, Vec<u8>)> {
        panic!("adding a market downloads nothing: {url}");
    }

    async fn query(&self, url: &str, _body: serde_json::Value) -> anyhow::Result<(u16, Option<String>, Vec<u8>)> {
        panic!("adding a market asks for no versions: {url}");
    }
}

fn markets(probe: Arc<FakeProbe>) -> (Arc<Store>, Markets) {
    let store = Arc::new(Store::open_in_memory().unwrap());
    (store.clone(), Markets::new(store, probe))
}

// ---- the Microsoft Marketplace ----

#[test]
fn fr_l31_14a_marketplace_hosts_are_detected_in_every_spelling() {
    for host in [
        "marketplace.visualstudio.com",
        "MARKETPLACE.VisualStudio.com",
        "marketplace.visualstudio.com.",
        "ms-python.gallery.vsassets.io",
        "foo.gallerycdn.vsassets.io",
        "vsassets.io",
        "a.b.vsassets.io",
        // Full-width letters that IDNA maps onto the ASCII host.
        "\u{ff4d}arketplace.visualstudio.com",
    ] {
        assert!(marketplace_host(host), "{host}");
    }
    for host in ["open-vsx.org", "visualstudio.com.example.org", "vsassets.io.example.org", "example.com"] {
        assert!(!marketplace_host(host), "{host}");
    }
}

#[test]
fn fr_l31_14a_a_market_address_is_an_https_base_and_never_the_marketplace() {
    assert_eq!(market_url("https://example.com/").unwrap(), "https://example.com");
    assert_eq!(market_url("https://Example.com/gallery/").unwrap(), "https://example.com/gallery");
    for bad in ["http://example.com", "https://user:pw@example.com", "https://example.com/?q=1", "https://example.com/#x", "ftp://example.com", "example.com", ""] {
        assert!(matches!(market_url(bad), Err(Refusal::BadAddress(_))), "{bad}");
    }
    for ms in [
        "https://marketplace.visualstudio.com/_apis/public/gallery",
        "https://MARKETPLACE.visualstudio.com./_apis/public/gallery",
        "https://ms-python.gallery.vsassets.io/",
    ] {
        assert_eq!(market_url(ms), Err(Refusal::Marketplace), "{ms}");
    }
}

#[test]
fn fr_l31_14a_the_test_request_must_answer_as_an_open_vsx_gallery() {
    assert_eq!(probe_verdict(200, None, br#"{"offset":0,"totalSize":3,"extensions":[]}"#), Ok(()));
    assert_eq!(probe_verdict(302, Some("https://marketplace.visualstudio.com/x"), b""), Err(Refusal::Marketplace));
    assert_eq!(probe_verdict(301, Some("https://cdn.gallery.vsassets.io/"), b""), Err(Refusal::Marketplace));
    assert_eq!(probe_verdict(302, Some("https://elsewhere.example/"), b""), Err(Refusal::NotGallery));
    assert_eq!(probe_verdict(200, None, b"<html>"), Err(Refusal::NotGallery));
    assert_eq!(probe_verdict(200, None, br#"{"items":[]}"#), Err(Refusal::NotGallery));
    assert_eq!(probe_verdict(500, None, b""), Err(Refusal::NotGallery));
    // The refusal names its reason for the person who typed the address.
    assert!(Refusal::Marketplace.to_string().contains("Microsoft"));
}

// ---- the stored list ----

#[tokio::test]
async fn fr_l31_14a_open_vsx_comes_first_and_an_added_market_follows() {
    let probe = FakeProbe::gallery();
    let (_store, m) = markets(probe.clone());
    let list = m.list().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, OPEN_VSX_ID);
    assert_eq!(list[0].url, "https://open-vsx.org");
    assert!(!list[0].removable);

    let added: Market = m.add("Team gallery", "https://gallery.example.com/", "owner").await.unwrap();
    assert_eq!(probe.asked.lock().unwrap().as_slice(), ["https://gallery.example.com/api/-/search?size=1"]);
    assert_eq!(added.url, "https://gallery.example.com");
    assert!(added.removable && added.id != OPEN_VSX_ID);
    let list = m.list().unwrap();
    assert_eq!(list.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["Open VSX", "Team gallery"]);
    assert_eq!(m.resolve(&added.id).unwrap(), Resolve::Url("https://gallery.example.com".into()));
    assert_eq!(m.resolve(OPEN_VSX_ID).unwrap(), Resolve::Url("https://open-vsx.org".into()));
    assert_eq!(m.resolve("nope").unwrap(), Resolve::Unknown);
}

#[tokio::test]
async fn fr_l31_14a_adding_refuses_the_marketplace_a_redirect_to_it_and_a_non_gallery() {
    let (_s, m) = markets(FakeProbe::gallery());
    assert_eq!(m.add("MS", "https://marketplace.visualstudio.com/_apis/public/gallery", "owner").await.unwrap_err(), Refusal::Marketplace);
    let (_s, m) = markets(FakeProbe::answering(302, Some("https://marketplace.visualstudio.com/"), b""));
    assert_eq!(m.add("Sneaky", "https://redirect.example.com", "owner").await.unwrap_err(), Refusal::Marketplace);
    let (_s, m) = markets(FakeProbe::answering(200, None, b"<html>"));
    assert_eq!(m.add("Web page", "https://example.com", "owner").await.unwrap_err(), Refusal::NotGallery);
    assert_eq!(m.list().unwrap().len(), 1, "nothing refused is stored");
    let (_s, m) = markets(FakeProbe::gallery());
    for name in ["", &"x".repeat(61)] {
        assert!(matches!(m.add(name, "https://example.com", "owner").await, Err(Refusal::BadName)), "{name:?}");
    }
}

#[tokio::test]
async fn fr_l31_14a_a_marketplace_entry_written_into_the_store_is_refused_when_used() {
    // Written by other means: straight into the database file, beside the server's own handle.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ember.db");
    let store = Arc::new(Store::open(&path).unwrap());
    let m = Markets::new(store, FakeProbe::gallery());
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT INTO ide_markets (id, name, url, added_by, added_at) VALUES ('m1', 'Planted', 'https://marketplace.visualstudio.com', 'x', 0)",
            [],
        )
        .unwrap();
    assert_eq!(m.resolve("m1").unwrap(), Resolve::Refused(Refusal::Marketplace));
}

#[tokio::test]
async fn fr_l31_14a_open_vsx_cannot_be_removed_and_a_user_market_can() {
    let (_s, m) = markets(FakeProbe::gallery());
    assert!(m.remove(OPEN_VSX_ID).is_err());
    let added = m.add("Team", "https://gallery.example.com", "owner").await.unwrap();
    assert!(m.remove(&added.id).unwrap());
    assert!(!m.remove(&added.id).unwrap(), "a second remove finds nothing");
    assert_eq!(m.list().unwrap().len(), 1);
}
