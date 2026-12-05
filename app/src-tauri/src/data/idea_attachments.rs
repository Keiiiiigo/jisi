use crate::data::domain::D2Service;
use crate::data::error::{ErrorCode, WorkbenchError};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const MAX_IMAGE_BYTES: usize = 15 * 1024 * 1024;
const MAX_ENCODED_BYTES: usize = (MAX_IMAGE_BYTES * 4 / 3) + 16;
const MAX_DIMENSION: i64 = 32_768;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadIdeaImageV1Request {
    pub schema_version: i64,
    pub mime_type: String,
    pub data_base64: String,
    pub width: i64,
    pub height: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadedIdeaImageV1 {
    pub asset_digest: String,
    pub object_key: String,
    pub mime_type: String,
    pub byte_length: i64,
    pub width: i64,
    pub height: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IdeaImageV1 {
    pub attachment_id: String,
    pub asset_digest: String,
    pub mime_type: String,
    pub byte_length: i64,
    pub width: i64,
    pub height: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReadIdeaImageV1Result {
    pub image: IdeaImageV1,
    pub data_base64: String,
}

impl D2Service {
    pub fn upload_idea_image_v1(
        &self,
        request: &UploadIdeaImageV1Request,
    ) -> Result<UploadedIdeaImageV1, WorkbenchError> {
        if request.schema_version != 1
            || request.data_base64.len() > MAX_ENCODED_BYTES
            || !(1..=MAX_DIMENSION).contains(&request.width)
            || !(1..=MAX_DIMENSION).contains(&request.height)
        {
            return Err(error(
                ErrorCode::ValidationFailed,
                "image request, dimensions, or encoded size is invalid",
            ));
        }
        let extension = extension_for_mime(&request.mime_type)?;
        let bytes = BASE64.decode(&request.data_base64).map_err(|_| {
            error(
                ErrorCode::ValidationFailed,
                "image payload is not valid base64",
            )
        })?;
        if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
            return Err(error(
                ErrorCode::ValidationFailed,
                "image must be between 1 byte and 15 MiB",
            ));
        }
        validate_magic(&request.mime_type, &bytes)?;
        let (decoded_width, decoded_height) = encoded_dimensions(&request.mime_type, &bytes)?;
        if decoded_width != request.width || decoded_height != request.height {
            return Err(error(
                ErrorCode::ValidationFailed,
                "declared image dimensions differ from encoded bytes",
            ));
        }
        let digest = format!("{:x}", Sha256::digest(&bytes));
        let object_key = format!("{digest}.{extension}");
        let object_dir = image_object_dir(&self.store.root)?;
        let target = object_dir.join(&object_key);
        if target.exists() {
            verify_regular_file(&target, bytes.len() as u64, &digest)?;
        } else {
            let staging = object_dir.join(".staging");
            ensure_real_directory(&staging)?;
            let temporary = staging.join(format!("{}.tmp", Uuid::new_v4()));
            let result = (|| {
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&temporary)
                    .map_err(storage)?;
                file.write_all(&bytes).map_err(storage)?;
                file.sync_all().map_err(storage)?;
                drop(file);
                fs::rename(&temporary, &target).map_err(storage)?;
                sync_directory(&object_dir)?;
                verify_regular_file(&target, bytes.len() as u64, &digest)
            })();
            if result.is_err() && temporary.exists() {
                let _ = fs::remove_file(&temporary);
            }
            result?;
        }
        Ok(UploadedIdeaImageV1 {
            asset_digest: digest,
            object_key,
            mime_type: request.mime_type.clone(),
            byte_length: bytes.len() as i64,
            width: request.width,
            height: request.height,
        })
    }

    pub fn idea_image(&self, idea_id: &str) -> Result<Option<IdeaImageV1>, WorkbenchError> {
        validate_uuid(idea_id)?;
        self.store
            .connection
            .query_row(
                "SELECT id,asset_digest,mime_type,byte_length,width,height FROM idea_attachments WHERE idea_id=?1",
                [idea_id],
                |row| {
                    Ok(IdeaImageV1 {
                        attachment_id: row.get(0)?,
                        asset_digest: row.get(1)?,
                        mime_type: row.get(2)?,
                        byte_length: row.get(3)?,
                        width: row.get(4)?,
                        height: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(database)
    }

    pub fn read_idea_image_v1(
        &self,
        idea_id: &str,
    ) -> Result<ReadIdeaImageV1Result, WorkbenchError> {
        validate_uuid(idea_id)?;
        let row: Option<(IdeaImageV1, String)> = self
            .store
            .connection
            .query_row(
                "SELECT id,asset_digest,mime_type,byte_length,width,height,object_key FROM idea_attachments WHERE idea_id=?1",
                [idea_id],
                |row| {
                    Ok((
                        IdeaImageV1 {
                            attachment_id: row.get(0)?,
                            asset_digest: row.get(1)?,
                            mime_type: row.get(2)?,
                            byte_length: row.get(3)?,
                            width: row.get(4)?,
                            height: row.get(5)?,
                        },
                        row.get(6)?,
                    ))
                },
            )
            .optional()
            .map_err(database)?;
        let (image, object_key) =
            row.ok_or_else(|| error(ErrorCode::NotFound, "idea image attachment was not found"))?;
        let expected_key = object_key_for(&image.asset_digest, &image.mime_type)?;
        if object_key != expected_key {
            return Err(error(
                ErrorCode::InvariantViolation,
                "idea image object key differs from its digest",
            ));
        }
        let path = image_object_dir(&self.store.root)?.join(object_key);
        verify_regular_file(&path, image.byte_length as u64, &image.asset_digest)?;
        let bytes = fs::read(path).map_err(storage)?;
        Ok(ReadIdeaImageV1Result {
            image,
            data_base64: BASE64.encode(bytes),
        })
    }

    pub(crate) fn validate_uploaded_idea_image(
        &self,
        image: &UploadedIdeaImageV1,
    ) -> Result<(), WorkbenchError> {
        if image.byte_length <= 0
            || image.byte_length as usize > MAX_IMAGE_BYTES
            || !(1..=MAX_DIMENSION).contains(&image.width)
            || !(1..=MAX_DIMENSION).contains(&image.height)
            || image.asset_digest.len() != 64
            || !image
                .asset_digest
                .bytes()
                .all(|value| value.is_ascii_digit() || (b'a'..=b'f').contains(&value))
        {
            return Err(error(
                ErrorCode::ValidationFailed,
                "uploaded image descriptor is invalid",
            ));
        }
        if image.object_key != object_key_for(&image.asset_digest, &image.mime_type)? {
            return Err(error(
                ErrorCode::ValidationFailed,
                "uploaded image object key is invalid",
            ));
        }
        verify_regular_file(
            &image_object_dir(&self.store.root)?.join(&image.object_key),
            image.byte_length as u64,
            &image.asset_digest,
        )
    }
}

/// Knowledge cards store images as links whose URL is `asset:<sha256>.<ext>#<bytes>`.
/// The file itself lives in the same content-addressed store as idea images.
pub(crate) const IMAGE_ASSET_SCHEME: &str = "asset:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ImageAssetRef {
    pub object_key: String,
    pub digest: String,
    pub bytes: u64,
}

pub(crate) fn parse_image_asset_url(url: &str) -> Option<ImageAssetRef> {
    let (object_key, bytes) = url.strip_prefix(IMAGE_ASSET_SCHEME)?.split_once('#')?;
    let digest = valid_object_key(object_key)?;
    if bytes.is_empty() || bytes.starts_with('0') || !bytes.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let bytes: u64 = bytes.parse().ok()?;
    if bytes == 0 || bytes > MAX_IMAGE_BYTES as u64 {
        return None;
    }
    Some(ImageAssetRef {
        object_key: object_key.to_owned(),
        digest: digest.to_owned(),
        bytes,
    })
}

/// Returns the digest part of a well-formed `<sha256>.<png|jpg|webp>` object key.
fn valid_object_key(object_key: &str) -> Option<&str> {
    let (digest, extension) = object_key.split_once('.')?;
    let hex = digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    (hex && matches!(extension, "png" | "jpg" | "webp")).then_some(digest)
}

/// Confirms that a referenced image file exists in the store and matches its size and digest.
pub(crate) fn verify_image_asset(root: &Path, asset: &ImageAssetRef) -> Result<(), WorkbenchError> {
    verify_regular_file(
        &image_object_dir(root)?.join(&asset.object_key),
        asset.bytes,
        &asset.digest,
    )
    .map_err(|_| {
        error(
            ErrorCode::ValidationFailed,
            "referenced image is missing or does not match its reference",
        )
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReadImageAssetV1Result {
    pub object_key: String,
    pub mime_type: String,
    pub byte_length: i64,
    pub data_base64: String,
}

impl D2Service {
    pub fn read_image_asset_v1(
        &self,
        object_key: &str,
    ) -> Result<ReadImageAssetV1Result, WorkbenchError> {
        let digest = valid_object_key(object_key)
            .ok_or_else(|| error(ErrorCode::ValidationFailed, "image object key is invalid"))?;
        let mime_type = match object_key.rsplit_once('.').map(|(_, ext)| ext) {
            Some("png") => "image/png",
            Some("jpg") => "image/jpeg",
            _ => "image/webp",
        };
        let path = image_object_dir(&self.store.root)?.join(object_key);
        let length = fs::symlink_metadata(&path)
            .map_err(|_| error(ErrorCode::NotFound, "image asset was not found"))?
            .len();
        verify_regular_file(&path, length, digest)?;
        let bytes = fs::read(path).map_err(storage)?;
        Ok(ReadImageAssetV1Result {
            object_key: object_key.to_owned(),
            mime_type: mime_type.to_owned(),
            byte_length: bytes.len() as i64,
            data_base64: BASE64.encode(bytes),
        })
    }
}

pub(crate) fn bind_idea_image(
    transaction: &Transaction<'_>,
    idea_id: &str,
    attachment_id: &str,
    image: &UploadedIdeaImageV1,
    now: &str,
) -> Result<(), WorkbenchError> {
    validate_uuid(attachment_id)?;
    transaction.execute("INSERT INTO idea_attachments(id,idea_id,asset_digest,object_key,mime_type,byte_length,width,height,version,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,1,?9,?9)",params![attachment_id,idea_id,image.asset_digest,image.object_key,image.mime_type,image.byte_length,image.width,image.height,now]).map_err(constraint)?;
    Ok(())
}

pub(crate) fn replace_idea_image(
    transaction: &Transaction<'_>,
    idea_id: &str,
    attachment_id: &str,
    image: &UploadedIdeaImageV1,
    now: &str,
) -> Result<(), WorkbenchError> {
    transaction
        .execute("DELETE FROM idea_attachments WHERE idea_id=?1", [idea_id])
        .map_err(database)?;
    bind_idea_image(transaction, idea_id, attachment_id, image, now)
}

fn extension_for_mime(mime: &str) -> Result<&'static str, WorkbenchError> {
    match mime {
        "image/png" => Ok("png"),
        "image/jpeg" => Ok("jpg"),
        "image/webp" => Ok("webp"),
        _ => Err(error(
            ErrorCode::ValidationFailed,
            "only PNG, JPEG, and WebP images are supported",
        )),
    }
}

fn object_key_for(digest: &str, mime: &str) -> Result<String, WorkbenchError> {
    Ok(format!("{digest}.{}", extension_for_mime(mime)?))
}

fn validate_magic(mime: &str, bytes: &[u8]) -> Result<(), WorkbenchError> {
    let valid = match mime {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "image/webp" => bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP",
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(error(
            ErrorCode::ValidationFailed,
            "image bytes do not match the declared type",
        ))
    }
}

fn encoded_dimensions(mime: &str, bytes: &[u8]) -> Result<(i64, i64), WorkbenchError> {
    let dimensions = match mime {
        "image/png" if bytes.len() >= 24 && &bytes[12..16] == b"IHDR" => Some((
            u32::from_be_bytes(bytes[16..20].try_into().unwrap()) as i64,
            u32::from_be_bytes(bytes[20..24].try_into().unwrap()) as i64,
        )),
        "image/jpeg" => jpeg_dimensions(bytes),
        "image/webp" => webp_dimensions(bytes),
        _ => None,
    };
    let (width, height) = dimensions.ok_or_else(|| {
        error(
            ErrorCode::ValidationFailed,
            "image dimensions could not be decoded",
        )
    })?;
    if !(1..=MAX_DIMENSION).contains(&width) || !(1..=MAX_DIMENSION).contains(&height) {
        return Err(error(
            ErrorCode::ValidationFailed,
            "encoded image dimensions are invalid or too large",
        ));
    }
    Ok((width, height))
}

fn jpeg_dimensions(bytes: &[u8]) -> Option<(i64, i64)> {
    if !bytes.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut offset = 2usize;
    while offset + 4 <= bytes.len() {
        while offset < bytes.len() && bytes[offset] == 0xff {
            offset += 1;
        }
        if offset >= bytes.len() {
            break;
        }
        let marker = bytes[offset];
        offset += 1;
        if marker == 0xd9 || marker == 0xda {
            break;
        }
        if marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            continue;
        }
        if offset + 2 > bytes.len() {
            break;
        }
        let length = u16::from_be_bytes([bytes[offset], bytes[offset + 1]]) as usize;
        if length < 2 || offset + length > bytes.len() {
            break;
        }
        if matches!(
            marker,
            0xc0 | 0xc1
                | 0xc2
                | 0xc3
                | 0xc5
                | 0xc6
                | 0xc7
                | 0xc9
                | 0xca
                | 0xcb
                | 0xcd
                | 0xce
                | 0xcf
        ) && length >= 7
        {
            let height = u16::from_be_bytes([bytes[offset + 3], bytes[offset + 4]]) as i64;
            let width = u16::from_be_bytes([bytes[offset + 5], bytes[offset + 6]]) as i64;
            return Some((width, height));
        }
        offset += length;
    }
    None
}

fn webp_dimensions(bytes: &[u8]) -> Option<(i64, i64)> {
    if bytes.len() < 20 || !bytes.starts_with(b"RIFF") || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let kind = &bytes[12..16];
    let data = &bytes[20..];
    if kind == b"VP8X" && data.len() >= 10 {
        let width = 1 + u32::from_le_bytes([data[4], data[5], data[6], 0]);
        let height = 1 + u32::from_le_bytes([data[7], data[8], data[9], 0]);
        return Some((width as i64, height as i64));
    }
    if kind == b"VP8L" && data.len() >= 5 && data[0] == 0x2f {
        let width = 1 + ((((data[2] & 0x3f) as u16) << 8) | data[1] as u16);
        let height = 1
            + ((((data[4] & 0x0f) as u16) << 10)
                | ((data[3] as u16) << 2)
                | ((data[2] as u16) >> 6));
        return Some((width as i64, height as i64));
    }
    if kind == b"VP8 " && data.len() >= 10 && data[3..6] == [0x9d, 0x01, 0x2a] {
        let width = u16::from_le_bytes([data[6], data[7]]) & 0x3fff;
        let height = u16::from_le_bytes([data[8], data[9]]) & 0x3fff;
        return Some((width as i64, height as i64));
    }
    None
}

#[cfg(test)]
pub(crate) fn synthetic_png_bytes(width: u32, height: u32, payload: &[u8]) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

fn image_object_dir(root: &Path) -> Result<PathBuf, WorkbenchError> {
    let data = root.join("data");
    let assets = data.join("assets");
    let ideas = assets.join("ideas");
    for path in [&data, &assets, &ideas] {
        ensure_real_directory(path)?;
    }
    Ok(ideas)
}

fn ensure_real_directory(path: &Path) -> Result<(), WorkbenchError> {
    if path.exists() {
        let metadata = fs::symlink_metadata(path).map_err(storage)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(error(
                ErrorCode::StorageUnavailable,
                "image asset directory is not a real directory",
            ));
        }
    } else {
        fs::create_dir(path).map_err(storage)?;
    }
    Ok(())
}

fn verify_regular_file(path: &Path, bytes: u64, digest: &str) -> Result<(), WorkbenchError> {
    let metadata = fs::symlink_metadata(path).map_err(storage)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.nlink() != 1 {
            return Err(error(
                ErrorCode::InvariantViolation,
                "idea image object is not a private regular file",
            ));
        }
    }
    if metadata.len() != bytes {
        return Err(error(
            ErrorCode::InvariantViolation,
            "idea image object byte length differs",
        ));
    }
    let actual = fs::read(path).map_err(storage)?;
    if format!("{:x}", Sha256::digest(actual)) != digest {
        return Err(error(
            ErrorCode::InvariantViolation,
            "idea image object digest differs",
        ));
    }
    Ok(())
}

fn sync_directory(path: &Path) -> Result<(), WorkbenchError> {
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(storage)
}

fn validate_uuid(value: &str) -> Result<(), WorkbenchError> {
    let id = Uuid::parse_str(value)
        .map_err(|_| error(ErrorCode::ValidationFailed, "canonical UUID v4 required"))?;
    if id.get_version() != Some(uuid::Version::Random)
        || id.is_nil()
        || id.hyphenated().to_string() != value
    {
        return Err(error(
            ErrorCode::ValidationFailed,
            "canonical UUID v4 required",
        ));
    }
    Ok(())
}

fn error(code: ErrorCode, detail: impl Into<String>) -> WorkbenchError {
    WorkbenchError::new(code, detail)
}

fn storage(error: std::io::Error) -> WorkbenchError {
    WorkbenchError::new(ErrorCode::StorageUnavailable, error.to_string())
}

fn database(error: rusqlite::Error) -> WorkbenchError {
    WorkbenchError::new(ErrorCode::StorageUnavailable, error.to_string())
}

fn constraint(error: rusqlite::Error) -> WorkbenchError {
    WorkbenchError::new(ErrorCode::InvariantViolation, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::domain::{D2Service, OperationContext};
    use crate::data::ideas::IdeaPayload;
    use crate::data::store::{StoreBootstrap, TestStoreRoot};

    fn context(service: &D2Service) -> OperationContext {
        OperationContext {
            operation_id: Uuid::new_v4().hyphenated().to_string(),
            store_generation: service.store_generation().unwrap(),
        }
    }

    fn png_request() -> UploadIdeaImageV1Request {
        let bytes = synthetic_png_bytes(320, 180, b"synthetic-private-image");
        UploadIdeaImageV1Request {
            schema_version: 1,
            mime_type: "image/png".into(),
            data_base64: BASE64.encode(bytes),
            width: 320,
            height: 180,
        }
    }

    #[test]
    fn upload_create_read_replace_remove_and_reopen_preserve_one_image() {
        let root = TestStoreRoot::new();
        let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let uploaded = service.upload_idea_image_v1(&png_request()).unwrap();
        let duplicate = service.upload_idea_image_v1(&png_request()).unwrap();
        assert_eq!(duplicate, uploaded);

        let idea_id = Uuid::new_v4().hyphenated().to_string();
        let first_attachment = Uuid::new_v4().hyphenated().to_string();
        service
            .create_idea_with_image_v1(
                &context(&service),
                &idea_id,
                &first_attachment,
                &IdeaPayload {
                    title: "截图想法".into(),
                    notes: "附带说明".into(),
                    tags: vec!["截图".into()],
                },
                &uploaded,
            )
            .unwrap();
        let read = service.read_idea_image_v1(&idea_id).unwrap();
        assert_eq!(read.image.attachment_id, first_attachment);
        assert_eq!(read.image.asset_digest, uploaded.asset_digest);
        assert_eq!(read.data_base64, png_request().data_base64);

        let jpeg = vec![0xff, 0xd8, 0xff, 0xc0, 0, 7, 8, 1, 104, 2, 128, 0xff, 0xd9];
        let replacement = service
            .upload_idea_image_v1(&UploadIdeaImageV1Request {
                schema_version: 1,
                mime_type: "image/jpeg".into(),
                data_base64: BASE64.encode(jpeg),
                width: 640,
                height: 360,
            })
            .unwrap();
        service
            .set_idea_image_v1(
                &context(&service),
                &idea_id,
                1,
                Some(&Uuid::new_v4().hyphenated().to_string()),
                Some(&replacement),
            )
            .unwrap();
        assert_eq!(
            service
                .read_idea_image_v1(&idea_id)
                .unwrap()
                .image
                .mime_type,
            "image/jpeg"
        );
        drop(service);

        let mut reopened = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        assert_eq!(reopened.get_idea(&idea_id).unwrap().version, 2);
        reopened
            .set_idea_image_v1(&context(&reopened), &idea_id, 2, None, None)
            .unwrap();
        assert!(reopened.get_idea(&idea_id).unwrap().image.is_none());
        assert_eq!(
            reopened.read_idea_image_v1(&idea_id).unwrap_err().code,
            ErrorCode::NotFound
        );
    }

    #[test]
    fn invalid_type_magic_dimensions_and_forged_descriptor_never_bind() {
        let root = TestStoreRoot::new();
        let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let mut invalid = png_request();
        invalid.mime_type = "image/gif".into();
        assert_eq!(
            service.upload_idea_image_v1(&invalid).unwrap_err().code,
            ErrorCode::ValidationFailed
        );
        invalid = png_request();
        invalid.data_base64 = BASE64.encode(b"not-a-png");
        assert_eq!(
            service.upload_idea_image_v1(&invalid).unwrap_err().code,
            ErrorCode::ValidationFailed
        );
        invalid = png_request();
        invalid.width = 0;
        assert_eq!(
            service.upload_idea_image_v1(&invalid).unwrap_err().code,
            ErrorCode::ValidationFailed
        );
        invalid = png_request();
        invalid.width = 321;
        assert_eq!(
            service.upload_idea_image_v1(&invalid).unwrap_err().code,
            ErrorCode::ValidationFailed
        );

        let uploaded = service.upload_idea_image_v1(&png_request()).unwrap();
        let mut forged = uploaded.clone();
        forged.asset_digest = forged.asset_digest.to_ascii_uppercase();
        let idea_id = Uuid::new_v4().hyphenated().to_string();
        let error = service
            .create_idea_with_image_v1(
                &context(&service),
                &idea_id,
                &Uuid::new_v4().hyphenated().to_string(),
                &IdeaPayload {
                    title: "不能写入".into(),
                    notes: String::new(),
                    tags: vec![],
                },
                &forged,
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationFailed);
        assert!(service.get_idea(&idea_id).is_err());
    }
}
