//! Private bounded journal files. No business connection, gate release or live rename.
use super::*;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;

const LIMIT: u64 = 8192;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum State {
    SwitchReady,
    Switched,
    RollbackRequired,
    RolledBack,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Journal {
    pub version: u32,
    pub operation_id: String,
    pub backup_id: String,
    pub safety_backup_id: String,
    pub old_generation: String,
    pub candidate_generation: String,
    pub old_digest: String,
    pub candidate_digest: String,
    pub live_basename: String,
    pub candidate_basename: String,
    pub rollback_basename: String,
    pub state: State,
}

pub(super) fn basename(operation: &str) -> String {
    format!(".restore-{operation}.journal")
}

pub(super) fn read(root: &Path, operation: &str) -> Result<Journal, WorkbenchError> {
    validate_uuid(operation)?;
    let value = Directory::open(&root.join("data"))?.read(&basename(operation))?;
    if value.operation_id != operation {
        return Err(storage("journal operation differs"));
    }
    Ok(value)
}

/// Only the already-bound ready journal may advance. No generic overwrite or
/// rollback is exposed. Unknown partials are retained, never truncated.
pub(super) fn mark_switched(
    root: &Path,
    ready: &Journal,
    pulse: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    transition(root, ready, State::Switched, pulse)
}

pub(super) fn mark_old_terminal(
    root: &Path,
    ready: &Journal,
    pulse: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    transition(root, ready, State::RolledBack, pulse)
}

pub(super) fn mark_rollback_required(
    root: &Path,
    switched: &Journal,
    pulse: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    if switched.state != State::Switched {
        return Err(storage("rollback requires switched journal"));
    }
    transition(root, switched, State::RollbackRequired, pulse)
}

pub(super) fn mark_rolled_back(
    root: &Path,
    required: &Journal,
    pulse: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    if required.state != State::RollbackRequired {
        return Err(storage("rollback completion requires consumed permission"));
    }
    transition(root, required, State::RolledBack, pulse)
}

fn transition(
    root: &Path,
    ready: &Journal,
    next: State,
    pulse: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    ready.validate()?;
    if !matches!(
        (&ready.state, &next),
        (State::SwitchReady, State::Switched | State::RolledBack)
            | (State::Switched, State::RollbackRequired)
            | (State::RollbackRequired, State::RolledBack)
    ) {
        return Err(storage("switch journal transition is invalid"));
    }
    let mut target = ready.clone();
    target.state = next;
    let bytes = serde_json::to_vec(&target).map_err(serialization)?;
    pulse("before_switched_journal_open")?;
    let directory = Directory::open(&root.join("data"))?;
    let name = basename(&ready.operation_id);
    let temporary = format!("{name}.next");
    let original = directory.read(&name)?;
    if original != *ready && original != target {
        return Err(storage("switched journal binding differs"));
    }
    if original == *ready {
        pulse("before_switched_journal_create")?;
        let mut file = match directory.file(&temporary, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL)
        {
            Ok(file) => {
                pulse("switched_journal_created")?;
                file
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                directory.file(&temporary, libc::O_RDWR).map_err(storage)?
            }
            Err(error) => return Err(storage(error)),
        };
        let meta = file.metadata().map_err(storage)?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.len() > bytes.len() as u64
        {
            return Err(storage("switched journal partial is unsafe"));
        }
        let mut prefix = Vec::new();
        (&mut file)
            .take(LIMIT + 1)
            .read_to_end(&mut prefix)
            .map_err(storage)?;
        if !bytes.starts_with(&prefix) {
            return Err(storage("switched journal partial differs"));
        }
        for chunk in bytes[prefix.len()..].chunks(64) {
            pulse("before_switched_journal_write")?;
            file.write_all(chunk).map_err(storage)?;
            pulse("switched_journal_written")?;
        }
        pulse("before_switched_journal_file_fsync")?;
        file.sync_all().map_err(storage)?;
        pulse("switched_journal_file_fsynced")?;
        drop(file);
        if directory.read(&temporary)? != target {
            return Err(storage("switched journal partial verification failed"));
        }
        pulse("before_switched_journal_publish")?;
        if directory.read(&name)? != *ready {
            return Err(storage("journal predecessor changed"));
        }
        let from = std::ffi::CString::new(temporary.as_str()).map_err(storage)?;
        let to = std::ffi::CString::new(name.as_str()).map_err(storage)?;
        if unsafe {
            libc::renameat(
                directory.fd.as_raw_fd(),
                from.as_ptr(),
                directory.fd.as_raw_fd(),
                to.as_ptr(),
            )
        } != 0
        {
            return Err(storage(std::io::Error::last_os_error()));
        }
        pulse("switched_journal_published")?;
    } else {
        match directory.file(&temporary, libc::O_RDONLY) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(file) => {
                if private_bytes(file)? != bytes {
                    return Err(storage("unknown temporary beside switched journal"));
                }
            }
            _ => return Err(storage("unknown temporary beside switched journal")),
        }
    }
    pulse("before_switched_journal_final_fsync")?;
    directory
        .file(&name, libc::O_RDONLY)
        .and_then(|file| file.sync_all())
        .map_err(storage)?;
    pulse("switched_journal_final_fsynced")?;
    directory.fd.sync_all().map_err(storage)?;
    pulse("switched_journal_directory_fsynced")?;
    if directory.read(&name)? != target {
        return Err(storage("switched journal publication differs"));
    }
    pulse("switched_journal_verified")
}

impl Journal {
    pub(super) fn validate(&self) -> Result<(), WorkbenchError> {
        for id in [
            &self.operation_id,
            &self.backup_id,
            &self.safety_backup_id,
            &self.old_generation,
            &self.candidate_generation,
        ] {
            validate_uuid(id)?;
        }
        validate_digest(&self.old_digest)?;
        validate_digest(&self.candidate_digest)?;
        if self.version != 1
            || self.old_generation == self.candidate_generation
            || self.live_basename != "workbench.sqlite3"
            || self.candidate_basename != format!(".restore-{}.candidate", self.operation_id)
            || self.rollback_basename != format!(".restore-{}.rollback", self.operation_id)
        {
            return Err(storage("journal binding is invalid"));
        }
        Ok(())
    }
}

struct Directory {
    fd: File,
}
impl Directory {
    fn open(path: &Path) -> Result<Self, WorkbenchError> {
        let fd = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(path)
            .map_err(storage)?;
        let meta = fd.metadata().map_err(storage)?;
        if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } {
            return Err(storage("journal directory identity is unsafe"));
        }
        Ok(Self { fd })
    }
    fn file(&self, name: &str, flags: i32) -> Result<File, std::io::Error> {
        if name.contains('/') || name.contains('\0') {
            return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
        }
        let name = std::ffi::CString::new(name).map_err(|_| std::io::ErrorKind::InvalidInput)?;
        let fd = unsafe {
            libc::openat(
                self.fd.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
                0o600,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(unsafe { File::from_raw_fd(fd) })
    }
    fn read(&self, name: &str) -> Result<Journal, WorkbenchError> {
        let file = self.file(name, libc::O_RDONLY).map_err(storage)?;
        let bytes = private_bytes(file)?;
        let journal: Journal = serde_json::from_slice(&bytes).map_err(serialization)?;
        journal.validate()?;
        Ok(journal)
    }
}

fn private_bytes(mut file: File) -> Result<Vec<u8>, WorkbenchError> {
    let meta = file.metadata().map_err(storage)?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.len() > LIMIT
    {
        return Err(storage("journal file identity is unsafe"));
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(storage)?;
    if bytes.len() as u64 > LIMIT {
        return Err(storage("journal exceeds its bound"));
    }
    Ok(bytes)
}

/// No repair, creation, SQLite writes or live DB opens. All evidence produced
/// by this staged implementation remains nonterminal and blocks admission.
pub(super) fn pending(
    root: &Path,
    connection: Option<&Connection>,
) -> Result<Option<String>, WorkbenchError> {
    let mut pending = release::pending(root, connection)?;
    if let Some(connection) = connection {
        let mut statement=connection.prepare("SELECT operation_id,journal_basename FROM restore_attempts WHERE journal_basename IS NOT NULL ORDER BY operation_id").map_err(storage)?;
        let reserved = statement
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        for (operation, name) in reserved {
            validate_uuid(&operation)?;
            if name != basename(&operation) {
                return Err(storage("journal reservation is invalid"));
            }
            if !release::released(root, connection, &operation)? {
                pending = Some(operation);
            }
        }
    }
    let data = root.join("data");
    match fs::symlink_metadata(&data) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(pending),
        Err(error) => return Err(storage(error)),
        Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
            return Err(storage("journal directory is unsafe"))
        }
        _ => {}
    }
    let directory = Directory::open(&data)?;
    for entry in fs::read_dir(&data).map_err(storage)? {
        let name = entry.map_err(storage)?.file_name();
        let bytes = name.as_encoded_bytes();
        if !bytes.starts_with(b".restore-") || !bytes.windows(8).any(|part| part == b".journal") {
            continue;
        }
        let name = name
            .to_str()
            .ok_or_else(|| storage("journal filename is invalid"))?;
        if name.ends_with(".next") {
            return Err(storage("journal temporary requires original operation"));
        }
        let final_name = name.strip_suffix(".next").unwrap_or(name);
        let operation = final_name
            .strip_prefix(".restore-")
            .and_then(|v| v.strip_suffix(".journal"))
            .ok_or_else(|| storage("unknown journal evidence"))?;
        validate_uuid(operation)?;
        let journal = directory.read(name)?;
        if journal.operation_id != operation {
            return Err(storage("journal filename binding differs"));
        }
        let connection =
            connection.ok_or_else(|| storage("orphan journal has no protection binding"))?;
        let matched:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM restore_attempts a JOIN maintenance_sessions s USING(operation_id) JOIN protection_operations p USING(operation_id) WHERE a.operation_id=?1 AND a.journal_basename=?2 AND a.backup_id=?3 AND a.safety_backup_id=?4 AND a.expected_generation=?5 AND a.candidate_generation=?6 AND a.pre_restore_business_digest=?7 AND p.capability='RestoreBackupV1')",params![operation,final_name,journal.backup_id,journal.safety_backup_id,journal.old_generation,journal.candidate_generation,journal.old_digest],|r|r.get(0)).map_err(storage)?;
        if !matched {
            return Err(storage("journal differs from protection binding"));
        }
        if !release::released(root, connection, operation)? {
            pending = Some(operation.to_owned());
        }
    }
    Ok(pending)
}

/// Initial switch_ready publication only. Future state changes require a
/// separately reviewed identity-checked update protocol, not overwrite here.
pub(super) fn publish(
    root: &Path,
    expected: &Journal,
    pulse: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    expected.validate()?;
    if expected.state != State::SwitchReady {
        return Err(storage("only switch_ready journal publication is enabled"));
    }
    pulse("before_journal_directory_open")?;
    let directory = Directory::open(&root.join("data"))?;
    pulse("journal_directory_opened")?;
    let name = basename(&expected.operation_id);
    let temporary = format!("{name}.next");
    let bytes = serde_json::to_vec(expected).map_err(serialization)?;
    match directory.file(&name, libc::O_RDONLY) {
        Ok(file) => {
            let actual: Journal =
                serde_json::from_slice(&private_bytes(file)?).map_err(serialization)?;
            if &actual != expected {
                return Err(storage("existing journal identity differs"));
            }
            match directory.file(&temporary, libc::O_RDONLY) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Ok(file) => {
                    if private_bytes(file)? != bytes {
                        return Err(storage("unknown temporary beside published journal"));
                    }
                }
                _ => return Err(storage("unknown temporary beside published journal")),
            }
            pulse("journal_existing_verified")?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            pulse("before_journal_temporary_create")?;
            let mut file =
                match directory.file(&temporary, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL) {
                    Ok(file) => {
                        pulse("journal_temporary_created")?;
                        file
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        pulse("before_journal_temporary_resume")?;
                        directory.file(&temporary, libc::O_RDWR).map_err(storage)?
                    }
                    Err(error) => return Err(storage(error)),
                };
            let metadata = file.metadata().map_err(storage)?;
            if !metadata.is_file()
                || metadata.nlink() != 1
                || metadata.uid() != unsafe { libc::geteuid() }
                || metadata.len() > bytes.len() as u64
            {
                return Err(storage("journal partial identity is unsafe"));
            }
            let mut prefix = Vec::new();
            (&mut file)
                .take(LIMIT + 1)
                .read_to_end(&mut prefix)
                .map_err(storage)?;
            if !bytes.starts_with(&prefix) {
                return Err(storage("journal partial differs from original binding"));
            }
            pulse("journal_temporary_prefix_verified")?;
            let remaining = &bytes[prefix.len()..];
            for chunk in remaining.chunks(64) {
                pulse("before_journal_write")?;
                file.write_all(chunk).map_err(storage)?;
                pulse("journal_written")?;
            }
            pulse("before_journal_file_fsync")?;
            file.sync_all().map_err(storage)?;
            pulse("journal_file_fsynced")?;
            drop(file);
            if directory.read(&temporary)? != *expected {
                return Err(storage("journal staged verification failed"));
            }
            pulse("journal_temporary_verified")?;
            let source = std::ffi::CString::new(temporary.as_str()).map_err(storage)?;
            let target = std::ffi::CString::new(name.as_str()).map_err(storage)?;
            #[cfg(target_os = "macos")]
            if unsafe {
                libc::renameatx_np(
                    directory.fd.as_raw_fd(),
                    source.as_ptr(),
                    directory.fd.as_raw_fd(),
                    target.as_ptr(),
                    libc::RENAME_EXCL,
                )
            } != 0
            {
                return Err(storage(std::io::Error::last_os_error()));
            }
            #[cfg(not(target_os = "macos"))]
            return Err(storage("journal publication requires macOS"));
            pulse("journal_published")?;
        }
        Err(error) => return Err(storage(error)),
    }
    pulse("before_journal_final_fsync")?;
    directory
        .file(&name, libc::O_RDONLY)
        .and_then(|f| f.sync_all())
        .map_err(storage)?;
    pulse("journal_final_fsynced")?;
    directory.fd.sync_all().map_err(storage)?;
    pulse("journal_directory_fsynced")?;
    if directory.read(&name)? != *expected {
        return Err(storage("published journal verification failed"));
    }
    pulse("journal_published_verified")?;
    Ok(())
}
