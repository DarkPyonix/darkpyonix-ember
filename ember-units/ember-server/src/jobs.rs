//! Node jobs started for sessions, and the report of their end into the session (SPEC FR-X4).
//!
//! - **Start.** A session's agent asks for a job through the A2A runtime API ([`api`],
//!   `ember-a2a job start`). The server sends `JobStart` (FR-X9m) to the session's current
//!   computer and records the job (computer id, job id, session id, ...) in the A2A store. The job
//!   belongs to that computer: a later switch of the session changes nothing about it.
//! - **Follow.** While a computer has a job without a report, one follower holds a `NodeEvents`
//!   subscription to it from the last `seq` handled (kept in the store) and ends when the last
//!   such job is reported. Right after each subscription, and every reconcile interval while it
//!   lasts, it reads `JobList` and settles each unreported job: finished is reported with its
//!   `JobGet` tail, absent is reported lost (the node restarted or the job was removed), running
//!   waits. A dropped stream or an unreachable computer is retried after the retry time; a removed
//!   computer has its jobs reported lost.
//! - **Report.** [`A2a::deliver_job_report`] stores the report in the transaction that marks the
//!   job reported (exactly once) and delivers it through the A2A queue: an idle session is woken,
//!   a busy one gets it at its turn end.
//! - **Restart.** [`SessionJobs::start`] follows again every computer with an unreported job.

pub mod api;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ember_network::work::client::WorkClient;
use ember_network::work::{job_start, node_event, Argv, JobInfo, JobStart, JobState, RefusalCode};
use tokio::sync::mpsc;

use crate::a2a::{A2a, SessionJob};
use crate::computers::{Computers, LOCAL};
use crate::session::Sessions;
use crate::store::now_ms;

/// Bytes of a job's output tail put in its report.
pub const REPORT_TAIL_BYTES: usize = 4096;

/// Timings of the followers.
#[derive(Debug, Clone, Copy)]
pub struct JobTimes {
    /// How often a follower reads `JobList` while it is subscribed (default 60 s).
    pub reconcile: Duration,
    /// How long a follower waits before it subscribes again (default 5 s).
    pub retry: Duration,
}

impl Default for JobTimes {
    fn default() -> JobTimes {
        JobTimes { reconcile: Duration::from_secs(60), retry: Duration::from_secs(5) }
    }
}

/// How the jobs service reaches computers. [`ComputersJobs`] is the server's; tests give fakes.
pub trait JobComputers: Send + Sync {
    /// The session's current computer: its id and name.
    fn current(&self, session_id: &str) -> Result<(String, String), String>;
    /// The work client of `computer_id`; `Ok(None)` when the computer is no longer registered.
    fn work(&self, computer_id: &str) -> Result<Option<WorkClient>, String>;
}

/// [`JobComputers`] over the server's [`Computers`].
pub struct ComputersJobs {
    pub computers: Arc<Computers>,
    pub sessions: Arc<Sessions>,
}

impl JobComputers for ComputersJobs {
    fn current(&self, session_id: &str) -> Result<(String, String), String> {
        let c = self.computers.current(&self.sessions, session_id).map_err(|e| format!("{e:#}"))?;
        Ok((c.computer.id, c.computer.name))
    }

    fn work(&self, computer_id: &str) -> Result<Option<WorkClient>, String> {
        if computer_id != LOCAL && matches!(self.computers.registry().get(computer_id), Ok(None)) {
            return Ok(None);
        }
        self.computers.work(computer_id).map(Some).map_err(|e| format!("{e:#}"))
    }
}

/// What an agent asks for.
#[derive(Debug, Clone, Default)]
pub struct NewJob {
    /// Run by the node's shell. Exactly one of `command` and `argv`.
    pub command: Option<String>,
    pub argv: Option<Vec<String>>,
    /// Absolute, or relative to the session's directory; `None` is the session's directory.
    pub cwd: Option<String>,
    pub label: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum JobError {
    #[error("{0}")]
    BadRequest(String),
    #[error("session {0} not found")]
    SessionNotFound(String),
    #[error("the computer refused the job ({code:?}): {message}")]
    Refused { code: RefusalCode, message: String },
    #[error("computer {0} is unreachable: {1}")]
    Unreachable(String, String),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// How a job ended, for its report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobEnd {
    /// Exited with this status (`None` when the node could not know it).
    Exited(Option<i32>),
    Signaled(i32),
    /// The server can no longer learn its end: why.
    Lost(String),
}

/// The report text of `job`'s end. `info` is the node's last view of it, when there is one.
pub fn build_job_report(job: &SessionJob, end: &JobEnd, info: Option<&JobInfo>, tail: &str) -> String {
    let how = match end {
        JobEnd::Exited(Some(code)) => format!("exited with status {code}"),
        JobEnd::Exited(None) => "exited (status unknown)".to_string(),
        JobEnd::Signaled(signal) => format!("was ended by signal {signal}"),
        JobEnd::Lost(why) => format!("is lost: {why}"),
    };
    let mut out = format!("Job {} on computer {} {how}.\n", job.id, job.computer_name);
    if let Some(label) = &job.label {
        out.push_str(&format!("Label: {label}\n"));
    }
    out.push_str(&format!("Command: {}\n", job.command));
    out.push_str(&format!("Directory: {}\n", job.cwd));
    if let Some(i) = info {
        if let Some(finished) = i.finished_ms {
            let secs = finished.saturating_sub(i.started_ms) / 1000;
            out.push_str(&format!("Ran for: {}\n", duration_text(secs)));
        }
    }
    let tail = tail_end(tail, REPORT_TAIL_BYTES);
    if tail.trim().is_empty() {
        out.push_str("Output: none kept");
    } else {
        match info {
            Some(i) if i.output_bytes as usize > tail.len() => {
                out.push_str(&format!("Output (last {} of {} bytes):\n{tail}", tail.len(), i.output_bytes))
            }
            _ => out.push_str(&format!("Output:\n{tail}")),
        }
    }
    out
}

fn duration_text(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => format!("{} min {} s", s / 60, s % 60),
        s => format!("{} h {} min", s / 3600, (s % 3600) / 60),
    }
}

/// The last `max` bytes of `text` at most, cut at a character boundary.
fn tail_end(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// True when `path` is absolute on a node whose `std::env::consts::OS` is `os`: on Windows a drive
/// path (`C:\work`, `C:/work`) or a UNC path (`\\host\share`), elsewhere a path starting with `/`.
pub fn node_path_is_absolute(os: &str, path: &str) -> bool {
    if os == "windows" {
        let b = path.as_bytes();
        let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/');
        drive || path.starts_with("\\\\") || path.starts_with("//")
    } else {
        path.starts_with('/')
    }
}

/// The job directory for `given` on a node whose OS is `os`: `given` when the node reads it as
/// absolute, else joined to the session directory `base` with the node's separator. On Windows a
/// drive-relative path (rooted with no drive, `\work` or `/work`, or a drive with no root,
/// `C:work`) is neither, so it is refused with the reason, never joined.
pub fn node_path(os: &str, base: &str, given: &str) -> Result<String, String> {
    if node_path_is_absolute(os, given) {
        return Ok(given.to_string());
    }
    if os == "windows" {
        let b = given.as_bytes();
        if b.first().is_some_and(|c| *c == b'\\' || *c == b'/') {
            return Err(format!("cwd {given} names no drive; give C:{given} or a relative path"));
        }
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            let (drive, rest) = given.split_at(2);
            return Err(format!("cwd {given} has a drive but no root; give {drive}\\{rest} or a relative path"));
        }
    }
    let sep = if os == "windows" { '\\' } else { '/' };
    let base = base.trim_end_matches(|c| c == '/' || (os == "windows" && c == '\\'));
    Ok(format!("{base}{sep}{given}"))
}

fn end_of(info: &JobInfo) -> Option<JobEnd> {
    let exit = info.exit.as_ref();
    match JobState::try_from(info.state).unwrap_or(JobState::Unspecified) {
        JobState::Exited => Some(JobEnd::Exited(exit.and_then(|e| e.code))),
        JobState::Signaled => Some(match exit.and_then(|e| e.signal) {
            Some(signal) => JobEnd::Signaled(signal),
            None => JobEnd::Exited(exit.and_then(|e| e.code)),
        }),
        JobState::Running | JobState::Unspecified => None,
    }
}

const LOST_ON_NODE: &str = "the computer no longer has this job (its node restarted, which ends its jobs, or the job was removed)";
const LOST_COMPUTER: &str = "the computer was removed from Ember";

/// The jobs service (FR-X4).
pub struct SessionJobs {
    a2a: Arc<A2a>,
    sessions: Arc<Sessions>,
    computers: Arc<dyn JobComputers>,
    times: JobTimes,
    /// Computers with a running follower.
    followers: Mutex<HashSet<String>>,
}

impl SessionJobs {
    pub fn new(a2a: Arc<A2a>, sessions: Arc<Sessions>, computers: Arc<dyn JobComputers>, times: JobTimes) -> Arc<SessionJobs> {
        Arc::new(SessionJobs { a2a, sessions, computers, times, followers: Mutex::new(HashSet::new()) })
    }

    /// Follow every computer that has an unreported job (at server start). Call inside the runtime,
    /// after [`A2a::start`], so a report can be delivered.
    pub fn start(self: &Arc<Self>) {
        match self.a2a.store().computers_with_open_jobs() {
            Ok(ids) => {
                for id in ids {
                    self.ensure_follow(&id);
                }
            }
            Err(e) => tracing::error!("listing the computers with open jobs failed: {e:#}"),
        }
    }

    /// The jobs started for `session`, oldest first.
    pub fn list(&self, session: &str) -> Result<Vec<SessionJob>, JobError> {
        Ok(self.a2a.store().session_jobs(session)?)
    }

    /// Starts a job for `session` on its current computer and follows it to its end.
    pub async fn start_job(self: &Arc<Self>, session: &str, new: NewJob) -> Result<SessionJob, JobError> {
        let rec = self
            .sessions
            .store()
            .session(session)
            .map_err(JobError::Other)?
            .ok_or_else(|| JobError::SessionNotFound(session.to_string()))?;
        let (program, command) = match (new.command, new.argv) {
            (Some(c), None) if !c.trim().is_empty() => (job_start::Program::Shell(c.clone()), c),
            (None, Some(args)) if args.first().is_some_and(|a| !a.is_empty()) => {
                let joined = args.join(" ");
                (job_start::Program::Argv(Argv { args }), joined)
            }
            (Some(_), Some(_)) => return Err(JobError::BadRequest("give command or argv, not both".into())),
            _ => return Err(JobError::BadRequest("give a command or an argv that names a program".into())),
        };
        let label = new.label.filter(|l| !l.trim().is_empty()).unwrap_or_else(|| format!("session {session}"));
        let (computer, computer_name) = self.computers.current(session).map_err(|e| JobError::Other(anyhow::anyhow!(e)))?;
        let work = match self.computers.work(&computer) {
            Ok(Some(w)) => w,
            Ok(None) => return Err(JobError::BadRequest(format!("computer {computer} is not registered"))),
            Err(e) => return Err(JobError::Unreachable(computer_name, e)),
        };
        let cwd = match new.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
            None => rec.cwd.clone(),
            Some(c) => {
                // The node's platform reads the path, never this server's.
                let os = work.describe().await.map_err(|e| JobError::Unreachable(computer_name.clone(), e.to_string()))?.os;
                node_path(&os, &rec.cwd, c).map_err(JobError::BadRequest)?
            }
        };
        let start = JobStart {
            program: Some(program),
            cwd: cwd.clone(),
            label: Some(label.clone()),
            ..Default::default()
        };
        let info = work.job_start(start).await.map_err(|e| match e.code() {
            Some(code) => JobError::Refused { code, message: e.to_string() },
            None => JobError::Unreachable(computer_name.clone(), e.to_string()),
        })?;
        let job = SessionJob {
            id: info.id.clone(),
            computer: computer.clone(),
            computer_name,
            session_id: session.to_string(),
            label: Some(label),
            command,
            cwd,
            started_at: now_ms(),
            reported_at: None,
        };
        self.a2a.store().insert_session_job(&job)?;
        self.ensure_follow(&computer);
        // A job that ended before its record existed was skipped by a running follower: settle it
        // now. The report is stored once whichever of the two gets there first.
        match work.job(&job.id, Some(REPORT_TAIL_BYTES as u64)).await {
            Ok(detail) => {
                if let Some(i) = detail.job.as_ref() {
                    self.settle(&computer, &job, Some(i), &detail.tail).await;
                }
            }
            Err(e) => tracing::debug!(computer = %computer, job = %job.id, "reading a new job failed: {e}"),
        }
        Ok(job)
    }

    /// Starts a follower for `computer` unless one runs.
    fn ensure_follow(self: &Arc<Self>, computer: &str) {
        if !self.followers.lock().unwrap().insert(computer.to_string()) {
            return;
        }
        let (this, computer) = (self.clone(), computer.to_string());
        tokio::spawn(async move { this.follow(computer).await });
    }

    /// True (and the follower deregistered) when `computer` has no unreported job left. Checked
    /// under the followers lock, so a job recorded meanwhile starts a new follower.
    fn done_following(&self, computer: &str) -> bool {
        let mut followers = self.followers.lock().unwrap();
        match self.a2a.store().open_jobs(computer) {
            Ok(open) if open.is_empty() => {
                followers.remove(computer);
                true
            }
            _ => false,
        }
    }

    async fn follow(self: Arc<Self>, computer: String) {
        loop {
            if self.done_following(&computer) {
                return;
            }
            let work = match self.computers.work(&computer) {
                Ok(Some(w)) => w,
                Ok(None) => {
                    self.report_all_lost(&computer, LOST_COMPUTER).await;
                    continue;
                }
                Err(e) => {
                    tracing::debug!(computer = %computer, "job follower cannot reach the computer: {e}");
                    tokio::time::sleep(self.times.retry).await;
                    continue;
                }
            };
            let after = self.a2a.store().job_event_offset(&computer).ok().flatten();
            // The stored boot_id names the run the seq counts in: a node that restarted since
            // starts the stream at its first event (FR-X9m).
            let resume = after.as_ref().map(|(boot, seq)| (boot.as_str(), *seq));
            let mut stream = match work.node_events(resume.map(|(b, _)| b), resume.map_or(0, |(_, s)| s)).await {
                Ok(s) => s,
                Err(e) => {
                    tracing::debug!(computer = %computer, "subscribing to node events failed: {e}");
                    tokio::time::sleep(self.times.retry).await;
                    continue;
                }
            };
            // The stream is read by a task of its own (its `next` is not cancel safe); aborting the
            // task drops the stream, which ends the subscription on the node.
            let (tx, mut rx) = mpsc::channel(64);
            let reader = tokio::spawn(async move {
                while let Ok(Some(event)) = stream.next().await {
                    if tx.send(event).await.is_err() {
                        return;
                    }
                }
            });
            self.reconcile(&computer, &work).await;
            let mut tick = tokio::time::interval(self.times.reconcile);
            tick.tick().await;
            let mut boot = after.map(|(b, _)| b);
            loop {
                if self.done_following(&computer) {
                    reader.abort();
                    return;
                }
                tokio::select! {
                    event = rx.recv() => {
                        let Some(event) = event else { break };
                        if boot.as_deref().is_some_and(|b| b != event.boot_id) {
                            // The node restarted: what this subscription skipped is settled from
                            // its job list.
                            self.reconcile(&computer, &work).await;
                        }
                        boot = Some(event.boot_id.clone());
                        if let Some(node_event::Kind::JobFinished(f)) = &event.kind {
                            if let Some(info) = &f.job {
                                self.finished_event(&computer, info, &f.tail).await;
                            }
                        }
                        if let Err(e) = self.a2a.store().set_job_event_offset(&computer, &event.boot_id, event.seq) {
                            tracing::warn!(computer = %computer, "storing the node event offset failed: {e:#}");
                        }
                    }
                    _ = tick.tick() => self.reconcile(&computer, &work).await,
                }
            }
            reader.abort();
            tracing::debug!(computer = %computer, "node event stream ended; subscribing again");
            tokio::time::sleep(self.times.retry).await;
        }
    }

    /// A `job_finished` event: reported when the server started that job and has not reported it.
    async fn finished_event(&self, computer: &str, info: &JobInfo, tail: &str) {
        let open = self.a2a.store().open_jobs(computer).unwrap_or_default();
        if let Some(job) = open.iter().find(|j| j.id == info.id) {
            self.settle(computer, job, Some(info), tail).await;
        }
    }

    /// Settles every unreported job of `computer` from the node's job list.
    async fn reconcile(&self, computer: &str, work: &WorkClient) {
        let open = match self.a2a.store().open_jobs(computer) {
            Ok(open) if !open.is_empty() => open,
            _ => return,
        };
        let listed = match work.jobs().await {
            Ok(listed) => listed,
            Err(e) => {
                tracing::debug!(computer = %computer, "listing the node's jobs failed: {e}");
                return;
            }
        };
        for job in &open {
            match listed.iter().find(|i| i.id == job.id) {
                None => self.report(computer, job, &JobEnd::Lost(LOST_ON_NODE.into()), None, "").await,
                Some(info) if end_of(info).is_some() => match work.job(&job.id, Some(REPORT_TAIL_BYTES as u64)).await {
                    Ok(detail) => {
                        let info = detail.job.as_ref().unwrap_or(info);
                        self.settle(computer, job, Some(info), &detail.tail).await;
                    }
                    Err(e) if e.code() == Some(RefusalCode::NotFound) => {
                        self.report(computer, job, &JobEnd::Lost(LOST_ON_NODE.into()), None, "").await
                    }
                    Err(e) => tracing::debug!(computer = %computer, job = %job.id, "reading a finished job failed: {e}"),
                },
                Some(_) => {}
            }
        }
    }

    /// Reports `job` when `info` shows it finished.
    async fn settle(&self, computer: &str, job: &SessionJob, info: Option<&JobInfo>, tail: &str) {
        if let Some(end) = info.and_then(end_of) {
            self.report(computer, job, &end, info, tail).await;
        }
    }

    async fn report_all_lost(&self, computer: &str, why: &str) {
        for job in self.a2a.store().open_jobs(computer).unwrap_or_default() {
            self.report(computer, &job, &JobEnd::Lost(why.into()), None, "").await;
        }
    }

    async fn report(&self, computer: &str, job: &SessionJob, end: &JobEnd, info: Option<&JobInfo>, tail: &str) {
        let text = build_job_report(job, end, info, tail);
        if let Err(e) = self.a2a.deliver_job_report(computer, &job.id, &text).await {
            tracing::warn!(computer = %computer, job = %job.id, "storing a job report failed: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_network::work::ExitStatus;

    fn job() -> SessionJob {
        SessionJob {
            id: "j1".into(),
            computer: "pi-1".into(),
            computer_name: "pi".into(),
            session_id: "s1".into(),
            label: Some("nightly".into()),
            command: "make all".into(),
            cwd: "/w".into(),
            started_at: 0,
            reported_at: None,
        }
    }

    fn info(state: JobState, code: Option<i32>, signal: Option<i32>, bytes: u64) -> JobInfo {
        JobInfo {
            id: "j1".into(),
            state: state as i32,
            exit: Some(ExitStatus { code, signal }),
            started_ms: 1_000,
            finished_ms: Some(126_000),
            output_bytes: bytes,
            ..Default::default()
        }
    }

    #[test]
    fn fr_x4_node_paths_follow_the_node_os() {
        for abs in [r"C:\work", "C:/work", r"\\host\share\w", "d:\\"] {
            assert!(node_path_is_absolute("windows", abs), "{abs}");
            assert_eq!(node_path("windows", r"C:\proj", abs).as_deref(), Ok(abs));
            assert!(!node_path_is_absolute("linux", abs), "{abs} on linux");
        }
        assert_eq!(node_path("windows", r"C:\proj\", "build").as_deref(), Ok(r"C:\proj\build"));
        // Drive-relative on Windows: refused with the reason, never joined.
        assert_eq!(
            node_path("windows", r"C:\proj", r"\work"),
            Err(r"cwd \work names no drive; give C:\work or a relative path".to_string())
        );
        assert_eq!(
            node_path("windows", r"C:\proj", "/work"),
            Err("cwd /work names no drive; give C:/work or a relative path".to_string())
        );
        assert_eq!(
            node_path("windows", r"C:\proj", "C:work"),
            Err(r"cwd C:work has a drive but no root; give C:\work or a relative path".to_string())
        );
        assert!(!node_path_is_absolute("windows", "/work") && !node_path_is_absolute("windows", "C:work"));
        assert_eq!(node_path("linux", "/w/acme", "/srv/x").as_deref(), Ok("/srv/x"));
        assert_eq!(node_path("macos", "/w/acme/", "build").as_deref(), Ok("/w/acme/build"));
        assert_eq!(node_path("linux", "/w/acme", r"C:\work").as_deref(), Ok(r"/w/acme/C:\work"));
    }

    #[test]
    fn fr_x4_the_report_says_how_the_job_ended() {
        let exited = info(JobState::Exited, Some(2), None, 5);
        let text = build_job_report(&job(), &end_of(&exited).unwrap(), Some(&exited), "fail\n");
        assert!(text.starts_with("Job j1 on computer pi exited with status 2.\n"), "{text}");
        for line in ["Label: nightly\n", "Command: make all\n", "Directory: /w\n", "Ran for: 2 min 5 s\n", "Output:\nfail\n"] {
            assert!(text.contains(line), "{line:?} missing: {text}");
        }
        let killed = info(JobState::Signaled, None, Some(15), 10_000);
        let long = "é".repeat(3000);
        let text = build_job_report(&job(), &end_of(&killed).unwrap(), Some(&killed), &long);
        assert!(text.starts_with("Job j1 on computer pi was ended by signal 15.\n"), "{text}");
        let shown = text.split_once("bytes):\n").expect("a cut tail names its size").1;
        assert!(shown.len() <= REPORT_TAIL_BYTES && shown.chars().all(|c| c == 'é'), "{}", shown.len());
        assert!(text.contains(&format!("Output (last {} of 10000 bytes):\n", shown.len())), "{text}");
        let lost = build_job_report(&job(), &JobEnd::Lost(LOST_ON_NODE.into()), None, "");
        assert!(lost.starts_with("Job j1 on computer pi is lost: the computer no longer has this job"), "{lost}");
        assert!(lost.ends_with("Output: none kept") && !lost.contains("Ran for"), "{lost}");
        assert_eq!(end_of(&info(JobState::Running, None, None, 0)), None);
    }
}
