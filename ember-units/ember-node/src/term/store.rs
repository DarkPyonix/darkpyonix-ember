//! Session metadata on disk: `<state dir>/terms/<id>.json` (one [`TermRecord`] per session) and
//! `<id>.snap` (a screen snapshot written on a graceful node shutdown). The directory is created
//! `0700`. The keepers' unix sockets are not here: they are `pty-<id prefix>.sock` in the per-user
//! socket directory ([`Store::socket_path`], SPEC FR-D3a), short whatever the state dir is.

use std::io;
use std::path::{Path, PathBuf};

use super::session::TermRecord;

pub struct Store {
    dir: PathBuf,
    /// The keepers' socket directory; `None`: the per-user socket directory (SPEC FR-D3a).
    #[cfg_attr(not(unix), allow(dead_code))]
    sockets: Option<PathBuf>,
}

impl Store {
    pub fn open(state_dir: &Path, sockets: Option<PathBuf>) -> io::Result<Self> {
        let dir = state_dir.join("terms");
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(state_dir, std::fs::Permissions::from_mode(0o700));
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self { dir, sockets })
    }

    fn record_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    fn snapshot_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.snap"))
    }

    /// The keeper socket of session `id`: `pty-<first 12 characters of id>.sock` in the given
    /// socket directory, else the per-user one (SPEC FR-D3a). Session ids are random, so the prefix does not collide
    /// between nodes that share the directory. Fails with an error naming the path and the limit
    /// when it would not fit `sun_path`.
    #[cfg(unix)]
    pub fn socket_path(&self, id: &str) -> io::Result<PathBuf> {
        let name = format!("pty-{}.sock", &id[..12.min(id.len())]);
        Ok(ember_platform::socket::socket_path_or_default(self.sockets.as_deref(), &name)?)
    }

    /// Keepers are unix-only.
    #[cfg(not(unix))]
    pub fn socket_path(&self, _id: &str) -> io::Result<PathBuf> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "PTY keeper is only supported on Unix"))
    }

    fn write_atomic(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        std::fs::write(&tmp, data)?;
        std::fs::rename(&tmp, path)
    }

    pub fn save(&self, rec: &TermRecord) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(rec).map_err(io::Error::other)?;
        self.write_atomic(&self.record_path(&rec.id), &json)
    }

    /// Every readable record; unreadable files are skipped with a warning.
    pub fn load_all(&self) -> Vec<TermRecord> {
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return Vec::new() };
        let mut out = Vec::new();
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            match std::fs::read(&p).map_err(|e| e.to_string()).and_then(|b| serde_json::from_slice::<TermRecord>(&b).map_err(|e| e.to_string())) {
                Ok(r) => out.push(r),
                Err(e) => tracing::warn!(path = %p.display(), "skipping unreadable terminal record: {e}"),
            }
        }
        out.sort_by_key(|r| r.created_ms);
        out
    }

    pub fn remove(&self, id: &str) {
        let _ = std::fs::remove_file(self.record_path(id));
        let _ = std::fs::remove_file(self.snapshot_path(id));
    }

    pub fn save_snapshot(&self, id: &str, data: &[u8]) -> io::Result<()> {
        self.write_atomic(&self.snapshot_path(id), data)
    }

    /// Read and delete a shutdown snapshot.
    pub fn take_snapshot(&self, id: &str) -> Option<Vec<u8>> {
        let p = self.snapshot_path(id);
        let data = std::fs::read(&p).ok();
        let _ = std::fs::remove_file(&p);
        data
    }
}
