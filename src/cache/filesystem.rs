use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::errors::ZenmanageError;

use super::{CacheBackend, CacheFuture};

/// Cache backend that keeps each entry in a file, so it survives a restart.
///
/// Several processes can share a directory. A file is replaced as a whole, so
/// one that is read at the same moment gives the old value or the new one. Where
/// the directory doesn't allow that, the file is written in place, and a read at
/// that moment can fail.
#[derive(Clone, Debug)]
pub struct FileSystemCache {
    directory: PathBuf,
    writes: Arc<Writes>,
}

/// Keeps the writes of a cache and its clones in the order they were asked for. A write goes on
/// after its caller has given up, so without this a slow one could replace a newer value.
#[derive(Debug, Default)]
struct Writes {
    asked: AtomicU64,
    /// The number of the last write that reached each file.
    done: Mutex<HashMap<PathBuf, u64>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CacheFile {
    value: String,
    expires_at_unix: u64,
    /// Of the fields above. A file that is written in place while another process reads it can
    /// give that one the start of the old value and the end of the new one, and that can parse.
    /// Last, so that it comes from the newer one. Releases up to 2.1.0 don't write it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checksum: Option<u32>,
}

impl CacheFile {
    fn new(value: String, expires_at_unix: u64) -> Self {
        let mut file = Self {
            value,
            expires_at_unix,
            checksum: None,
        };
        file.checksum = Some(file.sum());
        file
    }

    fn sum(&self) -> u32 {
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(self.value.as_bytes());
        hasher.update(&self.expires_at_unix.to_le_bytes());
        hasher.finalize()
    }

    fn is_whole(&self) -> bool {
        self.checksum.is_none_or(|checksum| checksum == self.sum())
    }
}

impl FileSystemCache {
    /// Stores entries in `directory`, which is created on the first write.
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            writes: Arc::default(),
        }
    }

    fn file_path(&self, key: &str) -> PathBuf {
        let safe_key: String = key
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .collect();

        self.directory.join(format!("{safe_key}.json"))
    }

    fn unix_now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }
}

impl CacheBackend for FileSystemCache {
    fn get<'a>(&'a self, key: &'a str) -> CacheFuture<'a, Option<String>> {
        Box::pin(async move {
            let file_path = self.file_path(key);
            let contents = match tokio::fs::read_to_string(&file_path).await {
                Ok(contents) => contents,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };

            let parsed: CacheFile = serde_json::from_str(&contents)?;

            if !parsed.is_whole() {
                return Err(ZenmanageError::Cache(
                    "the cache file mixes two values".to_owned(),
                ));
            }

            // An expired file stays until the next write replaces it. Another process may have
            // just done that, and removing it here would cost the new value.
            Ok((Self::unix_now() < parsed.expires_at_unix).then_some(parsed.value))
        })
    }

    fn set<'a>(&'a self, key: &'a str, value: String, ttl: Duration) -> CacheFuture<'a, ()> {
        Box::pin(async move {
            let file_path = self.file_path(key);
            let payload = CacheFile::new(value, Self::unix_now().saturating_add(ttl.as_secs()));
            let encoded = serde_json::to_string(&payload).map_err(|error| {
                ZenmanageError::Cache(format!("failed to serialize cache payload: {error}"))
            })?;

            // In one piece, so that a caller that is dropped meanwhile leaves no unfinished file.
            let writes = self.writes.clone();
            let number = writes.asked.fetch_add(1, Ordering::Relaxed) + 1;
            tokio::task::spawn_blocking(move || {
                writes.write(number, &file_path, encoded.as_bytes())
            })
            .await
            .map_err(|error| {
                ZenmanageError::Cache(format!("the cache file wasn't written: {error}"))
            })??;
            Ok(())
        })
    }
}

impl Writes {
    /// Puts a new file in the place of the old one, if there is one. Does nothing when a write
    /// that was asked for later got there first.
    fn write(&self, number: u64, path: &Path, content: &[u8]) -> io::Result<()> {
        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory)?;
        }

        let new_path = unfinished_path(path);
        let created = create_like(path, &new_path).and_then(|mut file| file.write_all(content));
        // Only now, so that a write that is stuck doesn't hold up the others.
        let mut done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        if done.get(path).is_some_and(|last| *last > number) {
            let _ = fs::remove_file(&new_path);
            return Ok(());
        }

        let result = created.and_then(|()| fs::rename(&new_path, path));
        if result.is_err() {
            let _ = fs::remove_file(&new_path);
        }
        match result {
            // Rust 1.88 has no file locks to keep readers out. The checksum shows them a mix.
            Err(error) if is_denied(&error) => write_over(path, |path| fs::write(path, content))?,
            result => result?,
        }
        done.insert(path.to_owned(), number);
        Ok(())
    }
}

/// Writes to a file in place, and puts the old content back if that fails, for example because
/// the disk is full.
fn write_over(path: &Path, write: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    let old = fs::read(path);
    let result = write(path);
    if result.is_err()
        && let Ok(old) = old
    {
        // If this fails too, the next read finds a damaged file, which is a cache miss.
        let _ = fs::write(path, old);
    }
    result
}

/// A name in the same directory that no other write uses. Processes in containers can have the
/// same id, so it has the time too.
fn unfinished_path(path: &Path) -> PathBuf {
    static WRITES: AtomicU64 = AtomicU64::new(0);

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    path.with_extension(format!(
        "{}-{nanos}-{}.tmp",
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Creates a file that the same users can read and write as the old one, if there is one.
#[cfg(unix)]
fn create_like(old_path: &Path, new_path: &Path) -> io::Result<File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let Ok(old) = fs::metadata(old_path) else {
        return options.open(new_path);
    };

    let permissions = old.permissions();
    let file = options.mode(permissions.mode() & 0o777).open(new_path)?;
    // Again, because the process's umask applies to a file that is created. Not every file
    // system has permissions, so this may fail.
    let _ = file.set_permissions(permissions);
    Ok(file)
}

#[cfg(not(unix))]
fn create_like(_old_path: &Path, new_path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(new_path)
}

/// Whether the old file can't be replaced, though it can perhaps be written: a directory can be
/// read-only while the file is not, and Windows may not replace a file that is open.
fn is_denied(error: &io::Error) -> bool {
    const SHARING_VIOLATION: i32 = 32;
    const LOCK_VIOLATION: i32 = 33;

    error.kind() == io::ErrorKind::PermissionDenied
        || (cfg!(windows)
            && matches!(
                error.raw_os_error(),
                Some(SHARING_VIOLATION | LOCK_VIOLATION)
            ))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    use super::*;

    /// A directory of the test's own, removed when it ends, even if it fails.
    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            Self(unfinished_path(
                &Path::new(env!("CARGO_MANIFEST_DIR")).join("target/test-file-cache"),
            ))
        }

        fn cache(&self) -> FileSystemCache {
            FileSystemCache::new(&self.0)
        }

        fn names(&self) -> Vec<String> {
            fs::read_dir(&self.0)
                .expect("the directory")
                .map(|entry| entry.expect("entry").file_name().into_string().unwrap())
                .collect()
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            #[cfg(unix)]
            set_mode(&self.0, 0o755);
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
    }

    const LONG: Duration = Duration::from_secs(30);

    async fn set(cache: &FileSystemCache, value: &str, ttl: Duration) {
        cache
            .set("rules", value.to_owned(), ttl)
            .await
            .expect("set");
    }

    async fn get(cache: &FileSystemCache) -> Option<String> {
        cache.get("rules").await.expect("get")
    }

    #[tokio::test]
    async fn writes_and_reads_cache_file() {
        let directory = TestDirectory::new();
        let cache = directory.cache();
        assert_eq!(get(&cache).await, None);

        for value in ["payload", "another"] {
            set(&cache, value, LONG).await;
            assert_eq!(get(&cache).await, Some(value.to_owned()));
        }

        assert_eq!(directory.names(), ["rules.json"]);
    }

    #[tokio::test]
    async fn an_expired_file_is_a_miss_and_stays_for_the_next_write() {
        let directory = TestDirectory::new();
        let cache = directory.cache();

        set(&cache, "old", Duration::ZERO).await;
        assert_eq!(get(&cache).await, None);
        assert_eq!(directory.names(), ["rules.json"]);

        set(&cache, "new", LONG).await;
        assert_eq!(get(&cache).await, Some("new".to_owned()));
    }

    #[tokio::test]
    async fn a_file_of_an_earlier_release_is_read_and_one_that_is_damaged_is_an_error() {
        let directory = TestDirectory::new();
        let cache = directory.cache();
        set(&cache, "a value", LONG).await;
        let path = directory.0.join("rules.json");
        let written = fs::read_to_string(&path).unwrap();

        fs::write(
            &path,
            r#"{"value":"earlier","expires_at_unix":99999999999}"#,
        )
        .unwrap();
        assert_eq!(get(&cache).await, Some("earlier".to_owned()));

        for damaged in [
            String::new(),
            written[..written.len() / 2].to_owned(),
            written.replace("a value", "b value"),
        ] {
            fs::write(&path, damaged).unwrap();
            assert!(cache.get("rules").await.is_err());
        }
    }

    #[tokio::test]
    async fn a_write_that_was_held_up_does_not_replace_a_newer_value() {
        let directory = TestDirectory::new();
        let cache = directory.cache();
        let path = cache.file_path("rules");
        let late = cache.writes.asked.fetch_add(1, Ordering::Relaxed) + 1;
        // A clone, as each has to know of the others' writes.
        set(&cache.clone(), "new", LONG).await;

        cache.writes.write(late, &path, b"old").expect("write");

        assert_eq!(get(&cache).await, Some("new".to_owned()));
        assert_eq!(directory.names(), ["rules.json"]);
        set(&cache, "newer", LONG).await;
        assert_eq!(get(&cache).await, Some("newer".to_owned()));
    }

    /// Reads while another thread writes, and returns how many reads got each value.
    async fn read_while_writing(cache: &FileSystemCache) -> [usize; 2] {
        // Of one length, and too long to be read in one go.
        let values = ["a", "b"].map(|letter| letter.repeat(300_000));
        set(cache, &values[0], LONG).await;
        let is_done = Arc::new(AtomicBool::new(false));
        let writes = Arc::new(AtomicUsize::new(0));
        let writer = tokio::spawn({
            let (cache, values) = (cache.clone(), values.clone());
            let (is_done, writes) = (is_done.clone(), writes.clone());
            async move {
                while !is_done.load(Ordering::SeqCst) {
                    let write = writes.fetch_add(1, Ordering::SeqCst);
                    set(&cache, &values[(write + 1) % 2], LONG).await;
                }
            }
        });

        let mut seen = [0, 0];
        for reads in 0.. {
            if reads >= 500 && seen.iter().all(|count| *count > 0) {
                break;
            }
            // Where files are written in place, a read can fail, but never gives a mix.
            if let Ok(value) = cache.get("rules").await {
                let value = value.expect("the value never expires");
                let position = values.iter().position(|known| *known == value);
                seen[position.expect("a mix of two values")] += 1;
            }
        }
        is_done.store(true, Ordering::SeqCst);
        writer.await.expect("writer");
        assert!(writes.load(Ordering::SeqCst) > 1);
        seen
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_reader_never_gets_half_a_file() {
        let directory = TestDirectory::new();
        let cache = directory.cache();
        let failed = Arc::new(AtomicUsize::new(0));
        let is_done = Arc::new(AtomicBool::new(false));
        let reader = tokio::spawn({
            let (cache, failed, is_done) = (cache.clone(), failed.clone(), is_done.clone());
            async move {
                while !is_done.load(Ordering::SeqCst) {
                    if cache.get("rules").await.is_err() {
                        failed.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
        });

        read_while_writing(&cache).await;
        is_done.store(true, Ordering::SeqCst);
        reader.await.expect("reader");

        assert_eq!(failed.load(Ordering::SeqCst), 0);
        assert_eq!(directory.names(), ["rules.json"]);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_that_cannot_be_replaced_is_written_in_place_and_never_gives_a_mix() {
        let directory = TestDirectory::new();
        let cache = directory.cache();
        set(&cache, "first", LONG).await;
        set_mode(&directory.0, 0o555);
        if File::create(directory.0.join("probe")).is_ok() {
            // Root may write anywhere.
            return;
        }

        set(&cache, "second", LONG).await;
        assert_eq!(get(&cache).await, Some("second".to_owned()));
        read_while_writing(&cache).await;

        // With no file yet there is nothing to write over.
        assert!(cache.set("other", "x".to_owned(), LONG).await.is_err());
    }

    #[tokio::test]
    async fn a_failed_write_in_place_keeps_the_old_value() {
        let directory = TestDirectory::new();
        let cache = directory.cache();
        set(&cache, "first", LONG).await;

        let result = write_over(&directory.0.join("rules.json"), |path| {
            fs::write(path, r#"{"value":"sec"#)?;
            Err(io::ErrorKind::StorageFull.into())
        });

        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::StorageFull);
        assert_eq!(get(&cache).await, Some("first".to_owned()));
    }

    /// The start of one file and the end of the other, wherever a read is cut.
    #[test]
    fn the_checksum_shows_every_mix() {
        let encode = |file| serde_json::to_string(&file).unwrap();
        let old = encode(CacheFile::new("a".repeat(50), 1_900_000_000));
        let new = encode(CacheFile::new("b".repeat(50), 1_900_000_001));
        let start = r#"{"value":""#.len();
        let mut mixes = 0;

        for cut in start + 1..old.len().min(new.len()) {
            let mix = format!("{}{}", &old[..cut], &new[cut..]);
            if mix != old
                && mix != new
                && let Ok(file) = serde_json::from_str::<CacheFile>(&mix)
            {
                mixes += 1;
                assert!(!file.is_whole(), "{mix}");
            }
        }

        assert!(mixes > 50, "{mixes}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_permissions_of_a_file_stay() {
        use std::os::unix::fs::PermissionsExt;

        let directory = TestDirectory::new();
        let cache = directory.cache();
        set(&cache, "first", LONG).await;
        let path = directory.0.join("rules.json");

        // The first takes less than a new file gets, the second more than a usual umask lets it.
        for mode in [0o600, 0o666] {
            set_mode(&path, mode);
            set(&cache, "second", LONG).await;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                mode
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_directory_that_several_create_at_once_works_for_each() {
        for _ in 0..20 {
            let directory = TestDirectory::new();
            let nested = directory.0.join("a/b/c");
            let mut writers = tokio::task::JoinSet::new();
            for _ in 0..8 {
                let cache = FileSystemCache::new(&nested);
                writers.spawn(async move { set(&cache, "value", LONG).await });
            }

            assert_eq!(writers.join_all().await.len(), 8);
            assert_eq!(
                get(&FileSystemCache::new(&nested)).await,
                Some("value".to_owned())
            );
        }
    }

    #[tokio::test]
    async fn a_write_that_fails_leaves_nothing_behind() {
        let directory = TestDirectory::new();
        // A directory where the file should be.
        fs::create_dir_all(directory.0.join("rules.json/in-the-way")).unwrap();

        let result = directory.cache().set("rules", "x".to_owned(), LONG).await;

        assert!(result.is_err());
        assert_eq!(directory.names(), ["rules.json"]);
    }
}
