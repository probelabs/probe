//! Exact use-site definitions bypass the graph. Track disk changes across
//! lookups so an edit in an imported module reaches the live server too.
use super::{json, LspServer, Path, PathBuf, Result, Value};
use std::collections::HashMap;
use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use url::Url;

pub(super) struct Workspace {
    started: SystemTime,
    previous: Option<Arc<Snapshot>>,
    // Cancellation can interrupt the normal close. Clear this overlay before
    // the next request so it cannot shadow an updated file.
    opened: Option<PathBuf>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            started: SystemTime::now(),
            previous: None,
            opened: None,
        }
    }
}

impl LspServer {
    fn uses_open_close(sync: &Value) -> bool {
        matches!(sync.as_u64(), Some(1 | 2))
            || sync.get("openClose").and_then(Value::as_bool) == Some(true)
    }

    pub(crate) async fn live_definition(
        &self,
        roots: Vec<PathBuf>,
        file: &Path,
        line: u32,
        column: u32,
    ) -> Result<Option<Value>> {
        let mut state = self.definition_workspace.lock().await;
        let previous = state.previous.clone();
        let started = state.started;
        let caller = file.to_owned();
        let Some((next, changes)) = tokio::task::spawn_blocking(move || {
            Snapshot::refresh(roots, &caller, previous.as_deref(), started)
        })
        .await?
        else {
            return Ok(None);
        };
        // Never disturb an overlay held by another operation.
        let documents = self.opened_documents.lock().await;
        if !documents.is_empty() {
            return Ok(None);
        }
        if let Some(path) = &state.opened {
            self.close_document(path).await?;
            state.opened = None;
        }
        // A branch switch can be larger than a single JSON-RPC frame.
        for chunk in changes.chunks(1024) {
            self.send_notification("workspace/didChangeWatchedFiles", json!({"changes":chunk}))
                .await?;
        }
        state.previous = Some(Arc::new(next));
        let open = self
            .advertised_capabilities
            .lock()
            .await
            .as_ref()
            .and_then(|caps| caps.get("textDocumentSync"))
            .is_some_and(Self::uses_open_close);
        if open {
            let content = tokio::fs::read_to_string(file).await?;
            state.opened = Some(file.to_owned());
            self.open_document(file, &content).await?;
        }
        let result = self.definition(file, line, column).await;
        if open {
            self.close_document(file).await?;
            state.opened = None;
        }
        result.map(Some)
    }
}

struct Snapshot {
    roots: Vec<PathBuf>,
    files: HashMap<PathBuf, Stamp>,
}

impl Snapshot {
    fn refresh(
        roots: Vec<PathBuf>,
        caller: &Path,
        previous: Option<&Self>,
        started: SystemTime,
    ) -> Option<(Self, Vec<Value>)> {
        let deadline = Instant::now() + Duration::from_millis(1500);
        let mut roots: Vec<_> = roots
            .into_iter()
            .map(fs::canonicalize)
            .collect::<std::io::Result<_>>()
            .ok()?;
        roots.sort_unstable();
        roots.dedup();
        if !roots.iter().any(|root| caller.starts_with(root)) {
            return None;
        }
        let mut remaining = 32 * 1024 * 1024usize;
        let mut files = HashMap::new();
        let mut changes = Vec::new();
        let mut changed = |path: &Path, kind: u8| {
            let uri = Url::from_file_path(path).ok()?;
            changes.push(json!({"uri":uri.as_str(), "type":kind}));
            Some(())
        };
        // An earlier operation may already have loaded an imported file.
        let started = started.checked_sub(Duration::from_millis(10))?;
        for (i, root) in roots.iter().enumerate() {
            if root.parent().is_none() {
                return None;
            }
            if roots[..i].iter().any(|r| root.starts_with(r)) {
                continue;
            }
            let mut dirs = vec![root.clone()];
            while let Some(dir) = dirs.pop() {
                if Instant::now() > deadline {
                    return None;
                }
                for entry in fs::read_dir(&dir).ok()? {
                    if Instant::now() > deadline {
                        return None;
                    }
                    let entry = entry.ok()?;
                    if entry.file_name() == ".git" {
                        continue;
                    }
                    let path = entry.path();
                    remaining = remaining.checked_sub(
                        std::mem::size_of::<(PathBuf, Stamp)>() + path.as_os_str().len(),
                    )?;
                    let stamp = Stamp::read(&path)?;
                    if stamp.dir {
                        dirs.push(path);
                    } else if !stamp.link {
                        match previous.and_then(|old| old.files.get(&path)) {
                            Some(old) if old != &stamp => changed(&path, 2)?,
                            Some(_) => (),
                            None if previous.is_some_and(|old| {
                                old.roots.iter().any(|r| path.starts_with(r))
                            }) =>
                            {
                                changed(&path, 1)?
                            }
                            None if stamp.recent(started) => changed(&path, 2)?,
                            None => (),
                        }
                        files.insert(path, stamp);
                    }
                }
            }
        }
        if let Some(old) = previous {
            for path in old.files.keys() {
                if !files.contains_key(path) && roots.iter().any(|r| path.starts_with(r)) {
                    changed(path, 3)?;
                }
            }
        }
        files
            .contains_key(caller)
            .then_some((Self { roots, files }, changes))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    dir: bool,
    link: bool,
    length: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    change: (u64, u64, i64, i64),
}

impl Stamp {
    fn recent(&self, started: SystemTime) -> bool {
        #[cfg(unix)]
        {
            let start = started
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default();
            self.change.2 > start.as_secs() as i64
                || (self.change.2 == start.as_secs() as i64
                    && (self.change.3 == 0 || self.change.3 >= start.subsec_nanos() as i64))
        }
        #[cfg(not(unix))]
        {
            self.modified >= started
        }
    }

    fn read(path: &Path) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let m = fs::symlink_metadata(path).ok()?;

        Some(Self {
            dir: m.is_dir(),
            link: !m.is_file() && !m.is_dir(),
            length: m.len(),
            modified: m.modified().ok()?,
            #[cfg(unix)]
            change: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_include_imports_and_only_newly_registered_roots_catch_up() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let app = base.join("app");
        let library = base.join("lib");
        fs::create_dir(&app).unwrap();
        fs::create_dir(&library).unwrap();
        let caller = app.join("use.py");
        let import = library.join("target.py");
        let moved = library.join("new.py");
        fs::write(&caller, "call()").unwrap();
        fs::write(&import, "pass").unwrap();
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        let scan = |roots, previous| Snapshot::refresh(roots, &caller, previous, started).unwrap();
        let event = |p: &Path, kind: u8| json!({"uri":Url::from_file_path(p).unwrap().as_str(),"type":kind});
        let (one, changes) = scan(vec![app.clone()], None);
        assert_eq!(changes, [event(&caller, 2)]);
        let roots = vec![app, library];
        let (two, changes) = scan(roots.clone(), Some(&one));
        assert_eq!(changes, [event(&import, 2)]);
        let (same, changes) = scan(roots.clone(), Some(&two));
        assert!(changes.is_empty());
        fs::write(&import, "def call(): pass").unwrap();
        let (written, changes) = scan(roots.clone(), Some(&same));
        assert_eq!(changes, [event(&import, 2)]);
        fs::rename(&import, &moved).unwrap();
        let (_, changes) = scan(roots, Some(&written));
        assert_eq!(changes, [event(&moved, 1), event(&import, 3)]);
    }

    #[test]
    fn failed_workspace_checks_never_admit_an_untracked_caller() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let root = base.join("app");
        fs::create_dir(&root).unwrap();
        let outside = base.join("outside.py");
        fs::write(&outside, "call()").unwrap();
        let scan =
            |caller: &Path| Snapshot::refresh(vec![root.clone()], caller, None, SystemTime::now());
        assert!(scan(&outside).is_none());
        assert!(scan(&root.join("missing.py")).is_none());
        #[cfg(unix)]
        {
            let link = root.join("link.py");
            std::os::unix::fs::symlink(outside, &link).unwrap();
            assert!(scan(&link).is_none());
        }
    }

    #[test]
    fn handles_both_forms_of_document_sync_capabilities() {
        for sync in [json!(1), json!(2), json!({"openClose":true})] {
            assert!(LspServer::uses_open_close(&sync));
        }
        for sync in [
            json!(0),
            json!(null),
            json!({}),
            json!({"openClose":false,"change":2}),
        ] {
            assert!(!LspServer::uses_open_close(&sync));
        }
    }
}
