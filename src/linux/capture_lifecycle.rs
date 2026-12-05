//! Per-capture identity, temporary files and portal response correlation.
use std::fs::{self, DirBuilder, File};
use std::io::{self, Read};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, atomic::{AtomicU64, Ordering}};

fn next_attempt() -> io::Result<u64> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let mut id = NEXT.load(Ordering::Relaxed);
    loop {
        let next = id.checked_add(1).ok_or_else(|| io::Error::other("capture counter exhausted"))?;
        match NEXT.compare_exchange_weak(id, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return Ok(id),
            Err(actual) => id = actual,
        }
    }
}

pub fn portal_token() -> io::Result<String> {
    static NONCE: OnceLock<u128> = OnceLock::new();
    if NONCE.get().is_none() {
        let mut bytes = [0u8; 16];
        File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        let _ = NONCE.set(u128::from_be_bytes(bytes));
    }
    // The counter is unique in-process; the nonce makes other processes or a
    // previous process with a reused PID unable to predict the next handle.
    Ok(format!("ledgegrab_{:032x}_{:016x}", NONCE.get().unwrap(), next_attempt()?))
}

pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(runtime: &Path) -> io::Result<Self> {
        let mut dir = DirBuilder::new();
        dir.mode(0o700);
        loop {
            let path = runtime.join(format!("ledge-grab-{}-{}", std::process::id(), next_attempt()?));
            match dir.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }

    pub fn png(&self, monitor: usize) -> PathBuf {
        self.0.join(format!("{monitor}.png"))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Also remove abandoned GIO replacement files owned by this attempt.
        // The shell cannot publish into a subsequent attempt's directory.
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn read_and_remove(path: &Path) -> io::Result<Vec<u8>> {
    let result = fs::read(path);
    // Do not skip cleanup on read failure; decoding happens after removal.
    let _ = fs::remove_file(path);
    result
}

const REQUEST_ROOT: &str = "/org/freedesktop/portal/desktop/request/";
const MAX_EARLY: usize = 8;

#[derive(Debug, PartialEq, Eq)]
pub enum Bind<T> {
    Waiting,
    Response(T),
    CloseLate,
}

pub struct Request<T> {
    predicted: String,
    bound: Option<String>,
    sender: String,
    predicted_response: Option<T>,
    other_early: Vec<(String, T)>,
    finished: bool,
}

impl<T> Request<T> {
    pub fn new(sender: String, token: &str) -> Self {
        Self {
            predicted: format!("{REQUEST_ROOT}{sender}/{token}"),
            bound: None,
            sender,
            predicted_response: None,
            other_early: Vec::new(),
            finished: false,
        }
    }

    fn own_handle(&self, path: &str) -> bool {
        let Some(tail) = path.strip_prefix(REQUEST_ROOT) else { return false };
        match tail.split_once('/') {
            // A legacy portal may use a single element instead of sender/token.
            None => !tail.is_empty(),
            Some((owner, token)) => owner == self.sender && !token.is_empty() && !token.contains('/'),
        }
    }

    pub fn handle(&self) -> &str {
        self.bound.as_deref().unwrap_or(&self.predicted)
    }

    pub fn bind(&mut self, path: &str) -> Result<Bind<T>, ()> {
        if self.finished {
            // An early Close on the predicted path may have missed the object
            // even when the method eventually returns that very same path.
            if self.bound.is_none() && self.own_handle(path) {
                self.bound = Some(path.to_owned());
                return Ok(Bind::CloseLate);
            }
            return Ok(Bind::Waiting);
        }
        if !self.own_handle(path) {
            return Err(());
        }
        self.bound = Some(path.to_owned());
        let response = if path == self.predicted {
            self.predicted_response.take()
        } else {
            self.other_early.drain(..).find(|(p, _)| p == path).map(|(_, result)| result)
        };
        self.predicted_response = None;
        self.other_early.clear();
        Ok(response.map_or(Bind::Waiting, Bind::Response))
    }

    pub fn reply(&mut self, path: &str, result: T) -> Option<T> {
        if self.finished {
            return None;
        }
        if let Some(handle) = &self.bound {
            return (handle == path).then_some(result);
        }
        // Signals may beat the method reply. Buffer only bounded candidates,
        // but do not deliver anything until the returned handle confirms it.
        if path == self.predicted {
            self.predicted_response.get_or_insert(result);
        } else if self.own_handle(path) && self.other_early.len() < MAX_EARLY
            && !self.other_early.iter().any(|(p, _)| p == path)
        {
            self.other_early.push((path.to_owned(), result));
        }
        None
    }

    pub fn finish(&mut self) -> bool {
        self.predicted_response = None;
        self.other_early.clear();
        !std::mem::replace(&mut self.finished, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn missing_response_closes_bound_handle_once_and_retry_ignores_old_signal() {
        let mut first = Request::<u32>::new("1_7".into(), "first");
        let first_handle = first.handle().to_owned();
        let actual = format!("{REQUEST_ROOT}legacy_handle");
        assert_eq!(first.bind(&actual), Ok(Bind::Waiting));
        assert_eq!(first.handle(), actual);
        assert!(first.finish()); // deadline wins
        assert_eq!(first.bind(&actual), Ok(Bind::Waiting)); // already bound and closed
        assert_eq!(first.reply(&actual, 1), None);
        assert!(!first.finish()); // a late callback cannot finish twice

        let mut retry = Request::new("1_7".into(), "retry");
        let retry_handle = retry.handle().to_owned();
        assert_ne!(first_handle, retry_handle);
        assert_eq!(retry.bind(&retry_handle), Ok(Bind::Waiting));
        assert_eq!(retry.reply(&actual, 1), None);
        assert_eq!(retry.reply(&retry_handle, 2), Some(2));
        assert!(retry.finish());
    }

    #[test]
    fn early_signals_wait_for_the_authoritative_handle() {
        let mut request = Request::new("1_7".into(), "guess");
        let predicted = request.handle().to_owned();
        let actual = format!("{REQUEST_ROOT}1_7/actual");
        assert_eq!(request.reply(&predicted, 1), None);
        assert_eq!(request.reply(&actual, 2), None);
        assert_eq!(request.bind(&actual), Ok(Bind::Response(2)));
        assert!(request.finish());
        assert_eq!(request.reply(&predicted, 3), None);

        let mut request = Request::new("1_7".into(), "fast");
        let handle = request.handle().to_owned();
        assert_eq!(request.reply(&handle, 4), None);
        assert_eq!(request.bind(&handle), Ok(Bind::Response(4)));
    }

    #[test]
    fn reject_foreign_and_non_request_handles() {
        let mut request = Request::<()>::new("1_7".into(), "guess");
        let expected = request.handle().to_owned();
        assert_eq!(request.bind("/outside"), Err(()));
        assert_eq!(request.bind(&format!("{REQUEST_ROOT}1_8/other")), Err(()));
        assert_eq!(request.handle(), expected);
    }

    #[test]
    fn timeout_closes_late_owned_handle_without_redelivering() {
        for suffix in ["1_7/guess", "1_7/alternate", "legacy"] {
            let mut request = Request::new("1_7".into(), "guess");
            let predicted = request.handle().to_owned();
            assert_eq!(request.reply(&predicted, 1), None);
            assert!(request.finish());
            assert_eq!(request.bind(&format!("{REQUEST_ROOT}1_8/foreign")), Ok(Bind::Waiting));
            assert_eq!(request.bind("/outside"), Ok(Bind::Waiting));
            let actual = format!("{REQUEST_ROOT}{suffix}");
            assert_eq!(request.bind(&actual), Ok(Bind::CloseLate));
            assert_eq!(request.bind(&actual), Ok(Bind::Waiting));
            assert_eq!(request.reply(&actual, 2), None);
            assert!(!request.finish());
        }
    }

    #[test]
    fn tokens_stay_unique_through_many_same_tick_attempts() {
        let mut previous = 0;
        for _ in 0..4096 {
            let token = portal_token().unwrap();
            assert!(token.starts_with("ledgegrab_"));
            assert!(token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
            let count = u64::from_str_radix(token.rsplit('_').next().unwrap(), 16).unwrap();
            assert!(count > previous);
            previous = count;
        }
    }

    #[test]
    fn scratch_directories_are_private_unique_and_clean_up_owned_files() {
        let root = Scratch::new(&std::env::temp_dir()).unwrap();
        let a = Scratch::new(&root.0).unwrap();
        let b = Scratch::new(&root.0).unwrap();
        assert_ne!(a.0, b.0);
        assert_eq!(fs::metadata(&a.0).unwrap().permissions().mode() & 0o077, 0);
        assert_eq!(a.png(0).extension().unwrap(), "png");
        let unreadable = a.png(0);
        symlink(a.0.join("absent"), &unreadable).unwrap();
        assert!(read_and_remove(&unreadable).is_err());
        assert!(unreadable.symlink_metadata().is_err());
        let malformed = a.png(1);
        fs::write(&malformed, b"not a PNG").unwrap();
        assert_eq!(read_and_remove(&malformed).unwrap(), b"not a PNG");
        assert!(!malformed.exists());
        fs::write(a.0.join(".goutputstream-abandoned"), b"partial").unwrap();
        fs::write(b.png(0), b"new attempt").unwrap();
        let old = a.0.clone();
        drop(a);
        assert!(!old.exists());
        assert_eq!(fs::read(b.png(0)).unwrap(), b"new attempt");
    }
}
