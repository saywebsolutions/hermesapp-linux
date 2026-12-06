//! Album art kept on disk, so a picture is fetched once and not again after a restart. The cache
//! has a size limit; past it, the oldest pictures go first.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::settings;

/// The most the cache folder may hold, in bytes.
const LIMIT: u64 = 50 * 1024 * 1024;

/// The cache folder: `$XDG_CACHE_HOME/hermes/art`, else `~/.cache/hermes/art`.
pub fn dir() -> PathBuf {
    settings::base_dir("XDG_CACHE_HOME", ".cache").join("hermes/art")
}

/// The file of the picture at `url`: the URL with every character other than an ASCII letter, a
/// digit, '.', '-' or '_' made '_'.
fn path(dir: &Path, url: &str) -> PathBuf {
    let name: String = url
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || ".-_".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    dir.join(name)
}

/// The stored picture of `url`; `None` when there is none, or it is empty or unreadable.
pub fn find(dir: &Path, url: &str) -> Option<Vec<u8>> {
    fs::read(path(dir, url)).ok().filter(|data| !data.is_empty())
}

/// Stores the picture of `url`, then removes the oldest pictures while the folder is over its
/// limit. The picture just stored stays.
pub fn store(dir: &Path, url: &str, data: &[u8]) -> io::Result<()> {
    let path = path(dir, url);
    settings::write_whole(&path, data)?;
    trim(dir, LIMIT, &path);
    Ok(())
}

/// Removes the picture of `url`, for one that turned out to be broken.
pub fn forget(dir: &Path, url: &str) {
    let _ = fs::remove_file(path(dir, url));
}

/// Deletes the oldest files by modification time, all but `keep`, until `dir` holds at most
/// `limit` bytes.
fn trim(dir: &Path, limit: u64, keep: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut files: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let metadata = entry.metadata().ok().filter(|metadata| metadata.is_file())?;
            Some((metadata.modified().ok()?, metadata.len(), entry.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|(_, len, _)| len).sum();
    files.sort();
    for (_, len, path) in files {
        if total <= limit {
            break;
        }
        if path != keep && fs::remove_file(&path).is_ok() {
            total -= len;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::settings::tests::Dir;

    const URL: &str = "https://example.com/art/a b?size=500.jpg";

    #[test]
    fn a_stored_picture_is_found() {
        let dir = Dir::new("art-found");
        store(&dir.0, URL, b"picture").unwrap();
        assert_eq!(find(&dir.0, URL).as_deref(), Some(&b"picture"[..]));
        assert_eq!(find(&dir.0, "https://example.com/art/other.jpg"), None);
        forget(&dir.0, URL);
        assert_eq!(find(&dir.0, URL), None);
    }

    #[test]
    fn the_file_name_is_safe_and_stable() {
        let path = path(Path::new("/cache"), URL);
        assert_eq!(path, PathBuf::from("/cache/https___example.com_art_a_b_size_500.jpg"));
        assert_eq!(
            super::path(Path::new("/cache"), "aZ09.-_é/"),
            PathBuf::from("/cache/aZ09.-___")
        );
    }

    #[test]
    fn a_broken_file_is_not_found() {
        let dir = Dir::new("art-broken");
        fs::write(path(&dir.0, URL), b"").unwrap();
        assert_eq!(find(&dir.0, URL), None);
        // A folder where the file should be cannot be read.
        fs::create_dir(path(&dir.0, "folder")).unwrap();
        assert_eq!(find(&dir.0, "folder"), None);
    }

    /// Writes `name` with `len` bytes, last changed `age` seconds ago.
    fn file(dir: &Path, name: &str, len: usize, age: u64) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, vec![1; len]).unwrap();
        let time = SystemTime::now() - Duration::from_secs(age);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(time)
            .unwrap();
        path
    }

    #[test]
    fn over_the_limit_the_oldest_go_first() {
        let dir = Dir::new("art-trim");
        let oldest = file(&dir.0, "oldest", 10, 300);
        let old = file(&dir.0, "old", 10, 200);
        let newer = file(&dir.0, "newer", 10, 100);
        let newest = file(&dir.0, "newest", 10, 0);

        // At the limit, nothing goes.
        trim(&dir.0, 40, &newest);
        assert!([&oldest, &old, &newer, &newest].iter().all(|path| path.exists()));

        trim(&dir.0, 25, &newest);
        assert!(!oldest.exists() && !old.exists());
        assert!(newer.exists() && newest.exists());

        // The picture just stored stays, even alone over the limit.
        trim(&dir.0, 5, &newest);
        assert!(!newer.exists() && newest.exists());
    }

    #[test]
    fn the_picture_kept_stays_even_when_oldest() {
        let dir = Dir::new("art-keep");
        let kept = file(&dir.0, "kept", 10, 300);
        let other = file(&dir.0, "other", 10, 0);
        trim(&dir.0, 15, &kept);
        assert!(kept.exists() && !other.exists());
    }

    #[test]
    fn storing_trims_and_keeps_the_new_picture() {
        let dir = Dir::new("art-store-trim");
        // 50 MB with the new picture: at the limit, so it stays.
        let old = file(&dir.0, "old", 50 * 1024 * 1024 - 7, 100);
        store(&dir.0, URL, b"picture").unwrap();
        assert!(old.exists());
        store(&dir.0, "https://example.com/new.jpg", b"new").unwrap();
        assert!(!old.exists());
        assert_eq!(find(&dir.0, URL).as_deref(), Some(&b"picture"[..]));
        assert_eq!(
            find(&dir.0, "https://example.com/new.jpg").as_deref(),
            Some(&b"new"[..])
        );
    }

    #[test]
    fn the_folder_is_in_the_cache() {
        assert!(dir().ends_with("hermes/art"));
    }
}
