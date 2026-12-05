//! No persistent state: managed candidate identity and manifest-last I/O only.
use super::*;

/// Stable advisory owner only. Never lock/open an extra FD on SQLite's inode:
/// its close would bypass SQLite VFS's POSIX-lock descriptor bookkeeping.
pub(super) fn owner(root: &Path) -> Result<File, WorkbenchError> {
    directory(root)?;
    let path = root.join(".backup-artifact.lock");
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    options
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .mode(0o600);
    let file = match options.open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            options.create_new(true);
            match options.open(&path) {
                Ok(file) => {
                    file.sync_all().map_err(storage)?;
                    sync_dir(root)?;
                    file
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    options.create_new(false);
                    options.open(&path).map_err(storage)?
                }
                Err(error) => return Err(storage(error)),
            }
        }
        Err(error) => {
            return Err(err(
                ErrorCode::ResultUnknown,
                format!("artifact owner identity unavailable: {error}"),
            ))
        }
    };
    let metadata = file.metadata().map_err(storage)?;
    private_file(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let named = fs::symlink_metadata(&path).map_err(storage)?;
        if !metadata.is_file()
            || metadata.nlink() != 1
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.dev() != named.dev()
            || metadata.ino() != named.ino()
        {
            return Err(unknown("artifact owner FD differs from stable path"));
        }
    }
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(unknown("another artifact filesystem owner is active"));
        }
        use std::os::unix::fs::MetadataExt;
        let named = fs::symlink_metadata(&path).map_err(storage)?;
        if !named.is_file()
            || named.nlink() != 1
            || named.uid() != unsafe { libc::geteuid() }
            || metadata.dev() != named.dev()
            || metadata.ino() != named.ino()
        {
            return Err(unknown("artifact owner path changed while taking lock"));
        }
    }
    Ok(file)
}

fn unknown(message: &str) -> WorkbenchError {
    err(ErrorCode::ResultUnknown, message)
}

pub(super) fn directory(path: &Path) -> Result<(), WorkbenchError> {
    let metadata = fs::symlink_metadata(path).map_err(storage)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(unknown("managed backup directory identity differs"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != unsafe { libc::geteuid() } {
            return Err(unknown("managed backup directory owner differs"));
        }
    }
    Ok(())
}

pub(super) fn private_file(path: &Path) -> Result<(), WorkbenchError> {
    let metadata = fs::symlink_metadata(path).map_err(storage)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(unknown("managed backup file identity differs"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 || metadata.uid() != unsafe { libc::geteuid() } {
            return Err(unknown(
                "managed backup file ownership/link identity differs",
            ));
        }
    }
    Ok(())
}

pub(super) fn exists(path: &Path) -> Result<bool, WorkbenchError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(storage(error)),
    }
}

fn entries(path: &Path) -> Result<BTreeSet<String>, WorkbenchError> {
    directory(path)?;
    fs::read_dir(path)
        .map_err(storage)?
        .map(|entry| {
            let entry = entry.map_err(storage)?;
            entry
                .file_name()
                .into_string()
                .map_err(|_| unknown("non UTF-8 managed filename"))
        })
        .collect()
}

pub(super) fn read_manifest(path: &Path) -> Result<BackupManifestV1, WorkbenchError> {
    private_file(path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    let mut bytes = Vec::new();
    options
        .open(path)
        .map_err(storage)?
        .read_to_end(&mut bytes)
        .map_err(storage)?;
    let mut raw: Value = serde_json::from_slice(&bytes)
        .map_err(|_| unknown("managed manifest JSON is malformed"))?;
    let mut manifest: BackupManifestV1 = serde_json::from_slice(&bytes)
        .map_err(|_| unknown("managed manifest is not a bound identity"))?;
    let object = raw
        .as_object_mut()
        .ok_or_else(|| unknown("managed manifest is not an object"))?;
    manifest.legacy_empty_assets_omitted = !object.contains_key("assets");
    if manifest.legacy_empty_assets_omitted
        && (!manifest.assets.is_empty()
            || !matches!(
                (manifest.manifest_version, manifest.artifact_format_version),
                (1, 1) | (2, 2)
            ))
    {
        return Err(unknown(
            "managed manifest legacy assets representation differs",
        ));
    }
    if !object.contains_key("purposeOperationId") {
        return Err(unknown("managed manifest purpose binding missing"));
    }
    object.remove("artifactDigest");
    if canonical_digest(&raw)? != manifest.artifact_digest
        || manifest_digest(&manifest)? != manifest.artifact_digest
    {
        return Err(unknown("managed manifest raw selfdigest differs"));
    }
    Ok(manifest)
}

/// Before a digest exists, only the closed managed filename set proves identity;
/// it does not prove the candidate database or partial asset contents verified.
pub(super) fn candidate(dir: &Path) -> Result<(), WorkbenchError> {
    directory(
        dir.parent()
            .ok_or_else(|| unknown("candidate parent missing"))?,
    )?;
    for name in entries(dir)? {
        match name.as_str() {
            "business.sqlite3" | "manifest.json" | "manifest.json.tmp" => {
                private_file(&dir.join(name))?
            }
            "assets" => {
                let assets = dir.join("assets");
                let asset_names = entries(&assets)?;
                if !asset_names.is_subset(&BTreeSet::from(["ideas".into()])) {
                    return Err(unknown("candidate assets root differs"));
                }
                if !asset_names.contains("ideas") {
                    continue;
                }
                let ideas = assets.join("ideas");
                for key in entries(&ideas)? {
                    let (digest, extension) = key
                        .split_once('.')
                        .ok_or_else(|| unknown("candidate asset basename differs"))?;
                    if validate_digest(digest).is_err()
                        || !matches!(extension, "png" | "jpg" | "webp")
                    {
                        return Err(unknown("candidate asset basename differs"));
                    }
                    private_file(&ideas.join(key))?;
                }
            }
            _ => return Err(unknown("candidate contains an unbound file")),
        }
    }
    Ok(())
}

pub(super) fn finish_manifest(directory: &Path, bytes: &[u8]) -> Result<(), WorkbenchError> {
    let temporary = directory.join("manifest.json.tmp");
    let mut options = OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    if exists(&temporary)? {
        private_file(&temporary)?;
        let partial = fs::read(&temporary).map_err(storage)?;
        if !bytes.starts_with(&partial) {
            return Err(unknown("candidate manifest temporary bytes conflict"));
        }
        options.truncate(true);
    } else {
        options.create_new(true);
    }
    let mut file = options.open(&temporary).map_err(storage)?;
    file.write_all(bytes).map_err(storage)?;
    file.flush().map_err(storage)?;
    file.sync_all().map_err(storage)?;
    drop(file);
    fs::rename(&temporary, directory.join("manifest.json")).map_err(storage)?;
    sync_dir(directory)
}

/// Validate all remaining bytes before deleting any of them. The durable
/// manifest remains until last, so a restart can prove the exact remaining subset.
pub(super) fn remove_bound(
    dir: &Path,
    manifest: Option<&BackupManifestV1>,
) -> Result<(), WorkbenchError> {
    remove_bound_with_probe(dir, manifest, &mut |_| Ok(()))
}

pub(super) fn remove_bound_with_probe(
    dir: &Path,
    manifest: Option<&BackupManifestV1>,
    probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    directory(
        dir.parent()
            .ok_or_else(|| unknown("deletion parent missing"))?,
    )?;
    let names = entries(dir)?;
    let Some(manifest) = manifest else {
        if !names.is_empty() {
            return Err(unknown("manifest-less deletion directory is not empty"));
        }
        fs::remove_dir(dir).map_err(storage)?;
        probe("deletion_directory_removed")?;
        return Ok(());
    };
    let mut files = BTreeMap::from([(
        "business.sqlite3".to_owned(),
        (manifest.database.bytes, manifest.database.sha256.clone()),
    )]);
    for asset in &manifest.assets {
        validate_asset_descriptor(asset)
            .map_err(|_| unknown("deletion asset descriptor differs"))?;
        if files
            .insert(
                format!("assets/ideas/{}", asset.object_key),
                (asset.bytes, asset.sha256.clone()),
            )
            .is_some()
        {
            return Err(unknown("duplicate deletion object"));
        }
    }
    let allowed = BTreeSet::from([
        "business.sqlite3".into(),
        "manifest.json".into(),
        "assets".into(),
    ]);
    if !names.is_subset(&allowed) || !names.contains("manifest.json") {
        return Err(unknown("remaining deletion file set differs"));
    }
    if names.contains("assets") {
        let asset_names = entries(&dir.join("assets"))?;
        if !asset_names.is_subset(&BTreeSet::from(["ideas".into()])) {
            return Err(unknown("remaining assets root differs"));
        }
        if asset_names.contains("ideas") {
            for key in entries(&dir.join("assets/ideas"))? {
                if !files.contains_key(&format!("assets/ideas/{key}")) {
                    return Err(unknown("remaining asset not in manifest"));
                }
            }
        }
    }
    let mut remaining = Vec::new();
    for (name, (bytes, digest)) in files {
        let path = dir.join(name);
        if exists(&path)? {
            private_file(&path)?;
            if fs::metadata(&path).map_err(storage)?.len() != bytes || file_sha256(&path)? != digest
            {
                return Err(unknown("remaining deletion bytes differ"));
            }
            remaining.push(path);
        }
    }
    private_file(&dir.join("manifest.json"))?;
    for path in remaining {
        fs::remove_file(&path).map_err(storage)?;
        sync_dir(path.parent().unwrap())?;
        probe("deletion_file_removed")?;
    }
    for path in [dir.join("assets/ideas"), dir.join("assets")] {
        if exists(&path)? {
            fs::remove_dir(&path).map_err(storage)?;
            sync_dir(path.parent().unwrap())?;
        }
    }
    fs::remove_file(dir.join("manifest.json")).map_err(storage)?;
    sync_dir(dir)?;
    probe("deletion_manifest_removed")?;
    fs::remove_dir(dir).map_err(storage)?;
    probe("deletion_directory_removed")?;
    Ok(())
}
