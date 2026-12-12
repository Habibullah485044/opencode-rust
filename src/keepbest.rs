//! Keep-best fix rounds: while a journal is open for a folder, the first
//! write to each file inside it saves what the file held before (or that it
//! did not exist). If a fix round leaves the checks no better, `restore`
//! puts every file back. Only `write` and `edit` are journalled; files a
//! shell command changes are not.
//!
//! A journal belongs to the fix round's chat: only writes made by that
//! chat's tool calls (or its subagents') are recorded, so a restore never
//! undoes another chat's work on the same project, or an `/edit` the user
//! accepted meanwhile.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Open journals: root folder → (journal id, owner chat, original contents by file).
type Journals = HashMap<PathBuf, (u64, String, HashMap<PathBuf, Option<Vec<u8>>>)>;

tokio::task_local! {
    /// The chat whose agent tool call is running, then its parent chats.
    static WRITER: Vec<String>;
}

thread_local! {
    /// [`WRITER`] on a blocking thread (task-locals do not follow
    /// `spawn_blocking`; the file tools run there).
    static BLOCKING_WRITER: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

/// Run `fut` (an agent's tool call) as chat `chain[0]`, whose parents follow.
pub async fn as_writer<F: std::future::Future>(chain: Vec<String>, fut: F) -> F::Output {
    WRITER.scope(chain, fut).await
}

/// The chat (and its parents) whose tool call is writing, if any.
pub fn current_writer() -> Option<Vec<String>> {
    BLOCKING_WRITER.with(|w| w.borrow().clone()).or_else(|| WRITER.try_with(Clone::clone).ok())
}

/// Run `f` on this (blocking) thread as `writer`.
pub fn with_writer<T>(writer: Option<Vec<String>>, f: impl FnOnce() -> T) -> T {
    let before = BLOCKING_WRITER.with(|w| w.replace(writer));
    let out = f();
    BLOCKING_WRITER.with(|w| *w.borrow_mut() = before);
    out
}

fn journals() -> &'static Mutex<Journals> {
    static J: OnceLock<Mutex<Journals>> = OnceLock::new();
    J.get_or_init(Default::default)
}

fn key(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Files the tools wrote, newest last (the post-run checks look here for
/// changed web pages).
fn writes() -> &'static Mutex<Vec<(PathBuf, std::time::SystemTime)>> {
    static W: OnceLock<Mutex<Vec<(PathBuf, std::time::SystemTime)>>> = OnceLock::new();
    W.get_or_init(Default::default)
}

/// Files under `root` the tools wrote at or after `since`.
pub fn written_since(root: &Path, since: std::time::SystemTime) -> Vec<PathBuf> {
    let w = writes().lock().unwrap_or_else(|e| e.into_inner());
    since_in(&w, &key(root), since)
}

/// [`written_since`] over a given write log: newest first, each file once.
fn since_in(w: &[(PathBuf, std::time::SystemTime)], root: &Path, since: std::time::SystemTime) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for (p, t) in w.iter().rev() {
        if *t >= since && p.starts_with(root) && !out.contains(p) {
            out.push(p.clone());
        }
    }
    out
}

/// Add a write to the log; past 2000 entries the oldest 1000 go.
fn record(w: &mut Vec<(PathBuf, std::time::SystemTime)>, file: PathBuf, at: std::time::SystemTime) {
    if w.len() >= 2000 {
        w.drain(..1000);
    }
    w.push((file, at));
}

/// Record the state of `file` before the tools change it, if a journal
/// covers it and the file was not recorded yet.
pub fn before_write(file: &Path) {
    let file = key(file);
    record(&mut writes().lock().unwrap_or_else(|e| e.into_inner()), file.clone(), std::time::SystemTime::now());
    let writer = current_writer().unwrap_or_default();
    let mut map = journals().lock().unwrap_or_else(|e| e.into_inner());
    for (root, (_, owner, saved)) in map.iter_mut() {
        if file.starts_with(root) && writer.contains(owner) && !saved.contains_key(&file) {
            saved.insert(file.clone(), std::fs::read(&file).ok());
        }
    }
}

/// An open journal. Dropping it keeps the changes.
pub struct Journal {
    root: PathBuf,
    id: u64,
}

impl Journal {
    /// Start recording first writes under `root` made by chat `owner` or
    /// its subagents (replaces an older journal for the same folder).
    pub fn begin(root: &Path, owner: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let root = key(root);
        journals()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(root.clone(), (id, owner.to_string(), HashMap::new()));
        Self { root, id }
    }

    /// Files written since `begin`.
    pub fn changed(&self) -> usize {
        let map = journals().lock().unwrap_or_else(|e| e.into_inner());
        map.get(&self.root).filter(|(id, ..)| *id == self.id).map_or(0, |(.., s)| s.len())
    }

    /// Put every journalled file back as it was. Returns how many.
    pub fn restore(self) -> usize {
        let saved = {
            let mut map = journals().lock().unwrap_or_else(|e| e.into_inner());
            match map.get(&self.root) {
                Some((id, ..)) if *id == self.id => map.remove(&self.root).map(|(.., s)| s).unwrap_or_default(),
                _ => HashMap::new(),
            }
        };
        let mut n = 0;
        for (file, before) in saved {
            let ok = match before {
                Some(bytes) => std::fs::write(&file, bytes).is_ok(),
                None => !file.exists() || std::fs::remove_file(&file).is_ok(),
            };
            n += usize::from(ok);
        }
        n
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        let mut map = journals().lock().unwrap_or_else(|e| e.into_inner());
        if map.get(&self.root).is_some_and(|(id, ..)| *id == self.id) {
            map.remove(&self.root);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This test thread writes as chat "a" (each test has its own thread).
    fn writing_as_a() {
        BLOCKING_WRITER.with(|w| *w.borrow_mut() = Some(vec!["a".into()]));
    }

    #[test]
    fn restore_puts_files_back_and_removes_new_ones() {
        writing_as_a();
        let dir = std::env::temp_dir().join(format!("ocrs-keepbest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("a.txt");
        let new = dir.join("b.txt");
        std::fs::write(&old, "before").unwrap();

        let j = Journal::begin(&dir, "a");
        before_write(&old);
        std::fs::write(&old, "worse").unwrap();
        before_write(&old); // a second write keeps the first original
        std::fs::write(&old, "worse again").unwrap();
        before_write(&new);
        std::fs::write(&new, "new").unwrap();
        before_write(&std::env::temp_dir().join("outside.txt")); // not under the root
        assert_eq!(j.changed(), 2);
        assert_eq!(j.restore(), 2);
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "before");
        assert!(!new.exists());

        let j = Journal::begin(&dir, "a");
        before_write(&old);
        std::fs::write(&old, "better").unwrap();
        drop(j); // kept
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "better");
        before_write(&old); // no journal: nothing recorded
        assert!(journals().lock().unwrap().get(&key(&dir)).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fix round's undo takes back its own chat's writes (and its
    /// subagents'), never another chat's or the user's own `/edit`.
    #[test]
    fn restore_only_touches_the_owner_chats_writes() {
        let dir = std::env::temp_dir().join(format!("ocrs-keepbest-owner-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = |n: &str| dir.join(n);
        for n in ["mine.txt", "child.txt", "other.txt", "user.txt"] {
            std::fs::write(file(n), "before").unwrap();
        }
        let j = Journal::begin(&dir, "a");
        let write_as = |who: Option<Vec<String>>, n: &str| {
            with_writer(who, || {
                before_write(&file(n));
                std::fs::write(file(n), "after").unwrap();
            })
        };
        write_as(Some(vec!["a".into()]), "mine.txt");
        write_as(Some(vec!["child".into(), "a".into()]), "child.txt");
        write_as(Some(vec!["b".into()]), "other.txt");
        write_as(None, "user.txt");
        assert_eq!(current_writer(), None, "with_writer puts the old writer back");
        assert_eq!(j.restore(), 2);
        let read = |n: &str| std::fs::read_to_string(file(n)).unwrap();
        assert_eq!((read("mine.txt"), read("child.txt")), ("before".into(), "before".into()));
        assert_eq!((read("other.txt"), read("user.txt")), ("after".into(), "after".into()), "not ours: kept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The writer set around an agent's tool call (a task-local) reaches a
    /// file tool on a blocking thread the way `tools::execute_with` passes it.
    #[tokio::test]
    async fn the_writer_follows_the_call_onto_a_blocking_thread() {
        assert_eq!(current_writer(), None);
        let seen = as_writer(vec!["a".into()], async {
            let writer = current_writer();
            tokio::task::spawn_blocking(move || with_writer(writer, current_writer)).await.unwrap()
        })
        .await;
        assert_eq!(seen, Some(vec!["a".to_string()]));
    }

    /// T-083: the write log is filtered by folder and time, names each
    /// file once (newest first) and keeps at most 2000 entries.
    #[test]
    fn the_write_log_filters_dedups_and_drains() {
        use std::time::{Duration, SystemTime};
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let at = |s: u64| t0 + Duration::from_secs(s);
        let (root, other) = (PathBuf::from("/ws"), PathBuf::from("/elsewhere"));
        let mut w = Vec::new();
        record(&mut w, root.join("old.txt"), at(0));
        record(&mut w, root.join("a.txt"), at(10));
        record(&mut w, other.join("x.txt"), at(11));
        record(&mut w, root.join("b.txt"), at(12));
        record(&mut w, root.join("a.txt"), at(13));
        assert_eq!(since_in(&w, &root, at(10)), [root.join("a.txt"), root.join("b.txt")]);
        assert_eq!(since_in(&w, &root, at(0)).len(), 3);
        assert_eq!(since_in(&w, &other, at(0)), [other.join("x.txt")]);
        assert!(since_in(&w, &root, at(14)).is_empty());
        for i in 0..2100 {
            record(&mut w, root.join(format!("f{i}")), at(100 + i));
        }
        assert!(w.len() <= 2000, "{}", w.len());
        assert_eq!(w.last().unwrap().0, root.join("f2099"), "the newest stay");
        assert!(!w.iter().any(|(p, _)| p.ends_with("old.txt")), "the oldest went");
    }

    /// T-083: `changed` counts the files of this journal only; a newer
    /// journal for the same folder takes over.
    #[test]
    fn changed_counts_first_writes_of_this_journal() {
        writing_as_a();
        let dir = std::env::temp_dir().join(format!("ocrs-keepbest-changed-{}", std::process::id()));
        let j = Journal::begin(&dir, "a");
        assert_eq!(j.changed(), 0);
        before_write(&dir.join("a.txt"));
        before_write(&dir.join("a.txt"));
        before_write(&dir.join("sub").join("b.txt"));
        assert_eq!(j.changed(), 2, "each file once");
        let newer = Journal::begin(&dir, "a");
        assert_eq!(j.changed(), 0, "replaced by the newer journal");
        before_write(&dir.join("c.txt"));
        assert_eq!(newer.changed(), 1);
        assert!(written_since(&dir, std::time::SystemTime::UNIX_EPOCH).contains(&key(&dir.join("c.txt"))));
    }
}
