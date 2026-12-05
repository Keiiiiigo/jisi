//! Private connection/FD primitives. No restore state or live replacement.
use super::*;
use std::os::unix::fs::MetadataExt;

#[cfg(target_os = "macos")]
pub(super) fn publish_new_directory(source: &Path, target: &Path) -> Result<(), WorkbenchError> {
    use std::os::unix::ffi::OsStrExt;
    let source = std::ffi::CString::new(source.as_os_str().as_bytes()).map_err(storage)?;
    let target = std::ffi::CString::new(target.as_os_str().as_bytes()).map_err(storage)?;
    if unsafe {
        libc::renameatx_np(
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            target.as_ptr(),
            libc::RENAME_EXCL,
        )
    } != 0
    {
        return Err(storage(std::io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub(super) fn publish_new_directory(_: &Path, _: &Path) -> Result<(), WorkbenchError> {
    Err(storage("safety no-replace publication requires macOS"))
}

pub(super) fn open(path: &Path) -> Result<Connection, WorkbenchError> {
    let metadata = fs::symlink_metadata(path).map_err(storage)?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.nlink() != 1
        || metadata.uid() != unsafe { libc::geteuid() }
    {
        return Err(storage(
            "maintenance database is not a private regular file",
        ));
    }
    // macOS's OS temp directory uses /var -> /private/var. Resolve only the
    // already-owned parent; SQLite NOFOLLOW must still reject the final file.
    let connection = Connection::open_with_flags(
        sqlite_path(path)?,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(storage)?;
    connection
        .busy_timeout(Duration::from_millis(100))
        .map_err(storage)?;
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(storage)?;
    Ok(connection)
}

pub(super) fn sqlite_path(path: &Path) -> Result<PathBuf, WorkbenchError> {
    let parent = path
        .parent()
        .ok_or_else(|| storage("maintenance parent missing"))?;
    let name = path
        .file_name()
        .ok_or_else(|| storage("maintenance basename missing"))?;
    Ok(parent.canonicalize().map_err(storage)?.join(name))
}

pub(super) fn converge(connection: &Connection) -> Result<(), WorkbenchError> {
    converge_with_probe(connection, &mut |_| Ok(()))
}

pub(super) fn converge_with_probe(
    connection: &Connection,
    pulse: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    let mut persist: libc::c_int = 0;
    // The connection remains uniquely borrowed and open throughout both calls.
    let result = unsafe {
        rusqlite::ffi::sqlite3_file_control(
            connection.handle(),
            c"main".as_ptr(),
            rusqlite::ffi::SQLITE_FCNTL_PERSIST_WAL,
            (&mut persist as *mut libc::c_int).cast(),
        )
    };
    if result != rusqlite::ffi::SQLITE_OK || persist != 0 {
        return Err(storage("maintenance could not disable persistent WAL"));
    }
    pulse("candidate_persist_wal_disabled")?;
    let mut log = -1;
    let mut done = -1;
    let result = unsafe {
        rusqlite::ffi::sqlite3_wal_checkpoint_v2(
            connection.handle(),
            c"main".as_ptr(),
            rusqlite::ffi::SQLITE_CHECKPOINT_TRUNCATE,
            &mut log,
            &mut done,
        )
    };
    if result != rusqlite::ffi::SQLITE_OK || log > 0 || done > 0 {
        return Err(storage("maintenance checkpoint was not fully truncated"));
    }
    pulse("candidate_truncated")?;
    Ok(())
}

pub(super) fn identities(path: &Path) -> Result<Vec<(u64, u64)>, WorkbenchError> {
    let mut result = Vec::new();
    for name in [
        path.to_path_buf(),
        PathBuf::from(format!("{}-wal", path.display())),
        PathBuf::from(format!("{}-shm", path.display())),
    ] {
        match fs::symlink_metadata(name) {
            Ok(metadata)
                if metadata.is_file()
                    && !metadata.file_type().is_symlink()
                    && metadata.nlink() == 1 =>
            {
                result.push((metadata.dev(), metadata.ino()))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(storage("maintenance sidecar identity is unsafe")),
        }
    }
    Ok(result)
}

pub(super) fn verify_closed(path: &Path, identities: &[(u64, u64)]) -> Result<(), WorkbenchError> {
    verify_closed_with_probe(path, identities, &mut |_| Ok(()))
}

pub(super) fn verify_closed_with_probe(
    path: &Path,
    identities: &[(u64, u64)],
    pulse: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    for suffix in ["-wal", "-shm", "-journal"] {
        match fs::symlink_metadata(format!("{}{suffix}", path.display())) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(storage("maintenance sidecar remains after close")),
        }
    }
    pulse("candidate_sidecars_absent")?;
    // Pure observation. The coordinator fences main and directory fsync as
    // separate actions after this proof, never as implicit error cleanup.
    verify_no_local_fd(identities)?;
    pulse("candidate_local_fds_clear")
}

#[cfg(target_os = "macos")]
fn verify_no_local_fd(identities: &[(u64, u64)]) -> Result<(), WorkbenchError> {
    let item_size = std::mem::size_of::<libc::proc_fdinfo>();
    let pid = std::process::id() as i32;
    let required =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    if required <= 0 {
        return Err(storage("maintenance FD inventory unavailable"));
    }
    let count = required as usize / item_size + 64;
    let mut descriptors: Vec<libc::proc_fdinfo> = (0..count)
        .map(|_| libc::proc_fdinfo {
            proc_fd: -1,
            proc_fdtype: 0,
        })
        .collect();
    let bytes = descriptors.len() * item_size;
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            descriptors.as_mut_ptr().cast(),
            bytes as i32,
        )
    };
    if read <= 0 || read as usize >= bytes || read as usize % item_size != 0 {
        return Err(storage("maintenance FD inventory is uncertain"));
    }
    for descriptor in &descriptors[..read as usize / item_size] {
        if descriptor.proc_fdtype != libc::PROX_FDTYPE_VNODE as u32 {
            continue;
        }
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe { libc::fstat(descriptor.proc_fd, stat.as_mut_ptr()) } != 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EBADF) {
                continue;
            }
            return Err(storage("maintenance FD identity unavailable"));
        }
        let stat = unsafe { stat.assume_init() };
        if identities.contains(&(stat.st_dev as u64, stat.st_ino)) {
            return Err(storage("maintenance database still has an open local FD"));
        }
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn verify_no_local_fd(_: &[(u64, u64)]) -> Result<(), WorkbenchError> {
    Err(storage("maintenance FD proof requires macOS"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::store::{StoreBootstrap, TestStoreRoot};

    #[test]
    fn safety_2a_wal_only_generation_is_main_durable_and_no_fd_proof_detects_leak() {
        let root = TestStoreRoot::new();
        let service = StoreBootstrap::open_d2_at_root(root.path()).unwrap();
        let old = service.store_generation().unwrap();
        drop(service);
        let path = root.path().join("data/workbench.sqlite3");
        let writer = open(&path).unwrap();
        writer.pragma_update(None, "journal_mode", "WAL").unwrap();
        writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        let mut persist = 1i32;
        assert_eq!(
            unsafe {
                rusqlite::ffi::sqlite3_file_control(
                    writer.handle(),
                    c"main".as_ptr(),
                    rusqlite::ffi::SQLITE_FCNTL_PERSIST_WAL,
                    (&mut persist as *mut i32).cast(),
                )
            },
            rusqlite::ffi::SQLITE_OK
        );
        let new = Uuid::new_v4().to_string();
        writer
            .execute(
                "UPDATE store_metadata SET store_generation=?1 WHERE id=1",
                [&new],
            )
            .unwrap();
        let immutable = || {
            Connection::open_with_flags(
                format!("file:{}?immutable=1", sqlite_path(&path).unwrap().display()),
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
            )
            .unwrap()
        };
        assert_eq!(
            immutable()
                .query_row("SELECT store_generation FROM store_metadata", [], |r| {
                    r.get::<_, String>(0)
                })
                .unwrap(),
            old,
            "negative control must ignore WAL-only generation"
        );
        writer.close().unwrap();
        assert!(PathBuf::from(format!("{}-wal", path.display())).exists());
        let maintenance = open(&path).unwrap();
        converge(&maintenance).unwrap();
        let ids = identities(&path).unwrap();
        maintenance.close().unwrap();
        let leaked = File::open(&path).unwrap();
        assert!(
            verify_closed(&path, &ids).is_err(),
            "open raw main FD is not zero-FD proof"
        );
        drop(leaked);
        verify_closed(&path, &ids).unwrap();
        assert_eq!(
            immutable()
                .query_row("SELECT store_generation FROM store_metadata", [], |r| {
                    r.get::<_, String>(0)
                })
                .unwrap(),
            new
        );
    }

    #[test]
    fn safety_2a_real_reader_blocks_truncate_until_released() {
        let root = TestStoreRoot::new();
        drop(StoreBootstrap::open_d2_at_root(root.path()).unwrap());
        let path = root.path().join("data/workbench.sqlite3");
        let writer = open(&path).unwrap();
        writer.pragma_update(None, "journal_mode", "WAL").unwrap();
        let reader = open_read_only(&path).unwrap();
        reader
            .execute_batch("BEGIN; SELECT * FROM store_metadata;")
            .unwrap();
        writer
            .execute("UPDATE store_metadata SET commit_seq=commit_seq+1", [])
            .unwrap();
        assert!(
            converge(&writer).is_err(),
            "SQLITE_BUSY must not be interpreted as convergence"
        );
        reader.execute_batch("ROLLBACK").unwrap();
        reader.close().unwrap();
        converge(&writer).unwrap();
        let ids = identities(&path).unwrap();
        writer.close().unwrap();
        verify_closed(&path, &ids).unwrap();
    }

    #[test]
    fn safety_2a_unknown_publication_directory_is_never_replaced() {
        let root = TestStoreRoot::new();
        let source = root.path().join("synthetic-source");
        let target = root.path().join("synthetic-unknown");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&target).unwrap();
        // Even an empty foreign directory cannot be replaced by rename.
        assert!(publish_new_directory(&source, &target).is_err());
        assert!(source.is_dir());
        assert!(target.is_dir());
    }
}
