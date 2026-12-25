//! SPEC FR-L31.14b (3): the main server resolves the extensions of the user's VS Code once, on
//! the node the owner picks, and nodes inherit the result with no prompt and no route to GitHub.
//! The node, Open VSX and the CI index are fakes here.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ember_server::store::Store;
use ember_server::vscode_extensions::{
    ExtensionIndex, IndexEntry, InstalledExtension, ListSource, Lookup, Source, VscodeExtensions,
};

const PYLANCE: &str = "ms-python.vscode-pylance";
const BASEDPYRIGHT: &str = "detachhead.basedpyright";
const RUST: &str = "rust-lang.rust-analyzer";
const ONLY_GH: &str = "acme.release-only";
const VSIX: &[u8] = b"PK fake vsix of acme.release-only";

fn installed(id: &str, version: &str) -> InstalledExtension {
    InstalledExtension { id: id.into(), version: version.into() }
}

/// Each computer's VS Code list; a computer missing here is unreachable. Records every read.
#[derive(Default)]
struct FakeNodes {
    lists: Mutex<HashMap<String, Vec<InstalledExtension>>>,
    reads: Mutex<Vec<String>>,
}

#[async_trait]
impl ListSource for FakeNodes {
    async fn read(&self, computer: &str) -> anyhow::Result<Vec<InstalledExtension>> {
        self.reads.lock().unwrap().push(computer.into());
        self.lists.lock().unwrap().get(computer).cloned().ok_or_else(|| anyhow::anyhow!("{computer} is unreachable"))
    }
}

/// Open VSX knows rust-analyzer and basedpyright; the index has the GitHub-only extension and
/// maps Pylance to basedpyright. Records every `.vsix` download.
#[derive(Default)]
struct FakeWeb {
    downloads: Mutex<Vec<String>>,
    /// Another release of the GitHub-only extension: its version and the size of its file.
    release: Mutex<Option<(String, usize)>>,
}

#[async_trait]
impl Lookup for FakeWeb {
    async fn open_vsx(&self, id: &str) -> anyhow::Result<Option<String>> {
        Ok(match id {
            RUST => Some("0.3.2500".into()),
            BASEDPYRIGHT => Some("1.31.0".into()),
            _ => None,
        })
    }

    async fn index(&self) -> anyhow::Result<ExtensionIndex> {
        Ok(ExtensionIndex {
            extensions: vec![IndexEntry {
                id: ONLY_GH.into(),
                repo: "acme/release-only".into(),
                version: self.release.lock().unwrap().as_ref().map_or("2.1.0".into(), |(v, _)| v.clone()),
                vsix_url: "https://github.com/acme/release-only/releases/download/v2.1.0/release-only-2.1.0.vsix".into(),
                license: "MIT".into(),
            }],
            alternatives: HashMap::from([(PYLANCE.to_string(), BASEDPYRIGHT.to_string())]),
        })
    }

    async fn download(&self, url: &str) -> anyhow::Result<Vec<u8>> {
        self.downloads.lock().unwrap().push(url.into());
        Ok(self.release.lock().unwrap().as_ref().map_or(VSIX.to_vec(), |(_, size)| vec![0; *size]))
    }
}

fn setup(main_list: Vec<InstalledExtension>) -> (VscodeExtensions, Arc<FakeNodes>, Arc<FakeWeb>) {
    let nodes = Arc::new(FakeNodes::default());
    nodes.lists.lock().unwrap().insert("local".into(), main_list);
    let web = Arc::new(FakeWeb::default());
    let store = Arc::new(Store::open_in_memory().unwrap());
    (VscodeExtensions::new(store, nodes.clone(), web.clone()), nodes, web)
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// Acceptance (3): an Open VSX extension, a GitHub-release-only extension and Pylance resolve to
/// Open VSX, GitHub after one confirmation, and an alternative (basedpyright).
#[tokio::test]
async fn fr_l31_14b_resolves_open_vsx_github_after_one_confirmation_and_the_alternative() {
    let (vx, nodes, web) = setup(vec![installed(RUST, "0.3.2400"), installed(ONLY_GH, "2.0.0"), installed(PYLANCE, "2025.1.1")]);
    // The default source is the main server machine's local node.
    let state = vx.refresh().await.unwrap();
    assert_eq!(state.source_computer, "local");
    assert_eq!(*nodes.reads.lock().unwrap(), vec!["local".to_string()]);

    let by_id = |id: &str| state.entries.iter().find(|e| e.id == id).cloned().unwrap();
    let rust = by_id(RUST);
    assert_eq!(rust.source, Source::OpenVsx);
    assert_eq!(rust.version.as_deref(), Some("0.3.2500"));
    let gh = by_id(ONLY_GH);
    assert_eq!(gh.source, Source::Github);
    assert_eq!(gh.repo.as_deref(), Some("acme/release-only"));
    assert!(gh.confirmed_by.is_none(), "a GitHub release is asked once before it is used");
    let py = by_id(PYLANCE);
    assert_eq!(py.source, Source::Alternative);
    assert_eq!(py.alternative.as_deref(), Some(BASEDPYRIGHT));

    // Before the confirmation the record has rust-analyzer and basedpyright, not the GitHub one,
    // and nothing was downloaded.
    let ids: Vec<String> = vx.extensions().await.unwrap().into_iter().map(|e| e.id).collect();
    assert!(ids.contains(&RUST.to_string()) && ids.contains(&BASEDPYRIGHT.to_string()), "{ids:?}");
    assert!(!ids.contains(&ONLY_GH.to_string()) && !ids.contains(&PYLANCE.to_string()), "{ids:?}");
    assert!(web.downloads.lock().unwrap().is_empty());

    // One confirmation: the .vsix is fetched once, cached, and the entry joins with its SHA-256.
    vx.confirm(ONLY_GH, "owner").await.unwrap();
    assert_eq!(web.downloads.lock().unwrap().len(), 1);
    let ext = vx.extensions().await.unwrap().into_iter().find(|e| e.id == ONLY_GH).expect("joined after confirmation");
    assert_eq!(ext.version.as_deref(), Some("2.1.0"));
    assert_eq!(ext.vsix.as_deref(), Some(sha256_hex(VSIX).as_str()));
    let cached = vx.vsix(&sha256_hex(VSIX)).await.unwrap().expect("the main server keeps the file");
    assert_eq!(cached.data, VSIX);
    assert_eq!(cached.id, ONLY_GH);
}

/// Acceptance (3): what a node installs needs no question and no route to GitHub: a second read
/// of the resolved list downloads nothing more and asks nothing.
#[tokio::test]
async fn fr_l31_14b_a_second_node_gets_the_list_with_no_prompt_and_no_github_route() {
    let (vx, _nodes, web) = setup(vec![installed(ONLY_GH, "2.0.0")]);
    vx.refresh().await.unwrap();
    vx.confirm(ONLY_GH, "owner").await.unwrap();
    let first = vx.extensions().await.unwrap();
    let second = vx.extensions().await.unwrap();
    assert_eq!(first, second);
    assert_eq!(web.downloads.lock().unwrap().len(), 1, "nodes get the cached bytes from the main server");
    // A refresh keeps the confirmation (the same repository is followed with no new question).
    let state = vx.refresh().await.unwrap();
    let gh = state.entries.iter().find(|e| e.id == ONLY_GH).unwrap();
    assert_eq!(gh.confirmed_by.as_deref(), Some("owner"));
}

/// Leader decision 2026-12-19: the owner picks the node the list is read from.
#[tokio::test]
async fn fr_l31_14b_the_owner_picks_the_source_node() {
    let (vx, nodes, _web) = setup(vec![installed(RUST, "0.3.2400")]);
    nodes.lists.lock().unwrap().insert("laptop".into(), vec![installed(BASEDPYRIGHT, "1.30.0")]);
    let state = vx.set_source("laptop").await.unwrap();
    assert_eq!(state.source_computer, "laptop");
    let ids: Vec<&str> = state.entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, vec![BASEDPYRIGHT]);
    // The choice is kept.
    assert_eq!(vx.state().await.unwrap().source_computer, "laptop");
}

/// SPEC: a node that cannot be reached leaves the last resolution in place, with the read error.
#[tokio::test]
async fn fr_l31_14b_an_unreachable_node_keeps_the_last_resolution() {
    let (vx, nodes, _web) = setup(vec![installed(RUST, "0.3.2400")]);
    vx.refresh().await.unwrap();
    nodes.lists.lock().unwrap().remove("local");
    let state = vx.refresh().await.unwrap();
    assert_eq!(state.entries.len(), 1);
    assert!(state.read_error.as_deref().unwrap_or("").contains("unreachable"), "{:?}", state.read_error);
}

/// An id with no Open VSX release, no index entry and no alternative is VS Code only, and it
/// never joins the record.
#[tokio::test]
async fn fr_l31_14b_an_unknown_extension_is_vscode_only() {
    let (vx, _nodes, _web) = setup(vec![installed("ms-vscode.cpptools", "1.22.0")]);
    let state = vx.refresh().await.unwrap();
    assert_eq!(state.entries[0].source, Source::VscodeOnly);
    assert!(vx.extensions().await.unwrap().is_empty());
}

/// Only ids and versions leave the node: its `extensions.json` is parsed to that (shared with the
/// node, so it lives in ember-network).
#[test]
fn fr_l31_14b_extensions_json_gives_only_ids_and_versions() {
    let json = r#"[{"identifier":{"id":"rust-lang.rust-analyzer","uuid":"x"},"version":"0.3.2400",
        "location":{"$mid":1,"path":"/Users/me/.vscode/extensions/rust-lang.rust-analyzer-0.3.2400"},
        "relativeLocation":"rust-lang.rust-analyzer-0.3.2400","metadata":{"installedTimestamp":1}}]"#;
    let list = ember_network::editor_config::parse_extensions_json(json).unwrap();
    assert_eq!(list, vec![installed(RUST, "0.3.2400")]);
}

/// Leader decision 2026-12-19: an extension the owner removes from the server record stays out
/// at every later read, until the owner lifts the exclusion.
#[tokio::test]
async fn fr_l31_14b_a_removed_extension_stays_out_until_the_exclusion_is_lifted() {
    use ember_network::editor_config::EditorExtension;
    let (vx, _nodes, _web) = setup(vec![installed(RUST, "0.3.2400"), installed(PYLANCE, "2025.1.1")]);
    vx.refresh().await.unwrap();
    let before = vx.extensions().await.unwrap();
    // The owner saves the record without rust-analyzer.
    let after: Vec<EditorExtension> = before.iter().filter(|e| e.id != RUST).cloned().collect();
    vx.record_removals(&before, &after, "owner").await.unwrap();

    let st = vx.refresh().await.unwrap();
    let ex = st.excluded.iter().find(|x| x.id == RUST).expect("kept on the exclusion list");
    assert_eq!(ex.removed_by, "owner");
    let ids: Vec<String> = vx.extensions().await.unwrap().into_iter().map(|e| e.id).collect();
    assert!(!ids.contains(&RUST.to_string()), "a read does not bring it back: {ids:?}");
    assert!(ids.contains(&BASEDPYRIGHT.to_string()));

    // An extension the resolution never added is not put on the list.
    vx.record_removals(&[EditorExtension { id: "x.mine".into(), version: None, vsix: None }], &[], "owner").await.unwrap();
    assert!(!vx.state().await.unwrap().excluded.iter().any(|x| x.id == "x.mine"));

    // Lifting the exclusion brings it back.
    vx.unexclude(RUST).await.unwrap();
    let ids: Vec<String> = vx.extensions().await.unwrap().into_iter().map(|e| e.id).collect();
    assert!(ids.contains(&RUST.to_string()));
    assert!(vx.state().await.unwrap().excluded.is_empty());
}

/// FR-W6 (3) (#1489): a file over the 64 MiB a node takes is refused when the owner confirms it,
/// and a newer release that is too large leaves the confirmed one in place.
#[tokio::test]
async fn fr_l31_14b_a_file_over_the_limit_is_refused() {
    use ember_server::vscode_extensions::MAX_VSIX_BYTES;
    assert_eq!(MAX_VSIX_BYTES, 64 * 1024 * 1024);
    let (vx, _, web) = setup(vec![installed(ONLY_GH, "2.0.0")]);
    *web.release.lock().unwrap() = Some(("2.1.0".into(), MAX_VSIX_BYTES + 1));
    vx.refresh().await.unwrap();
    let error = vx.confirm(ONLY_GH, "owner").await.unwrap_err().to_string();
    assert!(error.contains(ONLY_GH) && error.contains("64MiB"), "{error}");
    let entry = vx.state().await.unwrap().entries[0].clone();
    assert!(entry.confirmed_by.is_none() && entry.sha256.is_none(), "{entry:?}");

    *web.release.lock().unwrap() = None;
    let confirmed = vx.confirm(ONLY_GH, "owner").await.unwrap().entries[0].clone();
    *web.release.lock().unwrap() = Some(("3.0.0".into(), MAX_VSIX_BYTES + 1));
    let after = vx.refresh().await.unwrap().entries[0].clone();
    assert_eq!(after, confirmed);
}
