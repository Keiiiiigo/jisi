use serde_json::{json, Value};
use jisi_lib::data::command::{
    canonical_payload_digest, validate_envelope, CommandErrorCode, ValidationCounters,
    D1_COMMAND_ID,
};
use uuid::Uuid;

fn valid_envelope(generation: Uuid) -> Value {
    let payload = json!({ "probe": "validate" });
    json!({
        "schema_version": 1,
        "command_id": D1_COMMAND_ID,
        "operation_id": Uuid::new_v4().hyphenated().to_string(),
        "actor": { "type": "local_ui", "id": "local-ui" },
        "payload": payload,
        "payload_digest": canonical_payload_digest(&payload),
        "store_generation": generation.hyphenated().to_string()
    })
}

fn assert_rejected(
    value: &Value,
    generation: Uuid,
    expected: CommandErrorCode,
    expected_reads: u64,
) {
    for _ in 0..2 {
        let mut counters = ValidationCounters::default();
        let error = validate_envelope(
            &serde_json::to_string(value).unwrap(),
            &mut counters,
            || Ok(generation.hyphenated().to_string()),
        )
        .unwrap_err();
        assert_eq!(error, expected);
        assert_eq!(counters.sqlite_reads, expected_reads);
        assert_eq!(counters.transactions, 0);
        assert_eq!(counters.receipt_writes, 0);
        assert_eq!(counters.business_writes, 0);
    }
}

#[test]
fn valid_d1_envelope_reaches_only_the_generation_read() {
    let generation = Uuid::new_v4();
    let envelope = valid_envelope(generation);
    let mut counters = ValidationCounters::default();
    let validated = validate_envelope(
        &serde_json::to_string(&envelope).unwrap(),
        &mut counters,
        || Ok(generation.hyphenated().to_string()),
    )
    .expect("valid envelope");
    assert_eq!(validated.command_id, D1_COMMAND_ID);
    assert_eq!(validated.store_generation, generation);
    assert_eq!(counters.sqlite_reads, 1);
    assert_eq!(counters.transactions, 0);
    assert_eq!(counters.receipt_writes, 0);
    assert_eq!(counters.business_writes, 0);
}

#[test]
fn malformed_json_is_the_first_error_with_zero_io() {
    for raw in ["{", "[]", "null", "42"] {
        let mut counters = ValidationCounters::default();
        let error = validate_envelope(raw, &mut counters, || {
            panic!("generation read is forbidden")
        })
        .unwrap_err();
        assert_eq!(error, CommandErrorCode::InvalidEnvelope);
        assert_eq!(counters, ValidationCounters::default());
    }
}

#[test]
fn every_fail_fast_stage_has_one_stable_error_and_zero_writes() {
    let generation = Uuid::new_v4();

    let mut missing = valid_envelope(generation);
    missing.as_object_mut().unwrap().remove("command_id");
    assert_rejected(&missing, generation, CommandErrorCode::InvalidEnvelope, 0);

    let mut extra_actor = valid_envelope(generation);
    extra_actor["actor"]["extra"] = json!(true);
    assert_rejected(
        &extra_actor,
        generation,
        CommandErrorCode::InvalidEnvelope,
        0,
    );

    let mut schema = valid_envelope(generation);
    schema["schema_version"] = json!(2);
    assert_rejected(
        &schema,
        generation,
        CommandErrorCode::UnsupportedSchemaVersion,
        0,
    );

    let mut command = valid_envelope(generation);
    command["command_id"] = json!("UnknownV1");
    assert_rejected(&command, generation, CommandErrorCode::UnknownCommand, 0);

    let mut operation = valid_envelope(generation);
    operation["operation_id"] = json!(Uuid::nil().hyphenated().to_string());
    assert_rejected(
        &operation,
        generation,
        CommandErrorCode::InvalidOperationId,
        0,
    );

    let mut actor = valid_envelope(generation);
    actor["actor"]["type"] = json!("remote");
    assert_rejected(&actor, generation, CommandErrorCode::InvalidActor, 0);

    let mut payload = valid_envelope(generation);
    payload["payload"] = json!({ "probe": "validate", "extra": true });
    assert_rejected(&payload, generation, CommandErrorCode::InvalidPayload, 0);

    let mut digest = valid_envelope(generation);
    digest["payload_digest"] = json!("0".repeat(64));
    assert_rejected(
        &digest,
        generation,
        CommandErrorCode::PayloadDigestMismatch,
        0,
    );

    let mut store_generation = valid_envelope(generation);
    store_generation["store_generation"] = json!(Uuid::new_v4().hyphenated().to_string());
    assert_rejected(
        &store_generation,
        generation,
        CommandErrorCode::StoreGenerationMismatch,
        1,
    );
}

#[test]
fn multi_defect_inputs_return_only_the_highest_priority_error() {
    let generation = Uuid::new_v4();

    let mut structure_first = valid_envelope(generation);
    structure_first
        .as_object_mut()
        .unwrap()
        .remove("command_id");
    structure_first["schema_version"] = json!(99);
    structure_first["operation_id"] = json!("bad");
    assert_rejected(
        &structure_first,
        generation,
        CommandErrorCode::InvalidEnvelope,
        0,
    );

    let mut schema_first = valid_envelope(generation);
    schema_first["schema_version"] = json!(99);
    schema_first["command_id"] = json!("UnknownV1");
    schema_first["operation_id"] = json!("bad");
    assert_rejected(
        &schema_first,
        generation,
        CommandErrorCode::UnsupportedSchemaVersion,
        0,
    );

    let mut command_first = valid_envelope(generation);
    command_first["command_id"] = json!("UnknownV1");
    command_first["operation_id"] = json!("bad");
    command_first["actor"]["type"] = json!("remote");
    assert_rejected(
        &command_first,
        generation,
        CommandErrorCode::UnknownCommand,
        0,
    );

    let mut operation_first = valid_envelope(generation);
    operation_first["operation_id"] = json!("bad");
    operation_first["actor"]["type"] = json!("remote");
    operation_first["payload"] = json!({});
    assert_rejected(
        &operation_first,
        generation,
        CommandErrorCode::InvalidOperationId,
        0,
    );

    let mut payload_before_digest = valid_envelope(generation);
    payload_before_digest["payload"] = json!({});
    payload_before_digest["payload_digest"] = json!("bad");
    assert_rejected(
        &payload_before_digest,
        generation,
        CommandErrorCode::InvalidPayload,
        0,
    );
}

#[test]
fn canonical_payload_digest_sorts_keys_and_normalizes_unicode() {
    let composed = json!({ "z": [2, 1], "label": "é" });
    let decomposed = json!({ "label": "e\u{301}", "z": [2, 1] });
    assert_eq!(
        canonical_payload_digest(&composed),
        canonical_payload_digest(&decomposed)
    );
}
