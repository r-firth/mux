//! Bounded, traversal-safe directory listing and file reading relative to a
//! pane's live working directory (`Request::ListDirectoryFiles`, `Request::ReadPaneFile`).

use std::collections::{HashSet, VecDeque};
use std::fs::{self, File};
use std::io::Read as _;
use std::path::Path;

use mux_protocol::{ErrorCode, RemoteError, validate_relative_pane_path};

/// Hard upper bound on files returned by `ListDirectoryFiles`.
pub const MAX_LIST_FILES: usize = 50_000;
/// Hard upper bound on bytes read by `ReadPaneFile` (1 MiB).
pub const MAX_READ_FILE_BYTES: u64 = 1024 * 1024;
/// Maximum directory depth walked during `ListDirectoryFiles`.
const MAX_WALK_DEPTH: usize = 32;
/// Directory names skipped during directory walks.
const SKIPPED_DIRS: &[&str] = &[".git", "target", "node_modules"];

/// Walk bounded relative file paths under `root`, skipping `.git`, `target`,
/// and `node_modules` and ignoring any symlink that points outside `root`.
pub fn list_directory_files(root: &Path, max_files: u32) -> Result<Vec<String>, RemoteError> {
    if max_files == 0 {
        return Ok(Vec::new());
    }
    let limit = usize::try_from(max_files)
        .unwrap_or(MAX_LIST_FILES)
        .min(MAX_LIST_FILES);
    let canonical_root = fs::canonicalize(root).map_err(|err| {
        RemoteError::new(
            ErrorCode::NotFound,
            format!("pane working directory unavailable: {err}"),
        )
    })?;
    if !canonical_root.is_dir() {
        return Err(RemoteError::new(
            ErrorCode::InvalidRequest,
            "pane working directory is not a directory",
        ));
    }

    let mut visited_dirs = HashSet::new();
    visited_dirs.insert(canonical_root.clone());

    let mut queue = VecDeque::new();
    queue.push_back((canonical_root.clone(), String::new(), 0_usize));

    let mut results = Vec::new();
    while let Some((dir, rel_prefix, depth)) = queue.pop_front() {
        if results.len() >= limit {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<_> = entries.filter_map(Result::ok).collect();
        children.sort_by_key(fs::DirEntry::file_name);

        for entry in children {
            if results.len() >= limit {
                break;
            }
            let file_name = entry.file_name();
            let Some(name_str) = file_name.to_str() else {
                continue;
            };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let rel_path = if rel_prefix.is_empty() {
                name_str.to_owned()
            } else {
                format!("{rel_prefix}/{name_str}")
            };

            if file_type.is_symlink() {
                let Ok(target) = fs::canonicalize(entry.path()) else {
                    continue;
                };
                if !target.starts_with(&canonical_root) {
                    continue;
                }
                if target.is_dir() {
                    if !is_skipped_dir(name_str)
                        && depth < MAX_WALK_DEPTH
                        && visited_dirs.insert(target.clone())
                    {
                        queue.push_back((target, rel_path, depth + 1));
                    }
                } else if target.is_file() {
                    results.push(rel_path);
                }
            } else if file_type.is_dir() {
                if !is_skipped_dir(name_str) && depth < MAX_WALK_DEPTH {
                    let path = entry.path();
                    if visited_dirs.insert(path.clone()) {
                        queue.push_back((path, rel_path, depth + 1));
                    }
                }
            } else if file_type.is_file() {
                results.push(rel_path);
            }
        }
    }

    results.sort();
    Ok(results)
}

/// Read up to `min(max_bytes, 1 MiB)` bytes from a validated relative path
/// inside `root`, rejecting traversal and symlink escapes.
pub fn read_pane_file(
    root: &Path,
    relative_path: &str,
    max_bytes: u64,
) -> Result<Vec<u8>, RemoteError> {
    let validated = validate_relative_pane_path(relative_path)?;
    let canonical_root = fs::canonicalize(root).map_err(|err| {
        RemoteError::new(
            ErrorCode::NotFound,
            format!("pane working directory unavailable: {err}"),
        )
    })?;
    let candidate = canonical_root.join(validated);
    let canonical_target = fs::canonicalize(&candidate).map_err(|err| {
        let code = if err.kind() == std::io::ErrorKind::NotFound {
            ErrorCode::NotFound
        } else {
            ErrorCode::InvalidRequest
        };
        RemoteError::new(code, format!("cannot access pane file: {err}"))
    })?;

    if !canonical_target.starts_with(&canonical_root) {
        return Err(RemoteError::new(
            ErrorCode::InvalidRequest,
            "requested file resolves outside the pane working directory",
        ));
    }

    let metadata = fs::metadata(&canonical_target).map_err(|err| {
        RemoteError::new(
            ErrorCode::InvalidRequest,
            format!("cannot read pane file metadata: {err}"),
        )
    })?;
    if !metadata.is_file() {
        return Err(RemoteError::new(
            ErrorCode::InvalidRequest,
            "requested path is not a regular file",
        ));
    }

    let cap = max_bytes.min(MAX_READ_FILE_BYTES);
    let file = File::open(&canonical_target).map_err(|err| {
        RemoteError::new(
            ErrorCode::Internal,
            format!("failed opening pane file: {err}"),
        )
    })?;
    let mut bytes = Vec::new();
    file.take(cap).read_to_end(&mut bytes).map_err(|err| {
        RemoteError::new(
            ErrorCode::Internal,
            format!("failed reading pane file: {err}"),
        )
    })?;
    Ok(bytes)
}

fn is_skipped_dir(name: &str) -> bool {
    SKIPPED_DIRS.contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_bounded_files_skipping_ignored_dirs() {
        let root = tempfile::tempdir().expect("temp dir");
        fs::create_dir_all(root.path().join("src")).expect("src");
        fs::create_dir_all(root.path().join(".git/objects")).expect("git");
        fs::create_dir_all(root.path().join("target/debug")).expect("target");
        fs::create_dir_all(root.path().join("node_modules/pkg")).expect("node_modules");

        fs::write(root.path().join("README.md"), b"readme").expect("readme");
        fs::write(root.path().join("src/main.rs"), b"fn main() {}").expect("main");
        fs::write(root.path().join(".git/objects/abc"), b"git").expect("git file");
        fs::write(root.path().join("target/debug/bin"), b"bin").expect("target file");
        fs::write(root.path().join("node_modules/pkg/index.js"), b"js").expect("nm file");

        let files = list_directory_files(root.path(), 100).expect("list files");
        assert_eq!(
            files,
            vec!["README.md".to_owned(), "src/main.rs".to_owned()]
        );

        let bounded = list_directory_files(root.path(), 1).expect("bounded list");
        assert_eq!(bounded.len(), 1);
    }

    #[test]
    fn reads_file_within_root_and_enforces_cap() {
        let root = tempfile::tempdir().expect("temp dir");
        fs::create_dir_all(root.path().join("sub")).expect("sub");
        fs::write(root.path().join("sub/hello.txt"), b"0123456789").expect("write");

        let full = read_pane_file(root.path(), "sub/hello.txt", 1024).expect("read full");
        assert_eq!(full, b"0123456789");

        let capped = read_pane_file(root.path(), "sub/hello.txt", 4).expect("read capped");
        assert_eq!(capped, b"0123");

        let large = vec![b'z'; usize::try_from(MAX_READ_FILE_BYTES).expect("usize") + 1024];
        fs::write(root.path().join("large.bin"), &large).expect("write large");
        let hard_capped =
            read_pane_file(root.path(), "large.bin", 10 * 1024 * 1024).expect("hard cap");
        assert_eq!(
            hard_capped.len(),
            usize::try_from(MAX_READ_FILE_BYTES).expect("usize")
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escapes_in_listing_and_reading() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().expect("root dir");
        let outside = tempfile::tempdir().expect("outside dir");
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, b"top-secret").expect("write secret");
        fs::write(root.path().join("ok.txt"), b"public").expect("write ok");
        symlink(&secret, root.path().join("escape.txt")).expect("symlink escape");
        symlink(outside.path(), root.path().join("escape-dir")).expect("symlink dir escape");

        let listed = list_directory_files(root.path(), 100).expect("list");
        assert_eq!(listed, vec!["ok.txt".to_owned()]);

        let err = read_pane_file(root.path(), "escape.txt", 1024).expect_err("escape rejected");
        assert_eq!(err.code, ErrorCode::InvalidRequest);

        let err =
            read_pane_file(root.path(), "../outside.txt", 1024).expect_err("traversal rejected");
        assert_eq!(err.code, ErrorCode::InvalidRequest);
    }
}
