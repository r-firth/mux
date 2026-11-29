//! Chunked remote file staging (`Request::StageFile`).
//!
//! Writes uploaded chunks into `<state_dir>/drops/<upload_id>-<filename>` with
//! strict validation:
//! - Filenames validated by [`mux_protocol::validate_stage_filename`]
//! - 50 MiB per-file size cap
//! - Bounded concurrent in-flight uploads per connection
//! - `drops/` directory created with mode `0700`, staged files mode `0600`
//! - Symlinks rejected for `drops/` and destination files
//! - Incomplete uploads automatically removed when the client disconnects

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use mux_protocol::{ErrorCode, RemoteError, Response, validate_stage_filename};
use uuid::Uuid;

/// Maximum total size of a single staged file (50 MiB).
pub const MAX_STAGED_FILE_BYTES: usize = 50 * 1024 * 1024;
/// Maximum number of concurrent unfinished uploads per client connection.
pub const MAX_CONCURRENT_UPLOADS: usize = 16;
/// Subdirectory under `state_dir` where staged uploads are written.
pub const DROPS_DIR_NAME: &str = "drops";

struct ActiveUpload {
    filename: String,
    temp_path: PathBuf,
    final_path: PathBuf,
    file: File,
    bytes_written: usize,
}

/// Per-connection upload tracker. Dropping the manager cleans up all incomplete
/// partial files on disk.
pub struct UploadManager {
    state_dir: PathBuf,
    active: HashMap<u64, ActiveUpload>,
}

impl UploadManager {
    #[must_use]
    pub fn new(state_dir: PathBuf) -> Self {
        Self {
            state_dir,
            active: HashMap::new(),
        }
    }

    /// Process one `Request::StageFile` chunk.
    pub fn stage_chunk(
        &mut self,
        upload_id: u64,
        filename: &str,
        chunk: &[u8],
        done: bool,
    ) -> Result<Response, RemoteError> {
        let filename = validate_stage_filename(filename)?;

        if !self.active.contains_key(&upload_id) {
            if self.active.len() >= MAX_CONCURRENT_UPLOADS {
                return Err(RemoteError::new(
                    ErrorCode::Conflict,
                    format!("too many concurrent uploads (limit: {MAX_CONCURRENT_UPLOADS})"),
                ));
            }
            let entry = self.start_upload(upload_id, filename)?;
            self.active.insert(upload_id, entry);
        }

        let Some(upload) = self.active.get_mut(&upload_id) else {
            return Err(RemoteError::new(
                ErrorCode::Internal,
                "active upload missing immediately after insert",
            ));
        };

        if upload.filename != filename {
            return Err(RemoteError::new(
                ErrorCode::InvalidRequest,
                "upload filename does not match earlier chunks for this upload_id",
            ));
        }

        let Some(new_total) = upload.bytes_written.checked_add(chunk.len()) else {
            self.abort_upload(upload_id);
            return Err(RemoteError::new(
                ErrorCode::InvalidRequest,
                "staged file size overflowed",
            ));
        };
        if new_total > MAX_STAGED_FILE_BYTES {
            self.abort_upload(upload_id);
            return Err(RemoteError::new(
                ErrorCode::InvalidRequest,
                format!("staged file exceeds maximum size of {MAX_STAGED_FILE_BYTES} bytes"),
            ));
        }

        if let Err(err) = upload.file.write_all(chunk) {
            self.abort_upload(upload_id);
            return Err(RemoteError::new(
                ErrorCode::Internal,
                format!("failed writing staged upload chunk: {err}"),
            ));
        }
        upload.bytes_written = new_total;

        if !done {
            return Ok(Response::Ack);
        }

        let Some(mut completed) = self.active.remove(&upload_id) else {
            return Err(RemoteError::new(
                ErrorCode::Internal,
                "active upload missing during finalization",
            ));
        };

        if let Err(err) = finalize_upload(&mut completed) {
            let _ = fs::remove_file(&completed.temp_path);
            return Err(err);
        }

        Ok(Response::StagedFile {
            path: completed.final_path,
        })
    }

    fn start_upload(&self, upload_id: u64, filename: &str) -> Result<ActiveUpload, RemoteError> {
        let drops_dir = ensure_drops_dir(&self.state_dir)?;
        let final_path = drops_dir.join(format!("{upload_id}-{filename}"));
        reject_symlink(&final_path)?;

        let temp_name = format!(
            ".upload-{}-{}-{upload_id}.part",
            std::process::id(),
            Uuid::new_v4()
        );
        let temp_path = drops_dir.join(temp_name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let file = options.open(&temp_path).map_err(|err| {
            RemoteError::new(
                ErrorCode::Internal,
                format!("failed creating temporary staged file: {err}"),
            )
        })?;

        Ok(ActiveUpload {
            filename: filename.to_owned(),
            temp_path,
            final_path,
            file,
            bytes_written: 0,
        })
    }

    fn abort_upload(&mut self, upload_id: u64) {
        if let Some(upload) = self.active.remove(&upload_id) {
            drop(upload.file);
            let _ = fs::remove_file(&upload.temp_path);
        }
    }
}

impl Drop for UploadManager {
    fn drop(&mut self) {
        for (_, upload) in self.active.drain() {
            drop(upload.file);
            let _ = fs::remove_file(&upload.temp_path);
        }
    }
}

fn ensure_drops_dir(state_dir: &Path) -> Result<PathBuf, RemoteError> {
    reject_symlink(state_dir)?;
    let drops_dir = state_dir.join(DROPS_DIR_NAME);
    match fs::symlink_metadata(&drops_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(RemoteError::new(
                    ErrorCode::InvalidRequest,
                    "drops staging directory must be a real directory, not a symlink",
                ));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(&drops_dir).map_err(|create_err| {
                RemoteError::new(
                    ErrorCode::Internal,
                    format!("failed creating drops directory: {create_err}"),
                )
            })?;
        }
        Err(err) => {
            return Err(RemoteError::new(
                ErrorCode::Internal,
                format!("failed inspecting drops directory: {err}"),
            ));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&drops_dir, fs::Permissions::from_mode(0o700)).map_err(|err| {
            RemoteError::new(
                ErrorCode::Internal,
                format!("failed setting drops directory permissions: {err}"),
            )
        })?;
    }
    Ok(drops_dir)
}

fn reject_symlink(path: &Path) -> Result<(), RemoteError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(RemoteError::new(
            ErrorCode::InvalidRequest,
            "refusing to stage through a symbolic link",
        )),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(RemoteError::new(
            ErrorCode::Internal,
            format!("failed inspecting staging path: {err}"),
        )),
    }
}

fn finalize_upload(upload: &mut ActiveUpload) -> Result<(), RemoteError> {
    upload.file.flush().map_err(|err| {
        RemoteError::new(
            ErrorCode::Internal,
            format!("failed flushing staged file: {err}"),
        )
    })?;
    upload.file.sync_all().map_err(|err| {
        RemoteError::new(
            ErrorCode::Internal,
            format!("failed syncing staged file: {err}"),
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        upload
            .file
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|err| {
                RemoteError::new(
                    ErrorCode::Internal,
                    format!("failed setting staged file permissions: {err}"),
                )
            })?;
    }
    reject_symlink(&upload.final_path)?;
    fs::rename(&upload.temp_path, &upload.final_path).map_err(|err| {
        RemoteError::new(
            ErrorCode::Internal,
            format!("failed moving staged file into place: {err}"),
        )
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunked_upload_creates_private_file_and_drops_dir() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut manager = UploadManager::new(dir.path().to_path_buf());

        assert_eq!(
            manager
                .stage_chunk(7, "notes.txt", b"hello ", false)
                .expect("chunk 1"),
            Response::Ack
        );
        let response = manager
            .stage_chunk(7, "notes.txt", b"world", true)
            .expect("chunk 2");
        let Response::StagedFile { path } = response else {
            panic!("expected StagedFile, got {response:?}");
        };
        assert_eq!(path, dir.path().join("drops").join("7-notes.txt"));
        assert_eq!(fs::read(&path).expect("read staged"), b"hello world");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let dir_mode = fs::metadata(dir.path().join("drops"))
                .expect("dir meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            let file_mode = fs::metadata(&path).expect("file meta").permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600);
        }
    }

    #[test]
    fn rejects_traversal_size_cap_and_cleans_up_on_drop() {
        let dir = tempfile::tempdir().expect("temp dir");
        {
            let mut manager = UploadManager::new(dir.path().to_path_buf());
            assert_eq!(
                manager
                    .stage_chunk(1, "../evil.txt", b"x", true)
                    .expect_err("traversal rejected")
                    .code,
                ErrorCode::InvalidRequest
            );
            assert_eq!(
                manager
                    .stage_chunk(2, "partial.bin", b"incomplete", false)
                    .expect("start partial"),
                Response::Ack
            );

            // Exceed 50 MiB cap across two chunks.
            let big = vec![0_u8; 30 * 1024 * 1024];
            assert_eq!(
                manager
                    .stage_chunk(3, "huge.bin", &big, false)
                    .expect("first 30 MiB"),
                Response::Ack
            );
            let err = manager
                .stage_chunk(3, "huge.bin", &big, true)
                .expect_err("exceeds 50 MiB");
            assert_eq!(err.code, ErrorCode::InvalidRequest);
        }

        // After dropping UploadManager, no `.part` files remain in drops/.
        let drops = dir.path().join("drops");
        let entries: Vec<_> = fs::read_dir(&drops)
            .expect("read drops")
            .filter_map(Result::ok)
            .collect();
        assert!(
            entries.is_empty(),
            "incomplete uploads should be cleaned up on drop, found: {entries:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_drops_dir_and_symlink_destination() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("temp dir");
        let outside = tempfile::tempdir().expect("outside dir");
        symlink(outside.path(), dir.path().join("drops")).expect("symlink drops");

        let mut manager = UploadManager::new(dir.path().to_path_buf());
        let err = manager
            .stage_chunk(1, "a.txt", b"data", true)
            .expect_err("symlink drops rejected");
        assert_eq!(err.code, ErrorCode::InvalidRequest);

        fs::remove_file(dir.path().join("drops")).expect("remove symlink");
        fs::create_dir(dir.path().join("drops")).expect("real drops");
        let outside_file = outside.path().join("target.txt");
        fs::write(&outside_file, b"original").expect("write target");
        symlink(&outside_file, dir.path().join("drops").join("2-a.txt")).expect("symlink file");

        let err = manager
            .stage_chunk(2, "a.txt", b"overwrite", true)
            .expect_err("symlink destination rejected");
        assert_eq!(err.code, ErrorCode::InvalidRequest);
        assert_eq!(fs::read(&outside_file).expect("read"), b"original");
    }

    #[test]
    fn enforces_max_concurrent_uploads() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut manager = UploadManager::new(dir.path().to_path_buf());
        for id in 0..MAX_CONCURRENT_UPLOADS as u64 {
            assert_eq!(
                manager
                    .stage_chunk(id, "f.txt", b"x", false)
                    .expect("within limit"),
                Response::Ack
            );
        }
        let err = manager
            .stage_chunk(MAX_CONCURRENT_UPLOADS as u64, "f.txt", b"x", false)
            .expect_err("over limit");
        assert_eq!(err.code, ErrorCode::Conflict);
    }
}
