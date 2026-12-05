//! Private candidate file primitives; no operation state or live replacement.
use super::*;
use std::os::unix::fs::MetadataExt;

/// The final content-addressed name is never a copy destination. An exact
/// operation-scoped partial is appendable only after proving every existing
/// byte is a prefix of the verified source. Unknown/conflicting files remain.
pub(super) fn install_asset(
    source: &Path,
    target: &Path,
    operation: &str,
    asset: &BackupAssetV2,
    pulse: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    validate_uuid(operation)?;
    validate_asset_descriptor(asset)?;
    let parent = target
        .parent()
        .ok_or_else(|| storage("asset parent missing"))?;
    let partial = parent.join(format!(".restore-{operation}-{}.part", asset.object_key));
    pulse("before_candidate_asset_input")?;
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(source)
        .map_err(storage)?;
    let source_meta = input.metadata().map_err(storage)?;
    if !source_meta.is_file() || source_meta.nlink() != 1 || source_meta.len() != asset.bytes {
        return Err(storage("asset source identity changed"));
    }
    pulse("candidate_asset_input_open")?;
    let mut output = match OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&partial)
    {
        Ok(file) => {
            pulse("candidate_asset_created")?;
            file
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            pulse("before_candidate_asset_resume_open")?;
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&partial)
                .map_err(storage)?;
            pulse("candidate_asset_resume_open")?;
            file
        }
        Err(error) => return Err(storage(error)),
    };
    let metadata = output.metadata().map_err(storage)?;
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.len() > asset.bytes
    {
        return Err(storage("asset partial identity is unsafe"));
    }
    let identity = (metadata.dev(), metadata.ino());
    let mut existing = metadata.len();
    let mut source_buffer = [0u8; 128 * 1024];
    let mut partial_buffer = [0u8; 128 * 1024];
    while existing > 0 {
        let count = existing.min(source_buffer.len() as u64) as usize;
        pulse("before_candidate_asset_prefix_read")?;
        input
            .read_exact(&mut source_buffer[..count])
            .map_err(storage)?;
        pulse("candidate_asset_prefix_source_read")?;
        output
            .read_exact(&mut partial_buffer[..count])
            .map_err(storage)?;
        pulse("candidate_asset_prefix_partial_read")?;
        if source_buffer[..count] != partial_buffer[..count] {
            return Err(err(
                ErrorCode::BackupValidationFailed,
                "asset partial does not match the original operation source",
            ));
        }
        existing -= count as u64;
    }
    pulse("candidate_asset_prefix_verified")?;
    // Both offsets are now at the proven prefix length; no seek/truncate or
    // overwrite is used, including after a mid-write crash.
    loop {
        pulse("before_candidate_asset_copy")?;
        let count = input.read(&mut source_buffer).map_err(storage)?;
        pulse("candidate_asset_read")?;
        if count == 0 {
            break;
        }
        output.write_all(&source_buffer[..count]).map_err(storage)?;
        pulse("candidate_asset_copied")?;
    }
    pulse("before_candidate_asset_partial_fsync")?;
    output.sync_all().map_err(storage)?;
    pulse("candidate_asset_partial_fsynced")?;
    drop(output);
    drop(input);
    verify_private_asset(&partial, asset)?;
    pulse("candidate_asset_partial_verified")?;
    let current = fs::symlink_metadata(&partial).map_err(storage)?;
    if (current.dev(), current.ino()) != identity {
        return Err(storage("asset partial inode changed"));
    }
    pulse("before_candidate_asset_publish")?;
    // renameatx_np(RENAME_EXCL) is type-agnostic. The same no-replace primitive
    // used for safety directories publishes only this verified regular file.
    maintenance::publish_new_directory(&partial, target)?;
    pulse("candidate_asset_published")?;
    sync_dir(parent)?;
    pulse("candidate_asset_publish_directory_fsynced")?;
    verify_private_asset(target, asset)?;
    pulse("candidate_asset_published_verified")?;
    Ok(())
}

pub(super) fn copy_new(
    source: &Path,
    target: &Path,
    pulse: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    pulse("before_candidate_copy")?;
    let parent = target
        .parent()
        .ok_or_else(|| storage("candidate parent missing"))?;
    let metadata = fs::symlink_metadata(parent).map_err(storage)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(storage("candidate parent is not a real directory"));
    }
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(source)
        .map_err(storage)?;
    let metadata = input.metadata().map_err(storage)?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(storage("candidate source is not a private regular file"));
    }
    pulse("candidate_source_open")?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(target)
        .map_err(storage)?;
    pulse("candidate_created")?;
    let mut buffer = [0u8; 128 * 1024];
    loop {
        pulse("before_candidate_copy_chunk")?;
        let count = input.read(&mut buffer).map_err(storage)?;
        pulse("candidate_copy_read")?;
        if count == 0 {
            break;
        }
        output.write_all(&buffer[..count]).map_err(storage)?;
        pulse("candidate_copy_chunk")?;
    }
    pulse("before_candidate_copy_fsync")?;
    output.sync_all().map_err(storage)?;
    pulse("candidate_copy_fsynced")?;
    sync_dir(parent)?;
    pulse("candidate_copy_directory_fsynced")?;
    Ok(())
}

/// `immutable=1` observes only the main file: a generation left in WAL must
/// never satisfy the post-close verification. Paths are URI escaped, not SQL.
pub(super) fn open_immutable(path: &Path) -> Result<Connection, WorkbenchError> {
    use std::os::unix::ffi::OsStrExt;
    let metadata = fs::symlink_metadata(path).map_err(storage)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.nlink() != 1 {
        return Err(storage("immutable database is not a private regular file"));
    }
    let path = maintenance::sqlite_path(path)?;
    let encoded: String = path
        .as_os_str()
        .as_bytes()
        .iter()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"/-._~".contains(byte) {
                (*byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect();
    Connection::open_with_flags(
        format!("file:{encoded}?immutable=1"),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(storage)
}

/// All original business tables are conserved. The only permitted additions
/// are v8's empty attachment table, migration row and a new store generation.
pub(super) fn conserved_digest(
    connection: &Connection,
    source_version: i64,
) -> Result<String, WorkbenchError> {
    let mut hasher = Sha256::new();
    for (table, _) in BACKUP_TABLES {
        if matches!(*table, "schema_migrations" | "store_metadata")
            || (*table == "idea_attachments" && source_version == 7)
        {
            continue;
        }
        hash_table(connection, table, &mut hasher)?;
    }
    let metadata: (i64, i64, String, String) = connection
        .query_row(
            "SELECT id,commit_seq,created_at,updated_at FROM store_metadata WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .map_err(storage)?;
    let mut statement = connection.prepare("SELECT version,name,checksum,applied_at FROM schema_migrations WHERE version<=?1 ORDER BY version").map_err(storage)?;
    let migrations = statement
        .query_map([source_version], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    hasher.update(serde_json::to_vec(&(metadata, migrations)).map_err(serialization)?);
    Ok(format!("{:x}", hasher.finalize()))
}
