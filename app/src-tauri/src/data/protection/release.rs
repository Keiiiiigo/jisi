//! Durable terminal-publication evidence. No SQLite writes or live repair.
use super::*;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;

const PREFIX: &str = ".restore-release-";
const LIMIT: u64 = 16384;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum State {
    Pending,
    Released,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Marker {
    pub version: u32,
    pub operation_id: String,
    pub payload_digest: String,
    pub journal: journal::Journal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_journal: Option<journal::Journal>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub generation: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub digest: String,
    pub state: State,
}

impl Marker {
    /// Only a fully closed local owner may replay the equivalent historical
    /// v1/v2 encoding. Same-version initial bindings remain exact.
    pub(super) fn closed_replay_matches(&self, other: &Self) -> Result<bool, WorkbenchError> {
        self.validate()?;
        other.validate()?;
        if self.state != State::Released || other.state != State::Released {
            return Ok(false);
        }
        if self.version == other.version {
            return Ok(self == other);
        }
        if !matches!((self.version, other.version), (1, 2) | (2, 1)) {
            return Ok(false);
        }
        let mut left = self.clone();
        let mut right = other.clone();
        left.version = 1;
        right.version = 1;
        left.initial_journal = None;
        right.initial_journal = None;
        Ok(left == right)
    }

    pub(super) fn neutral(
        journal: journal::Journal,
        payload_digest: String,
    ) -> Result<Self, WorkbenchError> {
        let marker = Self {
            version: 2,
            operation_id: journal.operation_id.clone(),
            payload_digest,
            initial_journal: Some(journal.clone()),
            journal,
            outcome: String::new(),
            error_code: None,
            generation: String::new(),
            digest: String::new(),
            state: State::Pending,
        };
        marker.validate()?;
        Ok(marker)
    }

    pub(super) fn pending_binding(&self) -> Result<Self, WorkbenchError> {
        if self.version != 2 {
            return Err(storage("legacy pending cannot be rebound"));
        }
        Self::neutral(
            self.initial_journal
                .clone()
                .ok_or_else(|| storage("missing initial journal"))?,
            self.payload_digest.clone(),
        )
    }

    /// A proposed terminal is only in memory until authoritative rows/live are
    /// verified and publish writes Released. It never rewrites Pending.
    pub(super) fn select_terminal(
        &self,
        journal: journal::Journal,
        success: bool,
    ) -> Result<Self, WorkbenchError> {
        self.validate()?;
        let mut marker = self.pending_binding()?;
        marker.journal = journal;
        marker.outcome = if success {
            "committed"
        } else {
            "explicit_failed"
        }
        .into();
        marker.error_code = if success {
            None
        } else {
            Some("restore_verification_failed".into())
        };
        marker.generation = if success {
            marker.journal.candidate_generation.clone()
        } else {
            marker.journal.old_generation.clone()
        };
        marker.digest = if success {
            marker.journal.candidate_digest.clone()
        } else {
            marker.journal.old_digest.clone()
        };
        marker.state = State::Released;
        marker.validate()?;
        Ok(marker)
    }

    fn validate(&self) -> Result<(), WorkbenchError> {
        validate_uuid(&self.operation_id)?;
        validate_digest(&self.payload_digest)?;
        self.journal.validate()?;
        if self.operation_id != self.journal.operation_id {
            return Err(storage("release operation differs"));
        }
        if self.version == 2 {
            let initial = self
                .initial_journal
                .as_ref()
                .ok_or_else(|| storage("missing release initial binding"))?;
            initial.validate()?;
            let mut binding = self.journal.clone();
            binding.state = initial.state.clone();
            if &binding != initial
                || !matches!(
                    initial.state,
                    journal::State::SwitchReady | journal::State::Switched
                )
            {
                return Err(storage("release static identity differs"));
            }
            if self.state == State::Pending {
                if self.journal != *initial
                    || !self.outcome.is_empty()
                    || self.error_code.is_some()
                    || !self.generation.is_empty()
                    || !self.digest.is_empty()
                {
                    return Err(storage("pending must not choose an outcome"));
                }
                return Ok(());
            }
            if initial.state == journal::State::SwitchReady && self.outcome != "explicit_failed" {
                return Err(storage("unswitched pending cannot commit"));
            }
        } else if self.version != 1 || self.initial_journal.is_some() {
            return Err(storage("unsupported release version"));
        }
        validate_uuid(&self.generation)?;
        validate_digest(&self.digest)?;
        let success = self.outcome == "committed"
            && self.error_code.is_none()
            && self.journal.state == journal::State::Switched
            && self.generation == self.journal.candidate_generation
            && self.digest == self.journal.candidate_digest;
        let failure = self.outcome == "explicit_failed"
            && self.error_code.as_deref() == Some("restore_verification_failed")
            && self.journal.state == journal::State::RolledBack
            && self.generation == self.journal.old_generation
            && self.digest == self.journal.old_digest;
        if !(success || failure) {
            return Err(storage("restore release identity is invalid"));
        }
        self.journal.validate()
    }
}

fn name(operation: &str) -> String {
    format!("{PREFIX}{operation}.json")
}
struct Directory(File);
impl Directory {
    fn open(root: &Path) -> Result<Self, WorkbenchError> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(root.join("protection"))
            .map_err(storage)?;
        let meta = file.metadata().map_err(storage)?;
        if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } {
            return Err(storage("release parent is unsafe"));
        }
        Ok(Self(file))
    }
    fn file(&self, name: &str, flags: i32) -> Result<File, std::io::Error> {
        if name.contains('/') {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let name = std::ffi::CString::new(name).map_err(|_| std::io::ErrorKind::InvalidInput)?;
        let fd = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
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
    fn names(&self) -> Result<Vec<String>, WorkbenchError> {
        // dup only the directory, never the business gate. Enumeration and
        // subsequent openat share the same stable directory inode.
        let duplicate = unsafe { libc::fcntl(self.0.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if duplicate < 0 {
            return Err(storage(std::io::Error::last_os_error()));
        }
        let stream = unsafe { libc::fdopendir(duplicate) };
        if stream.is_null() {
            unsafe { libc::close(duplicate) };
            return Err(storage("release directory scan failed"));
        }
        let result = (|| {
            let mut names = Vec::new();
            loop {
                #[cfg(target_os = "macos")]
                unsafe {
                    *libc::__error() = 0;
                }
                let entry = unsafe { libc::readdir(stream) };
                if entry.is_null() {
                    if std::io::Error::last_os_error().raw_os_error().unwrap_or(0) != 0 {
                        return Err(storage("release directory scan is uncertain"));
                    }
                    break;
                }
                let bytes =
                    unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
                if bytes.starts_with(PREFIX.as_bytes()) {
                    names.push(std::str::from_utf8(bytes).map_err(storage)?.to_owned());
                }
            }
            Ok(names)
        })();
        unsafe { libc::closedir(stream) };
        result
    }
    fn read(&self, name: &str) -> Result<Marker, WorkbenchError> {
        let bytes = read_private(self.file(name, libc::O_RDONLY).map_err(storage)?)?;
        let marker: Marker = serde_json::from_slice(&bytes).map_err(serialization)?;
        marker.validate()?;
        Ok(marker)
    }
}
fn read_private(mut file: File) -> Result<Vec<u8>, WorkbenchError> {
    let meta = file.metadata().map_err(storage)?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.len() > LIMIT
    {
        return Err(storage("release file is unsafe"));
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(storage)?;
    if bytes.len() as u64 > LIMIT {
        return Err(storage("release file exceeds bound"));
    }
    Ok(bytes)
}

pub(super) fn read(root: &Path, operation: &str) -> Result<Marker, WorkbenchError> {
    validate_uuid(operation)?;
    let marker = Directory::open(root)?.read(&name(operation))?;
    if marker.operation_id != operation {
        return Err(storage("release basename binding differs"));
    }
    Ok(marker)
}

/// Historical evidence only: never compare today's live generation/digest.
pub(super) fn terminal_matches(
    connection: &Connection,
    marker: &Marker,
    session_terminal: bool,
) -> Result<bool, WorkbenchError> {
    let state = if marker.outcome == "committed" {
        "committed"
    } else {
        "rolled_back"
    };
    let matches:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM restore_attempts a JOIN protection_operations p USING(operation_id) JOIN maintenance_sessions s USING(operation_id) WHERE a.operation_id=?1 AND a.state=?2 AND a.backup_id=?3 AND a.safety_backup_id=?4 AND a.expected_generation=?5 AND a.candidate_generation=?6 AND a.pre_restore_business_digest=?7 AND a.journal_basename=?8 AND p.capability='RestoreBackupV1' AND p.target_id=a.backup_id AND p.payload_digest=?9 AND p.outcome=?10 AND p.error_code IS ?11 AND (?12=0 AND s.state='switching' OR s.state=?2) AND (SELECT count(*) FROM protection_audit x WHERE x.operation_id=a.operation_id)=1 AND EXISTS(SELECT 1 FROM protection_audit x WHERE x.operation_id=a.operation_id AND x.actor_id=p.actor_id AND x.capability=p.capability AND x.target_id=p.target_id AND x.old_generation=a.expected_generation AND x.new_generation IS ?13 AND x.outcome=p.outcome AND x.error_code IS p.error_code))",params![marker.operation_id,state,marker.journal.backup_id,marker.journal.safety_backup_id,marker.journal.old_generation,marker.journal.candidate_generation,marker.journal.old_digest,journal::basename(&marker.operation_id),marker.payload_digest,marker.outcome,marker.error_code,session_terminal,if marker.outcome=="committed" {Some(&marker.generation)} else {None}],|r|r.get(0)).map_err(storage)?;
    if !matches {
        return Ok(false);
    }
    {
        let encoded: String = connection
            .query_row(
                "SELECT result_canonical FROM protection_operations WHERE operation_id=?1",
                [&marker.operation_id],
                |r| r.get(0),
            )
            .map_err(storage)?;
        let result: RestoreBackupV1Result =
            serde_json::from_str(&encoded).map_err(serialization)?;
        if result.operation_id != marker.operation_id
            || result.backup_id != marker.journal.backup_id
            || result.safety_backup_id.as_deref() != Some(&marker.journal.safety_backup_id)
            || result.old_store_generation != marker.journal.old_generation
            || result.new_store_generation.as_deref()
                != if marker.outcome == "committed" {
                    Some(marker.generation.as_str())
                } else {
                    None
                }
            || result.outcome != marker.outcome
            || result.state != state
            || result.replayed
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn released(
    root: &Path,
    connection: &Connection,
    operation: &str,
) -> Result<bool, WorkbenchError> {
    let directory = match Directory::open(root) {
        Ok(value) => value,
        Err(_) => return Ok(false),
    };
    match directory.file(&format!("{}.next", name(operation)), libc::O_RDONLY) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Ok(false),
    }
    let marker = match read(root, operation) {
        Ok(value) => value,
        Err(_) => return Ok(false),
    };
    Ok(marker.state == State::Released
        && terminal_matches(connection, &marker, true)?
        && journal::read(root, operation)? == marker.journal)
}

pub(super) fn pending(
    root: &Path,
    connection: Option<&Connection>,
) -> Result<Option<String>, WorkbenchError> {
    match fs::symlink_metadata(root.join("protection")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(storage(error)),
        _ => {}
    }
    let directory = Directory::open(root)?;
    for entry in directory.names()? {
        let operation = entry
            .strip_prefix(PREFIX)
            .and_then(|value| value.strip_suffix(".json"))
            .ok_or_else(|| storage("unknown release temporary"))?;
        validate_uuid(operation)?;
        let marker = directory.read(&entry)?;
        if marker.operation_id != operation {
            return Err(storage("release operation differs"));
        }
        if marker.state == State::Pending {
            return Ok(Some(operation.into()));
        }
        if !released(
            root,
            connection.ok_or_else(|| storage("orphan release"))?,
            operation,
        )? {
            return Err(storage("release terminal binding differs"));
        }
    }
    Ok(None)
}

pub(super) fn publish(
    root: &Path,
    expected: &Marker,
    pulse: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    expected.validate()?;
    pulse("before_release_open")?;
    let directory = Directory::open(root)?;
    let final_name = name(&expected.operation_id);
    let temporary = format!("{final_name}.next");
    let bytes = serde_json::to_vec(expected).map_err(serialization)?;
    let previous = match directory.file(&final_name, libc::O_RDONLY) {
        Ok(file) => {
            let value: Marker =
                serde_json::from_slice(&read_private(file)?).map_err(serialization)?;
            value.validate()?;
            Some(value)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(storage(error)),
    };
    if expected.version != 2 {
        return Err(storage("legacy release is read only"));
    }
    let pending = expected.pending_binding()?;
    if previous
        .as_ref()
        .is_some_and(|value| value != expected && value != &pending)
        || (previous.is_none() && expected.state != State::Pending)
    {
        return Err(storage("release predecessor differs"));
    }
    let needs_write = previous.as_ref() != Some(expected);
    if needs_write {
        pulse("before_release_temporary_create")?;
        let mut file = match directory.file(&temporary, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL)
        {
            Ok(file) => {
                pulse("release_temporary_created")?;
                file
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                directory.file(&temporary, libc::O_RDWR).map_err(storage)?
            }
            Err(error) => return Err(storage(error)),
        };
        let prefix = read_private(file.try_clone().map_err(storage)?)?;
        if !bytes.starts_with(&prefix) {
            return Err(storage("release partial differs from exact binding"));
        }
        for chunk in bytes[prefix.len()..].chunks(64) {
            pulse("before_release_write")?;
            file.write_all(chunk).map_err(storage)?;
            pulse("release_written")?;
        }
        pulse("before_release_file_fsync")?;
        file.sync_all().map_err(storage)?;
        pulse("release_file_fsynced")?;
        drop(file);
        if directory.read(&temporary)? != *expected {
            return Err(storage("release staged verification failed"));
        }
        pulse("before_release_publish")?;
        let from = std::ffi::CString::new(temporary.as_str()).map_err(storage)?;
        let to = std::ffi::CString::new(final_name.as_str()).map_err(storage)?;
        if let Some(previous) = previous {
            if directory.read(&final_name)? != previous {
                return Err(storage("release changed before publication"));
            }
            if unsafe {
                libc::renameat(
                    directory.0.as_raw_fd(),
                    from.as_ptr(),
                    directory.0.as_raw_fd(),
                    to.as_ptr(),
                )
            } != 0
            {
                return Err(storage(std::io::Error::last_os_error()));
            }
        } else if unsafe {
            libc::renameatx_np(
                directory.0.as_raw_fd(),
                from.as_ptr(),
                directory.0.as_raw_fd(),
                to.as_ptr(),
                libc::RENAME_EXCL,
            )
        } != 0
        {
            return Err(storage(std::io::Error::last_os_error()));
        }
        pulse("release_published")?;
    } else {
        match directory.file(&temporary, libc::O_RDONLY) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(storage("temporary beside settled release")),
        }
    }
    pulse("before_release_final_fsync")?;
    directory
        .file(&final_name, libc::O_RDONLY)
        .and_then(|file| file.sync_all())
        .map_err(storage)?;
    pulse("release_final_fsynced")?;
    directory.0.sync_all().map_err(storage)?;
    pulse("release_directory_fsynced")?;
    if directory.read(&final_name)? != *expected {
        return Err(storage("release verification failed"));
    }
    pulse("release_verified")
}
