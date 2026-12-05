use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;
use uuid::{Uuid, Version};

const TOP_LEVEL_FIELDS: [&str; 7] = [
    "actor",
    "command_id",
    "operation_id",
    "payload",
    "payload_digest",
    "schema_version",
    "store_generation",
];
const ACTOR_FIELDS: [&str; 2] = ["id", "type"];
pub const D1_COMMAND_ID: &str = "D1ValidateV1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandErrorCode {
    InvalidEnvelope,
    UnsupportedSchemaVersion,
    UnknownCommand,
    InvalidOperationId,
    InvalidActor,
    InvalidPayload,
    PayloadDigestMismatch,
    StoreGenerationMismatch,
}

impl CommandErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidEnvelope => "invalid_envelope",
            Self::UnsupportedSchemaVersion => "unsupported_schema_version",
            Self::UnknownCommand => "unknown_command",
            Self::InvalidOperationId => "invalid_operation_id",
            Self::InvalidActor => "invalid_actor",
            Self::InvalidPayload => "invalid_payload",
            Self::PayloadDigestMismatch => "payload_digest_mismatch",
            Self::StoreGenerationMismatch => "store_generation_mismatch",
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ValidationCounters {
    pub sqlite_reads: u64,
    pub transactions: u64,
    pub receipt_writes: u64,
    pub business_writes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedEnvelope {
    pub command_id: String,
    pub operation_id: Uuid,
    pub actor_id: String,
    pub payload_digest: String,
    pub store_generation: Uuid,
}

pub fn validate_envelope(
    raw: &str,
    counters: &mut ValidationCounters,
    generation_reader: impl FnOnce() -> Result<String, ()>,
) -> Result<ValidatedEnvelope, CommandErrorCode> {
    // 1. JSON parsing.
    let value: Value = serde_json::from_str(raw).map_err(|_| CommandErrorCode::InvalidEnvelope)?;
    let object = value.as_object().ok_or(CommandErrorCode::InvalidEnvelope)?;

    // 2. Complete fixed structure. Payload fields are command-specific and checked at stage 7.
    if !has_exact_fields(object, &TOP_LEVEL_FIELDS) {
        return Err(CommandErrorCode::InvalidEnvelope);
    }
    let actor = object
        .get("actor")
        .and_then(Value::as_object)
        .ok_or(CommandErrorCode::InvalidEnvelope)?;
    if !has_exact_fields(actor, &ACTOR_FIELDS) {
        return Err(CommandErrorCode::InvalidEnvelope);
    }

    // 3. Schema version.
    if object.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return Err(CommandErrorCode::UnsupportedSchemaVersion);
    }

    // 4. Command identity.
    let command_id = object
        .get("command_id")
        .and_then(Value::as_str)
        .ok_or(CommandErrorCode::UnknownCommand)?;
    if command_id != D1_COMMAND_ID {
        return Err(CommandErrorCode::UnknownCommand);
    }

    // 5. Operation identity.
    let operation_id = object
        .get("operation_id")
        .and_then(Value::as_str)
        .and_then(parse_canonical_v4)
        .ok_or(CommandErrorCode::InvalidOperationId)?;

    // 6. Actor identity.
    let actor_type = actor.get("type").and_then(Value::as_str);
    let actor_id = actor.get("id").and_then(Value::as_str);
    if actor_type != Some("local_ui") || !actor_id.is_some_and(valid_actor_id) {
        return Err(CommandErrorCode::InvalidActor);
    }

    // 7. D1 probe payload. D1 deliberately exposes no business command.
    let payload = object
        .get("payload")
        .ok_or(CommandErrorCode::InvalidPayload)?;
    let payload_object = payload
        .as_object()
        .ok_or(CommandErrorCode::InvalidPayload)?;
    if !has_exact_fields(payload_object, &["probe"])
        || payload_object.get("probe").and_then(Value::as_str) != Some("validate")
    {
        return Err(CommandErrorCode::InvalidPayload);
    }

    // 8. Canonical payload digest.
    let supplied_digest = object
        .get("payload_digest")
        .and_then(Value::as_str)
        .ok_or(CommandErrorCode::PayloadDigestMismatch)?;
    let expected_digest = canonical_payload_digest(payload);
    if !is_lower_sha256(supplied_digest) || supplied_digest != expected_digest {
        return Err(CommandErrorCode::PayloadDigestMismatch);
    }

    // 9. Store generation. This is the only validation stage allowed to read SQLite.
    let supplied_generation = object
        .get("store_generation")
        .and_then(Value::as_str)
        .and_then(parse_canonical_v4)
        .ok_or(CommandErrorCode::StoreGenerationMismatch)?;
    counters.sqlite_reads += 1;
    let current_generation = generation_reader()
        .ok()
        .and_then(|generation| parse_canonical_v4(&generation))
        .ok_or(CommandErrorCode::StoreGenerationMismatch)?;
    if supplied_generation != current_generation {
        return Err(CommandErrorCode::StoreGenerationMismatch);
    }

    Ok(ValidatedEnvelope {
        command_id: command_id.to_owned(),
        operation_id,
        actor_id: actor_id.unwrap_or_default().to_owned(),
        payload_digest: expected_digest,
        store_generation: supplied_generation,
    })
}

pub fn canonical_payload_digest(value: &Value) -> String {
    let canonical = canonicalize(value);
    let bytes = serde_json::to_vec(&canonical).expect("JSON Value serialization is infallible");
    hex_sha256(&bytes)
}

fn canonicalize(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut keys = object.keys().collect::<Vec<_>>();
            keys.sort_unstable();
            let mut result = Map::new();
            for key in keys {
                result.insert(key.nfc().collect(), canonicalize(&object[key]));
            }
            Value::Object(result)
        }
        Value::Array(values) => Value::Array(values.iter().map(canonicalize).collect()),
        Value::String(value) => Value::String(value.nfc().collect()),
        _ => value.clone(),
    }
}

fn hex_sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn has_exact_fields(object: &Map<String, Value>, expected: &[&str]) -> bool {
    if object.len() != expected.len() {
        return false;
    }
    expected.iter().all(|field| object.contains_key(*field))
}

fn parse_canonical_v4(value: &str) -> Option<Uuid> {
    let uuid = Uuid::parse_str(value).ok()?;
    (uuid.get_version() == Some(Version::Random)
        && !uuid.is_nil()
        && uuid.hyphenated().to_string() == value)
        .then_some(uuid)
}

fn valid_actor_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn is_lower_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
