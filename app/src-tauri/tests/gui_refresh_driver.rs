//! Opt-in real MCP writer for a separately identified QA GUI bundle only.
//! Never invoked by the ordinary test suite. Tokens are memory-only and not printed.
#![cfg(feature = "mcp-test-support")]

use rmcp::{
    model::CallToolRequestParams,
    transport::{ConfigureCommandExt, TokioChildProcess},
    ServiceExt,
};
use serde_json::{json, Value};
use std::{path::PathBuf, time::Duration};
use jisi_lib::control::{ControlStore, Scope};

const PREFIX: &str = "QA-20260927-";

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Explicit QA_BUNDLE_BINARY, QA_IDENTIFIER, QA_ACTION and isolated GUI root required"]
async fn gui_refresh_external_writer() -> Result<(), Box<dyn std::error::Error>> {
    let binary = PathBuf::from(std::env::var("QA_BUNDLE_BINARY")?).canonicalize()?;
    let identifier = std::env::var("QA_IDENTIFIER")?;
    assert!(
        identifier.starts_with("com.jisi.workbench.qa."),
        "QA identifier required"
    );
    assert!(identifier
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-'));
    let artifacts = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("qa-artifacts")
        .canonicalize()?;
    assert!(
        binary.starts_with(&artifacts),
        "Only frozen qa-artifacts binaries are allowed"
    );
    let plist = binary
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("Info.plist");
    let actual = std::process::Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", "Print :CFBundleIdentifier"])
        .arg(&plist)
        .output()?;
    assert!(actual.status.success(), "Cannot verify bundle identity");
    assert_eq!(String::from_utf8(actual.stdout)?.trim(), identifier);
    let qa_root = PathBuf::from(std::env::var("HOME")?)
        .join("Library/Application Support")
        .join(&identifier);
    // The GUI must already have created its own isolated root; reject symlink redirection.
    assert_eq!(
        qa_root.canonicalize()?,
        qa_root,
        "QA root must not redirect to another store"
    );
    let action = std::env::var("QA_ACTION")?;
    assert!([
        "seed",
        "update-task",
        "complete-task",
        "archive-task",
        "update-idea"
    ]
    .contains(&action.as_str()));
    let control = ControlStore::open_test_root(&qa_root)?;
    let issued = control.issue_credential(
        "QA-20260927-isolated-refresh-driver",
        &[Scope::Read, Scope::Business],
        1,
    )?;
    let transport =
        TokioChildProcess::new(tokio::process::Command::new(&binary).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .env("JISI_WORKBENCH_MCP_TOKEN", &issued.token);
        }))?;
    let client = tokio::time::timeout(Duration::from_secs(15), ().serve(transport)).await??;
    macro_rules! call {
        ($name:expr, $payload:expr) => {{
            let payload: Value = $payload;
            let reply = tokio::time::timeout(
                Duration::from_secs(15),
                client.call_tool(
                    CallToolRequestParams::new($name)
                        .with_arguments(payload.as_object().unwrap().clone()),
                ),
            )
            .await??;
            assert_ne!(
                reply.is_error,
                Some(true),
                "QA synthetic MCP command failed: {}",
                $name
            );
            let parsed: Value = serde_json::from_str(
                &reply.content[0]
                    .as_text()
                    .ok_or("missing JSON response")?
                    .text,
            )?;
            tokio::time::sleep(Duration::from_millis(65)).await;
            parsed
        }};
    }
    let bootstrap = call!("workbench_bootstrap_v2", json!({}));
    let generation = bootstrap["result"]["storeGeneration"]
        .as_str()
        .ok_or("missing generation")?
        .to_owned();
    macro_rules! write {
        ($name:expr, $payload:expr) => {{
            let mut payload: Value = $payload;
            payload["context"] = json!({"operationId":uuid::Uuid::new_v4().to_string(),"storeGeneration":generation});
            let reply = call!($name, payload);
            assert_eq!(reply["result"]["operation"]["status"], "committed", "Write did not commit");
            reply
        }};
    }
    if action == "seed" {
        let task_id = uuid::Uuid::new_v4().to_string();
        let idea_id = uuid::Uuid::new_v4().to_string();
        write!(
            "workbench_task_create_v2",
            json!({"taskId":task_id,"title":format!("{PREFIX}Agent任务"),"priority":"normal","timePlan":{"kind":"unscheduled","date":null},"nextAction":"合成刷新验收","projectId":null,"areaId":null,"taskTypeId":null})
        );
        write!(
            "workbench_idea_create_v1",
            json!({"ideaId":idea_id,"version":null,"title":format!("{PREFIX}Agent想法"),"notes":"合成刷新验收","tags":["qa"]})
        );
        println!(
            "QA_SYNTHETIC_IDS={}",
            json!({"taskId":task_id,"ideaId":idea_id})
        );
    } else if action == "update-idea" {
        let id = std::env::var("QA_OBJECT_ID")?;
        uuid::Uuid::parse_str(&id)?;
        let snapshot = call!("workbench_idea_get_v1", json!({"ideaId":id}));
        let idea = &snapshot["result"];
        assert!(
            idea["title"]
                .as_str()
                .unwrap_or_default()
                .starts_with(PREFIX),
            "Only marked synthetic ideas may be changed"
        );
        let title = format!("{PREFIX}Agent想法外部更新-{}", uuid::Uuid::new_v4());
        write!(
            "workbench_idea_update_v1",
            json!({"ideaId":id,"version":idea["version"],"title":title,"notes":idea["notes"],"tags":idea["tags"]})
        );
        println!(
            "QA_SYNTHETIC_UPDATED={}",
            json!({"ideaId":id,"title":title})
        );
    } else {
        let id = std::env::var("QA_OBJECT_ID")?;
        uuid::Uuid::parse_str(&id)?;
        let snapshot = call!("workbench_task_write_snapshot_get_v2", json!({"taskId":id}));
        let task = &snapshot["result"]["task"];
        assert!(
            task["title"]
                .as_str()
                .unwrap_or_default()
                .starts_with(PREFIX),
            "Only marked synthetic tasks may be changed"
        );
        let version = &snapshot["result"]["version"];
        if action == "update-task" {
            let title = format!("{PREFIX}Agent任务外部更新-{}", uuid::Uuid::new_v4());
            write!(
                "workbench_task_update_v2",
                json!({"taskId":id,"version":version,"title":title,"priority":task["priority"],"timePlan":task["timePlan"],"nextAction":task["nextAction"],"projectId":task["projectId"],"areaId":task["areaId"],"taskTypeId":task["taskTypeId"]})
            );
            println!(
                "QA_SYNTHETIC_UPDATED={}",
                json!({"taskId":id,"title":title})
            );
        } else {
            let tool = if action == "complete-task" {
                "workbench_task_complete_v2"
            } else {
                "workbench_task_archive_v2"
            };
            write!(tool, json!({"taskId":id,"version":version}));
            println!(
                "QA_SYNTHETIC_LIFECYCLE={}",
                json!({"taskId":id,"action":action})
            );
        }
    }
    tokio::time::timeout(Duration::from_secs(5), client.cancel()).await??;
    Ok(())
}
