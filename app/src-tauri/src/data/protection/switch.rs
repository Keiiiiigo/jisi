//! Pinned same-parent file primitives only; no state machine or gate release.
use super::*;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity(u64, u64);

pub(super) struct Pinned {
    directory: File,
    path: PathBuf,
    live: String,
    candidate: String,
    live_id: Option<Identity>,
    candidate_id: Option<Identity>,
}

impl Pinned {
    pub(super) fn open(root: &Path, journal: &journal::Journal) -> Result<Self, WorkbenchError> {
        Self::open_with_candidate(root, journal, &journal.candidate_basename)
    }

    pub(super) fn open_rollback(
        root: &Path,
        journal: &journal::Journal,
    ) -> Result<Self, WorkbenchError> {
        Self::open_with_candidate(root, journal, &journal.rollback_basename)
    }

    fn open_with_candidate(
        root: &Path,
        journal: &journal::Journal,
        candidate: &str,
    ) -> Result<Self, WorkbenchError> {
        let path = root.join("data");
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .map_err(storage)?;
        let meta = directory.metadata().map_err(storage)?;
        if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } {
            return Err(storage("switch parent is unsafe"));
        }
        let mut value = Self {
            directory,
            path,
            live: journal.live_basename.clone(),
            candidate: candidate.into(),
            live_id: None,
            candidate_id: None,
        };
        value.live_id = value.identity(&value.live)?;
        value.candidate_id = value.identity(&value.candidate)?;
        value.check()?;
        Ok(value)
    }

    fn file(&self, name: &str) -> Result<File, std::io::Error> {
        if name.contains('/') || name.is_empty() || name == "." || name == ".." {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let name = std::ffi::CString::new(name).map_err(|_| std::io::ErrorKind::InvalidInput)?;
        let fd = unsafe {
            libc::openat(
                self.directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn identity(&self, name: &str) -> Result<Option<Identity>, WorkbenchError> {
        let file = match self.file(name) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(storage(error)),
        };
        let meta = file.metadata().map_err(storage)?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.dev() != self.directory.metadata().map_err(storage)?.dev()
        {
            return Err(storage(
                "switch file is not a same-device private regular file",
            ));
        }
        Ok(Some(Identity(meta.dev(), meta.ino())))
    }

    pub(super) fn candidate_missing(&self) -> bool {
        self.candidate_id.is_none()
    }

    pub(super) fn check(&self) -> Result<(), WorkbenchError> {
        let path = fs::symlink_metadata(&self.path).map_err(storage)?;
        let fd = self.directory.metadata().map_err(storage)?;
        if !path.is_dir()
            || path.file_type().is_symlink()
            || (path.dev(), path.ino()) != (fd.dev(), fd.ino())
            || self.identity(&self.live)? != self.live_id
            || self.identity(&self.candidate)? != self.candidate_id
        {
            return Err(storage("pinned switch identity changed"));
        }
        Ok(())
    }

    /// Consumes the candidate basename once. There is deliberately no retry.
    pub(super) fn replace_once(
        &mut self,
        pulse: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
    ) -> Result<(), WorkbenchError> {
        if self.live_id.is_none()
            || self.candidate_id.is_none()
            || self.live_id == self.candidate_id
        {
            return Err(storage("switch requires distinct old and candidate files"));
        }
        pulse("before_switch_candidate_fsync")?;
        self.check()?;
        self.file(&self.candidate)
            .and_then(|file| file.sync_all())
            .map_err(storage)?;
        pulse("switch_candidate_fsynced")?;
        self.check()?;
        let from = std::ffi::CString::new(self.candidate.as_str()).map_err(storage)?;
        let to = std::ffi::CString::new(self.live.as_str()).map_err(storage)?;
        pulse("before_live_rename")?;
        self.check()?;
        for name in [&self.live, &self.candidate] {
            let path = self.path.join(name);
            maintenance::verify_closed(&path, &maintenance::identities(&path)?)?;
        }
        // FD inventory can itself be slow; never spend its elapsed lease on
        // the following live mutation.
        pulse("live_replace_fenced")?;
        #[cfg(target_os = "macos")]
        let result = unsafe {
            libc::renameat(
                self.directory.as_raw_fd(),
                from.as_ptr(),
                self.directory.as_raw_fd(),
                to.as_ptr(),
            )
        };
        #[cfg(not(target_os = "macos"))]
        let result = -1;
        if result != 0 {
            return Err(storage(std::io::Error::last_os_error()));
        }
        self.live_id = self.candidate_id.take();
        pulse("live_renamed")?;
        self.check()?;
        Ok(())
    }

    pub(super) fn sync_live(
        &self,
        pulse: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
    ) -> Result<(), WorkbenchError> {
        if self.live_id.is_none() || self.candidate_id.is_some() {
            return Err(storage("new live identity is uncertain"));
        }
        pulse("before_switched_live_fsync")?;
        self.check()?;
        self.file(&self.live)
            .and_then(|file| file.sync_all())
            .map_err(storage)?;
        pulse("switched_live_fsynced")?;
        self.check()?;
        pulse("before_switched_parent_fsync")?;
        self.directory.sync_all().map_err(storage)?;
        pulse("switched_parent_fsynced")?;
        self.check()
    }
}
