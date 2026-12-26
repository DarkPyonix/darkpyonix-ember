//! SPEC FR-W6 (3), FR-L31.14b (3) (#1489): the server sends a computer the VSIX files its editor
//! settings name before the settings, only those the node lacks, each on its own. The node is a
//! fake `WorkHandler` that records what it was sent; the node's own side is tested in ember-node
//! (`fr_w7a_node_editor_settings.rs`), and both together in `composed/fr_w7_editor_settings.rs`.

use std::sync::{Arc, Mutex};

use ember_network::editor_config::{BundledVsix, EditorExtension, NodeEditorSettings, THEME_EXTENSION};
use ember_network::work::client::WorkClient;
use ember_network::work::{
    editor_settings as wire_settings, input, output, refused, work, Done, EditorApplyField, EditorApplyResult, EditorVsixMissing,
    Inputs, Output, Outputs, RefusalCode, Work, WorkHandler,
};
use ember_server::computers::{default_connector, Computers, LocalComputer, Registry, LOCAL};
use ember_server::editor_settings::{self as es, EditorSettingsService};
use ember_server::store::Store;
use ember_server::vscode_extensions as vx;
use futures::future::BoxFuture;

#[derive(Default)]
struct Seen {
    /// Each kind of work, in order.
    kinds: Vec<&'static str>,
    kept: Vec<BundledVsix>,
    settings: Vec<NodeEditorSettings>,
}

#[derive(Clone, Default)]
struct FakeNode {
    seen: Arc<Mutex<Seen>>,
    /// A node from before `EditorVsixMissing`.
    old: bool,
    /// The hash of a file it cannot keep.
    refuses: Option<String>,
}

impl WorkHandler for FakeNode {
    fn handle(&self, work: Work, mut inputs: Inputs, mut outputs: Outputs) -> BoxFuture<'static, ()> {
        let node = self.clone();
        Box::pin(async move {
            let out = |kind| Output { kind: Some(kind) };
            let answer = match work.kind {
                Some(work::Kind::EditorVsixMissing(asked)) if !node.old => {
                    let mut seen = node.seen.lock().unwrap();
                    seen.kinds.push("missing");
                    let sha256s = asked.sha256s.into_iter().filter(|s| seen.kept.iter().all(|v| v.sha256 != *s)).collect();
                    out(output::Kind::EditorVsixMissing(EditorVsixMissing { sha256s }))
                }
                Some(work::Kind::OseVsixPut(put)) => {
                    assert!(put.keep, "a file for the settings is kept");
                    let mut data = Vec::new();
                    while (data.len() as u64) < put.size {
                        match inputs.recv().await {
                            Some(Ok(i)) => match i.kind {
                                Some(input::Kind::FileChunk(c)) => data.extend_from_slice(&c.data),
                                other => panic!("not a file chunk: {other:?}"),
                            },
                            other => panic!("the bytes ended early: {other:?}"),
                        }
                    }
                    let mut seen = node.seen.lock().unwrap();
                    seen.kinds.push("put");
                    if node.refuses.as_ref() == Some(&put.sha256) {
                        refused(RefusalCode::Internal, "disk full")
                    } else {
                        let v = BundledVsix { id: "file".into(), sha256: put.sha256, data };
                        v.verify().unwrap();
                        seen.kept.push(v);
                        out(output::Kind::Done(Done {}))
                    }
                }
                Some(work::Kind::EditorSettingsPut(record)) => {
                    let mut seen = node.seen.lock().unwrap();
                    seen.kinds.push("settings");
                    seen.settings.push(wire_settings::decode_settings(record).unwrap());
                    let ok = || Some(EditorApplyField { applied: true, ..Default::default() });
                    out(output::Kind::EditorApplyResult(EditorApplyResult {
                        applied_at: 1,
                        editor_server: ok(),
                        extensions: ok(),
                        theme: ok(),
                        settings: ok(),
                    }))
                }
                _ => refused(RefusalCode::UnknownKind, "this node does not know that kind of work"),
            };
            let _ = outputs.send(&answer).await;
        })
    }
}

struct Local(FakeNode);

impl LocalComputer for Local {
    fn work(&self) -> WorkClient {
        WorkClient::in_process(Arc::new(self.0.clone()))
    }

    fn allow_folder(&self, _folder: &std::path::Path) -> bool {
        true
    }
}

fn service(store: &Arc<Store>, node: &FakeNode) -> EditorSettingsService {
    let computers = Computers::new(Registry::new(store.clone()), default_connector());
    let node = node.clone();
    computers.set_local_start(Arc::new(move |_calls| Ok(Arc::new(Local(node.clone())) as Arc<dyn LocalComputer>)));
    EditorSettingsService::new(store.clone(), computers)
}

/// The user's VS Code list, the CI index and the GitHub downloads for `files`.
struct Github(Vec<(String, Vec<u8>)>);

#[async_trait::async_trait]
impl vx::ListSource for Github {
    async fn read(&self, _computer: &str) -> anyhow::Result<Vec<vx::InstalledExtension>> {
        Ok(self.0.iter().map(|(id, _)| vx::InstalledExtension { id: id.clone(), version: "1.0.0".into() }).collect())
    }
}

#[async_trait::async_trait]
impl vx::Lookup for Github {
    async fn open_vsx(&self, _id: &str) -> anyhow::Result<Option<String>> {
        Ok(None)
    }

    async fn index(&self) -> anyhow::Result<vx::ExtensionIndex> {
        let extensions = self.0.iter().map(|(id, _)| vx::IndexEntry {
            id: id.clone(),
            repo: format!("acme/{id}"),
            version: "1.0.0".into(),
            vsix_url: id.clone(),
            license: "MIT".into(),
        });
        Ok(vx::ExtensionIndex { extensions: extensions.collect(), ..Default::default() })
    }

    async fn download(&self, url: &str) -> anyhow::Result<Vec<u8>> {
        Ok(self.0.iter().find(|(id, _)| id == url).expect("a listed file").1.clone())
    }
}

/// A server whose owner confirmed `files` as GitHub extensions at 1.0.0, and their hashes.
struct Db {
    store: Arc<Store>,
    hashes: Vec<String>,
    path: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

async fn store_with(files: &[(&str, Vec<u8>)]) -> Db {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ember.db");
    let store = Arc::new(Store::open(&path).unwrap());
    let github = Arc::new(Github(files.iter().map(|(id, data)| (id.to_string(), data.clone())).collect()));
    let extensions = vx::VscodeExtensions::new(store.clone(), github.clone(), github);
    extensions.refresh().await.unwrap();
    for (id, _) in files {
        extensions.confirm(id, "owner").await.unwrap();
    }
    let mut record = es::load(&store).unwrap();
    for (id, _) in files {
        record.extensions.push(EditorExtension { id: id.to_string(), version: Some("1.0.0".into()), vsix: None });
    }
    es::save(&store, &record).unwrap();
    let hashes = files.iter().map(|(id, data)| BundledVsix::from_bytes(*id, data.clone()).sha256).collect();
    Db { store, hashes, path, _dir: dir }
}

/// The files go first, whole and by hash, also over one work frame; the settings then name them. A
/// second apply sends no file again.
#[tokio::test]
async fn fr_w6_files_go_before_the_settings_and_only_once() {
    let big = vec![9u8; 2 * 1024 * 1024 + 3];
    let db = store_with(&[("acme.big", big.clone()), ("acme.small", b"small".to_vec())]).await;
    let hashes = &db.hashes;
    let node = FakeNode::default();
    let service = service(&db.store, &node);
    assert!(service.apply_to(LOCAL).await.all_applied());
    {
        let seen = node.seen.lock().unwrap();
        assert_eq!(seen.kinds, ["missing", "put", "put", "put", "settings"]);
        assert!(seen.kept.iter().any(|v| v.sha256 == hashes[0] && v.data == big));
        let named: Vec<_> = seen.settings[0].extensions.iter().map(|x| (x.id.clone(), x.vsix.clone())).collect();
        assert_eq!(
            named,
            [
                (THEME_EXTENSION.to_string(), Some(es::theme_vsix().sha256)),
                ("acme.big".into(), Some(hashes[0].clone())),
                ("acme.small".into(), Some(hashes[1].clone())),
            ]
        );
    }
    node.seen.lock().unwrap().kinds.clear();
    assert!(service.apply_to(LOCAL).await.all_applied());
    assert_eq!(node.seen.lock().unwrap().kinds, ["missing", "settings"]);
}

/// One file the node cannot keep, and one the server no longer has: the other files and the
/// settings still go, the theme and settings fields are applied, and the extensions field names
/// both extensions with their reasons.
#[tokio::test]
async fn fr_w6_a_file_that_cannot_be_sent_does_not_stop_the_settings() {
    let db =
        store_with(&[("acme.refused", b"one".to_vec()), ("acme.lost", b"two".to_vec()), ("acme.fine", b"three".to_vec())]).await;
    let hashes = &db.hashes;
    let lost = rusqlite::Connection::open(&db.path).unwrap();
    assert_eq!(lost.execute("DELETE FROM vscode_extension_vsix WHERE sha256 = ?1", [&hashes[1]]).unwrap(), 1);
    let node = FakeNode { refuses: Some(hashes[0].clone()), ..Default::default() };
    let report = service(&db.store, &node).apply_to(LOCAL).await;
    let f = &report.fields;
    assert!(f.editor_server.applied && f.theme.applied && f.settings.applied, "{report:?}");
    assert!(!f.extensions.applied && !f.extensions.pending, "{report:?}");
    let reason = f.extensions.reason.as_deref().unwrap();
    assert!(reason.contains("acme.refused") && reason.contains("disk full"), "{reason}");
    assert!(reason.contains("acme.lost") && reason.contains("메인 서버에 파일이 없습니다"), "{reason}");
    assert!(!reason.contains("acme.fine"), "{reason}");
    let seen = node.seen.lock().unwrap();
    assert!(seen.kept.iter().any(|v| v.sha256 == hashes[2]));
    // Still named by its hash: without it the node would install the id from Open VSX.
    let lost = seen.settings[0].extensions.iter().find(|x| x.id == "acme.lost").unwrap();
    assert_eq!(lost.vsix.as_ref(), Some(&hashes[1]));
}

/// A node from before `EditorVsixMissing` gets neither files nor settings, and every field says to
/// update it.
#[tokio::test]
async fn fr_w6_an_old_node_is_told_to_update() {
    let db = store_with(&[]).await;
    let node = FakeNode { old: true, ..Default::default() };
    let report = service(&db.store, &node).apply_to(LOCAL).await;
    let f = &report.fields;
    for field in [&f.editor_server, &f.extensions, &f.theme, &f.settings] {
        assert!(!field.applied && field.reason.as_deref().unwrap().contains("ember-node를 업데이트"), "{report:?}");
    }
    assert!(node.seen.lock().unwrap().kinds.is_empty());
}
