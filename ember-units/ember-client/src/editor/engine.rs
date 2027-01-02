//! The session core: a synchronous state machine with no I/O.
//!
//! Everything the editor session decides is decided here, from [`Input`]s, as a list of
//! [`Effect`]s: RPC calls to the extension host (with a [`Token`] when the reply matters), RPC
//! cancellations, replies to extension-host requests, remote-filesystem reads / writes / watches,
//! and [`SessionUpdate`]s for the UI. [`crate::editor::session`] owns the sockets and executes the effects;
//! the replies come back as inputs. This split is what lets every bridge be tested without a
//! server, and keeps one ordering for all RPC traffic (effects are executed in order, so
//! `$acceptModelChanged` for version n always precedes a request made at version n).
//!
//! Time is an input too (`now` on every call, plus [`SessionCore::next_wake`]), so debounces are
//! deterministic in tests.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::editor_conn::document::DocumentMirror;
use crate::editor_conn::exthost::{self, Call, DocumentsAndEditorsDelta};
use crate::editor_conn::remote_fs::{FileChange, FileChangeType};
use crate::editor_conn::rpc::{js_error, Arg, IncomingRequest, Reply};
use crate::editor_conn::uri::UriComponents;
use serde_json::{json, Value};

use crate::editor::codelens::{CodeLenses, CommandDto};
use crate::editor::coords::{WidgetPos, WidgetRange};
use crate::editor::diagnostics::Diagnostics;
use crate::editor::document::{decode, DiskBase, OpenDocument};
use crate::editor::folding::{parse_provider_folds, DocFolds, FoldRegion};
use crate::editor::highlight::{Action as HighlightAction, HighlightJob, HighlightOutput, Highlights, Problem};
use crate::editor::hover::{HoverPopup, HoverState};
use crate::editor::ids::{DecorationIds, IdSpace};
use crate::editor::inline::{self, EndReason, Ghost, InlineDoc, ReplyOutcome, TypeThrough};
use crate::editor::languages::{LanguageInfo, LanguageRegistry};
use crate::editor::text_format::{decode_as, decode_detect, decode_reload, DocumentFormat, Encoding, EncodingMode, Eol};
use crate::editor::registry::{KindTag, ProviderKind, Registry, RegistryChange};
use crate::editor::search::{FileHits, ReplaceReport, ReplaceRequest, SearchEnd, SearchRequest, Target};
use crate::editor::semantic::{decode_semantic_tokens, overlay_semantic_runs, DocSemanticTokens};
use crate::editor::widget::{Decoration, DecorationKind, WidgetCommand, WidgetEvent};

mod actors;
mod debugging;
mod format_save;
mod language;

/// How many versions behind the document an answer of the highlighter may be and still be shown.
const MAX_SPAN_VERSION_LAG: u32 = 500;

/// Identifies an outstanding RPC call or file write of the core.
pub type Token = u64;

#[derive(Debug, Clone)]
pub struct CoreOptions {
    /// `TabWidth` for the widget and `tabSize` for the extension host's editor options.
    pub tab_width: u32,
    pub insert_spaces: bool,
    /// Quiet time after the last edit before CodeLenses are re-requested.
    pub codelens_debounce: Duration,
    /// At most this many unresolved lenses are resolved per list (FR-38 has no viewport event).
    pub codelens_resolve_cap: usize,
    /// Ask inline-completion providers while typing.
    pub inline_completions: bool,
}

impl Default for CoreOptions {
    fn default() -> Self {
        Self {
            tab_width: 4,
            insert_spaces: true,
            codelens_debounce: Duration::from_millis(250),
            codelens_resolve_cap: 100,
            inline_completions: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadPurpose {
    /// The user opened the file.
    Open,
    /// The watcher reported a change to an open file.
    Reload,
    /// An explicit reload of an open file after a work-tree discard (replaces the buffer even if dirty).
    ForceReload,
    /// `MainThreadDocuments.$tryOpenDocument` from the extension host (`workspace.openTextDocument`).
    ExtHostOpen { req: u32 },
    /// A grammar file the syntax highlighting needs (`scope` is the grammar's scope name).
    Grammar { scope: String },
    /// A file that is not open, read for replace `id` (FR-E7).
    Replace { id: u64 },
    /// A file that is not open, read for workspace edit `id` (FR-L31.13).
    WorkspaceEdit { id: u64 },
    /// The log file of output channel `id`, read after `MainThreadOutputService.$update`.
    OutputChannel { id: String },
    /// A local resource request `request` of webview `handle` (FR-E8).
    WebviewResource { handle: String, request: u64 },
    /// `.vscode/launch.json` for debug start `start`.
    LaunchJson { start: u64 },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    Open { uri: UriComponents },
    Close { uri: UriComponents },
    /// Reload an open document from disk even if its buffer has unsaved edits (e.g. after discard).
    Reload { uri: UriComponents },
    /// The editor of `uri` became the active one.
    Focus { uri: UriComponents },
    /// Show `text` (widget form) as the buffer of `uri`, opening the file first if it is not open: the
    /// window's buffer kept across a reconnect (FR-L31.6). The document is dirty unless `text` equals
    /// the file on disk; equal text changes nothing. `base` is the file text (widget form) the window's
    /// buffer was based on, when it knows it: a file that no longer holds it changed meanwhile, so a
    /// buffer with edits raises the conflict instead of silently standing in for the newer file, and a
    /// buffer without edits yields to the newer file. With no base the buffer is put back as it is.
    Restore { uri: UriComponents, text: String, base: Option<String> },
    /// An event from the `CodeEditor` node rendered with key `generation`.
    Widget { uri: UriComponents, generation: u64, event: WidgetEvent },
    /// Explicit inline-completion request at `pos` (a keyboard command).
    TriggerInline { uri: UriComponents, generation: u64, pos: WidgetPos },
    ExtHostRequest(IncomingRequest),
    RpcReply { token: Token, result: Result<Value, String> },
    FileRead { uri: UriComponents, purpose: ReadPurpose, result: Result<Vec<u8>, String> },
    FileWritten { uri: UriComponents, token: Token, result: Result<(), String> },
    /// The file no longer holds what a save expected ([`Effect::WriteFile::expect`]), so the write for
    /// `token` was not made.
    SaveStale { uri: UriComponents, token: Token },
    FilesChanged(Vec<FileChange>),
    /// The highlighting worker finished a batch of jobs.
    Highlighted(HighlightOutput),
    /// Execute a command (dispatches to extension host or workbench).
    ExecuteCommand { id: String, arguments: Vec<Value> },
    /// Search the workspace folder `folder` (FR-E7). A running search is cancelled first.
    Search { id: u64, request: SearchRequest, folder: UriComponents },
    /// Stop search `id`.
    CancelSearch { id: u64 },
    /// Replace the chosen matches (FR-E7); answered with [`SessionUpdate::ReplaceDone`].
    Replace { id: u64, request: ReplaceRequest },
    /// Change the line ending of an open document (FR-L31.7); it becomes dirty.
    SetEol { uri: UriComponents, eol: Eol },
    /// Reopen an open document in `encoding` (its unsaved edits are discarded) or save it in
    /// `encoding` (FR-L31.7).
    SetEncoding { uri: UriComponents, encoding: Encoding, mode: EncodingMode },
    /// Change the indentation options of an open document, or its leading whitespace: one choice of
    /// the status bar's indentation pick. Options belong to the document, not to the settings.
    SetIndentation { uri: UriComponents, action: crate::editor::indentation::IndentationAction },
    /// Put an open document under a language id; `None` detects it from the path again (FR-L31.7).
    SetLanguage { uri: UriComponents, language_id: Option<String> },
    /// The user's answer to the workspace trust prompt (FR-L31.18): `true` grants trust.
    DecideWorkspaceTrust { trusted: bool },
    /// The window's colour scheme changed: `true` is dark (FR-L31.43).
    SetColorTheme { dark: bool },
    /// The user closed extension message `id`: with the chosen button's handle, or `None` for
    /// `undefined` (FR-L31.16).
    AnswerMessage { id: u64, handle: Option<i64> },
    /// The window shows output channel `id`; a log channel is read again only while it is shown.
    ActiveOutputChannel { id: Option<String> },
    /// A language feature the window asks for (FR-L31.13); answered with [`SessionUpdate::Language`].
    Language(crate::editor::language::LanguageRequest),
    /// An event of an extension webview or its host (FR-E8).
    Webview(crate::editor::webview::WebviewEvent),
    /// Outcome of a `MainThreadSecretState` operation (`$getPassword`, `$setPassword`, `$deletePassword`).
    SecretState { req: u32, result: Result<crate::editor::secret_state::SecretReply, String> },
    /// A request of the debugging window; answered with [`SessionUpdate::Debug`].
    Debug(crate::editor::debugger::DebugRequest),
    /// What the problem matchers of a task found (FR-L31.42): the markers of `owner` per file,
    /// `None` removing them, as `MainThreadDiagnostics.$changeMany` gives them.
    TaskMarkers { owner: String, entries: Vec<(UriComponents, Option<Vec<crate::editor_conn::exthost::MarkerData>>)> },
    /// The values of `${taskVar:<name>}` the window's tasks captured (FR-L31.42): the named
    /// groups of the `endsPattern` that ended a background pass, the latest value of a name kept.
    TaskVariables { variables: BTreeMap<String, String> },
    /// Result of reading one persisted extension storage file (`MainThreadStorage`).
    StorageRead { shared: bool, extension_id: String, result: Result<Option<Vec<u8>>, String> },
    /// Result of moving a corrupt extension storage file aside to `*.corrupt.<millis>-<seq>`.
    StorageQuarantined { shared: bool, extension_id: String, result: Result<(), String> },
    /// Result of writing or deleting one persisted extension storage file (`MainThreadStorage`).
    StorageWritten { token: Token, result: Result<(), String> },
    /// A `shared = true` (`globalState`) update broadcast from another session on the same hub.
    SharedStorageChanged { extension_id: String, value: Option<String> },
    /// Result of reloading a `shared = true` storage file after a watcher event or hub lag.
    SharedStorageReloaded { extension_id: String, generation: u64, result: Result<Option<Vec<u8>>, String> },
    /// Resync all cached `shared = true` keys from disk (e.g. after `StorageHub` broadcast lag).
    ResyncSharedStorage,
    /// Nothing happened; run due timers.
    Tick,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Send `call`. With a token the reply comes back as [`Input::RpcReply`]; without one it is
    /// only logged on error.
    Rpc { token: Option<Token>, call: Call },
    /// RPC `Cancel` for the call started with this token (its reply is then never delivered).
    Cancel(Token),
    /// Answer extension-host request `req`.
    Respond { req: u32, result: Result<Reply, Option<Value>> },
    ReadFile { uri: UriComponents, purpose: ReadPurpose },
    /// Write `bytes`. With `expect`, the file is read first and the write is made only when it still
    /// holds that; otherwise the answer is [`Input::SaveStale`] and nothing is written. A file that
    /// is not there passes the check.
    WriteFile { uri: UriComponents, bytes: Vec<u8>, token: Token, expect: Option<DiskBase> },
    /// Read one extension storage file; answered with [`Input::StorageRead`].
    ReadStorage { uri: UriComponents, shared: bool, extension_id: String },
    /// Reload one `shared = true` storage file after a watcher event or hub lag; answered with
    /// [`Input::SharedStorageReloaded`].
    ReloadSharedStorage { uri: UriComponents, extension_id: String, generation: u64 },
    /// Move a corrupt extension storage file aside (`*.corrupt.<millis>-<seq>`); answered with
    /// [`Input::StorageQuarantined`].
    QuarantineStorage { from: UriComponents, to: UriComponents, shared: bool, extension_id: String },
    /// Atomically write (`Some`) or delete (`None`) one extension storage file; answered with [`Input::StorageWritten`].
    WriteStorage { uri: UriComponents, bytes: Option<Vec<u8>>, token: Token },
    /// Broadcast a `shared = true` (`globalState`) update to peer sessions on the same [`crate::editor::storage::StorageHub`].
    BroadcastStorage { extension_id: String, value: Option<String> },
    Watch { uri: UriComponents },
    Unwatch { uri: UriComponents },
    /// Work for the highlighting thread; its answer comes back as [`Input::Highlighted`].
    Highlight(HighlightJob),
    /// Run a `MainThreadSecretState` operation against the secret store; answered with [`Input::SecretState`].
    SecretState { req: u32, op: crate::editor::secret_state::SecretOp },
    Ui(SessionUpdate),
}

/// Whether a read failed because the file is not there (the OSE's `EntryNotFound`, the OS's `ENOENT`).
fn is_missing_file(error: &str) -> bool {
    let e = error.to_lowercase();
    e.contains("entrynotfound") || e.contains("enoent") || e.contains("not found") || e.contains("no such file")
}

/// What a [`SessionUpdate::FileNotice`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileNoticeKind {
    /// The file changed on disk but reading or decoding the new content failed, so the buffer may be behind it.
    ReloadFailed,
    /// The server refused to watch the file, so a change to it is not reported.
    WatchRefused,
    /// The server's file watcher reported an error.
    WatcherError,
    /// The widget did not apply an edit the session sent (the user edited the same place).
    EditRejected,
}

/// The generation of the next widget node, counted across every session of the process. A session
/// made after a reconnect must not hand out a number the window's widget still has as its key.
static GENERATIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn next_generation() -> u64 {
    GENERATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalChange {
    /// The file changed on disk while the buffer has unsaved edits: the UI decides (reload or
    /// keep). Clean buffers are reloaded without asking.
    ChangedWhileDirty,
    Deleted,
}

/// What the UI layer applies to the widget and around it.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionUpdate {
    /// The coloured runs of the lines in `window` (first, last inclusive) of the node with key `generation`,
    /// written against document `version`; lines outside the window carry none. Replaces the earlier list.
    Syntax { uri: UriComponents, generation: u64, version: u32, window: (u32, u32), runs: Vec<crate::editor::textmate::DocRun> },
    /// The foldable regions of the node with key `generation`, written against document `version` (FR-E6).
    Folds { uri: UriComponents, generation: u64, version: u32, folds: Vec<FoldRegion> },
    /// Render a `CodeEditor` with key `generation`, `Text = text`, `TabWidth = tab_width`.
    Opened { uri: UriComponents, generation: u64, text: String, language_id: String, tab_width: u32 },
    OpenFailed { uri: UriComponents, error: String },
    /// A widget command (`SetText` = new node with a new key; `EditCode`).
    Command { uri: UriComponents, command: WidgetCommand },
    /// The full `Decorations` prop for the node with key `generation`.
    Decorations { uri: UriComponents, generation: u64, decorations: Vec<Decoration> },
    Hover(HoverPopup),
    HoverHidden { uri: UriComponents },
    Dirty { uri: UriComponents, dirty: bool },
    Saved { uri: UriComponents },
    SaveFailed { uri: UriComponents, error: String },
    /// The workspace's `.vscode/settings.json` changed on the server, whoever wrote it (FR-L31.17).
    WorkspaceSettingsChanged,
    ExternalChange { uri: UriComponents, change: ExternalChange },
    /// Acommand neither the extension host nor Ember implements (a workbench command such as
    /// `editor.action.showReferences`); the UI may handle it or ignore it.
    RunCommand { command: CommandDto },
    /// An extension command execution failed (`$executeContributedCommand`).
    CommandFailed { id: String, error: String },
    /// The widget and the session disagree about the document (lost event, bad range). The UI
    /// should call `EditorSession::resync` (re-sends the session's text as a new generation).
    Desync { uri: UriComponents, error: String },
    Closed { uri: UriComponents },
    /// The extension-host or management connection is gone.
    ConnectionLost { reason: String },
    /// An extension asked for workspace trust (`$requestWorkspaceTrust`) while the folder is in
    /// restricted mode: the window shows the trust prompt (FR-L31.18).
    WorkspaceTrustRequested,
    /// The problems list changed: every marker of every file, errors first.
    Problems { problems: Vec<crate::editor::diagnostics::Problem> },
    /// Output channels changed (channels list, or an append/clear).
    OutputChannels { channels: Vec<crate::editor::output::OutputChannel>, active_id: Option<String> },
    /// An extension surfaced a notification message ($showMessage). The call stays open until
    /// [`Input::AnswerMessage`] names its id (FR-L31.16).
    ExtensionMessage(crate::editor::output::ExtensionMessage),
    /// Commands contributed by extensions or registered at runtime.
    Commands { commands: Vec<crate::editor::commands::ContributedCommand> },
    /// More matches of search `id` (FR-E7), in arrival order.
    SearchHits { id: u64, files: Vec<FileHits> },
    /// Search `id` ended; no hits for it follow.
    SearchDone { id: u64, end: SearchEnd },
    /// Replace `id` finished.
    ReplaceDone { id: u64, report: ReplaceReport },
    /// The line ending, encoding and language of an open document (FR-L31.7): after it opens, is
    /// reloaded, or any of the three changes.
    Format { uri: UriComponents, format: DocumentFormat },
    /// The indentation options of an open document: after it opens, or the person changes them. The
    /// widget's tab width follows `tab_size`.
    Indentation { uri: UriComponents, indentation: crate::editor::indentation::Indentation },
    /// Reopening with an encoding failed; the document is unchanged (FR-L31.7).
    FormatFailed { uri: UriComponents, error: String },
    /// `editor.formatOnSave` changed the document, and the save now writes it at widget version `version`.
    FormattedForSave { uri: UriComponents, version: u32 },
    /// Something about a file went wrong that no user action caused: the window shows it.
    FileNotice { uri: Option<UriComponents>, kind: FileNoticeKind, detail: String },
    /// Every language the extensions contribute, for the language mode picker (FR-L31.7).
    Languages { languages: Vec<LanguageInfo> },
    /// The answer to a language feature request (FR-L31.13).
    Language(crate::editor::language::LanguageUpdate),
    /// An extension webview changed (FR-E8): the window applies it to its webview host and panes.
    Webview(crate::editor::webview::WebviewUpdate),
    /// Debug sessions, call stacks, variables, console lines and breakpoints.
    Debug(crate::editor::debugger::DebugUpdate),
    /// A call to a `todo` method of the coverage ledger that returns a value got the fallback
    /// reply (FR-E9). `count` is the number of such calls to `proxy.method` in this session so
    /// far; `extension` is set only when an argument of this call names the extension.
    ProtocolGap { proxy: String, method: String, extension: Option<String>, count: u32 },
}

#[derive(Debug, Clone)]
enum Pending {
    CodeLens { doc: String, handle: i64, version: u32 },
    CodeLensResolve { doc: String, handle: i64, serial: u64, index: usize },
    Folding { doc: String, handle: i64, version: u32 },
    SemanticTokens { doc: String, handle: i64, version: u32 },
    Hover { doc: String },
    Inline { doc: String },
    /// `$activateByEvent("onCommand:<id>")` before running a command not registered yet.
    ActivateThenRun { command: CommandDto },
    Command { id: String },
    /// `$provideTextSearchResults` of search `id`.
    Search { id: u64 },
    /// `$provideFileSearchResults` answering the extension host's `$checkExists` request `req`.
    CheckExists { req: u32 },
    /// A call of the language features (FR-L31.13).
    Language(language::PendingLang),
    /// A call of the webview model (FR-E8).
    Webview(crate::editor::webview::Pending),
    /// A call of the debug session layer.
    Debug(crate::editor::debugger::Pending),
    /// `$provideEvaluatableExpression` of provider number `order` (0 = best) for debug hover
    /// `hover` (FR-L31.42).
    EvaluatableExpression { hover: u64, order: usize },
}

/// The running search: the window's id, the provider session, its call, and the open documents whose
/// unsaved text was searched instead of the disk (their provider matches are dropped).
#[derive(Debug, Clone)]
struct ActiveSearch {
    id: u64,
    session: i64,
    token: Token,
    overlaid: HashSet<String>,
}

/// One replace in progress: what to replace, the matches per file key, files left, and the report so far.
#[derive(Debug, Clone)]
struct ReplaceJob {
    request: ReplaceRequest,
    targets: HashMap<String, Vec<Target>>,
    remaining: usize,
    report: ReplaceReport,
}

/// A file write of a replace: the job, the file, the counts it carries, and for an open document its
/// extension-host version when the new text was made, and that text.
#[derive(Debug, Clone)]
struct ReplaceWrite {
    id: u64,
    key: String,
    replaced: usize,
    skipped: usize,
    open: Option<(u64, String)>,
}

/// TextMate runs of one document: the version they were made for, the line window, and the runs.
type TextmateRuns = (u32, (u32, u32), Vec<crate::editor::textmate::DocRun>);

pub struct SessionCore {
    opts: CoreOptions,
    /// The window's settings (FR-L31.17); `None` until the session has read them.
    settings: Option<crate::editor::settings::SettingsScopes>,
    languages: LanguageRegistry,
    language_ids: Vec<String>,
    docs: HashMap<String, OpenDocument>,
    opening: HashSet<String>,
    /// Buffers to restore once their file has been read ([`Input::Restore`] before the open finished).
    restores: HashMap<String, (String, Option<String>)>,
    /// Documents announced to the extension host only (for `$tryOpenDocument`): key → (uri, version).
    exthost_only: HashMap<String, (UriComponents, u64)>,
    active: Option<String>,
    registry: Registry,
    diagnostics: Diagnostics,
    /// The values of `${taskVar:<name>}` the window's tasks captured (FR-L31.42).
    task_variables: BTreeMap<String, String>,
    lenses: CodeLenses,
    highlights: Highlights,
    textmate_runs: HashMap<String, TextmateRuns>,
    folds: HashMap<String, DocFolds>,
    folding_due: HashMap<String, inline::Debouncer>,
    folding_inflight: HashMap<(String, i64), Token>,
    semantic: HashMap<String, DocSemanticTokens>,
    semantic_due: HashMap<String, inline::Debouncer>,
    semantic_inflight: HashMap<(String, i64), Token>,
    codelens_due: HashMap<String, inline::Debouncer>,
    codelens_inflight: HashMap<(String, i64), Token>,
    hover: HoverState,
    inline: HashMap<String, InlineDoc>,
    ids: DecorationIds,
    pending: HashMap<Token, Pending>,
    /// `(extension_id, key)` of each secret write or delete awaiting its outcome, by request id.
    pub(crate) secret_writes: HashMap<u32, (String, String)>,
    saves: HashMap<Token, (String, u64, Vec<u8>)>,
    /// The write in flight per document key: one at a time, so an older write cannot land after a newer one.
    saving: HashMap<String, Token>,
    /// Documents asked to save while a write was in flight: they are written again, with the text of that time.
    /// The value says whether that save formats.
    save_queued: HashMap<String, bool>,
    /// Saves that wait for the formatter (`editor.formatOnSave`).
    format_saves: HashMap<String, format_save::FormatSave>,
    /// Documents whose file changed behind a buffer with edits and where the user has not chosen yet; a
    /// save then is the user's explicit overwrite.
    conflicts: HashSet<String>,
    /// Documents being read again in a chosen encoding (FR-L31.7): key → encoding.
    reopen: HashMap<String, Encoding>,
    /// Handle of the extension host's text search provider for the workspace's scheme (FR-E7).
    search_provider: Option<i64>,
    /// Handle of the extension host's file search provider for the workspace's scheme
    /// (`MainThreadWorkspace.$checkExists`, FR-E9).
    file_search_provider: Option<i64>,
    search_session: i64,
    search: Option<ActiveSearch>,
    replaces: HashMap<u64, ReplaceJob>,
    replace_writes: HashMap<Token, ReplaceWrite>,
    lang: language::LangState,
    /// Extension webviews (FR-E8).
    webviews: crate::editor::webview::Webviews,
    /// Debug configurations, sessions and breakpoints.
    debug: crate::editor::debugger::DebugState,
    /// Debug hovers waiting for the `EvaluatableExpressionProvider`s of their document, by hover id.
    eval_asks: HashMap<u64, debugging::EvalAsk>,
    /// Persistent extension storage (`MainThreadStorage`).
    storage: crate::editor::storage::ExtensionStorage,
    next_token: Token,
    next_editor: u64,
    next_edit_request: u32,
    reply_seq: u64,
    /// Workspace trust and the trust requests waiting for the user (FR-L31.18).
    trust: crate::editor::trust::WorkspaceTrust,
    output_seq: u64,
    output_channels: Vec<crate::editor::output::OutputChannel>,
    /// The output channel the window shows, as [`Input::ActiveOutputChannel`] last said.
    active_output: Option<String>,
    /// When the shown log channel is read again (one second apart while 출력 shows one).
    log_poll: crate::editor::inline::Debouncer,
    /// Open `$showMessage` calls by Ember message id (FR-L31.16).
    pending_messages: HashMap<u64, u32>,
    next_message_id: u64,
    /// Extension-host requests no actor trait implements: (proxy, method) to how often they came.
    unimplemented: BTreeMap<(String, String), u32>,
    touched: BTreeSet<String>,
    out: Vec<Effect>,
    now: Instant,
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

impl SessionCore {
    pub fn new(languages: LanguageRegistry, opts: CoreOptions, now: Instant) -> Self {
        let language_ids = languages.ids();
        Self {
            opts,
            settings: None,
            languages,
            language_ids,
            docs: HashMap::new(),
            opening: HashSet::new(),
            restores: HashMap::new(),
            exthost_only: HashMap::new(),
            active: None,
            registry: Registry::new(),
            diagnostics: Diagnostics::new(),
            task_variables: BTreeMap::new(),
            lenses: CodeLenses::new(),
            highlights: Highlights::new(),
            textmate_runs: HashMap::new(),
            folds: HashMap::new(),
            folding_due: HashMap::new(),
            folding_inflight: HashMap::new(),
            semantic: HashMap::new(),
            semantic_due: HashMap::new(),
            semantic_inflight: HashMap::new(),
            codelens_due: HashMap::new(),
            codelens_inflight: HashMap::new(),
            hover: HoverState::new(),
            inline: HashMap::new(),
            ids: DecorationIds::new(),
            pending: HashMap::new(),
            secret_writes: HashMap::new(),
            saves: HashMap::new(),
            saving: HashMap::new(),
            save_queued: HashMap::new(),
            format_saves: HashMap::new(),
            conflicts: HashSet::new(),
            reopen: HashMap::new(),
            search_provider: None,
            file_search_provider: None,
            search_session: 0,
            search: None,
            replaces: HashMap::new(),
            replace_writes: HashMap::new(),
            lang: language::LangState::default(),
            webviews: crate::editor::webview::Webviews::new(),
            debug: crate::editor::debugger::DebugState::new(now),
            eval_asks: HashMap::new(),
            storage: crate::editor::storage::ExtensionStorage::default(),
            next_token: 0,
            next_editor: 0,
            next_edit_request: 0,
            reply_seq: 0,
            trust: crate::editor::trust::WorkspaceTrust::default(),
            output_seq: 0,
            output_channels: Vec::new(),
            active_output: None,
            log_poll: Default::default(),
            pending_messages: HashMap::new(),
            next_message_id: 0,
            unimplemented: BTreeMap::new(),
            touched: BTreeSet::new(),
            out: Vec::new(),
            now,
        }
    }

    /// Take the window's settings (FR-L31.17). `editor.tabSize` and `editor.insertSpaces` apply to
    /// documents opened from now on; an open document keeps what it was opened with.
    pub fn set_settings(&mut self, scopes: crate::editor::settings::SettingsScopes) {
        self.settings = Some(scopes);
    }

    /// Tab size and insert-spaces for a document of `language`: the settings when the session has
    /// them, the start-up options otherwise.
    fn indent_for(&self, language: &str) -> (u32, bool) {
        match &self.settings {
            Some(scopes) => {
                let resolved = crate::editor::settings::EditorSettings::resolve(scopes, Some(language));
                (resolved.tab_size, resolved.insert_spaces)
            }
            None => (self.opts.tab_width, self.opts.insert_spaces),
        }
    }

    /// Process one input at time `now`; returns the effects in the order they must be executed.
    pub fn handle(&mut self, now: Instant, input: Input) -> Vec<Effect> {
        self.now = now;
        match input {
            Input::Open { uri } => self.on_open(uri),
            Input::Close { uri } => self.on_close(&uri),
            Input::Reload { uri } => self.on_reload(uri),
            Input::Focus { uri } => self.on_focus(&uri),
            Input::Restore { uri, text, base } => self.on_restore(uri, text, base),
            Input::Widget { uri, generation, event } => self.on_widget(&uri, generation, event),
            Input::TriggerInline { uri, generation, pos } => self.on_trigger_inline(&uri, generation, pos),
            Input::ExtHostRequest(r) => self.on_exthost_request(r),
            Input::RpcReply { token, result } => self.on_rpc_reply(token, result),
            Input::FileRead { uri, purpose, result } => self.on_file_read(uri, purpose, result),
            Input::FileWritten { uri, token, result } => self.on_file_written(&uri, token, result),
            Input::SaveStale { uri, token } => self.on_save_stale(&uri, token),
            Input::FilesChanged(changes) => self.on_files_changed(changes),
            Input::Highlighted(output) => self.on_highlighted(output),
            Input::ExecuteCommand { id, arguments } => {
                self.run_command(CommandDto { id, title: String::new(), tooltip: None, arguments });
            }
            Input::Search { id, request, folder } => self.on_search(id, request, folder),
            Input::CancelSearch { id } => self.on_cancel_search(id),
            Input::Replace { id, request } => self.on_replace(id, request),
            Input::SetEol { uri, eol } => self.on_set_eol(&uri, eol),
            Input::SetEncoding { uri, encoding, mode } => self.on_set_encoding(&uri, encoding, mode),
            Input::SetIndentation { uri, action } => self.on_set_indentation(&uri, action),
            Input::SetLanguage { uri, language_id } => self.on_set_language(&uri, language_id),
            Input::DecideWorkspaceTrust { trusted } => self.on_decide_trust(trusted),
            Input::SetColorTheme { dark } => {
                self.out.push(Effect::Rpc { token: None, call: crate::editor_conn::exthost::color_theme_call(dark) });
            }
            Input::ActiveOutputChannel { id } => self.show_output_channel(id),
            Input::AnswerMessage { id, handle } => {
                if let Some(req) = self.pending_messages.remove(&id) {
                    let reply = match handle { Some(h) => Reply::Json(Value::from(h)), None => Reply::Empty };
                    self.respond(req, Ok(reply));
                }
            }
            Input::Language(request) => self.on_language(request),
            Input::Webview(event) => {
                let out = self.webviews.on_event(event);
                self.apply_webview(out);
            }
            Input::SecretState { req, result } => self.on_secret_state_result(req, result),
            Input::Debug(request) => self.on_debug_request(request),
            Input::TaskMarkers { owner, entries } => self.on_task_markers(&owner, entries),
            Input::TaskVariables { variables } => self.on_task_variables(variables),
            Input::StorageRead { shared, extension_id, result } => {
                let next = self.next_token + 1;
                let outcome = self.storage.on_read_done(self.now, shared, &extension_id, result, || next);
                for (req, reply) in outcome.replies {
                    self.respond(req, reply);
                }
                if let Some((from, to, key)) = outcome.quarantine {
                    self.out.push(Effect::QuarantineStorage {
                        from,
                        to,
                        shared: key.shared,
                        extension_id: key.extension_id,
                    });
                }
                if let Some(write) = outcome.write {
                    self.next_token = write.token;
                    self.out.push(Effect::WriteStorage { uri: write.uri, bytes: write.bytes, token: write.token });
                }
            }
            Input::StorageQuarantined { shared, extension_id, result } => {
                let next = self.next_token + 1;
                let outcome = self.storage.on_quarantine_done(shared, &extension_id, result, || next);
                for (req, reply) in outcome.replies {
                    self.respond(req, reply);
                }
                if let Some(write) = outcome.write {
                    self.next_token = write.token;
                    self.out.push(Effect::WriteStorage { uri: write.uri, bytes: write.bytes, token: write.token });
                }
            }
            Input::StorageWritten { token, result } => {
                let next = self.next_token + 1;
                if let Some(write) = self.storage.on_write_done(self.now, token, result, || next) {
                    self.next_token = write.token;
                    self.out.push(Effect::WriteStorage { uri: write.uri, bytes: write.bytes, token: write.token });
                }
            }
            Input::SharedStorageChanged { extension_id, value } => {
                self.storage.on_external_shared_change(&extension_id, value.clone());
                let raw = value.as_deref().unwrap_or("{}");
                self.rpc(crate::editor_conn::exthost::accept_storage_value(true, &extension_id, raw));
            }
            Input::SharedStorageReloaded { extension_id, generation, result } => {
                if let Some(value) = self.storage.on_shared_reload_done(&extension_id, generation, result) {
                    let raw = value.as_deref().unwrap_or("{}");
                    self.rpc(crate::editor_conn::exthost::accept_storage_value(true, &extension_id, raw));
                }
            }
            Input::ResyncSharedStorage => {
                for (uri, extension_id, generation) in self.storage.cached_shared_keys() {
                    self.out.push(Effect::ReloadSharedStorage { uri, extension_id, generation });
                }
            }
            Input::Tick => {}
        }
        self.run_timers();
        self.flush_decorations();
        std::mem::take(&mut self.out)
    }

    /// The grammars the installed extensions contribute (`contributes.grammars`); documents opened after this
    /// are highlighted when their language has one.
    pub fn set_grammar_catalog(&mut self, catalog: crate::editor::textmate::GrammarCatalog) {
        for why in catalog.skipped() {
            tracing::debug!("ember-editor: grammar skipped: {why}");
        }
        self.highlights.set_catalog(catalog);
    }

    /// When [`Input::Tick`] must be delivered next (earliest debounce, log poll, debug, or storage retry deadline).
    pub fn next_wake(&self) -> Option<Instant> {
        let a = self.inline.values().filter_map(|s| s.debounce.deadline());
        let b = self.codelens_due.values().filter_map(|d| d.deadline());
        let c = self.folding_due.values().filter_map(|d| d.deadline());
        let d = self.semantic_due.values().filter_map(|d| d.deadline());
        let e = self.log_poll.deadline();
        let f = self.storage.next_wake();
        let g = self.format_saves.values().map(|s| s.deadline());
        a.chain(b).chain(c).chain(d).chain(e).chain(f).chain(g).chain(self.debug.next_deadline()).min()
    }

    /// Whether any extension storage write, retry, or quarantine is still pending.
    pub fn has_pending_storage_writes(&self) -> bool {
        self.storage.has_pending_writes()
    }

    /// Earliest deadline for a pending storage write retry.
    pub fn storage_next_wake(&self) -> Option<Instant> {
        self.storage.next_wake()
    }

    /// Every known language with its display name (FR-L31.7).
    pub fn language_list(&self) -> Vec<LanguageInfo> {
        self.languages.languages()
    }

    /// The text the session holds for a document, as the widget should have it.
    pub fn widget_text(&self, uri: &UriComponents) -> Option<String> {
        self.docs.get(&uri.key()).map(OpenDocument::widget_text)
    }

    /// Re-send the session's text to the widget as a new generation (after a [`SessionUpdate::Desync`]).
    /// The extension host is re-announced like on a reload, so both sides agree again.
    pub fn resync(&mut self, now: Instant, uri: &UriComponents) -> Vec<Effect> {
        self.now = now;
        let key = uri.key();
        if let Some(text) = self.docs.get(&key).map(|d| d.lines().join("\n")) {
            // The buffer goes back to the widget as it is. It is not the disk's text, so what the
            // buffer was based on stays: a dirty document is still dirty afterwards.
            self.replace_doc(&key, |doc, generation| doc.restore(&text, generation));
            self.announce_buffer_state(&key);
        }
        self.flush_decorations();
        std::mem::take(&mut self.out)
    }

    // ---- small helpers ------------------------------------------------------------------------

    fn token(&mut self) -> Token {
        self.next_token += 1;
        self.next_token
    }

    fn rpc(&mut self, call: Call) {
        self.out.push(Effect::Rpc { token: None, call });
    }

    fn rpc_with(&mut self, call: Call, pending: Pending) -> Token {
        let t = self.token();
        self.pending.insert(t, pending);
        self.out.push(Effect::Rpc { token: Some(t), call });
        t
    }

    fn cancel(&mut self, tokens: Vec<Token>) {
        for t in tokens {
            self.pending.remove(&t);
            self.out.push(Effect::Cancel(t));
        }
    }

    fn ui(&mut self, u: SessionUpdate) {
        self.out.push(Effect::Ui(u));
    }

    /// The workspace folder: where `.vscode/launch.json` is read and what `${workspaceFolder}`
    /// stands for. Set once, before the first input.
    pub fn set_workspace_folder(&mut self, folder: UriComponents) {
        self.debug.set_workspace(folder);
    }

    /// The trust state the extension host was started with (FR-L31.18); set once, before the
    /// first input.
    pub fn set_workspace_trust(&mut self, trust: crate::editor::trust::WorkspaceTrust) {
        self.trust = trust;
    }

    /// Configure persistent storage roots for `MainThreadStorage`; without roots, storage stays
    /// in memory for the lifetime of this core.
    pub fn set_storage_roots(&mut self, roots: crate::editor::storage::StorageRoots) {
        self.storage.set_roots(roots);
    }

    /// Register known extension ids so global storage watch events can map filenames back to them.
    pub fn register_storage_extensions(&mut self, ids: impl IntoIterator<Item = String>) {
        for id in ids {
            self.storage.register_shared_extension(&id);
        }
    }

    /// The extension storage state of this session.
    pub fn storage(&self) -> &crate::editor::storage::ExtensionStorage {
        &self.storage
    }

    /// The extension-host requests that fell back to the default reply because no actor trait
    /// implements them: (proxy, method) to the number of calls. It decides which actor gets
    /// behaviour next.
    pub fn unimplemented_calls(&self) -> &BTreeMap<(String, String), u32> {
        &self.unimplemented
    }

    pub fn workspace_trusted(&self) -> bool {
        self.trust.is_trusted()
    }

    /// Whether any open document at or below `prefix` is dirty.
    pub fn is_any_dirty_at_or_below(&self, prefix: &str) -> bool {
        let prefix = prefix.trim_end_matches('/');
        self.docs.values().any(|doc| {
            let path = doc.uri.path.trim_end_matches('/');
            (path == prefix || path.strip_prefix(prefix).is_some_and(|r| r.starts_with('/'))) && doc.is_dirty()
        })
    }

    fn on_secret_state_result(&mut self, req: u32, result: Result<crate::editor::secret_state::SecretReply, String>) {
        use crate::editor::secret_state::SecretReply;
        let write = self.secret_writes.remove(&req);
        match result {
            Ok(SecretReply::Value(Some(value))) => {
                self.respond(req, Ok(Reply::Json(Value::String(value))));
            }
            Ok(SecretReply::Value(None)) => self.respond(req, Ok(Reply::Empty)),
            Ok(reply @ (SecretReply::Unit | SecretReply::Deleted { .. })) => {
                self.respond(req, Ok(Reply::Empty));
                // The secret storage service raises a change only when a stored value changed,
                // so deleting an entry that did not exist is silent.
                let changed = !matches!(reply, SecretReply::Deleted { existed: false });
                if let (true, Some((extension_id, key))) = (changed, write) {
                    self.rpc(exthost::secret_changed(&extension_id, &key));
                }
            }
            Err(err) => {
                self.respond(req, Err(Some(js_error("Error", &err))));
            }
        }
    }

    fn on_decide_trust(&mut self, trusted: bool) {
        let (calls, answers) = self.trust.decide(trusted);
        for call in calls {
            self.out.push(Effect::Rpc { token: None, call });
        }
        for (req, reply) in answers {
            self.respond(req, Ok(reply));
        }
    }

    fn respond(&mut self, req: u32, result: Result<Reply, Option<Value>>) {
        self.out.push(Effect::Respond { req, result });
    }

    fn uri_of(&self, key: &str) -> Option<UriComponents> {
        self.docs.get(key).map(|d| d.uri.clone())
    }

    fn edit_request_id(&mut self) -> u32 {
        self.next_edit_request = self.next_edit_request.wrapping_add(1).max(1);
        self.next_edit_request
    }

    fn schedule_codelens(&mut self, key: &str, delay: Duration) {
        let now = self.now;
        self.codelens_due.entry(key.to_owned()).or_default().schedule(now, delay);
    }

    fn schedule_folding(&mut self, key: &str, delay: Duration) {
        let now = self.now;
        self.folding_due.entry(key.to_owned()).or_default().schedule(now, delay);
    }

    fn schedule_semantic(&mut self, key: &str, delay: Duration) {
        let now = self.now;
        self.semantic_due.entry(key.to_owned()).or_default().schedule(now, delay);
    }

    fn emit_folds(&mut self, key: &str) {
        let Some(doc) = self.docs.get(key) else { return };
        let (uri, generation, version) = (doc.uri.clone(), doc.generation(), doc.widget_version());
        let tab_width = doc.indentation().tab_size;
        let folds = self
            .folds
            .entry(key.to_owned())
            .or_default()
            .regions(version, doc.lines(), tab_width);
        self.ui(SessionUpdate::Folds { uri, generation, version, folds });
    }

    fn emit_syntax(&mut self, key: &str) {
        let Some(doc) = self.docs.get(key) else { return };
        let (uri, generation, current_version) = (doc.uri.clone(), doc.generation(), doc.widget_version());
        let default_window = self
            .highlights
            .window(key)
            .unwrap_or((0, crate::editor::highlight::WINDOW_MARGIN * 2));
        let (tm_version, window, tm_runs) = self
            .textmate_runs
            .get(key)
            .cloned()
            .unwrap_or((current_version, default_window, Vec::new()));
        let sem_runs = self
            .semantic
            .get(key)
            .map(|s| s.runs.as_slice())
            .unwrap_or(&[]);
        let version = if sem_runs.is_empty() {
            tm_version
        } else {
            tm_version.max(self.semantic.get(key).map_or(0, |s| s.version))
        };
        let runs = overlay_semantic_runs(&tm_runs, sem_runs, window);
        self.ui(SessionUpdate::Syntax { uri, generation, version, window, runs });
    }

    /// `ExtHostEditorTabs.$acceptEditorTabModel`: one group with a tab per open document.
    /// vscode-languageclient uses `window.tabGroups` to decide which documents to pull
    /// diagnostics for (found by the live OSE test).
    fn send_tab_model(&mut self) {
        let mut docs: Vec<&OpenDocument> = self.docs.values().collect();
        docs.sort_by(|a, b| a.editor_id.cmp(&b.editor_id));
        let tabs: Vec<Value> = docs
            .iter()
            .map(|d| {
                json!({
                    "id": format!("ember-tab-{}", d.editor_id),
                    "label": file_name(&d.uri.path),
                    "input": { "kind": 1, "uri": d.uri },
                    "editorId": "default",
                    "isActive": self.active.as_deref() == Some(d.uri.key().as_str()),
                    "isPinned": false,
                    "isPreview": false,
                    "isDirty": d.is_dirty(),
                })
            })
            .collect();
        let model = json!([{ "groupId": 1, "isActive": true, "viewColumn": 0, "tabs": tabs }]);
        self.rpc(Call {
            proxy: "ExtHostEditorTabs",
            method: "$acceptEditorTabModel",
            args: vec![Arg::Json(model)],
            cancellable: false,
        });
    }

    // ---- open / close / focus -----------------------------------------------------------------

    fn on_open(&mut self, uri: UriComponents) {
        let key = uri.key();
        if let Some(d) = self.docs.get(&key) {
            let u = SessionUpdate::Opened {
                uri: d.uri.clone(),
                generation: d.generation(),
                text: d.widget_text(),
                language_id: d.language_id.clone(),
                tab_width: d.indentation().tab_size,
            };
            let dirty = SessionUpdate::Dirty { uri: d.uri.clone(), dirty: d.is_dirty() };
            self.ui(u);
            // The window may rebuild its state for the document from `Opened`; say again whether
            // the buffer is unsaved so it never shows an unsaved buffer as saved.
            self.ui(dirty);
            self.emit_format(&key);
            self.emit_indentation(&key);
            self.emit_folds(&key);
            if self.textmate_runs.contains_key(&key) || self.semantic.contains_key(&key) {
                self.emit_syntax(&key);
            }
            self.touched.insert(key);
            return;
        }
        if self.opening.insert(key) {
            self.out.push(Effect::ReadFile { uri, purpose: ReadPurpose::Open });
        }
    }

    fn finish_open(&mut self, uri: UriComponents, bytes: Vec<u8>) {
        let key = uri.key();
        let (text, encoding) = match decode_detect(&bytes) {
            Ok(t) => t,
            Err(e) => {
                self.ui(SessionUpdate::OpenFailed { uri, error: e.to_string() });
                return;
            }
        };
        let language = self.languages.language_for(&uri.path);
        let mut ext_version = 1;
        if let Some((u, v)) = self.exthost_only.remove(&key) {
            // The extension host already has it (workspace.openTextDocument): remove first, then
            // add with the next version.
            let delta = DocumentsAndEditorsDelta { removed_documents: Some(vec![u]), ..Default::default() };
            self.rpc(exthost::accept_documents_and_editors_delta(&delta));
            ext_version = v + 1;
        }
        let generation = next_generation();
        self.next_editor += 1;
        let editor_id = format!("ember-editor-{}", self.next_editor);
        let (tab_width, insert_spaces) = self.indent_for(&language);
        let (mut doc, mut calls) = OpenDocument::open(
            uri.clone(),
            &text,
            encoding == Encoding::Utf8Bom,
            &language,
            &editor_id,
            ext_version,
            generation,
            tab_width,
            insert_spaces,
        );
        calls.extend(doc.set_encoding(encoding));
        doc.note_disk_encoding();
        for c in calls {
            self.rpc(c);
        }
        self.ui(SessionUpdate::Opened {
            uri: uri.clone(),
            generation: doc.generation(),
            text: doc.widget_text(),
            language_id: language,
            tab_width,
        });
        self.docs.insert(key.clone(), doc);
        self.emit_format(&key);
        self.emit_indentation(&key);
        self.folds.insert(key.clone(), DocFolds::default());
        self.emit_folds(&key);
        self.highlight_open(&key);
        self.active = Some(key.clone());
        self.out.push(Effect::Watch { uri });
        self.send_tab_model();
        self.schedule_codelens(&key, Duration::ZERO);
        self.schedule_folding(&key, Duration::ZERO);
        self.schedule_semantic(&key, Duration::ZERO);
        self.touched.insert(key.clone());
        if let Some((text, base)) = self.restores.remove(&key) {
            self.restore_doc(&key, &text, base.as_deref());
        }
    }

    fn on_restore(&mut self, uri: UriComponents, text: String, base: Option<String>) {
        let key = uri.key();
        if self.docs.contains_key(&key) {
            self.restore_doc(&key, &text, base.as_deref());
            return;
        }
        self.restores.insert(key.clone(), (text, base));
        if self.opening.insert(key) {
            self.out.push(Effect::ReadFile { uri, purpose: ReadPurpose::Open });
        }
    }

    /// Put `text` (widget form) in the buffer of open document `key` as a new generation and tell the
    /// window whether it is dirty. Text equal to the buffer changes nothing.
    ///
    /// `base` is the file text the window's buffer was based on. When the file no longer holds it, the
    /// file changed while the window was away: a buffer without edits (`text == base`) is not put back,
    /// the newer file stays; a buffer with edits is put back and the conflict is raised, so a save
    /// cannot overwrite the newer file unnoticed.
    fn restore_doc(&mut self, key: &str, text: &str, base: Option<&str>) {
        let normalized = text.replace("\r\n", "\n");
        let Some(doc) = self.docs.get(key) else { return };
        let disk = doc.disk_widget_text();
        let mut conflict = false;
        if let Some(base) = base.map(|b| b.replace("\r\n", "\n"))
            && disk != base {
                if normalized == base {
                    return;
                }
                conflict = normalized != disk;
            }
        if doc.widget_text() != normalized {
            self.replace_doc(key, |doc, generation| doc.restore(&normalized, generation));
            self.announce_buffer_state(key);
        }
        if conflict {
            self.raise_conflict(key);
        }
    }

    /// Tell the window whether the buffer is dirty, and show again the conflict bar a new widget node
    /// would have dropped.
    fn announce_buffer_state(&mut self, key: &str) {
        let Some(doc) = self.docs.get(key) else { return };
        let (uri, dirty) = (doc.uri.clone(), doc.is_dirty());
        self.ui(SessionUpdate::Dirty { uri, dirty });
        if self.conflicts.contains(key) {
            self.raise_conflict(key);
        }
    }

    /// The file changed on disk behind a buffer that must not be replaced: the window asks the user.
    fn raise_conflict(&mut self, key: &str) {
        let Some(doc) = self.docs.get(key) else { return };
        let uri = doc.uri.clone();
        self.conflicts.insert(key.to_owned());
        self.ui(SessionUpdate::ExternalChange { uri, change: ExternalChange::ChangedWhileDirty });
    }

    fn on_close(&mut self, uri: &UriComponents) {
        let key = uri.key();
        self.restores.remove(&key);
        self.save_queued.remove(&key);
        self.end_format_save(&key);
        self.conflicts.remove(&key);
        self.language_close(&key);
        let Some(doc) = self.docs.remove(&key) else { return };
        self.rpc(doc.remove_call());
        if let Some(job) = self.highlights.close(&key) {
            self.out.push(Effect::Highlight(job));
        }
        self.textmate_runs.remove(&key);
        self.folds.remove(&key);
        self.folding_due.remove(&key);
        let fold_inflight: Vec<(String, i64)> = self.folding_inflight.keys().filter(|(d, _)| *d == key).cloned().collect();
        for k in fold_inflight {
            if let Some(t) = self.folding_inflight.remove(&k) {
                self.cancel(vec![t]);
            }
        }
        if let Some(sem) = self.semantic.remove(&key)
            && let Some((handle, result_id)) = sem.last_result {
                self.rpc(exthost::release_document_semantic_tokens(handle, result_id));
            }
        self.semantic_due.remove(&key);
        let sem_inflight: Vec<(String, i64)> = self.semantic_inflight.keys().filter(|(d, _)| *d == key).cloned().collect();
        for k in sem_inflight {
            if let Some(t) = self.semantic_inflight.remove(&k) {
                self.cancel(vec![t]);
            }
        }
        self.out.push(Effect::Unwatch { uri: doc.uri.clone() });
        for (handle, cache_id) in self.lenses.close(&key) {
            self.rpc(exthost::release_code_lenses(handle, cache_id));
        }
        self.codelens_due.remove(&key);
        let inflight: Vec<(String, i64)> = self.codelens_inflight.keys().filter(|(d, _)| *d == key).cloned().collect();
        for k in inflight {
            if let Some(t) = self.codelens_inflight.remove(&k) {
                self.cancel(vec![t]);
            }
        }
        if let Some(mut st) = self.inline.remove(&key) {
            let tokens = st.cancel();
            self.cancel(tokens);
            if let Some(g) = st.ghost.take() {
                for c in inline::end_calls(&g.item, EndReason::Ignored { user_typing_disagreed: false }) {
                    self.rpc(c);
                }
            }
        }
        let (tokens, _) = self.hover.end_for(&key);
        self.cancel(tokens);
        self.ids.forget_document(&key);
        if self.diagnostics.remove_document(&key) {
            self.ui(SessionUpdate::Problems { problems: self.diagnostics.problems() });
        }
        if self.active.as_deref() == Some(key.as_str()) {
            self.active = self.docs.keys().next().cloned();
        }
        self.send_tab_model();
        self.ui(SessionUpdate::Closed { uri: doc.uri });
    }

    fn on_focus(&mut self, uri: &UriComponents) {
        let key = uri.key();
        let Some(call) = self.docs.get(&key).map(OpenDocument::focus_call) else { return };
        self.rpc(call);
        self.active = Some(key);
        self.send_tab_model();
    }

    fn on_reload(&mut self, uri: UriComponents) {
        if self.docs.contains_key(&uri.key()) {
            self.out.push(Effect::ReadFile { uri, purpose: ReadPurpose::ForceReload });
        }
    }

    // ---- widget events ------------------------------------------------------------------------

    fn on_widget(&mut self, uri: &UriComponents, generation: u64, event: WidgetEvent) {
        let key = uri.key();
        match self.docs.get(&key) {
            Some(d) if d.generation() == generation => {}
            _ => {
                tracing::debug!("ember-editor: dropping event for {key} generation {generation}: {event:?}");
                return;
            }
        }
        match event {
            WidgetEvent::CodeChanged { version, range, text } => self.on_code_changed(&key, version, range, &text),
            WidgetEvent::CodeEditRejected { request_id, base_version, current_version, .. } => {
                tracing::debug!("ember-editor: EditCode {request_id} on {key} rejected (base {base_version}, now {current_version})");
                self.format_save_edit_rejected(&key, request_id);
                let detail = format!("edit {request_id} was not applied: the text changed there (version {base_version}, now {current_version})");
                self.ui(SessionUpdate::FileNotice { uri: Some(uri.clone()), kind: FileNoticeKind::EditRejected, detail });
            }
            WidgetEvent::CodeHovered { decoration, pos, phase } => match phase {
                crate::editor::widget::HoverPhase::Rest => self.on_hover_rest(&key, decoration, pos),
                crate::editor::widget::HoverPhase::Leave => self.end_hover(),
            },
            WidgetEvent::CodeSaveRequested { .. } => self.on_save(&key, true),
            WidgetEvent::CodeDelaySaveRequested { .. } => self.on_save(&key, false),
            WidgetEvent::DecorationActivated { decoration } => self.on_activated(&key, decoration),
            WidgetEvent::SelectionChanged { active, .. } => self.on_selection_changed(&key, active),
            WidgetEvent::VisibleRangeChanged { first_line, last_line, .. } => self.on_visible_range_changed(&key, first_line, last_line),
            WidgetEvent::FoldChanged { start_line, collapsed } => {
                if self.folds.entry(key.clone()).or_default().set_fold(start_line, collapsed) {
                    self.emit_folds(&key);
                }
            }
        }
    }

    fn on_code_changed(&mut self, key: &str, version: u32, range: WidgetRange, text: &str) {
        let Some(doc) = self.docs.get_mut(key) else { return };
        let was_dirty = doc.is_dirty();
        match doc.apply_widget_change(version, range, text) {
            Ok(call) => {
                let now_dirty = doc.is_dirty();
                let uri = doc.uri.clone();
                self.rpc(call);
                if now_dirty != was_dirty {
                    self.ui(SessionUpdate::Dirty { uri, dirty: now_dirty });
                    self.send_tab_model();
                }
            }
            Err(e) => {
                let uri = doc.uri.clone();
                self.ui(SessionUpdate::Desync { uri, error: e.to_string() });
                return;
            }
        }
        self.diagnostics.on_edit(key, range, text);
        self.lenses.on_edit(key, range, text);
        self.folds.entry(key.to_owned()).or_default().on_edit(range, text);
        self.emit_folds(key);
        self.highlight_edit(key, version, range, text);
        // Monaco hides the hover on typing.
        let (tokens, shown) = self.hover.end_for(key);
        self.cancel(tokens);
        if shown.is_some()
            && let Some(uri) = self.uri_of(key) {
                self.ui(SessionUpdate::HoverHidden { uri });
            }
        self.inline_after_change(key, range, text);
        let delay = self.opts.codelens_debounce;
        self.schedule_codelens(key, delay);
        self.schedule_folding(key, delay);
        self.schedule_semantic(key, delay);
        self.touched.insert(key.to_owned());
        self.format_save_text_changed(key);
    }

    fn on_selection_changed(&mut self, key: &str, active: WidgetPos) {
        if let Some(doc) = self.docs.get_mut(key) {
            doc.set_cursor(active);
        }
        if self.inline.get(key).and_then(|s| s.ghost.as_ref()).is_some_and(|g| g.pos != active) {
            self.end_ghost(key, EndReason::Ignored { user_typing_disagreed: false });
        }
    }

    fn on_visible_range_changed(&mut self, key: &str, first_line: u32, last_line: u32) {
        if let Some(job) = self.highlights.visible(key, first_line, last_line) {
            self.out.push(Effect::Highlight(job));
        } else if self.semantic.get(key).is_some_and(|s| !s.runs.is_empty()) && !self.textmate_runs.contains_key(key) {
            self.emit_syntax(key);
        }
        let to_resolve = self.lenses.set_visible_range(key, first_line, last_line);
        for (handle, serial, index, dto) in to_resolve {
            self.rpc_with(
                exthost::resolve_code_lens(handle, &dto),
                Pending::CodeLensResolve { doc: key.to_owned(), handle, serial, index },
            );
        }
    }

    fn on_trigger_inline(&mut self, uri: &UriComponents, generation: u64, pos: WidgetPos) {
        let key = uri.key();
        let Some(doc) = self.docs.get_mut(&key) else { return };
        if doc.generation() != generation {
            return;
        }
        doc.set_cursor(pos);
        let now = self.now;
        self.inline.entry(key).or_default().schedule(now, Duration::ZERO, pos, true);
    }

    // ---- hover --------------------------------------------------------------------------------

    fn on_hover_rest(&mut self, key: &str, decoration: u64, pos: WidgetPos) {
        let had_anchor = self.hover.active_range(key).is_some();
        let Some(doc) = self.docs.get(key) else { return };
        let (uri, generation, version, language) = (doc.uri.clone(), doc.generation(), doc.widget_version(), doc.language_id.clone());
        let lookup_pos = if decoration != 0 {
            let dec_range = match DecorationIds::space_of(decoration) {
                Some(IdSpace::Diagnostic) => self.diagnostics.range_of_id(key, decoration, doc.lines(), &mut self.ids),
                Some(IdSpace::HoverAnchor) => self.hover.range_of_id(key, decoration, &mut self.ids),
                _ => None,
            };
            match dec_range {
                Some(r) if !r.contains(pos) => r.start,
                _ => pos,
            }
        } else {
            pos
        };
        let diags = self.diagnostics.at(key, lookup_pos);
        let handles: Vec<i64> = self.registry.matching(KindTag::Hover, &uri, &language).iter().map(|p| p.handle).collect();
        let cancel = self.hover.begin(key, generation, version, lookup_pos, diags);
        self.cancel(cancel);
        if had_anchor {
            self.touched.insert(key.to_owned());
        }
        for (order, handle) in handles.into_iter().enumerate() {
            let t = self.rpc_with(exthost::provide_hover(handle, &uri, lookup_pos.to_exthost()), Pending::Hover { doc: key.to_owned() });
            self.hover.add_pending(t, order);
        }
        if let Some(p) = self.hover.initial() {
            self.ui(SessionUpdate::Hover(p));
        }
    }

    fn end_hover(&mut self) {
        let had_anchor_doc = self.docs.keys().find(|k| self.hover.active_range(k).is_some()).cloned();
        let (tokens, shown) = self.hover.end();
        self.cancel(tokens);
        if let Some(key) = had_anchor_doc {
            self.touched.insert(key);
        }
        if let Some(key) = shown
            && let Some(uri) = self.uri_of(&key) {
                self.ui(SessionUpdate::HoverHidden { uri });
            }
    }

    // ---- line ending, encoding, language (FR-L31.7) --------------------------------------------

    fn emit_format(&mut self, key: &str) {
        let Some(doc) = self.docs.get(key) else { return };
        let format = DocumentFormat {
            eol: doc.eol(),
            encoding: doc.encoding(),
            language_id: doc.language_id.clone(),
            language_name: self.languages.display_name(&doc.language_id),
        };
        let uri = doc.uri.clone();
        self.ui(SessionUpdate::Format { uri, format });
    }

    fn emit_indentation(&mut self, key: &str) {
        let Some(doc) = self.docs.get(key) else { return };
        let (uri, indentation) = (doc.uri.clone(), doc.indentation());
        self.ui(SessionUpdate::Indentation { uri, indentation });
    }

    /// One choice of the indentation pick (Code-OSS `indentation.ts`): the document's options change,
    /// the extension host is told, and a conversion edits the widget's text like any other edit (the
    /// widget answers with `CodeChanged`, which makes the document dirty and undoable).
    fn on_set_indentation(&mut self, uri: &UriComponents, action: crate::editor::indentation::IndentationAction) {
        use crate::editor::indentation::{convert_indentation_edits, guess_indentation, trim_trailing_whitespace_edits, Indentation, IndentationAction};
        let key = uri.key();
        let Some(doc) = self.docs.get(&key) else { return };
        let current = doc.indentation();
        let next = match action {
            IndentationAction::IndentUsing { insert_spaces, size } => Indentation { tab_size: size, indent_size: size, insert_spaces },
            IndentationAction::DisplaySize(size) => Indentation { tab_size: size, ..current },
            IndentationAction::Detect => {
                // The defaults are the ones a document of this language opens with.
                let (default_size, default_spaces) = self.indent_for(&doc.language_id);
                let (size, insert_spaces) = guess_indentation(doc.lines(), default_size, default_spaces);
                Indentation::new(size, insert_spaces)
            }
            IndentationAction::Convert { to_spaces } => {
                let edits = convert_indentation_edits(doc.lines(), current.tab_size, to_spaces);
                let (uri, version) = (doc.uri.clone(), doc.widget_version());
                self.lang_edit_widget(&uri, version, &edits);
                Indentation { insert_spaces: to_spaces, ..current }
            }
            IndentationAction::TrimTrailingWhitespace => {
                let edits = trim_trailing_whitespace_edits(doc.lines());
                let (uri, version) = (doc.uri.clone(), doc.widget_version());
                self.lang_edit_widget(&uri, version, &edits);
                current
            }
        };
        let Some(doc) = self.docs.get_mut(&key) else { return };
        let Some(call) = doc.set_indentation(next) else { return };
        self.rpc(call);
        self.emit_indentation(&key);
        if next.tab_size != current.tab_size {
            self.emit_folds(&key);
        }
    }

    /// Code-OSS `ChangeEOLAction`: `pushEOL` on the model, which the extension host gets as a
    /// content change with `isEolChange`; the document is dirty after it.
    fn on_set_eol(&mut self, uri: &UriComponents, eol: Eol) {
        let key = uri.key();
        let Some(doc) = self.docs.get_mut(&key) else { return };
        let was_dirty = doc.is_dirty();
        let Some(call) = doc.set_eol(eol) else { return };
        let uri = doc.uri.clone();
        self.rpc(call);
        if !was_dirty {
            self.ui(SessionUpdate::Dirty { uri, dirty: true });
            self.send_tab_model();
        }
        self.emit_format(&key);
    }

    /// Code-OSS `TextFileEditorModel.setEncoding`: `Save` takes the encoding and saves; `Reopen` reads
    /// the file again decoded in it (a no-op when it is the current one). The window asks before a
    /// reopen discards unsaved edits, as Code-OSS does.
    fn on_set_encoding(&mut self, uri: &UriComponents, encoding: Encoding, mode: EncodingMode) {
        let key = uri.key();
        let Some(doc) = self.docs.get_mut(&key) else { return };
        match mode {
            EncodingMode::Save => {
                if let Some(call) = doc.set_encoding(encoding) {
                    self.rpc(call);
                }
                self.emit_format(&key);
                self.on_save(&key, true);
            }
            EncodingMode::Reopen => {
                if doc.encoding() == encoding {
                    return;
                }
                let uri = doc.uri.clone();
                self.reopen.insert(key, encoding);
                self.out.push(Effect::ReadFile { uri, purpose: ReadPurpose::ForceReload });
            }
        }
    }

    /// Code-OSS `ChangeLanguageAction` / `model.setLanguage`: the extension host is told with
    /// `$acceptModelLanguageChanged`; colours and lenses follow the new language.
    fn on_set_language(&mut self, uri: &UriComponents, language_id: Option<String>) {
        let key = uri.key();
        let Some(path) = self.docs.get(&key).map(|d| d.uri.path.clone()) else { return };
        let id = language_id.unwrap_or_else(|| self.languages.language_for(&path));
        let Some(doc) = self.docs.get_mut(&key) else { return };
        let calls = doc.set_language(&id);
        if calls.is_empty() {
            return;
        }
        let (uri, generation, version) = (doc.uri.clone(), doc.generation(), doc.widget_version());
        for c in calls {
            self.rpc(c);
        }
        if let Some(job) = self.highlights.close(&key) {
            self.out.push(Effect::Highlight(job));
        }
        self.ui(SessionUpdate::Syntax { uri, generation, version, window: (0, 0), runs: Vec::new() });
        self.highlight_open(&key);
        for (handle, cache_id) in self.lenses.close(&key) {
            self.rpc(exthost::release_code_lenses(handle, cache_id));
        }
        self.schedule_codelens(&key, Duration::ZERO);
        self.send_tab_model();
        self.touched.insert(key.clone());
        self.emit_format(&key);
    }

    /// `MainThreadLanguages.$changeLanguage(resource, languageId)` (`languages.setTextDocumentLanguage`):
    /// refused for an id no extension contributes, as Code-OSS does.
    fn on_change_language_request(&mut self, req: u32, uri: UriComponents, id: String) {
        if !self.language_ids.contains(&id) {
            self.respond(req, Err(Some(js_error("Error", &format!("Unknown language id: {id}")))));
            return;
        }
        let key = uri.key();
        if self.docs.contains_key(&key) {
            self.on_set_language(&uri, Some(id));
        } else if let Some((u, _)) = self.exthost_only.get(&key).cloned() {
            self.rpc(exthost::activate_by_event(&format!("onLanguage:{id}")));
            self.rpc(exthost::accept_model_language_changed(&u, &id));
        }
        self.respond(req, Ok(Reply::Empty));
    }

    // ---- save ---------------------------------------------------------------------------------

    /// Save document `key`. One write per document is in flight at a time: a request made meanwhile is
    /// run when that write is done, with the text the document has then. With `format`, the formatter
    /// runs first where `editor.formatOnSave` is on; a request made while it runs is covered by the
    /// write that follows it.
    fn on_save(&mut self, key: &str, format: bool) {
        if !self.docs.contains_key(key) {
            return;
        }
        if self.saving.contains_key(key) {
            *self.save_queued.entry(key.to_owned()).or_default() |= format;
            return;
        }
        if self.format_saves.contains_key(key) || (format && self.start_format_save(key)) {
            return;
        }
        self.start_save(key);
    }

    fn start_save(&mut self, key: &str) {
        let Some(doc) = self.docs.get(key) else { return };
        let bytes = doc.save_bytes();
        // Once the user has been told that the file changed, a save is their choice to overwrite it.
        let expect = if self.conflicts.contains(key) { None } else { Some(doc.disk_base()) };
        let (uri, ext_version) = (doc.uri.clone(), doc.ext_version());
        let t = self.token();
        self.saves.insert(t, (key.to_owned(), ext_version, bytes.clone()));
        self.saving.insert(key.to_owned(), t);
        self.out.push(Effect::WriteFile { uri, bytes, token: t, expect });
    }

    /// The write of `token` ended: the next save asked for meanwhile can start.
    fn save_ended(&mut self, key: &str, token: Token) {
        if self.saving.get(key) == Some(&token) {
            self.saving.remove(key);
        }
        if let Some(format) = self.save_queued.remove(key) {
            self.on_save(key, format);
        }
    }

    fn on_file_written(&mut self, uri: &UriComponents, token: Token, result: Result<(), String>) {
        if let Some(write) = self.replace_writes.remove(&token) {
            self.on_replace_written(uri, write, result);
            return;
        }
        if self.on_workspace_edit_written(uri, token, &result) {
            return;
        }
        let Some((key, ext_version, bytes)) = self.saves.remove(&token) else { return };
        match result {
            Ok(()) => {
                if let Some(doc) = self.docs.get_mut(&key) {
                    let calls = doc.saved(ext_version, &bytes);
                    let dirty = doc.is_dirty();
                    for c in calls {
                        self.rpc(c);
                    }
                    self.conflicts.remove(&key);
                    self.ui(SessionUpdate::Saved { uri: uri.clone() });
                    self.ui(SessionUpdate::Dirty { uri: uri.clone(), dirty });
                    self.send_tab_model();
                }
            }
            Err(error) => self.ui(SessionUpdate::SaveFailed { uri: uri.clone(), error }),
        }
        self.save_ended(&key, token);
    }

    /// The file no longer holds what the buffer was based on, so the save was not written. The window
    /// gets the conflict (reload or overwrite is the user's choice) and the failed save.
    fn on_save_stale(&mut self, uri: &UriComponents, token: Token) {
        let Some((key, _, _)) = self.saves.remove(&token) else { return };
        // A save queued behind this one would overwrite what this one refused to.
        self.save_queued.remove(&key);
        self.save_ended(&key, token);
        if !self.docs.contains_key(&key) {
            return;
        }
        self.raise_conflict(&key);
        self.ui(SessionUpdate::SaveFailed {
            uri: uri.clone(),
            error: "the file changed on disk after it was opened or last saved, so nothing was written".to_owned(),
        });
    }

    // ---- decoration activation / commands -----------------------------------------------------

    fn on_activated(&mut self, key: &str, decoration: u64) {
        match DecorationIds::space_of(decoration) {
            Some(IdSpace::CodeLens) => {
                if let Some((_, cmd)) = self.lenses.command_for(decoration) {
                    self.run_command(cmd);
                }
            }
            Some(IdSpace::GhostText) => self.accept_ghost(key, decoration),
            _ => {}
        }
    }

    /// Run a command from a CodeLens or an accepted inline completion. Commands the extension host
    /// registered run there; others are activated with `onCommand:<id>` first (an extension may
    /// register them on activation), and if still unknown handed to the UI.
    fn run_command(&mut self, cmd: CommandDto) {
        if cmd.id.is_empty() {
            return;
        }
        if self.registry.has_command(&cmd.id) {
            let call = exthost::execute_contributed_command(&cmd.id, &cmd.arguments);
            self.rpc_with(call, Pending::Command { id: cmd.id });
        } else {
            let call = exthost::activate_by_event(&format!("onCommand:{}", cmd.id));
            self.rpc_with(call, Pending::ActivateThenRun { command: cmd });
        }
    }

    // ---- inline completions -------------------------------------------------------------------

    fn inline_delay(&self, key: &str) -> Option<Duration> {
        let doc = self.docs.get(key)?;
        let providers = self.registry.matching(KindTag::InlineCompletions, &doc.uri, &doc.language_id);
        if providers.is_empty() {
            return None;
        }
        let ms = providers
            .iter()
            .filter_map(|p| match &p.kind {
                crate::editor::registry::ProviderKind::InlineCompletions(m) => m.debounce_ms,
                _ => None,
            })
            .max();
        Some(ms.map(Duration::from_millis).unwrap_or(inline::DEFAULT_DEBOUNCE))
    }

    fn end_ghost(&mut self, key: &str, reason: EndReason) {
        let Some(g) = self.inline.get_mut(key).and_then(|s| s.ghost.take()) else { return };
        for c in inline::end_calls(&g.item, reason) {
            self.rpc(c);
        }
        self.touched.insert(key.to_owned());
    }

    fn inline_after_change(&mut self, key: &str, range: WidgetRange, text: &str) {
        let st = self.inline.entry(key.to_owned()).or_default();
        // A ghost completed by the previous change and not accepted: it was typed out.
        if st.ghost.as_ref().is_some_and(|g| g.completed) {
            self.end_ghost(key, EndReason::Ignored { user_typing_disagreed: false });
        }
        let st = self.inline.entry(key.to_owned()).or_default();
        let mut keep_ghost = false;
        if let Some(g) = st.ghost.as_mut() {
            match g.type_through(range, text) {
                TypeThrough::Continue => keep_ghost = true,
                TypeThrough::Completed => {}
                TypeThrough::Disagreed => {
                    self.end_ghost(key, EndReason::Ignored { user_typing_disagreed: true });
                }
            }
            self.touched.insert(key.to_owned());
        }
        let st = self.inline.entry(key.to_owned()).or_default();
        let tokens = st.cancel();
        self.cancel(tokens);
        if keep_ghost || !self.opts.inline_completions {
            return;
        }
        let Some(delay) = self.inline_delay(key) else { return };
        let Some(pos) = self.docs.get(key).and_then(OpenDocument::cursor) else { return };
        let now = self.now;
        self.inline.entry(key.to_owned()).or_default().schedule(now, delay, pos, false);
    }

    fn fire_inline(&mut self, key: &str) {
        let Some((pos, explicit)) = self.inline.get_mut(key).and_then(|s| s.trigger.take()) else { return };
        let Some(doc) = self.docs.get(key) else { return };
        let (uri, version, language) = (doc.uri.clone(), doc.widget_version(), doc.language_id.clone());
        let handles: Vec<i64> = self
            .registry
            .matching(KindTag::InlineCompletions, &uri, &language)
            .iter()
            .map(|p| p.handle)
            .collect();
        if handles.is_empty() {
            return;
        }
        let cancel = self.inline.entry(key.to_owned()).or_default().begin(version, pos);
        self.cancel(cancel);
        let ms = now_ms();
        for (order, handle) in handles.into_iter().enumerate() {
            let call = inline::provide_call(handle, &uri, pos, explicit, ms);
            let t = self.rpc_with(call, Pending::Inline { doc: key.to_owned() });
            if let Some(st) = self.inline.get_mut(key) {
                st.add_pending(t, handle, order);
            }
        }
    }

    fn on_inline_reply(&mut self, token: Token, key: &str, result: Result<Value, String>) {
        let Some(version) = self.docs.get(key).map(OpenDocument::widget_version) else { return };
        let Some(st) = self.inline.get_mut(key) else { return };
        let value = result.unwrap_or(Value::Null);
        match st.reply(token, version, value) {
            ReplyOutcome::Ignored | ReplyOutcome::Pending => {}
            ReplyOutcome::Stale { free } => {
                let tokens = st.take_pending();
                self.cancel(tokens);
                for (handle, pid) in free {
                    self.rpc(exthost::free_inline_completions_list(handle, pid, "lostRace"));
                }
            }
            ReplyOutcome::Done { pos, replies } => self.choose_ghost(key, version, pos, replies),
        }
    }

    fn choose_ghost(&mut self, key: &str, version: u32, pos: WidgetPos, replies: Vec<(i64, Value)>) {
        let line = match self.docs.get(key).and_then(|d| d.line(pos.line)) {
            Some(l) => l.to_owned(),
            None => return,
        };
        let mut chosen: Option<(inline::InlineItem, String)> = None;
        let mut frees: Vec<(i64, i64, &'static str)> = Vec::new();
        for (handle, v) in replies {
            let supports = match self.registry.get(handle).map(|p| &p.kind) {
                Some(crate::editor::registry::ProviderKind::InlineCompletions(m)) => m.supports_handle_events,
                _ => false,
            };
            let Some((pid, items)) = inline::parse_list(&v, handle, supports) else { continue };
            if items.is_empty() {
                frees.push((handle, pid, "empty"));
                continue;
            }
            let mut taken = false;
            if chosen.is_none() {
                for item in items {
                    if let Some(ghost) = inline::ghost_for(&item, pos, &line) {
                        chosen = Some((item, ghost));
                        taken = true;
                        break;
                    }
                }
            }
            if !taken {
                frees.push((handle, pid, "notTaken"));
            }
        }
        for (handle, pid, kind) in frees {
            self.rpc(exthost::free_inline_completions_list(handle, pid, kind));
        }
        let Some((item, text)) = chosen else { return };
        // A new suggestion supersedes the one shown.
        self.end_ghost(key, EndReason::Ignored { user_typing_disagreed: false });
        let id = self.ids.id(IdSpace::GhostText, key, &format!("{}|{}|{}", item.handle, item.pid, item.idx));
        if let Some(c) = inline::did_show_call(&item) {
            self.rpc(c);
        }
        let st = self.inline.entry(key.to_owned()).or_default();
        st.ghost = Some(Ghost { item, id, pos, text, base_version: version, completed: false });
        self.touched.insert(key.to_owned());
    }

    fn accept_ghost(&mut self, key: &str, decoration: u64) {
        let Some(g) = self.inline.get(key).and_then(|s| s.ghost.clone()) else { return };
        if g.id.get() != decoration {
            return;
        }
        let Some((uri, version)) = self.docs.get(key).map(|d| (d.uri.clone(), d.widget_version())) else { return };
        if !g.completed && !g.text.is_empty() {
            // The widget did not insert the text itself: do it.
            let request_id = self.edit_request_id();
            self.ui(SessionUpdate::Command {
                uri: uri.clone(),
                command: WidgetCommand::EditCode { request_id, base_version: version, range: WidgetRange::empty(g.pos), text: g.text.clone() },
            });
        }
        for (range, text) in &g.item.additional_edits {
            let request_id = self.edit_request_id();
            self.ui(SessionUpdate::Command {
                uri: uri.clone(),
                command: WidgetCommand::EditCode { request_id, base_version: g.base_version, range: *range, text: text.clone() },
            });
        }
        self.end_ghost(key, EndReason::Accepted);
        if let Some(cmd) = g.item.command.clone() {
            self.run_command(cmd);
        }
    }

    // ---- CodeLens -----------------------------------------------------------------------------

    fn fire_codelens(&mut self, key: &str) {
        let Some(doc) = self.docs.get(key) else { return };
        let (uri, version, language) = (doc.uri.clone(), doc.widget_version(), doc.language_id.clone());
        let handles: Vec<i64> = self.registry.matching(KindTag::CodeLens, &uri, &language).iter().map(|p| p.handle).collect();
        for handle in handles {
            if let Some(old) = self.codelens_inflight.remove(&(key.to_owned(), handle)) {
                self.cancel(vec![old]);
            }
            let t = self.rpc_with(
                exthost::provide_code_lenses(handle, &uri),
                Pending::CodeLens { doc: key.to_owned(), handle, version },
            );
            self.codelens_inflight.insert((key.to_owned(), handle), t);
        }
    }

    fn on_codelens_reply(&mut self, token: Token, key: String, handle: i64, version: u32, result: Result<Value, String>) {
        if self.codelens_inflight.get(&(key.clone(), handle)) == Some(&token) {
            self.codelens_inflight.remove(&(key.clone(), handle));
        }
        let value = match result {
            Ok(v) => v,
            Err(e) => {
                tracing::debug!("ember-editor: $provideCodeLenses({handle}) failed: {e}");
                return;
            }
        };
        let current = self.docs.get(&key).map(OpenDocument::widget_version);
        if current != Some(version) {
            // Stale (the document changed or closed): release, a refresh is already scheduled.
            if let Some(c) = value.get("cacheId").and_then(Value::as_i64) {
                self.rpc(exthost::release_code_lenses(handle, c));
            }
            return;
        }
        let cap = self.opts.codelens_resolve_cap;
        let outcome = self.lenses.set_list(&key, handle, &value, cap);
        if let Some(c) = outcome.release {
            self.rpc(exthost::release_code_lenses(handle, c));
        }
        for (index, dto) in outcome.to_resolve {
            self.rpc_with(
                exthost::resolve_code_lens(handle, &dto),
                Pending::CodeLensResolve { doc: key.clone(), handle, serial: outcome.serial, index },
            );
        }
        self.touched.insert(key);
    }

    // ---- Folding & Semantic tokens (FR-E6) ----------------------------------------------------

    fn fire_folding(&mut self, key: &str) {
        let Some(doc) = self.docs.get(key) else { return };
        let (uri, version, language) = (doc.uri.clone(), doc.widget_version(), doc.language_id.clone());
        let handles: Vec<i64> = self
            .registry
            .matching(KindTag::FoldingRange, &uri, &language)
            .iter()
            .map(|p| p.handle)
            .collect();
        self.folds.entry(key.to_owned()).or_default().order = handles.clone();
        for handle in handles {
            if let Some(old) = self.folding_inflight.remove(&(key.to_owned(), handle)) {
                self.cancel(vec![old]);
            }
            let t = self.rpc_with(
                exthost::provide_folding_ranges(handle, &uri),
                Pending::Folding { doc: key.to_owned(), handle, version },
            );
            self.folding_inflight.insert((key.to_owned(), handle), t);
        }
    }

    fn on_folding_reply(&mut self, token: Token, key: String, handle: i64, version: u32, result: Result<Value, String>) {
        if self.folding_inflight.get(&(key.clone(), handle)) == Some(&token) {
            self.folding_inflight.remove(&(key.clone(), handle));
        }
        let value = match result {
            Ok(v) => v,
            Err(e) => {
                tracing::debug!("ember-editor: $provideFoldingRanges({handle}) failed: {e}");
                return;
            }
        };
        let Some((current, line_count)) = self.docs.get(&key).map(|d| (d.widget_version(), d.lines().len())) else { return };
        if current != version {
            return;
        }
        let ranges = parse_provider_folds(&value, line_count);
        let state = self.folds.entry(key.clone()).or_default();
        if !state.order.contains(&handle) {
            state.order.push(handle);
        }
        state.providers.insert(handle, ranges);
        self.emit_folds(&key);
    }

    fn fire_semantic(&mut self, key: &str) {
        let Some(doc) = self.docs.get(key) else { return };
        let (uri, version, language) = (doc.uri.clone(), doc.widget_version(), doc.language_id.clone());
        let Some(handle) = self
            .registry
            .matching(KindTag::DocumentSemanticTokens, &uri, &language)
            .first()
            .map(|p| p.handle)
        else {
            return;
        };
        if let Some(old) = self.semantic_inflight.remove(&(key.to_owned(), handle)) {
            self.cancel(vec![old]);
        }
        let t = self.rpc_with(
            exthost::provide_document_semantic_tokens(handle, &uri, 0),
            Pending::SemanticTokens { doc: key.to_owned(), handle, version },
        );
        self.semantic_inflight.insert((key.to_owned(), handle), t);
    }

    fn on_semantic_reply(&mut self, token: Token, key: String, handle: i64, version: u32, result: Result<Value, String>) {
        if self.semantic_inflight.get(&(key.clone(), handle)) == Some(&token) {
            self.semantic_inflight.remove(&(key.clone(), handle));
        }
        let value = match result {
            Ok(v) => v,
            Err(e) => {
                tracing::debug!("ember-editor: $provideDocumentSemanticTokens({handle}) failed: {e}");
                return;
            }
        };
        let Some(legend) = self.registry.get(handle).and_then(|p| match &p.kind {
            ProviderKind::DocumentSemanticTokens { legend, .. } => Some(legend.clone()),
            _ => None,
        }) else {
            return;
        };
        let Some((current, lines)) = self.docs.get(&key).map(|d| (d.widget_version(), d.lines().to_vec())) else { return };
        let Some(bytes) = Reply::buffer_from_json(&value) else {
            return;
        };
        let Some((result_id, runs)) = decode_semantic_tokens(&bytes, &legend, &lines) else {
            return;
        };
        if current != version {
            if result_id > 0 {
                self.rpc(exthost::release_document_semantic_tokens(handle, result_id));
            }
            return;
        }
        let prev = self.semantic.get_mut(&key).and_then(|s| s.last_result.take());
        if let Some((prev_handle, prev_id)) = prev
            && prev_id > 0 {
                self.rpc(exthost::release_document_semantic_tokens(prev_handle, prev_id));
            }
        let entry = self.semantic.entry(key.clone()).or_default();
        entry.version = version;
        entry.runs = runs;
        entry.last_result = (result_id > 0).then_some((handle, result_id));
        self.emit_syntax(&key);
    }

    // ---- extension-host requests --------------------------------------------------------------

    fn on_exthost_request(&mut self, r: IncomingRequest) {
        self.reply_seq += 1;
        if crate::editor_conn::webview::WebviewCall::is_webview_proxy(r.proxy) {
            match crate::editor_conn::webview::WebviewCall::parse(&r) {
                Ok(Some(call)) => {
                    let out = self.webviews.on_call(r.req, call);
                    self.apply_webview(out);
                    return;
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!("ember-editor: cannot decode webview call {:?}.{}: {e}", r.proxy, r.method);
                }
            }
        }
        self.route_exthost_request(r);
    }

    fn on_registry_change(&mut self, change: RegistryChange) {
        let keys: Vec<String> = self.docs.keys().cloned().collect();
        match change {
            RegistryChange::Registered { kind: KindTag::CodeLens, .. } | RegistryChange::CodeLensChanged { .. } => {
                let delay = self.opts.codelens_debounce;
                for k in keys {
                    self.schedule_codelens(&k, delay);
                }
            }
            RegistryChange::Unregistered { handle, kind: KindTag::CodeLens } => {
                // The provider is disposed in the extension host together with its cached lists.
                self.lenses.remove_provider(handle);
                self.touched.extend(keys);
            }
            RegistryChange::Registered { kind: KindTag::FoldingRange, .. } | RegistryChange::FoldingRangeChanged { .. } => {
                for k in keys {
                    self.schedule_folding(&k, Duration::ZERO);
                }
            }
            RegistryChange::Unregistered { handle, kind: KindTag::FoldingRange } => {
                for k in keys {
                    if let Some(st) = self.folds.get_mut(&k) {
                        st.providers.remove(&handle);
                        st.order.retain(|h| *h != handle);
                    }
                    self.emit_folds(&k);
                }
            }
            RegistryChange::Registered { kind: KindTag::DocumentSemanticTokens, .. } | RegistryChange::SemanticTokensChanged { .. } => {
                for k in keys {
                    self.schedule_semantic(&k, Duration::ZERO);
                }
            }
            RegistryChange::Unregistered { handle, kind: KindTag::DocumentSemanticTokens } => {
                for k in keys {
                    if self.semantic.get(&k).and_then(|s| s.last_result).is_some_and(|(h, _)| h == handle) {
                        self.semantic.remove(&k);
                        self.emit_syntax(&k);
                    }
                }
            }
            RegistryChange::Unregistered { handle, kind: KindTag::InlineCompletions } => {
                for k in keys {
                    if let Some(st) = self.inline.get_mut(&k)
                        && st.ghost.as_ref().is_some_and(|g| g.item.handle == handle) {
                            st.ghost = None;
                            self.touched.insert(k);
                        }
                }
            }
            RegistryChange::InlineCompletionsChanged { .. } => {
                if !self.opts.inline_completions {
                    return;
                }
                if let Some(k) = self.active.clone()
                    && let (Some(delay), Some(pos)) = (self.inline_delay(&k), self.docs.get(&k).and_then(OpenDocument::cursor)) {
                        let now = self.now;
                        self.inline.entry(k).or_default().schedule(now, delay, pos, false);
                    }
            }
            _ => {}
        }
    }

    /// `$tryOpenDocument(uri, options?)` → the URI once the document is in the extension host.
    fn on_try_open_document(&mut self, req: u32, uri: UriComponents) {
        let key = uri.key();
        if self.docs.contains_key(&key) || self.exthost_only.contains_key(&key) {
            self.respond(req, Ok(Reply::Json(serde_json::to_value(&uri).unwrap_or(Value::Null))));
        } else {
            self.out.push(Effect::ReadFile { uri, purpose: ReadPurpose::ExtHostOpen { req } });
        }
    }

    fn finish_exthost_open(&mut self, uri: UriComponents, req: u32, result: Result<Vec<u8>, String>) {
        let key = uri.key();
        if self.docs.contains_key(&key) || self.exthost_only.contains_key(&key) {
            self.respond(req, Ok(Reply::Json(serde_json::to_value(&uri).unwrap_or(Value::Null))));
            return;
        }
        let text = match result.and_then(|b| decode_detect(&b).map_err(|e| e.to_string())) {
            Ok((t, _)) => t,
            Err(e) => {
                self.respond(req, Err(Some(js_error("Error", &format!("cannot open {}: {e}", uri.path)))));
                return;
            }
        };
        let language = self.languages.language_for(&uri.path);
        let mirror = DocumentMirror::new(uri.clone(), &text, language.as_str());
        let delta = DocumentsAndEditorsDelta { added_documents: Some(vec![mirror.added_data()]), ..Default::default() };
        self.rpc(exthost::activate_by_event(&format!("onLanguage:{language}")));
        self.rpc(exthost::accept_documents_and_editors_delta(&delta));
        self.exthost_only.insert(key, (uri.clone(), mirror.version()));
        self.respond(req, Ok(Reply::Json(serde_json::to_value(&uri).unwrap_or(Value::Null))));
    }

    // ---- RPC replies --------------------------------------------------------------------------

    fn on_rpc_reply(&mut self, token: Token, result: Result<Value, String>) {
        let Some(p) = self.pending.remove(&token) else { return };
        match p {
            Pending::CodeLens { doc, handle, version } => self.on_codelens_reply(token, doc, handle, version, result),
            Pending::CodeLensResolve { doc, handle, serial, index } => {
                if let Ok(v) = result
                    && self.lenses.resolved(&doc, handle, serial, index, &v) {
                        self.touched.insert(doc);
                    }
            }
            Pending::Folding { doc, handle, version } => self.on_folding_reply(token, doc, handle, version, result),
            Pending::SemanticTokens { doc, handle, version } => self.on_semantic_reply(token, doc, handle, version, result),
            Pending::Hover { doc } => {
                let Some(version) = self.docs.get(&doc).map(OpenDocument::widget_version) else { return };
                let prev_range = self.hover.active_range(&doc);
                if let Some(p) = self.hover.reply(token, version, result.as_ref().map_err(|_| ())) {
                    self.ui(SessionUpdate::Hover(p));
                }
                if self.hover.active_range(&doc) != prev_range {
                    self.touched.insert(doc);
                }
            }
            Pending::Inline { doc } => self.on_inline_reply(token, &doc, result),
            Pending::ActivateThenRun { command } => {
                if self.registry.has_command(&command.id) {
                    let call = exthost::execute_contributed_command(&command.id, &command.arguments);
                    self.rpc_with(call, Pending::Command { id: command.id });
                } else {
                    self.ui(SessionUpdate::RunCommand { command });
                }
            }
            Pending::Command { id } => {
                if let Err(error) = result {
                    tracing::warn!("ember-editor: command {id} failed: {error}");
                    self.ui(SessionUpdate::CommandFailed { id, error });
                }
            }
            Pending::Search { id } => self.on_search_reply(id, result),
            Pending::CheckExists { req } => self.on_check_exists_reply(req, result),
            Pending::Language(pending) => self.on_language_reply(token, pending, result),
            Pending::Webview(pending) => {
                let out = self.webviews.on_reply(pending, result);
                self.apply_webview(out);
            }
            Pending::Debug(pending) => self.on_debug_reply(pending, result),
            Pending::EvaluatableExpression { hover, order } => self.on_evaluatable_expression(hover, order, result),
        }
    }

    // ---- extension webviews (FR-E8) -----------------------------------------------------------

    /// The webview model of this session.
    pub fn webviews(&self) -> &crate::editor::webview::Webviews {
        &self.webviews
    }

    fn apply_webview(&mut self, out: Vec<crate::editor::webview::Out>) {
        use crate::editor::webview::Out;
        for o in out {
            match o {
                Out::Rpc(call) => self.rpc(call),
                Out::RpcWith(call, pending) => {
                    self.rpc_with(call, Pending::Webview(pending));
                }
                Out::Respond { req, reply } => self.respond(req, Ok(reply)),
                Out::Ui(update) => self.ui(SessionUpdate::Webview(update)),
                Out::ReadFile { uri, handle, request } => {
                    self.out.push(Effect::ReadFile { uri, purpose: ReadPurpose::WebviewResource { handle, request } })
                }
                Out::Command { id, arguments } => self.run_command(CommandDto { id, title: String::new(), tooltip: None, arguments }),
            }
        }
    }

    // ---- files --------------------------------------------------------------------------------

    fn on_file_read(&mut self, uri: UriComponents, purpose: ReadPurpose, result: Result<Vec<u8>, String>) {
        match purpose {
            ReadPurpose::Open => {
                self.opening.remove(&uri.key());
                match result {
                    Ok(bytes) => self.finish_open(uri, bytes),
                    Err(error) => {
                        let key = uri.key();
                        // A buffer the window kept whose file is gone (hot exit, FR-L31.6a; a reconnect): it is
                        // put back over an empty document marked deleted, so the edits stay and a save writes
                        // the file again.
                        if self.restores.contains_key(&key) && is_missing_file(&error) {
                            // There is no file to compare with: the buffer goes back as it is.
                            if let Some(restore) = self.restores.get_mut(&key) {
                                restore.1 = None;
                            }
                            self.finish_open(uri.clone(), Vec::new());
                            if self.docs.contains_key(&key) {
                                self.ui(SessionUpdate::ExternalChange { uri, change: ExternalChange::Deleted });
                            } else {
                                self.restores.remove(&key);
                            }
                            return;
                        }
                        self.restores.remove(&key);
                        self.ui(SessionUpdate::OpenFailed { uri, error })
                    }
                }
            }
            ReadPurpose::Reload => {
                let key = uri.key();
                let Some(doc) = self.docs.get(&key) else { return };
                let (text, encoding) = match result.map_err(|e| e.to_string()).and_then(|bytes| decode_reload(&bytes, doc.encoding()).map_err(|e| e.to_string())) {
                    Ok(t) => t,
                    Err(detail) => {
                        // The buffer may be behind the file now: say so, a save would overwrite the change.
                        let uri = doc.uri.clone();
                        self.ui(SessionUpdate::FileNotice { uri: Some(uri), kind: FileNoticeKind::ReloadFailed, detail });
                        return;
                    }
                };
                if doc.matches_disk(&text) || doc.matches_buffer(&text) {
                    return; // our own save, or nothing new
                }
                if doc.is_dirty() {
                    self.raise_conflict(&key);
                    return;
                }
                self.conflicts.remove(&key);
                self.reset_doc(&key, &text, Some(encoding));
            }
            ReadPurpose::ForceReload => {
                let key = uri.key();
                // Reopen with an encoding (FR-L31.7) decodes exactly as chosen; a failure leaves the document as it was.
                let reopen = self.reopen.remove(&key);
                let bytes = match result {
                    Ok(b) => b,
                    Err(error) => {
                        if reopen.is_some() {
                            self.ui(SessionUpdate::FormatFailed { uri, error });
                        }
                        return;
                    }
                };
                let Some(current) = self.docs.get(&key).map(OpenDocument::encoding) else { return };
                let decoded = match reopen {
                    Some(enc) => decode_as(&bytes, enc).map(|t| (t, enc)),
                    None => decode_reload(&bytes, current),
                };
                let (text, encoding) = match decoded {
                    Ok(t) => t,
                    Err(e) => {
                        if reopen.is_some() {
                            self.ui(SessionUpdate::FormatFailed { uri, error: e.to_string() });
                        }
                        return;
                    }
                };
                self.conflicts.remove(&key);
                self.reset_doc(&key, &text, Some(encoding));
                self.ui(SessionUpdate::Dirty { uri, dirty: false });
            }
            ReadPurpose::ExtHostOpen { req } => self.finish_exthost_open(uri, req, result),
            ReadPurpose::OutputChannel { id } => self.finish_output_read(&id, result),
            ReadPurpose::Grammar { scope } => self.on_grammar_read(&scope, &uri, result),
            ReadPurpose::Replace { id } => self.on_replace_read(id, uri, result),
            ReadPurpose::WorkspaceEdit { id } => self.on_workspace_edit_read(id, uri, result),
            ReadPurpose::WebviewResource { handle, request } => {
                let out = self.webviews.on_resource_read(handle, request, &uri, result);
                self.apply_webview(out);
            }
            ReadPurpose::LaunchJson { start } => self.on_launch_json_read(start, result),
        }
    }

    // ---- search and replace (FR-E7) -----------------------------------------------------------

    fn on_search(&mut self, id: u64, request: SearchRequest, folder: UriComponents) {
        if let Some(old) = self.search.take() {
            self.cancel(vec![old.token]);
            self.ui(SessionUpdate::SearchDone { id: old.id, end: SearchEnd::Cancelled });
        }
        let Some(handle) = self.search_provider else {
            self.ui(SessionUpdate::SearchDone { id, end: SearchEnd::Unavailable });
            return;
        };
        let query = request.query(folder.clone());
        // Open documents with unsaved edits are searched in their buffer, as Code-OSS does.
        let mut overlaid = HashSet::new();
        let mut local: Vec<FileHits> = Vec::new();
        if let Ok(matcher) = crate::editor::search::Matcher::new(&request.options) {
            let excludes = query.effective_excludes();
            let mut keys: Vec<&String> = self.docs.keys().collect();
            keys.sort();
            for key in keys {
                let doc = &self.docs[key];
                if !doc.is_dirty() {
                    continue;
                }
                let Some(relative) = crate::editor::search::relative_to(&folder.path, &doc.uri.path) else { continue };
                if !crate::editor::search::path_included(relative, &query.include, &excludes) {
                    continue;
                }
                overlaid.insert(key.clone());
                let hits = matcher.hits_in_lines(doc.lines());
                if !hits.is_empty() {
                    local.push(FileHits { uri: doc.uri.clone(), hits });
                }
            }
        }
        self.search_session += 1;
        let session = self.search_session;
        let token = self.rpc_with(crate::editor_conn::search::provide_text_search_results(handle, session, &query), Pending::Search { id });
        self.search = Some(ActiveSearch { id, session, token, overlaid });
        if !local.is_empty() {
            self.ui(SessionUpdate::SearchHits { id, files: local });
        }
    }

    fn on_cancel_search(&mut self, id: u64) {
        if self.search.as_ref().is_some_and(|s| s.id == id) {
            if let Some(s) = self.search.take() {
                self.cancel(vec![s.token]);
            }
            self.ui(SessionUpdate::SearchDone { id, end: SearchEnd::Cancelled });
        }
    }

    fn on_text_matches(&mut self, session: i64, matches: Vec<crate::editor_conn::search::FileMatch>) {
        let Some(active) = self.search.as_ref().filter(|s| s.session == session) else { return };
        let id = active.id;
        let kept: Vec<_> = matches.into_iter().filter(|m| !active.overlaid.contains(&m.resource.key())).collect();
        let files = crate::editor::search::hits_from_matches(kept);
        if !files.is_empty() {
            self.ui(SessionUpdate::SearchHits { id, files });
        }
    }

    fn on_search_reply(&mut self, id: u64, result: Result<Value, String>) {
        if self.search.as_ref().is_some_and(|s| s.id == id) {
            self.search = None;
        }
        let end = match result {
            Ok(v) => SearchEnd::Complete { limit_hit: crate::editor_conn::search::SearchComplete::from_json(&v).limit_hit },
            Err(e) if e.contains("Canceled") => SearchEnd::Cancelled,
            Err(e) => SearchEnd::Failed(e),
        };
        self.ui(SessionUpdate::SearchDone { id, end });
    }

    /// The provider's answer to the file search of a `$checkExists` request (Code-OSS
    /// `checkGlobFileExists`): `limitHit` means a file matched. A cancelled search is `false`; any
    /// other failure rejects the request, as Code-OSS passes the search error on.
    fn on_check_exists_reply(&mut self, req: u32, result: Result<Value, String>) {
        let reply = match result {
            Ok(v) => Ok(Reply::Json(Value::Bool(crate::editor_conn::search::SearchComplete::from_json(&v).limit_hit))),
            Err(e) if e.contains("Canceled") => Ok(Reply::Json(Value::Bool(false))),
            Err(e) => Err(Some(js_error("Error", &e))),
        };
        self.respond(req, reply);
    }

    fn on_replace(&mut self, id: u64, request: ReplaceRequest) {
        let mut targets: HashMap<String, Vec<Target>> = HashMap::new();
        let mut uris: Vec<UriComponents> = Vec::new();
        for (uri, t) in &request.files {
            if t.is_empty() {
                continue;
            }
            let key = uri.key();
            if !targets.contains_key(&key) {
                uris.push(uri.clone());
            }
            targets.entry(key).or_default().extend(t.iter().copied());
        }
        if uris.is_empty() {
            self.ui(SessionUpdate::ReplaceDone { id, report: ReplaceReport::default() });
            return;
        }
        let job = ReplaceJob { request, targets, remaining: uris.len(), report: ReplaceReport::default() };
        self.replaces.insert(id, job);
        for uri in uris {
            let key = uri.key();
            match self.docs.get(&key) {
                // An open document is replaced in its buffer, unsaved edits included (Code-OSS saves it after).
                Some(doc) => {
                    let (text, bom) = match decode(&doc.save_bytes()) {
                        Ok(t) => t,
                        Err(e) => {
                            self.replace_file_failed(id, &uri, e.to_string());
                            continue;
                        }
                    };
                    let version = doc.ext_version();
                    self.replace_text(id, uri, &text, bom, Some(version));
                }
                None => self.out.push(Effect::ReadFile { uri, purpose: ReadPurpose::Replace { id } }),
            }
        }
    }

    fn on_replace_read(&mut self, id: u64, uri: UriComponents, result: Result<Vec<u8>, String>) {
        if !self.replaces.contains_key(&id) {
            return;
        }
        let decoded = result.and_then(|bytes| decode(&bytes).map_err(|e| e.to_string()));
        match decoded {
            Ok((text, bom)) => self.replace_text(id, uri, &text, bom, None),
            Err(e) => self.replace_file_failed(id, &uri, e),
        }
    }

    /// Replace in one file's text and write it; `open` is the open document's version the text came from.
    fn replace_text(&mut self, id: u64, uri: UriComponents, text: &str, bom: bool, open: Option<u64>) {
        let key = uri.key();
        let Some(job) = self.replaces.get(&id) else { return };
        let targets = job.targets.get(&key).cloned().unwrap_or_default();
        match crate::editor::search::replace_in_text(text, &job.request.options, &job.request.replacement, &targets) {
            Ok(r) if r.replaced == 0 => {
                if let Some(job) = self.replaces.get_mut(&id) {
                    job.report.skipped += r.skipped;
                }
                self.replace_file_done(id);
            }
            Ok(r) => {
                let mut bytes = Vec::with_capacity(r.text.len() + 3);
                if bom {
                    bytes.extend_from_slice("\u{feff}".as_bytes());
                }
                bytes.extend_from_slice(r.text.as_bytes());
                let token = self.token();
                let write = ReplaceWrite { id, key, replaced: r.replaced, skipped: r.skipped, open: open.map(|v| (v, r.text)) };
                self.replace_writes.insert(token, write);
                self.out.push(Effect::WriteFile { uri, bytes, token, expect: None });
            }
            Err(e) => self.replace_file_failed(id, &uri, e),
        }
    }

    fn on_replace_written(&mut self, uri: &UriComponents, write: ReplaceWrite, result: Result<(), String>) {
        match result {
            Ok(()) => {
                if let Some(job) = self.replaces.get_mut(&write.id) {
                    job.report.replaced += write.replaced;
                    job.report.skipped += write.skipped;
                    job.report.files += 1;
                }
                // The buffer takes the new text only now that it is on disk, and only if nobody typed meanwhile;
                // otherwise the watcher reports the change like any other.
                if let Some((version, text)) = write.open
                    && self.docs.get(&write.key).is_some_and(|d| d.ext_version() == version) {
                        self.reset_doc(&write.key, &text, None);
                        self.ui(SessionUpdate::Dirty { uri: uri.clone(), dirty: false });
                        self.ui(SessionUpdate::Saved { uri: uri.clone() });
                    }
                self.replace_file_done(write.id);
            }
            Err(e) => {
                if let Some(job) = self.replaces.get_mut(&write.id) {
                    job.report.skipped += write.replaced + write.skipped;
                    job.report.failures.push((uri.path.clone(), e));
                }
                self.replace_file_done(write.id);
            }
        }
    }

    fn replace_file_failed(&mut self, id: u64, uri: &UriComponents, error: String) {
        if let Some(job) = self.replaces.get_mut(&id) {
            job.report.skipped += job.targets.get(&uri.key()).map_or(0, Vec::len);
            job.report.failures.push((uri.path.clone(), error));
        }
        self.replace_file_done(id);
    }

    fn replace_file_done(&mut self, id: u64) {
        let finished = match self.replaces.get_mut(&id) {
            Some(job) => {
                job.remaining = job.remaining.saturating_sub(1);
                job.remaining == 0
            }
            None => false,
        };
        if finished
            && let Some(job) = self.replaces.remove(&id) {
                self.ui(SessionUpdate::ReplaceDone { id, report: job.report });
            }
    }

    // ---- syntax highlighting ------------------------------------------------------------------

    /// Turns what [`Highlights`] asks for into effects. `like` is any URI of the server: grammar files live on
    /// the same machine as the document.
    fn run_highlight_actions(&mut self, like: &UriComponents, actions: Vec<HighlightAction>) {
        for action in actions {
            match action {
                HighlightAction::Read { scope, path } => {
                    let uri = UriComponents::remote(&like.authority, &path);
                    self.out.push(Effect::ReadFile { uri, purpose: ReadPurpose::Grammar { scope } });
                }
                HighlightAction::Job(job) => self.out.push(Effect::Highlight(job)),
                HighlightAction::Off { key, why } => tracing::debug!("ember-editor: no colours for {key}: {why}"),
            }
        }
    }

    fn highlight_build(&mut self, key: &str) {
        let Some(doc) = self.docs.get(key) else { return };
        let (text, version) = (doc.lines().join("\n"), doc.widget_version());
        if let Some(job) = self.highlights.build_job(key, text, version) {
            self.out.push(Effect::Highlight(job));
        }
    }

    /// A document was opened, or its text replaced (reload, resync): colour it from the start.
    fn highlight_open(&mut self, key: &str) {
        let Some(doc) = self.docs.get(key) else { return };
        let (language, like) = (doc.language_id.clone(), doc.uri.clone());
        let (actions, ready) = self.highlights.open(key, &language);
        self.run_highlight_actions(&like, actions);
        if ready {
            self.highlight_build(key);
        }
    }

    fn highlight_edit(&mut self, key: &str, version: u32, range: WidgetRange, text: &str) {
        if let Some(job) = self.highlights.edit(key, range, text, version) {
            self.out.push(Effect::Highlight(job));
        }
    }

    fn on_grammar_read(&mut self, scope: &str, uri: &UriComponents, result: Result<Vec<u8>, String>) {
        let result = result.and_then(|bytes| {
            if bytes.len() as u64 > crate::editor::textmate::MAX_GRAMMAR_BYTES {
                return Err("the grammar file is too large".to_owned());
            }
            String::from_utf8(bytes).map_err(|_| "not UTF-8".to_owned())
        });
        let (actions, ready) = self.highlights.grammar_read(scope, &uri.path, result);
        self.run_highlight_actions(uri, actions);
        for key in ready {
            self.highlight_build(&key);
        }
    }

    fn on_highlighted(&mut self, output: HighlightOutput) {
        if !self.highlights.accept(&output) {
            return;
        }
        let key = output.key.clone();
        // Runs written against a version the document has not reached cannot be right, and ones far behind it
        // are past what the widget can move them across: neither is shown.
        if let Some(doc) = self.docs.get(&key) {
            let current = doc.widget_version();
            if output.problem.is_none() && (output.version > current || current - output.version > MAX_SPAN_VERSION_LAG) {
                tracing::debug!("ember-editor: dropped runs for version {} of {key} (document at {current})", output.version);
                return;
            }
        }
        match output.problem {
            Some(Problem::Rebuild) => {
                self.highlights.rebuild(&key);
                self.highlight_build(&key);
            }
            Some(Problem::Off(why)) => {
                tracing::debug!("ember-editor: no colours for {key}: {why}");
                self.highlights.turn_off(&key);
                self.textmate_runs.remove(&key);
                self.emit_syntax(&key);
            }
            None => {
                self.textmate_runs.insert(key.clone(), (output.version, output.window, output.runs));
                self.emit_syntax(&key);
            }
        }
    }

    fn on_files_changed(&mut self, changes: Vec<FileChange>) {
        let mut reload_shared: HashSet<String> = HashSet::new();
        for c in changes {
            if let Some((uri, extension_id, generation)) = self.storage.shared_extension_for_path(&c.resource.path) {
                if reload_shared.insert(extension_id.clone()) {
                    self.out.push(Effect::ReloadSharedStorage { uri, extension_id, generation });
                }
                continue;
            }
            // Match by path: the server's URI transformer decides the authority it sends back.
            let Some(uri) = self.docs.values().find(|d| d.uri.path == c.resource.path).map(|d| d.uri.clone()) else { continue };
            match c.kind {
                FileChangeType::Deleted => self.ui(SessionUpdate::ExternalChange { uri, change: ExternalChange::Deleted }),
                FileChangeType::Updated | FileChangeType::Added => {
                    self.out.push(Effect::ReadFile { uri, purpose: ReadPurpose::Reload })
                }
            }
        }
    }

    /// Replace a document's content wholesale (reload from disk, resync). `encoding: None` keeps the
    /// current encoding.
    fn reset_doc(&mut self, key: &str, text: &str, encoding: Option<Encoding>) {
        self.replace_doc(key, |doc, generation| {
            let encoding = encoding.unwrap_or_else(|| doc.encoding());
            doc.reset(text, encoding, generation)
        });
    }

    /// Replace a document's content with what `replace` puts in it, as a new widget generation: the
    /// extension host is re-announced, the overlays of the old text end, and the widget gets `SetText`.
    fn replace_doc(&mut self, key: &str, replace: impl FnOnce(&mut OpenDocument, u64) -> Vec<Call>) {
        let generation = next_generation();
        let Some(doc) = self.docs.get_mut(key) else { return };
        let calls = replace(doc, generation);
        let (uri, widget_text) = (doc.uri.clone(), doc.widget_text());
        for c in calls {
            self.rpc(c);
        }
        for (handle, cache_id) in self.lenses.close(key) {
            self.rpc(exthost::release_code_lenses(handle, cache_id));
        }
        self.textmate_runs.remove(key);
        if let Some(sem) = self.semantic.remove(key)
            && let Some((handle, result_id)) = sem.last_result {
                self.rpc(exthost::release_document_semantic_tokens(handle, result_id));
            }
        let fold_inflight: Vec<(String, i64)> = self.folding_inflight.keys().filter(|(d, _)| d == key).cloned().collect();
        for k in fold_inflight {
            if let Some(t) = self.folding_inflight.remove(&k) {
                self.cancel(vec![t]);
            }
        }
        let sem_inflight: Vec<(String, i64)> = self.semantic_inflight.keys().filter(|(d, _)| d == key).cloned().collect();
        for k in sem_inflight {
            if let Some(t) = self.semantic_inflight.remove(&k) {
                self.cancel(vec![t]);
            }
        }
        if let Some(st) = self.inline.get_mut(key) {
            let tokens = st.cancel();
            self.cancel(tokens);
        }
        self.end_ghost(key, EndReason::Ignored { user_typing_disagreed: false });
        let (tokens, shown) = self.hover.end_for(key);
        self.cancel(tokens);
        if shown.is_some() {
            self.ui(SessionUpdate::HoverHidden { uri: uri.clone() });
        }
        self.ids.forget_document(key);
        self.ui(SessionUpdate::Command { uri, command: WidgetCommand::SetText { generation, text: widget_text } });
        self.emit_format(key);
        self.folds.entry(key.to_owned()).or_default().providers.clear();
        self.emit_folds(key);
        self.highlight_open(key);
        self.send_tab_model();
        self.schedule_codelens(key, Duration::ZERO);
        self.schedule_folding(key, Duration::ZERO);
        self.schedule_semantic(key, Duration::ZERO);
        self.touched.insert(key.to_owned());
    }

    // ---- timers and decoration flush ----------------------------------------------------------

    fn run_timers(&mut self) {
        let now = self.now;
        if self.log_poll.take_due(now) {
            self.poll_log_channel();
        }
        self.run_format_save_deadlines();
        let due_inline: Vec<String> =
            self.inline.iter_mut().filter_map(|(k, s)| s.debounce.take_due(now).then(|| k.clone())).collect();
        for k in due_inline {
            self.fire_inline(&k);
        }
        let due_lens: Vec<String> =
            self.codelens_due.iter_mut().filter_map(|(k, d)| d.take_due(now).then(|| k.clone())).collect();
        for k in due_lens {
            self.fire_codelens(&k);
        }
        let due_fold: Vec<String> =
            self.folding_due.iter_mut().filter_map(|(k, d)| d.take_due(now).then(|| k.clone())).collect();
        for k in due_fold {
            self.fire_folding(&k);
        }
        let due_sem: Vec<String> =
            self.semantic_due.iter_mut().filter_map(|(k, d)| d.take_due(now).then(|| k.clone())).collect();
        for k in due_sem {
            self.fire_semantic(&k);
        }
        let mut next_tok = self.next_token;
        let tick = self.storage.on_tick(now, || {
            next_tok += 1;
            next_tok
        });
        self.next_token = next_tok;
        for write in tick.writes {
            self.out.push(Effect::WriteStorage { uri: write.uri, bytes: write.bytes, token: write.token });
        }
        for read in tick.reads {
            self.out.push(Effect::ReadStorage {
                uri: read.uri,
                shared: read.key.shared,
                extension_id: read.key.extension_id,
            });
        }
        self.debug_tick();
    }

    /// The `Decorations` prop of every document whose decorations may have changed.
    fn flush_decorations(&mut self) {
        let touched = std::mem::take(&mut self.touched);
        for key in touched {
            let Some(doc) = self.docs.get(&key) else { continue };
            let version = doc.widget_version();
            let mut decorations = self.diagnostics.decorations(&key, version, doc.lines(), &mut self.ids);
            decorations.extend(self.lenses.decorations(&key, version, doc.lines(), &mut self.ids));
            let mut live_hover = HashSet::new();
            if let Some(range) = self.hover.active_range(&key) {
                let clamped = crate::editor::coords::clamp_range(doc.lines(), range);
                let id = self.ids.id(
                    IdSpace::HoverAnchor,
                    &key,
                    &format!("hover|{}:{}..{}:{}", range.start.line, range.start.col, range.end.line, range.end.col),
                );
                live_hover.insert(id.get());
                decorations.push(Decoration {
                    id,
                    version,
                    kind: DecorationKind::HoverAnchor,
                    severity: None,
                    color: 0,
                    range: clamped,
                    text: String::new(),
                });
            }
            self.ids.retain(IdSpace::HoverAnchor, &key, &live_hover);
            if let Some(g) = self.inline.get(&key).and_then(|s| s.ghost.as_ref())
                && !g.text.is_empty() {
                    decorations.push(Decoration {
                        id: g.id,
                        version,
                        kind: DecorationKind::GhostText,
                        severity: None,
                        color: 0,
                        range: WidgetRange::empty(g.pos),
                        text: g.text.clone(),
                    });
                }
            decorations.sort_by(|a, b| a.range.cmp(&b.range).then(a.kind.cmp(&b.kind)).then(a.id.cmp(&b.id)));
            let (uri, generation) = (doc.uri.clone(), doc.generation());
            self.out.push(Effect::Ui(SessionUpdate::Decorations { uri, generation, decorations }));
        }
    }
}

#[cfg(test)]
mod fr_l31_43_tests {
    use super::*;

    #[test]
    fn fr_l31_43_a_theme_change_reaches_the_host() {
        let now = Instant::now();
        let mut core = SessionCore::new(LanguageRegistry::from_extensions(&[]), CoreOptions::default(), now);
        for dark in [false, true] {
            let fx = core.handle(now, Input::SetColorTheme { dark });
            let calls: Vec<_> = fx
                .iter()
                .filter_map(|e| match e {
                    Effect::Rpc { call, .. } => Some(call.clone()),
                    _ => None,
                })
                .collect();
            assert_eq!(calls, vec![crate::editor_conn::exthost::color_theme_call(dark)]);
        }
    }
}
