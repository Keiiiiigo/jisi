#![cfg(feature = "mcp-test-support")]

use jisi_lib::data::{
    domain::OperationContext, store::StoreBootstrap, ErrorCode, WorkbenchError,
};

#[test]
fn nested_read_failure_does_not_end_outer_snapshot_and_outer_error_releases_it(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let mut reader = StoreBootstrap::open_for_mcp_test(root.path())?;
    let generation = reader.store_generation()?;
    let context = || OperationContext {
        operation_id: uuid::Uuid::new_v4().to_string(),
        store_generation: generation.clone(),
    };
    let project = uuid::Uuid::new_v4().to_string();
    reader.create_project(&context(), &project, "independent-before", 0, 1)?;
    let mut writer = StoreBootstrap::open_for_mcp_test(root.path())?;
    let result: Result<(), WorkbenchError> = reader.read_snapshot(|outer| {
        let initial = outer.query_reference_data()?;
        let nested: Result<(), WorkbenchError> = outer.read_snapshot(|inner| {
            assert_eq!(inner.query_reference_data()?, initial);
            Err(WorkbenchError::new(
                ErrorCode::StorageUnavailable,
                "synthetic nested read error",
            ))
        });
        assert!(nested.is_err());
        writer.rename_project(&context(), &project, "independent-after", 1)?;
        // A nested helper must not commit or roll back its caller's pinned snapshot.
        assert_eq!(outer.query_reference_data()?, initial);
        Err(WorkbenchError::new(
            ErrorCode::StorageUnavailable,
            "synthetic outer read error",
        ))
    });
    assert!(result.is_err());
    // Error unwinding must release the owned transaction rather than leave later reads stale.
    let after = reader.query_reference_data()?;
    assert_eq!(
        after
            .projects
            .iter()
            .find(|item| item.id == project)
            .unwrap()
            .name,
        "independent-after"
    );
    reader.rename_project(&context(), &project, "independent-recovered", 2)?;
    assert_eq!(
        writer
            .query_reference_data()?
            .projects
            .iter()
            .find(|item| item.id == project)
            .unwrap()
            .name,
        "independent-recovered"
    );
    Ok(())
}
