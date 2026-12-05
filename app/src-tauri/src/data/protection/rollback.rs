//! Immutable rollback-copy primitives only; no live replacement or state.
use super::*;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;

pub(super) fn prepare(
    source: &Path,
    target: &Path,
    verify: &mut impl FnMut(&Path) -> Result<(), WorkbenchError>,
    pulse: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    pulse("before_rollback_copy_open")?;
    let parent = target
        .parent()
        .ok_or_else(|| storage("rollback parent missing"))?;
    let name = target
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| storage("rollback name invalid"))?;
    let partial = format!("{name}.part");
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(parent)
        .map_err(storage)?;
    let dm = directory.metadata().map_err(storage)?;
    if dm.uid() != unsafe { libc::geteuid() } {
        return Err(storage("rollback parent owner differs"));
    }
    let open = |name: &str, flags: i32| -> Result<File, std::io::Error> {
        let name = std::ffi::CString::new(name).map_err(|_| std::io::ErrorKind::InvalidInput)?;
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                0o600,
            )
        };
        if fd < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(unsafe { File::from_raw_fd(fd) })
        }
    };
    match open(name, libc::O_RDONLY) {
        Ok(file) => {
            private(&file, dm.dev())?;
            drop(file);
            match open(&partial, libc::O_RDONLY) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err(storage("temporary beside rollback candidate")),
            }
            pulse("rollback_existing_open")?;
            verify(target)?;
            pulse("rollback_existing_verified")?;
            open(name, libc::O_RDONLY)
                .and_then(|f| f.sync_all())
                .map_err(storage)?;
            pulse("rollback_existing_fsynced")?;
            directory.sync_all().map_err(storage)?;
            return pulse("rollback_existing_directory_fsynced");
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(storage(e)),
    }
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(source)
        .map_err(storage)?;
    let source_meta = input.metadata().map_err(storage)?;
    if !source_meta.is_file()
        || source_meta.nlink() != 1
        || source_meta.uid() != unsafe { libc::geteuid() }
    {
        return Err(storage("rollback source unsafe"));
    }
    pulse("rollback_source_open")?;
    let mut output = match open(&partial, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL) {
        Ok(file) => {
            pulse("rollback_copy_created")?;
            file
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            open(&partial, libc::O_RDWR).map_err(storage)?
        }
        Err(e) => return Err(storage(e)),
    };
    let meta = private(&output, dm.dev())?;
    if meta.len() > source_meta.len() {
        return Err(storage("rollback prefix too long"));
    }
    let mut left = meta.len();
    let mut a = [0u8; 65536];
    let mut b = [0u8; 65536];
    while left > 0 {
        let n = left.min(a.len() as u64) as usize;
        pulse("before_rollback_prefix_read")?;
        input.read_exact(&mut a[..n]).map_err(storage)?;
        pulse("rollback_prefix_source_read")?;
        output.read_exact(&mut b[..n]).map_err(storage)?;
        pulse("rollback_prefix_partial_read")?;
        if a[..n] != b[..n] {
            return Err(storage("rollback partial differs"));
        }
        left -= n as u64;
    }
    loop {
        pulse("before_rollback_copy_read")?;
        let n = input.read(&mut a).map_err(storage)?;
        pulse("rollback_copy_read")?;
        if n == 0 {
            break;
        }
        output.write_all(&a[..n]).map_err(storage)?;
        pulse("rollback_copy_written")?;
    }
    pulse("before_rollback_copy_fsync")?;
    output.sync_all().map_err(storage)?;
    pulse("rollback_copy_fsynced")?;
    drop(output);
    drop(input);
    let partial_path = parent.join(&partial);
    verify(&partial_path)?;
    pulse("rollback_copy_verified")?;
    let pm = fs::symlink_metadata(&partial_path).map_err(storage)?;
    let current = fs::symlink_metadata(parent).map_err(storage)?;
    if (pm.dev(), pm.ino()) != (meta.dev(), meta.ino())
        || (current.dev(), current.ino()) != (dm.dev(), dm.ino())
    {
        return Err(storage("rollback pinned identity changed"));
    }
    let from = std::ffi::CString::new(partial).map_err(storage)?;
    let to = std::ffi::CString::new(name).map_err(storage)?;
    pulse("before_rollback_copy_publish")?;
    let current_partial = fs::symlink_metadata(&partial_path).map_err(storage)?;
    let current_parent = fs::symlink_metadata(parent).map_err(storage)?;
    if (current_partial.dev(), current_partial.ino()) != (meta.dev(), meta.ino())
        || (current_parent.dev(), current_parent.ino()) != (dm.dev(), dm.ino())
    {
        return Err(storage("rollback publication identity changed"));
    }
    if unsafe {
        libc::renameatx_np(
            directory.as_raw_fd(),
            from.as_ptr(),
            directory.as_raw_fd(),
            to.as_ptr(),
            libc::RENAME_EXCL,
        )
    } != 0
    {
        return Err(storage(std::io::Error::last_os_error()));
    }
    pulse("rollback_copy_published")?;
    directory.sync_all().map_err(storage)?;
    pulse("rollback_copy_directory_fsynced")?;
    verify(target)?;
    pulse("rollback_candidate_verified")
}

fn private(file: &File, device: u64) -> Result<fs::Metadata, WorkbenchError> {
    let m = file.metadata().map_err(storage)?;
    if !m.is_file() || m.nlink() != 1 || m.uid() != unsafe { libc::geteuid() } || m.dev() != device
    {
        return Err(storage("rollback file unsafe"));
    }
    Ok(m)
}
