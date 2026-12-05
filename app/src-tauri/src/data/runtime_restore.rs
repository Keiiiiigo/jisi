//! Ephemeral worker ownership only; durable dispatch belongs to protection.
use super::*;
use crate::data::protection::restore_coordination::RestoreCoordinator;
use crate::data::protection::{
    self, RestoreBackupV1Request, RestoreBackupV1Result, RestoreBinding,
};
use std::sync::mpsc::{self, Receiver};

pub(crate) type Reply = Result<RestoreBackupV1Result, WorkbenchError>;
pub(crate) type Completion = Box<dyn FnOnce(&Reply) + Send + 'static>;

#[derive(Default)]
pub(super) struct WorkerSlot {
    request: Option<RestoreBackupV1Request>,
    actor: String,
    running: bool,
    joining: bool,
    join: Option<JoinHandle<()>>,
    retained: Option<RestoreCoordinator>,
}

pub(super) struct JoinGuard<'a>(&'a BusinessRuntime);
impl Drop for JoinGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.0.restore_worker.lock() {
            slot.joining = false;
        }
    }
}

#[cfg(all(test, feature = "mcp-test-support"))]
mod tests {
    use super::*;
    use crate::data::protection::{
        CreateManualBackupV1Request, GetProtectionOperationV1Request, PreviewRestoreBackupV1Request,
    };
    use crate::data::store::StoreBootstrap;
    fn fixture() -> (PathBuf, Arc<BusinessRuntime>, RestoreBackupV1Request) {
        let root = tempfile::tempdir().unwrap().keep().canonicalize().unwrap();
        eprintln!("restore driver worker retained root: {}", root.display());
        fs::write(
            root.join(".restore-driver-fixture"),
            b"isolated-synthetic-restore-driver",
        )
        .unwrap();
        let opener = root.clone();
        let runtime = BusinessRuntime::start(root.clone(), "gui", move || {
            StoreBootstrap::open_d2_at_root(&opener)
        })
        .unwrap();
        let service = runtime.service().unwrap();
        let generation = service.store_generation().unwrap();
        let backup = service
            .create_manual_backup_v1(&CreateManualBackupV1Request {
                schema_version: 1,
                operation_id: uuid::Uuid::new_v4().to_string(),
                store_generation: generation.clone(),
            })
            .unwrap()
            .backup;
        let preview = service
            .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
                schema_version: 1,
                backup_id: backup.backup_id.clone(),
                artifact_digest: backup.artifact_digest.clone().unwrap(),
                store_generation: generation.clone(),
            })
            .unwrap();
        drop(service);
        let request = RestoreBackupV1Request {
            schema_version: 1,
            operation_id: uuid::Uuid::new_v4().to_string(),
            backup_id: backup.backup_id,
            artifact_digest: backup.artifact_digest.unwrap(),
            store_generation: generation,
            preview_token: preview.preview_token,
        };
        (root, runtime, request)
    }
    fn call(runtime: &Arc<BusinessRuntime>, request: &RestoreBackupV1Request) -> Reply {
        runtime
            .restore_for_actor(request.clone(), "local_ui".into(), Box::new(|_| {}))
            .recv_timeout(Duration::from_secs(20))
            .unwrap()
    }
    #[test]
    fn restore_driver_actual_stage_failures_and_unknown_pending_explicit_retry_shutdown() {
        for point in [
            "safety_staging",
            "candidate_closed_verified",
            "pre_switch_pending_durable",
            "pre_switch_terminal_committed",
        ] {
            let (root, runtime, request) = fixture();
            if point.starts_with("pre_switch") {
                fs::write(root.join(".restore-driver-stage-fail"), b"safety_staging").unwrap();
            }
            fs::write(root.join(".restore-driver-fail"), point.as_bytes()).unwrap();
            let first = call(&runtime, &request).unwrap_err();
            let db =
                rusqlite::Connection::open(root.join("protection/protection.sqlite3")).unwrap();
            if point.starts_with("pre_switch") {
                assert_eq!(first.code, ErrorCode::ResultUnknown);
                assert!(runtime.service().is_err());
                assert!(acquire_exclusive_gate(&root).is_err());
                assert_eq!(
                    runtime.shutdown().unwrap_err().code,
                    ErrorCode::ResultUnknown
                );
                let receipt = runtime
                    .protection_reader()
                    .get_operation_for_actor(
                        &GetProtectionOperationV1Request {
                            schema_version: 1,
                            operation_id: request.operation_id.clone(),
                        },
                        "local_ui",
                    )
                    .unwrap()
                    .unwrap();
                assert!(matches!(
                    receipt.outcome.as_str(),
                    "prepared" | "explicit_failed"
                ));
                let mut changed = request.clone();
                changed.preview_token = "a".repeat(64);
                assert_eq!(
                    call(&runtime, &changed).unwrap_err().code,
                    ErrorCode::OperationConflict
                );
                fs::write(root.join(".restore-driver-fail"), b"disabled").unwrap();
                fs::write(root.join(".restore-driver-stage-fail"), b"disabled").unwrap();
                assert_eq!(
                    call(&runtime, &request).unwrap_err().code,
                    ErrorCode::SafetyBackupRequired
                );
            } else {
                assert_eq!(
                    first.code,
                    if point == "safety_staging" {
                        ErrorCode::SafetyBackupRequired
                    } else {
                        ErrorCode::CandidateStageFailed
                    }
                );
                assert!(runtime.service().is_ok());
            }
            let counts:(i64,i64)=db.query_row("SELECT (SELECT count(*) FROM protection_audit WHERE operation_id=?1),(SELECT count(*) FROM restore_attempts WHERE operation_id=?1 AND state='rolled_back' AND journal_basename IS NULL)",[&request.operation_id],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
            assert_eq!(counts, (1, 1));
            runtime.shutdown().unwrap();
        }
    }

    #[test]
    fn restore_driver_unknown_open_candidate_retains_ex_and_original_operation() {
        let (root, runtime, request) = fixture();
        fs::write(root.join(".restore-driver-fail"), b"candidate_open").unwrap();
        assert_eq!(
            call(&runtime, &request).unwrap_err().code,
            ErrorCode::ResultUnknown
        );
        assert!(runtime.service().is_err());
        assert!(acquire_exclusive_gate(&root).is_err());
        assert_eq!(
            runtime.shutdown().unwrap_err().code,
            ErrorCode::ResultUnknown
        );
        fs::write(root.join(".restore-driver-fail"), b"disabled").unwrap();
        assert_eq!(
            call(&runtime, &request).unwrap_err().code,
            ErrorCode::ResultUnknown
        );
        assert!(acquire_exclusive_gate(&root).is_err());
        let receipt = runtime
            .protection_reader()
            .get_operation_for_actor(
                &GetProtectionOperationV1Request {
                    schema_version: 1,
                    operation_id: request.operation_id.clone(),
                },
                "local_ui",
            )
            .unwrap()
            .unwrap();
        assert_eq!(receipt.outcome, "prepared");
        let db = rusqlite::Connection::open(root.join("protection/protection.sqlite3")).unwrap();
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                [request.operation_id],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        // Intentionally retained until process exit; no cleanup/implicit close.
    }

    #[test]
    fn restore_driver_unqualified_and_unbound_preconditions_have_zero_restore_effects() {
        let (root, runtime, request) = fixture();
        let db = rusqlite::Connection::open(root.join("protection/protection.sqlite3")).unwrap();
        let snapshot = || {
            db.query_row("SELECT (SELECT count(*) FROM protection_operations),(SELECT count(*) FROM protection_audit),(SELECT count(*) FROM restore_attempts),(SELECT count(*) FROM maintenance_sessions),(SELECT count(*) FROM backup_artifacts)",[],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?,r.get::<_,i64>(4)?))).unwrap()
        };
        let before = snapshot();
        fs::write(root.join(".restore-driver-fixture"), b"disabled").unwrap();
        assert_eq!(
            call(&runtime, &request).unwrap_err().code,
            ErrorCode::RestoreBusy
        );
        assert_eq!(snapshot(), before);
        assert!(runtime.service().is_ok());
        fs::write(
            root.join(".restore-driver-fixture"),
            b"isolated-synthetic-restore-driver",
        )
        .unwrap();
        let mut wrong = request.clone();
        wrong.store_generation = uuid::Uuid::new_v4().to_string();
        assert_eq!(
            call(&runtime, &wrong).unwrap_err().code,
            ErrorCode::StoreGenerationMismatch
        );
        assert_eq!(snapshot(), before);
        wrong = request.clone();
        wrong.preview_token = "a".repeat(64);
        assert_eq!(
            call(&runtime, &wrong).unwrap_err().code,
            ErrorCode::RestorePreviewStale
        );
        assert_eq!(snapshot(), before);
        runtime.shutdown().unwrap();
    }

    #[test]
    #[ignore]
    fn restore_driver_process_owner() {
        let root = PathBuf::from(std::env::var("JISI_DRIVER_ROOT").unwrap());
        let request: RestoreBackupV1Request =
            serde_json::from_str(&std::env::var("JISI_DRIVER_REQUEST").unwrap()).unwrap();
        let opener = root.clone();
        let runtime = BusinessRuntime::start(root.clone(), "gui", move || {
            StoreBootstrap::open_d2_at_root(&opener)
        })
        .unwrap();
        assert_eq!(
            call(&runtime, &request).unwrap_err().code,
            ErrorCode::ResultUnknown
        );
        assert_eq!(
            runtime.shutdown().unwrap_err().code,
            ErrorCode::ResultUnknown
        );
        assert!(acquire_exclusive_gate(&root).is_err());
        // Normal isolated process return; OS, not cleanup or kill, releases resources.
    }

    #[test]
    fn restore_driver_real_os_owner_exit_gui_runtime_original_id_resume() {
        let (root, runtime, request) = fixture();
        fs::write(root.join(".restore-driver-stage-fail"), b"safety_staging").unwrap();
        fs::write(
            root.join(".restore-driver-fail"),
            b"pre_switch_pending_durable",
        )
        .unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "data::runtime::runtime_restore::tests::restore_driver_process_owner",
                "--ignored",
                "--nocapture",
            ])
            .env("JISI_DRIVER_ROOT", &root)
            .env(
                "JISI_DRIVER_REQUEST",
                serde_json::to_string(&request).unwrap(),
            )
            .output()
            .unwrap();
        fs::write(root.join("driver-child.stdout.log"), &output.stdout).unwrap();
        fs::write(root.join("driver-child.stderr.log"), &output.stderr).unwrap();
        assert!(
            output.status.success(),
            "isolated owner evidence retained at {}",
            root.display()
        );
        assert!(runtime.service().is_err());
        fs::write(root.join(".restore-driver-stage-fail"), b"disabled").unwrap();
        fs::write(root.join(".restore-driver-fail"), b"disabled").unwrap();
        assert_eq!(
            call(&runtime, &request).unwrap_err().code,
            ErrorCode::SafetyBackupRequired
        );
        let db = rusqlite::Connection::open(root.join("protection/protection.sqlite3")).unwrap();
        let evidence:(i64,i64,String)=db.query_row("SELECT leader_epoch,(SELECT count(*) FROM protection_audit WHERE operation_id=?1),(SELECT outcome FROM protection_operations WHERE operation_id=?1) FROM maintenance_sessions WHERE operation_id=?1",[request.operation_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        assert_eq!(evidence, (2, 1, "explicit_failed".into()));
        runtime.shutdown().unwrap();
    }

    #[test]
    fn restore_driver_shutdown_join_fences_retry_then_failure_allows_original_retry() {
        let (root, runtime, request) = fixture();
        fs::write(root.join(".restore-driver-stage-fail"), b"safety_staging").unwrap();
        fs::write(
            root.join(".restore-driver-fail"),
            b"pre_switch_pending_durable",
        )
        .unwrap();
        let entered = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(std::sync::Barrier::new(2));
        let worker_entered = Arc::clone(&entered);
        let worker_release = Arc::clone(&release);
        let first = runtime.restore_for_actor(
            request.clone(),
            "local_ui".into(),
            Box::new(move |reply| {
                assert_eq!(reply.as_ref().unwrap_err().code, ErrorCode::ResultUnknown);
                worker_entered.wait();
                worker_release.wait();
            }),
        );
        entered.wait(); // running=false + retained coordinator, old JoinHandle still live.
        let shutdown_runtime = Arc::clone(&runtime);
        let shutdown = thread::spawn(move || shutdown_runtime.shutdown());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if runtime.restore_worker.lock().unwrap().join.is_none() {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        fs::write(root.join(".restore-driver-fail"), b"disabled").unwrap();
        fs::write(root.join(".restore-driver-stage-fail"), b"disabled").unwrap();
        fs::write(root.join(".restore-3c1-fixture"), b"isolated-synthetic-3c1").unwrap();
        fs::write(
            root.join(".restore-3c1-pause-gui-pre_switch_pending_durable"),
            b"pause",
        )
        .unwrap();
        let retry = runtime.restore_for_actor(request.clone(), "local_ui".into(), Box::new(|_| {}));
        let during_join = retry.recv_timeout(Duration::from_millis(100));
        // Always release both barriers before asserting, retaining any red fixture.
        fs::write(
            root.join(".restore-3c1-resume-gui-pre_switch_pending_durable"),
            b"resume",
        )
        .unwrap();
        release.wait();
        let _ = first.recv_timeout(Duration::from_secs(10)).unwrap();
        let stopped = shutdown.join().unwrap();
        assert!(
            matches!(
                during_join,
                Ok(Err(WorkbenchError {
                    code: ErrorCode::RestoreBusy,
                    ..
                }))
            ),
            "join interval must not schedule another worker"
        );
        assert_eq!(stopped.unwrap_err().code, ErrorCode::ResultUnknown);
        assert!(acquire_exclusive_gate(&root).is_err());
        assert_eq!(
            call(&runtime, &request).unwrap_err().code,
            ErrorCode::SafetyBackupRequired
        );
        runtime.shutdown().unwrap();
    }
    #[test]
    fn restore_driver_binding_race_never_returns_other_actor_receipt() {
        let (root, runtime, request) = fixture();
        let barrier = Arc::new(TestCloseBarrier {
            entered: std::sync::Barrier::new(2),
            resume: std::sync::Barrier::new(2),
        });
        runtime.test_hooks.lock().unwrap().restore_before_slot = Some(Arc::clone(&barrier));
        let caller = Arc::clone(&runtime);
        let original = request.clone();
        let delayed = thread::spawn(move || call(&caller, &original));
        barrier.entered.wait();
        let foreign = StoreBootstrap::open_d2_at_root(&root).unwrap();
        let mut owner = RestoreCoordinator::prepare(&foreign, &request, "synthetic-other").unwrap();
        drop(foreign);
        owner.detach().unwrap();
        owner.drain().unwrap();
        owner.prepare_safety().unwrap();
        owner.prepare_candidate().unwrap();
        owner.prepare_switch_ready().unwrap();
        owner.switch_once().unwrap();
        owner.finish_restore().unwrap();
        barrier.resume.wait();
        let result = delayed.join().unwrap();
        assert_eq!(result.unwrap_err().code, ErrorCode::OperationConflict);
        runtime.shutdown().unwrap();
    }

    #[test]
    fn restore_driver_slot_admission_rechecks_closed_after_delayed_entry() {
        let (root, runtime, request) = fixture();
        let mut owner = runtime
            .service()
            .unwrap()
            .detach_restore(&request, "local_ui")
            .unwrap();
        assert_eq!(
            owner.drain().unwrap(),
            protection::restore_coordination::DrainProgress::Exclusive
        );
        let barrier = Arc::new(TestCloseBarrier {
            entered: std::sync::Barrier::new(2),
            resume: std::sync::Barrier::new(2),
        });
        runtime.test_hooks.lock().unwrap().restore_before_slot = Some(Arc::clone(&barrier));
        let caller = Arc::clone(&runtime);
        let original = request.clone();
        let delayed = thread::spawn(move || call(&caller, &original));
        barrier.entered.wait();
        runtime.shutdown().unwrap();
        assert_eq!(runtime.state.lock().unwrap().phase, Phase::Closed);
        barrier.resume.wait();
        let result = delayed.join().unwrap();
        owner
            .fail_pre_switch(ErrorCode::SafetyBackupRequired)
            .unwrap();
        assert_eq!(result.unwrap_err().code, ErrorCode::RestoreBusy);
        assert!(runtime.restore_worker.lock().unwrap().request.is_none());
        assert!(acquire_exclusive_gate(&root).is_ok());
    }
}

impl Drop for WorkerSlot {
    fn drop(&mut self) {
        if let Some(coordinator) = self.retained.take() {
            std::mem::forget(coordinator);
        }
    }
}

impl BusinessRuntime {
    pub(crate) fn restore_for_actor(
        self: &Arc<Self>,
        request: RestoreBackupV1Request,
        actor: String,
        completion: Completion,
    ) -> Receiver<Reply> {
        let (tx, rx) = mpsc::channel();
        let reject = |reply: Reply, completion: Completion| {
            completion(&reply);
            let _ = tx.send(reply);
        };
        let binding = match protection::restore_binding(&self.root, &request, &actor) {
            Ok(b) => b,
            Err(e) => {
                reject(Err(e), completion);
                return rx;
            }
        };
        // Default builds only perform immutable history replay. No new restore.
        if !self.restore_fixture_qualified() {
            let result = match binding {
                RestoreBinding::Terminal => {
                    protection::restore_terminal_receipt(&self.root, &request.operation_id, true)
                }
                _ => Err(restore_busy()),
            };
            reject(result, completion);
            return rx;
        }
        if self.recovery_only && matches!(binding, RestoreBinding::New) {
            reject(Err(restore_busy()), completion);
            return rx;
        }
        if self
            .state
            .lock()
            .map(|state| state.phase == Phase::Closed)
            .unwrap_or(true)
        {
            let result = match binding {
                RestoreBinding::Terminal => {
                    protection::restore_terminal_receipt(&self.root, &request.operation_id, true)
                }
                _ => Err(restore_busy()),
            };
            reject(result, completion);
            return rx;
        }
        #[cfg(feature = "mcp-test-support")]
        {
            if self.is_shutting_down() && matches!(binding, RestoreBinding::New) {
                reject(Err(restore_busy()), completion);
                return rx;
            }
            #[cfg(test)]
            {
                let barrier = self
                    .test_hooks
                    .lock()
                    .ok()
                    .and_then(|hooks| hooks.restore_before_slot.clone());
                if let Some(barrier) = barrier {
                    barrier.entered.wait();
                    barrier.resume.wait();
                }
            }
            let mut slot = match self.restore_worker.lock() {
                Ok(s) => s,
                Err(_) => {
                    reject(Err(worker_unavailable()), completion);
                    return rx;
                }
            };
            // Shutdown releases state before acquiring this slot; no state->slot
            // nesting exists. Recheck Closed at the actual admission linearization.
            if self
                .state
                .lock()
                .map(|state| state.phase == Phase::Closed)
                .unwrap_or(true)
            {
                reject(Err(restore_busy()), completion);
                return rx;
            }
            if slot.joining {
                reject(Err(restore_busy()), completion);
                return rx;
            }
            if let Some(prior) = slot.request.as_ref() {
                if prior.operation_id == request.operation_id
                    && (slot.actor != actor
                        || serde_json::to_value(prior).ok() != serde_json::to_value(&request).ok())
                {
                    reject(
                        Err(WorkbenchError::new(
                            ErrorCode::OperationConflict,
                            "restore worker binding differs",
                        )),
                        completion,
                    );
                    return rx;
                }
            }
            if slot.running
                || (slot.retained.is_some()
                    && slot
                        .request
                        .as_ref()
                        .is_some_and(|r| r.operation_id != request.operation_id))
            {
                reject(Err(restore_busy()), completion);
                return rx;
            }
            // A finished worker never takes this mutex again; joining here is safe.
            if let Some(join) = slot.join.take() {
                if join.join().is_err() {
                    reject(Err(worker_unavailable()), completion);
                    return rx;
                }
            }
            let retained = slot.retained.take();
            slot.request = Some(request.clone());
            slot.actor = actor.clone();
            slot.running = true;
            let runtime = Arc::clone(self);
            slot.join = Some(thread::spawn(move || {
                let mut coordinator = retained;
                let replayed = !matches!(binding, RestoreBinding::New);
                let execution: Result<(), WorkbenchError> = (|| {
                    if coordinator.is_none() {
                        coordinator = match binding {
                            RestoreBinding::New => {
                                Some(runtime.service()?.detach_restore(&request, &actor)?)
                            }
                            RestoreBinding::Prepared => Some(RestoreCoordinator::take_over(
                                &runtime.root,
                                &request.operation_id,
                            )?),
                            RestoreBinding::Terminal => {
                                if protection::restore_terminal_receipt(
                                    &runtime.root,
                                    &request.operation_id,
                                    true,
                                )
                                .map(|_| true)
                                .unwrap_or_else(|e| e.code != ErrorCode::ResultUnknown)
                                {
                                    None
                                } else if RestoreCoordinator::resume_abort_publication(
                                    &runtime.root,
                                    &request.operation_id,
                                )? {
                                    None
                                } else {
                                    Some(RestoreCoordinator::take_over_terminal(
                                        &runtime.root,
                                        &request.operation_id,
                                    )?)
                                }
                            }
                        };
                    }
                    if let Some(coordinator) = coordinator.as_mut() {
                        runtime.pause_restore_fixture("driver_detached")?;
                        coordinator.run_driver_with_probe(&mut |point| {
                            runtime.pause_restore_fixture(point)?;
                            if runtime
                                .restore_fixture_flag(".restore-driver-fail", point.as_bytes())
                                || runtime.restore_fixture_flag(
                                    ".restore-driver-stage-fail",
                                    point.as_bytes(),
                                )
                            {
                                return Err(WorkbenchError::new(
                                    ErrorCode::StorageUnavailable,
                                    "isolated restore driver barrier",
                                ));
                            }
                            Ok(())
                        })?;
                    }
                    Ok(())
                })();
                let receipt = protection::restore_terminal_receipt(
                    &runtime.root,
                    &request.operation_id,
                    replayed,
                );
                let after_binding = protection::restore_binding(&runtime.root, &request, &actor);
                // Never return a success or stage error over unpublished authority.
                let result = if let Err(error) = &after_binding {
                    if coordinator.is_some() {
                        Err(WorkbenchError::new(
                            ErrorCode::ResultUnknown,
                            "restore binding changed while resources retained",
                        ))
                    } else {
                        Err(error.clone())
                    }
                } else {
                    match receipt {
                        Ok(result) => Ok(result),
                        _ if matches!(after_binding, Ok(RestoreBinding::New)) => {
                            Err(execution.err().unwrap_or_else(|| {
                                WorkbenchError::new(
                                    ErrorCode::ResultUnknown,
                                    "unbound restore execution did not produce authority",
                                )
                            }))
                        }
                        Err(error)
                            if error.code != ErrorCode::ResultUnknown && execution.is_ok() =>
                        {
                            Err(error)
                        }
                        Err(error)
                            if error.code != ErrorCode::ResultUnknown
                                && matches!(after_binding, Ok(RestoreBinding::Terminal)) =>
                        {
                            Err(error)
                        }
                        _ => Err(WorkbenchError::new(
                            ErrorCode::ResultUnknown,
                            "restore retained; query or retry original operation",
                        )),
                    }
                };
                if let Ok(mut slot) = runtime.restore_worker.lock() {
                    if result
                        .as_ref()
                        .is_err_and(|e| e.code == ErrorCode::ResultUnknown)
                    {
                        slot.retained = coordinator.take();
                    }
                    if matches!(after_binding, Ok(RestoreBinding::New)) && slot.retained.is_none() {
                        slot.request = None;
                        slot.actor.clear();
                    }
                    slot.running = false;
                }
                completion(&result);
                let _ = tx.send(result);
            }));
        }
        rx
    }

    fn restore_fixture_qualified(&self) -> bool {
        Self::restore_fixture_root_qualified(&self.root)
    }

    pub(crate) fn restore_fixture_root_qualified(root: &Path) -> bool {
        #[cfg(feature = "mcp-test-support")]
        {
            let canonical = root.canonicalize().ok();
            let temporary = std::env::temp_dir().canonicalize().ok();
            if canonical.as_deref() != Some(root)
                || !temporary
                    .as_ref()
                    .is_some_and(|p| root.starts_with(p) && root != p)
            {
                return false;
            }
            let expected = b"isolated-synthetic-restore-driver";
            let Ok(file) = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(root.join(".restore-driver-fixture"))
            else {
                return false;
            };
            if !file.metadata().is_ok_and(|m| {
                m.is_file()
                    && m.nlink() == 1
                    && m.uid() == unsafe { libc::geteuid() }
                    && m.len() == expected.len() as u64
            }) {
                return false;
            }
            let mut bounded = std::io::Read::take(file, expected.len() as u64 + 1);
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut bounded, &mut bytes).is_ok() && bytes == expected
        }
        #[cfg(not(feature = "mcp-test-support"))]
        {
            false
        }
    }

    #[cfg(feature = "mcp-test-support")]
    pub(crate) fn start_restore_recovery_shell(root: PathBuf) -> Result<Arc<Self>, WorkbenchError> {
        if !Self::restore_fixture_root_qualified(&root) {
            return Err(restore_busy());
        }
        Self::start_with_mode(root, "mcp", false, true, true, || Err(restore_busy()))
    }

    pub(super) fn join_restore_worker(&self) -> Result<JoinGuard<'_>, WorkbenchError> {
        let join = {
            let mut slot = self
                .restore_worker
                .lock()
                .map_err(|_| worker_unavailable())?;
            if slot.joining {
                return Err(restore_busy());
            }
            slot.joining = true;
            slot.join.take()
        };
        let guard = JoinGuard(self);
        if let Some(join) = join {
            join.join().map_err(|_| worker_unavailable())?;
        }
        // Retained resources cannot be closed by implicit Drop during Quit.
        if self
            .restore_worker
            .lock()
            .map_err(|_| worker_unavailable())?
            .retained
            .is_some()
        {
            return Err(WorkbenchError::new(
                ErrorCode::ResultUnknown,
                "restore resources retained until explicit retry or process exit",
            ));
        }
        Ok(guard)
    }
}
