use super::domain::D2Service;
use super::error::{ErrorCode, WorkbenchError};
use super::protection::{
    active_maintenance_operation, close_business_participant, register_business_participant,
    BusinessParticipantV1, ProtectionReaderV1,
};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::ops::{Deref, DerefMut};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;
#[path = "runtime_restore.rs"]
mod runtime_restore;

type BusinessOpener = dyn Fn() -> Result<D2Service, WorkbenchError> + Send + Sync + 'static;

type ReleaseOwners = std::collections::BTreeMap<PathBuf, (String, String)>;
static LOCAL_RELEASE_OWNERS: std::sync::OnceLock<Mutex<ReleaseOwners>> = std::sync::OnceLock::new();

/// Ephemeral same-process exclusion only. Durable admission remains in the
/// protection/journal protocol. Clearing is explicit AFTER the original FD closes.
pub(crate) struct LocalReleaseGuard {
    root: PathBuf,
    operation: String,
    token: String,
}

impl LocalReleaseGuard {
    pub(crate) fn install(root: &Path, operation: &str) -> Result<Self, WorkbenchError> {
        let root = root.canonicalize().map_err(storage)?;
        let token = uuid::Uuid::new_v4().to_string();
        let mut owners = LOCAL_RELEASE_OWNERS
            .get_or_init(Mutex::default)
            .lock()
            .map_err(|_| worker_unavailable())?;
        if owners.contains_key(&root) {
            return Err(restore_busy());
        }
        owners.insert(root.clone(), (operation.into(), token.clone()));
        Ok(Self {
            root,
            operation: operation.into(),
            token,
        })
    }

    pub(crate) fn clear(&self) -> Result<(), WorkbenchError> {
        let mut owners = LOCAL_RELEASE_OWNERS
            .get_or_init(Mutex::default)
            .lock()
            .map_err(|_| worker_unavailable())?;
        match owners.get(&self.root) {
            None => Ok(()),
            Some(owner) if owner == &(self.operation.clone(), self.token.clone()) => {
                owners.remove(&self.root);
                Ok(())
            }
            Some(_) => Err(restore_busy()),
        }
    }
}

fn check_local_release(root: &Path) -> Result<(), WorkbenchError> {
    let root = match root.canonicalize() {
        Ok(root) => root,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(storage(error)),
    };
    let owners = LOCAL_RELEASE_OWNERS
        .get_or_init(Mutex::default)
        .lock()
        .map_err(|_| worker_unavailable())?;
    if owners.contains_key(&root) {
        Err(restore_busy())
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Starting,
    Running,
    Closing,
    Drained,
    Reopening,
    Closed,
}

struct WatcherHandle {
    stop: Arc<std::sync::atomic::AtomicBool>,
    join: JoinHandle<()>,
}

struct RuntimeState {
    phase: Phase,
    accepting: bool,
    shutting_down: bool,
    participation_generation: u64,
    participant: Option<BusinessParticipantV1>,
    gate: Option<File>,
    registry_closed: bool,
    closing_operation_id: Option<String>,
    service: Option<D2Service>,
    cached_store_generation: Option<(u64, String)>,
    inflight: u64,
}

#[derive(Debug, Clone)]
pub struct MaintenanceDrainDiagnostic {
    pub participation_generation: u64,
    pub operation_id: Option<String>,
    pub stage: &'static str,
    pub consecutive_failures: u64,
    pub stalled_ms: u64,
    pub error_code: &'static str,
}

pub struct BusinessRuntime {
    root: PathBuf,
    process_kind: &'static str,
    opener: Arc<BusinessOpener>,
    eager_on_registration: bool,
    recovery_only: bool,
    state: Mutex<RuntimeState>,
    transition: Mutex<()>,
    watcher: Mutex<Option<WatcherHandle>>,
    drain_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    drain_diagnostic: Mutex<Option<MaintenanceDrainDiagnostic>>,
    close_intent: Mutex<Option<super::protection::CloseIntent>>,
    restore_worker: Mutex<runtime_restore::WorkerSlot>,
    #[cfg(test)]
    test_hooks: Mutex<RuntimeTestHooks>,
}

#[cfg(test)]
#[derive(Default)]
struct RuntimeTestHooks {
    restore_before_slot: Option<Arc<TestCloseBarrier>>,
    before_drain_proof: Option<Arc<TestCloseBarrier>>,
    before_close: Option<Arc<TestCloseBarrier>>,
    before_shutdown_query: Option<Arc<TestCloseBarrier>>,
    fail_shutdown_query_once: bool,
    fail_unlock_once: bool,
    hold_unlock: bool,
    fail_close_attempts: u32,
    lose_close_ack_once: bool,
    close_fault_point: Option<&'static str>,
    drain_clock_advance_once: Option<Duration>,
    fail_join_once: bool,
    before_reopen_resources: Option<Arc<TestCloseBarrier>>,
    resource_counts: TestResourceCounts,
    startup_trace: Vec<&'static str>,
    fail_startup_at: Option<&'static str>,
    startup_barrier_at: Option<&'static str>,
    startup_barrier: Option<Arc<TestCloseBarrier>>,
}

#[cfg(test)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct TestResourceCounts {
    shared_gate_acquires: u64,
    participant_registers: u64,
    watcher_starts: u64,
    service_opens: u64,
}

#[cfg(test)]
struct TestCloseBarrier {
    entered: std::sync::Barrier,
    resume: std::sync::Barrier,
}

#[cfg(test)]
pub(crate) struct RuntimeTestBarrier {
    inner: Arc<TestCloseBarrier>,
}

#[cfg(test)]
impl RuntimeTestBarrier {
    pub(crate) fn wait_until_entered(&self) {
        self.inner.entered.wait();
    }

    pub(crate) fn resume(&self) {
        self.inner.resume.wait();
    }
}

pub struct BusinessLease<'a> {
    state: MutexGuard<'a, RuntimeState>,
}

impl Deref for BusinessLease<'_> {
    type Target = D2Service;

    fn deref(&self) -> &Self::Target {
        self.state
            .service
            .as_ref()
            .expect("admitted runtime lease always owns a service")
    }
}

impl DerefMut for BusinessLease<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.state
            .service
            .as_mut()
            .expect("admitted runtime lease always owns a service")
    }
}

impl BusinessLease<'_> {
    #[cfg(test)]
    pub(crate) fn test_inflight(&self) -> u64 {
        self.state.inflight
    }

    /// Internal staged coordinator entry; public restore remains BR-R0. The
    /// consumed lease is released exactly once before the detached ACK is
    /// durable. The coordinator contains neither service nor shared gate.
    pub(crate) fn detach_restore(
        mut self,
        request: &super::protection::RestoreBackupV1Request,
        actor: &str,
    ) -> Result<super::protection::restore_coordination::RestoreCoordinator, WorkbenchError> {
        let mut coordinator = super::protection::restore_coordination::RestoreCoordinator::prepare(
            &self, request, actor,
        )?;
        self.state.accepting = false;
        drop(self);
        coordinator.detach()?;
        Ok(coordinator)
    }
}

impl Drop for BusinessLease<'_> {
    fn drop(&mut self) {
        self.state.inflight = self.state.inflight.saturating_sub(1);
    }
}

impl BusinessRuntime {
    pub fn start(
        root: PathBuf,
        process_kind: &'static str,
        opener: impl Fn() -> Result<D2Service, WorkbenchError> + Send + Sync + 'static,
    ) -> Result<Arc<Self>, WorkbenchError> {
        Self::start_with_mode(root, process_kind, true, true, false, opener)
    }

    pub fn start_lazy(
        root: PathBuf,
        process_kind: &'static str,
        opener: impl Fn() -> Result<D2Service, WorkbenchError> + Send + Sync + 'static,
    ) -> Result<Arc<Self>, WorkbenchError> {
        Self::start_with_mode(root, process_kind, false, false, false, opener)
    }

    fn start_with_mode(
        root: PathBuf,
        process_kind: &'static str,
        eager_on_registration: bool,
        allow_maintenance_shell: bool,
        recovery_only: bool,
        opener: impl Fn() -> Result<D2Service, WorkbenchError> + Send + Sync + 'static,
    ) -> Result<Arc<Self>, WorkbenchError> {
        if !matches!(process_kind, "gui" | "mcp") {
            return Err(WorkbenchError::new(
                ErrorCode::ValidationFailed,
                "business runtime process kind is invalid",
            ));
        }
        let runtime = Arc::new(Self {
            root,
            process_kind,
            opener: Arc::new(opener),
            eager_on_registration,
            recovery_only,
            state: Mutex::new(RuntimeState {
                phase: Phase::Starting,
                accepting: false,
                shutting_down: false,
                participation_generation: 1,
                participant: None,
                gate: None,
                registry_closed: false,
                closing_operation_id: None,
                service: None,
                cached_store_generation: None,
                inflight: 0,
            }),
            transition: Mutex::new(()),
            watcher: Mutex::new(None),
            drain_hook: Mutex::new(None),
            drain_diagnostic: Mutex::new(None),
            close_intent: Mutex::new(None),
            restore_worker: Mutex::new(Default::default()),
            #[cfg(test)]
            test_hooks: Mutex::new(RuntimeTestHooks::default()),
        });
        if recovery_only {
            runtime.mark_drained();
            return Ok(runtime);
        }
        // Startup may finish an exact already-terminal no-switch abort before
        // attempting ordinary registration. Admission/status readers remain
        // side-effect free and still reject pending or uncertain evidence.
        let startup_recovery = super::protection::check_restore_journal_admission(&runtime.root);
        if let Err(error) = &startup_recovery {
            runtime.observe_restore_fixture(
                &format!("startup_recovery_error_{}", error.code.as_str()),
                1,
            );
        }
        if startup_recovery.is_err() {
            // No registration or live resource has been created yet. A GUI
            // maintenance shell can later reopen after another publisher wins.
            runtime.mark_drained();
        }
        match startup_recovery.and_then(|()| runtime.open_current_generation()) {
            Ok(()) => Ok(runtime),
            Err(error) if error.code == ErrorCode::RestoreBusy && allow_maintenance_shell => {
                Ok(runtime)
            }
            Err(error) => {
                runtime.observe_restore_fixture(
                    &format!("startup_open_error_{}", error.code.as_str()),
                    1,
                );
                let retain_fail_closed = runtime
                    .state
                    .lock()
                    .map(|state| state.participant.is_some() || state.gate.is_some())
                    .unwrap_or(true);
                if retain_fail_closed {
                    let _ = Arc::into_raw(runtime);
                }
                Err(error)
            }
        }
    }

    #[cfg(test)]
    fn start_with_startup_failure(
        root: PathBuf,
        process_kind: &'static str,
        eager_on_registration: bool,
        fail_startup_at: &'static str,
        opener: impl Fn() -> Result<D2Service, WorkbenchError> + Send + Sync + 'static,
    ) -> (Arc<Self>, Result<(), WorkbenchError>) {
        let runtime = Arc::new(Self {
            root,
            process_kind,
            opener: Arc::new(opener),
            eager_on_registration,
            recovery_only: false,
            state: Mutex::new(RuntimeState {
                phase: Phase::Starting,
                accepting: false,
                shutting_down: false,
                participation_generation: 1,
                participant: None,
                gate: None,
                registry_closed: false,
                closing_operation_id: None,
                service: None,
                cached_store_generation: None,
                inflight: 0,
            }),
            transition: Mutex::new(()),
            watcher: Mutex::new(None),
            drain_hook: Mutex::new(None),
            drain_diagnostic: Mutex::new(None),
            close_intent: Mutex::new(None),
            restore_worker: Mutex::new(Default::default()),
            test_hooks: Mutex::new(RuntimeTestHooks {
                fail_startup_at: Some(fail_startup_at),
                ..RuntimeTestHooks::default()
            }),
        });
        let result = runtime.open_current_generation();
        (runtime, result)
    }

    #[cfg(test)]
    fn start_with_startup_barrier(
        root: PathBuf,
        process_kind: &'static str,
        eager_on_registration: bool,
        startup_barrier_at: &'static str,
        opener: impl Fn() -> Result<D2Service, WorkbenchError> + Send + Sync + 'static,
    ) -> (
        Arc<Self>,
        Arc<TestCloseBarrier>,
        JoinHandle<Result<(), WorkbenchError>>,
    ) {
        let barrier = Arc::new(TestCloseBarrier {
            entered: std::sync::Barrier::new(2),
            resume: std::sync::Barrier::new(2),
        });
        let runtime = Arc::new(Self {
            root,
            process_kind,
            opener: Arc::new(opener),
            eager_on_registration,
            recovery_only: false,
            state: Mutex::new(RuntimeState {
                phase: Phase::Starting,
                accepting: false,
                shutting_down: false,
                participation_generation: 1,
                participant: None,
                gate: None,
                registry_closed: false,
                closing_operation_id: None,
                service: None,
                cached_store_generation: None,
                inflight: 0,
            }),
            transition: Mutex::new(()),
            watcher: Mutex::new(None),
            drain_hook: Mutex::new(None),
            drain_diagnostic: Mutex::new(None),
            close_intent: Mutex::new(None),
            restore_worker: Mutex::new(Default::default()),
            test_hooks: Mutex::new(RuntimeTestHooks {
                startup_barrier_at: Some(startup_barrier_at),
                startup_barrier: Some(Arc::clone(&barrier)),
                ..RuntimeTestHooks::default()
            }),
        });
        let worker_runtime = Arc::clone(&runtime);
        let worker = thread::spawn(move || worker_runtime.open_current_generation());
        (runtime, barrier, worker)
    }

    pub fn set_drain_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        if let Ok(mut slot) = self.drain_hook.lock() {
            *slot = Some(hook);
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn is_recovery_only(&self) -> bool {
        self.recovery_only
    }

    pub fn protection_reader(&self) -> ProtectionReaderV1 {
        ProtectionReaderV1::new(self.root.clone())
    }

    pub fn is_shutting_down(&self) -> bool {
        self.state
            .lock()
            .map(|state| state.shutting_down || state.phase == Phase::Closed)
            .unwrap_or(true)
    }

    #[cfg(test)]
    pub(crate) fn test_resource_state(&self) -> (bool, bool, bool, bool, u64, bool) {
        let state = self.state.lock().unwrap();
        let watcher = self.watcher.lock().unwrap().is_some();
        (
            state.participant.is_some(),
            state.gate.is_some(),
            watcher,
            state.service.is_some(),
            state.inflight,
            state.shutting_down,
        )
    }

    #[cfg(test)]
    pub(crate) fn test_install_reopen_barrier(&self) -> RuntimeTestBarrier {
        let inner = Arc::new(TestCloseBarrier {
            entered: std::sync::Barrier::new(2),
            resume: std::sync::Barrier::new(2),
        });
        self.test_hooks.lock().unwrap().before_reopen_resources = Some(Arc::clone(&inner));
        RuntimeTestBarrier { inner }
    }

    #[cfg(test)]
    pub(crate) fn test_install_late_close_barrier(&self, before_proof: bool) -> RuntimeTestBarrier {
        let inner = Arc::new(TestCloseBarrier {
            entered: std::sync::Barrier::new(2),
            resume: std::sync::Barrier::new(2),
        });
        let mut hooks = self.test_hooks.lock().unwrap();
        if before_proof {
            hooks.before_drain_proof = Some(Arc::clone(&inner));
        } else {
            hooks.before_close = Some(Arc::clone(&inner));
        }
        RuntimeTestBarrier { inner }
    }

    #[cfg(test)]
    pub(crate) fn test_clear_late_close_barrier(&self) {
        let mut hooks = self.test_hooks.lock().unwrap();
        hooks.before_drain_proof = None;
        hooks.before_close = None;
    }

    #[cfg(test)]
    pub(crate) fn test_closing_operation(&self) -> Option<String> {
        self.state.lock().unwrap().closing_operation_id.clone()
    }

    #[cfg(test)]
    pub(crate) fn test_close_commit_fault(&self, point: &'static str) {
        self.test_hooks.lock().unwrap().close_fault_point = Some(point);
        if let Some(watcher) = self.watcher.lock().unwrap().take() {
            watcher
                .stop
                .store(true, std::sync::atomic::Ordering::Release);
            self.join_watcher(watcher).unwrap();
        }
    }

    #[cfg(test)]
    pub(crate) fn test_fail_unlock_once(&self) {
        self.test_hooks.lock().unwrap().fail_unlock_once = true;
    }

    #[cfg(test)]
    pub(crate) fn test_fail_released_durability_once(&self) {
        self.test_hooks.lock().unwrap().fail_startup_at = Some("abort_released_directory_resynced");
    }

    #[cfg(test)]
    pub(crate) fn test_old_drain_callback(
        &self,
        generation: u64,
        operation: &str,
    ) -> Result<(), WorkbenchError> {
        self.drain_generation(generation, operation)
    }

    #[cfg(test)]
    pub(crate) fn test_acquisition_counts(&self) -> (u64, u64, u64, u64) {
        let c = self.test_hooks.lock().unwrap().resource_counts;
        (
            c.shared_gate_acquires,
            c.participant_registers,
            c.watcher_starts,
            c.service_opens,
        )
    }

    #[cfg(test)]
    pub(crate) fn test_wait_for_phase(&self, expected: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            let matches = self
                .state
                .lock()
                .map(|state| {
                    matches!(
                        (expected, state.phase),
                        ("Starting", Phase::Starting)
                            | ("Running", Phase::Running)
                            | ("Closing", Phase::Closing)
                            | ("Drained", Phase::Drained)
                            | ("Reopening", Phase::Reopening)
                            | ("Closed", Phase::Closed)
                    )
                })
                .unwrap_or(false);
            if matches {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "runtime phase did not reach {expected}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn service(self: &Arc<Self>) -> Result<BusinessLease<'_>, WorkbenchError> {
        if self.recovery_only {
            return Err(restore_busy());
        }
        check_local_release(&self.root)?;
        if let Some(operation_id) = active_maintenance_operation(&self.root)? {
            self.drain_for_session(&operation_id)?;
            return Err(restore_busy());
        }
        let should_reopen = {
            let state = self.lock_state()?;
            state.phase == Phase::Drained && !state.shutting_down
        };
        if should_reopen {
            self.reopen()?;
        }
        let mut state = self.lock_state()?;
        if state.shutting_down || state.phase != Phase::Running || !state.accepting {
            return Err(restore_busy());
        }
        if state.service.is_none() {
            let service = (self.opener)()?;
            let generation = service.store_generation()?;
            let participation_generation = state.participation_generation;
            state.service = Some(service);
            state.cached_store_generation = Some((participation_generation, generation));
            self.observe_restore_fixture("service_opened", participation_generation);
        }
        state.inflight = state.inflight.checked_add(1).ok_or_else(|| {
            WorkbenchError::new(ErrorCode::InvariantViolation, "business inflight overflow")
        })?;
        Ok(BusinessLease { state })
    }

    pub fn status_generation(self: &Arc<Self>) -> Result<String, WorkbenchError> {
        if let Some(operation_id) = active_maintenance_operation(&self.root)? {
            self.drain_for_session(&operation_id)?;
            let state = self.lock_state()?;
            return state
                .cached_store_generation
                .as_ref()
                .filter(|(generation, _)| *generation == state.participation_generation)
                .map(|(_, value)| value.clone())
                .ok_or_else(restore_busy);
        }
        let lease = self.service()?;
        lease.store_generation()
    }

    pub fn shutdown(&self) -> Result<(), WorkbenchError> {
        self.shutdown_observed(|| {}, || {})
    }

    pub(crate) fn shutdown_observed(
        &self,
        before_admission_stop: impl FnOnce(),
        after_admission_stop: impl FnOnce(),
    ) -> Result<(), WorkbenchError> {
        before_admission_stop();
        let already_closed = {
            let mut state = self.lock_state()?;
            if state.phase == Phase::Closed {
                true
            } else {
                state.shutting_down = true;
                state.accepting = false;
                false
            }
        };
        after_admission_stop();
        if let Ok(state) = self.state.lock() {
            self.observe_restore_fixture(
                "shutdown_admission_stopped",
                state.participation_generation,
            );
        }
        if already_closed {
            return Ok(());
        }
        let _restore_join = self.join_restore_worker()?;
        let transition = self.transition.lock().map_err(|_| worker_unavailable())?;
        // A journal-blocked startup shell never registered or opened business.
        // It has no participant to ACK; unknown journal evidence must block
        // admission, not prevent closing this resource-free shell.
        let needs_maintenance_query = {
            let state = self.lock_state()?;
            state.phase != Phase::Drained
                || state.participant.is_some()
                || state.gate.is_some()
                || state.service.is_some()
        };
        let maintenance_operation = if needs_maintenance_query {
            self.shutdown_maintenance_operation()?
        } else {
            None
        };
        let (participant, gate, mut registry_closed, closing_operation_id, watcher) = {
            let mut state = self.lock_state()?;
            state.phase = Phase::Closing;
            close_service(&mut state)?;
            let closing_operation_id = state.closing_operation_id.clone().or(maintenance_operation);
            state.cached_store_generation = None;
            let participant = state.participant.take();
            let gate = state.gate.take();
            let registry_closed = state.registry_closed;
            let watcher = self
                .watcher
                .lock()
                .map_err(|_| worker_unavailable())?
                .take();
            (
                participant,
                gate,
                registry_closed,
                closing_operation_id,
                watcher,
            )
        };
        if let Ok(hook) = self.drain_hook.lock() {
            if let Some(hook) = hook.as_ref() {
                hook();
            }
        }
        if !registry_closed || closing_operation_id.is_some() {
            if let Some(participant_value) = participant.as_ref() {
                if let Err(error) = self.close_participation(
                    &self.root,
                    participant_value,
                    closing_operation_id.as_deref(),
                ) {
                    let mut state = self.lock_state()?;
                    state.participant = participant;
                    state.gate = gate;
                    state.registry_closed = false;
                    state.closing_operation_id = closing_operation_id;
                    *self.watcher.lock().map_err(|_| worker_unavailable())? = watcher;
                    return Err(error);
                }
                registry_closed = true;
            }
        }
        if let Err(error) = self.unlock_gate(gate.as_ref()) {
            let mut state = self.lock_state()?;
            state.participant = participant;
            state.gate = gate;
            state.registry_closed = registry_closed;
            state.closing_operation_id = closing_operation_id;
            *self.watcher.lock().map_err(|_| worker_unavailable())? = watcher;
            return Err(error);
        }
        drop(gate);
        {
            let mut state = self.lock_state()?;
            state.participant = None;
            state.gate = None;
            state.registry_closed = false;
            state.closing_operation_id = None;
        }
        drop(transition);
        if let Some(watcher) = watcher {
            watcher
                .stop
                .store(true, std::sync::atomic::Ordering::Release);
            self.join_watcher(watcher)?;
        }
        let mut state = self.lock_state()?;
        if state.inflight != 0
            || state.service.is_some()
            || state.participant.is_some()
            || state.gate.is_some()
            || self
                .watcher
                .lock()
                .map_err(|_| worker_unavailable())?
                .is_some()
        {
            return Err(WorkbenchError::new(
                ErrorCode::InvariantViolation,
                "business runtime cannot publish closed while resources remain",
            ));
        }
        state.phase = Phase::Closed;
        Ok(())
    }

    fn reopen(self: &Arc<Self>) -> Result<(), WorkbenchError> {
        let old_watcher = self
            .watcher
            .lock()
            .map_err(|_| worker_unavailable())?
            .take();
        if let Some(old_watcher) = old_watcher {
            old_watcher
                .stop
                .store(true, std::sync::atomic::Ordering::Release);
            self.join_watcher(old_watcher)?;
        }
        let transition = self.transition.lock().map_err(|_| worker_unavailable())?;
        {
            let mut state = self.lock_state()?;
            if state.shutting_down || state.phase != Phase::Drained {
                return Err(restore_busy());
            }
            state.phase = Phase::Reopening;
            *self.close_intent.lock().map_err(|_| worker_unavailable())? = None;
            state.participation_generation = state
                .participation_generation
                .checked_add(1)
                .ok_or_else(|| {
                    WorkbenchError::new(
                        ErrorCode::InvariantViolation,
                        "participation generation overflow",
                    )
                })?;
        }
        self.test_before_reopen_resources();
        self.pause_restore_fixture("before_reopen_resources")?;
        self.open_current_generation_owned(transition)
    }

    fn open_current_generation(self: &Arc<Self>) -> Result<(), WorkbenchError> {
        let transition = self.transition.lock().map_err(|_| worker_unavailable())?;
        self.open_current_generation_owned(transition)
    }

    fn open_current_generation_owned(
        self: &Arc<Self>,
        transition: MutexGuard<'_, ()>,
    ) -> Result<(), WorkbenchError> {
        if let Err(error) = check_local_release(&self.root) {
            self.mark_drained();
            return Err(error);
        }
        if let Err(error) = super::protection::check_restore_journal_admission(&self.root) {
            self.mark_drained();
            return Err(error);
        }
        // Shared by fresh startup and the original long-lived Drained runtime.
        // Complete only original terminal marker durability before any new SH,
        // registry or live resource; readers themselves never repair evidence.
        if let Err(error) = super::protection::restore_coordination::resume_terminal_publication_on_startup_with_probe(&self.root, &mut |stage| self.test_startup_point(stage)) {
            self.mark_drained();
            return Err(error);
        }
        self.test_startup_point("before_shared_gate")?;
        let gate = {
            let state = self.lock_state()?;
            if state.shutting_down || state.phase == Phase::Closed {
                return Err(restore_busy());
            }
            let gate = match acquire_shared_gate(&self.root) {
                Ok(gate) => gate,
                Err(error) => {
                    self.observe_restore_fixture(
                        "shared_gate_blocked",
                        state.participation_generation,
                    );
                    drop(state);
                    // A released session may still have an EX owner finishing
                    // local teardown. No resource was acquired; retry this same
                    // runtime on the next request instead of stranding Reopening.
                    self.mark_drained();
                    return Err(error);
                }
            };
            self.test_count_shared_gate();
            self.observe_restore_fixture("shared_gate_acquired", state.participation_generation);
            gate
        };
        if let Err(error) = self.test_startup_point("after_shared_gate") {
            unlock_unowned_gate(gate)?;
            self.mark_drained();
            return Err(error);
        }
        if let Err(error) = self.test_startup_point("before_identity") {
            unlock_unowned_gate(gate)?;
            self.mark_drained();
            return Err(error);
        }
        let participant = current_participant(self.process_kind)?;
        if let Err(error) = self.test_startup_point("after_identity") {
            unlock_unowned_gate(gate)?;
            self.mark_drained();
            return Err(error);
        }
        if let Err(error) = self.test_startup_point("before_participant_commit") {
            unlock_unowned_gate(gate)?;
            self.mark_drained();
            return Err(error);
        }
        // EX owner installs its token before the first unlock attempt. A SH
        // acquired across that race must not register in this same process.
        if let Err(error) = check_local_release(&self.root) {
            unlock_unowned_gate(gate)?;
            self.mark_drained();
            return Err(error);
        }
        let register_result = {
            let state = self.lock_state()?;
            if state.shutting_down || state.phase == Phase::Closed {
                drop(state);
                unlock_unowned_gate(gate)?;
                return Err(restore_busy());
            }
            let result = register_business_participant(&self.root, &participant);
            if let Err(error) = &result {
                self.observe_restore_fixture(
                    &format!("registration_error_{}", error.code.as_str()),
                    state.participation_generation,
                );
            }
            if result.is_ok() {
                self.test_count_participant_register();
                self.observe_restore_fixture(
                    "participant_registered",
                    state.participation_generation,
                );
            }
            result
        };
        if let Err(error) = register_result {
            if let Err(unlock_error) = unlock_unowned_gate(gate) {
                self.mark_drained();
                return Err(unlock_error);
            }
            self.mark_drained();
            return Err(error);
        }
        {
            let mut state = self.lock_state()?;
            state.participant = Some(participant.clone());
            state.gate = Some(gate);
            state.registry_closed = false;
            state.closing_operation_id = None;
        }
        if let Err(error) = self.test_startup_point("after_participant_commit") {
            self.abort_current_registration_owned(transition)?;
            return Err(error);
        }
        let generation = self.lock_state()?.participation_generation;
        if let Err(error) = self.test_startup_point("before_watcher_ready") {
            self.abort_current_registration_owned(transition)?;
            return Err(error);
        }
        let spawn_result = {
            let state = self.lock_state()?;
            if state.shutting_down || state.phase == Phase::Closed {
                drop(state);
                return self.abort_registration_for_exit(transition);
            }
            self.spawn_watcher(generation)
        };
        if let Err(error) = spawn_result {
            self.abort_current_registration_owned(transition)?;
            return Err(error);
        }
        if let Err(error) = self.test_startup_point("after_watcher_ready") {
            self.abort_current_registration_owned(transition)?;
            return Err(error);
        }
        if let Err(error) = self.test_startup_point("before_session_recheck") {
            self.abort_current_registration_owned(transition)?;
            return Err(error);
        }
        match {
            let state = self.lock_state()?;
            if state.shutting_down || state.phase == Phase::Closed {
                drop(state);
                return self.abort_registration_for_exit(transition);
            }
            active_maintenance_operation(&self.root)
        } {
            Ok(Some(operation_id)) => {
                self.drain_generation_owned(generation, &operation_id, transition)?;
                return Err(restore_busy());
            }
            Ok(None) => {}
            Err(error) => {
                self.abort_current_registration_owned(transition)?;
                return Err(error);
            }
        }
        if let Err(error) = self.test_startup_point("after_session_recheck") {
            self.abort_current_registration_owned(transition)?;
            return Err(error);
        }
        if !self.eager_on_registration {
            let mut state = self.lock_state()?;
            if state.shutting_down || state.phase == Phase::Closing || state.phase == Phase::Drained
            {
                return Err(restore_busy());
            }
            state.accepting = true;
            state.phase = Phase::Running;
            return Ok(());
        }
        if let Err(error) = self.test_startup_point("before_business_open") {
            self.abort_current_registration_owned(transition)?;
            return Err(error);
        }
        let open_result = {
            let mut state = self.lock_state()?;
            if state.shutting_down || state.phase == Phase::Closed {
                drop(state);
                return self.abort_registration_for_exit(transition);
            }
            let service = (self.opener)();
            match service {
                Ok(service) => match service.store_generation() {
                    Ok(store_generation) => {
                        self.test_count_service_open();
                        self.observe_restore_fixture(
                            "service_opened",
                            state.participation_generation,
                        );
                        if let Err(error) = self.test_startup_point("after_business_open") {
                            Err(error)
                        } else {
                            let participation_generation = state.participation_generation;
                            state.service = Some(service);
                            state.cached_store_generation =
                                Some((participation_generation, store_generation));
                            state.accepting = true;
                            state.phase = Phase::Running;
                            Ok(())
                        }
                    }
                    Err(error) => Err(error),
                },
                Err(error) => Err(error),
            }
        };
        if let Err(error) = open_result {
            self.abort_current_registration_owned(transition)?;
            return Err(error);
        }
        Ok(())
    }

    fn spawn_watcher(self: &Arc<Self>, generation: u64) -> Result<(), WorkbenchError> {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let runtime = Arc::downgrade(self);
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        let join = thread::Builder::new()
            .name(format!("business-maintenance-{generation}"))
            .spawn(move || {
                let _ = ready_tx.send(());
                let mut operation = None;
                let mut failures = 0_u64;
                let mut stage = "session_read";
                let mut last_progress = std::time::Instant::now();
                while !thread_stop.load(std::sync::atomic::Ordering::Acquire) {
                    let Some(runtime) = runtime.upgrade() else {
                        break;
                    };
                    let attempt_started = std::time::Instant::now();
                    let active: Result<bool, WorkbenchError> = (|| {
                        let state = runtime.lock_state()?;
                        if state.participation_generation != generation
                            || state.shutting_down
                            || matches!(state.phase, Phase::Drained | Phase::Closed)
                        {
                            return Ok(false);
                        }
                        if operation.is_none() {
                            operation = state.closing_operation_id.clone();
                        }
                        Ok(true)
                    })();
                    if matches!(active, Ok(false)) {
                        break;
                    }
                    let result = active.and_then(|_| {
                        if operation.is_none() {
                            operation = active_maintenance_operation(&runtime.root)?;
                        }
                        if let Some(operation) = operation.as_deref() {
                            runtime.drain_generation(generation, operation)?;
                        }
                        Ok(())
                    });
                    if let Err(error) = result {
                        failures = failures.saturating_add(1);
                        let next_stage = runtime
                            .lock_state()
                            .map(|state| {
                                if operation.is_none() {
                                    "session_read"
                                } else if state.service.is_some() {
                                    "close_service"
                                } else if !state.registry_closed {
                                    "close_registry"
                                } else if state.gate.is_some() {
                                    "unlock_shared"
                                } else {
                                    "session_read"
                                }
                            })
                            .unwrap_or("lifecycle_lock");
                        let observed = runtime.drain_observation_time();
                        // Observe the completed wait before advancing the
                        // stage clock. A first slow failure must not disappear
                        // merely because close_service already made progress.
                        let stalled = observed
                            .saturating_duration_since(last_progress)
                            .max(observed.saturating_duration_since(attempt_started));
                        if next_stage != stage {
                            stage = next_stage;
                            last_progress = observed;
                        }
                        if failures >= 3 || stalled >= Duration::from_secs(30) {
                            if let Ok(mut slot) = runtime.drain_diagnostic.lock() {
                                *slot = Some(MaintenanceDrainDiagnostic {
                                    participation_generation: generation,
                                    operation_id: operation.clone(),
                                    stage,
                                    consecutive_failures: failures,
                                    stalled_ms: stalled.as_millis().min(u64::MAX as u128) as u64,
                                    error_code: error.code.as_str(),
                                });
                            }
                        }
                    } else {
                        failures = 0;
                        last_progress = std::time::Instant::now();
                        if operation.is_some() {
                            break;
                        }
                    }
                    drop(runtime);
                    thread::sleep(Duration::from_millis(100));
                }
            })
            .map_err(|_| worker_unavailable())?;
        ready_rx.recv().map_err(|_| worker_unavailable())?;
        *self.watcher.lock().map_err(|_| worker_unavailable())? =
            Some(WatcherHandle { stop, join });
        self.test_count_watcher();
        self.observe_restore_fixture("watcher_started", generation);
        Ok(())
    }

    /// In-memory, bounded and non-sensitive. Reading it does not acquire a
    /// business lease, repair an operation, or wait for a blocked SQLite call.
    pub fn maintenance_drain_diagnostic(&self) -> Option<MaintenanceDrainDiagnostic> {
        self.drain_diagnostic
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
    }

    fn drain_observation_time(&self) -> std::time::Instant {
        let now = std::time::Instant::now();
        #[cfg(test)]
        if let Some(advance) = self
            .test_hooks
            .lock()
            .unwrap()
            .drain_clock_advance_once
            .take()
        {
            return now + advance;
        }
        now
    }

    fn drain_for_session(&self, operation_id: &str) -> Result<(), WorkbenchError> {
        let generation = self.lock_state()?.participation_generation;
        self.drain_generation(generation, operation_id)
    }

    fn drain_generation(&self, generation: u64, operation_id: &str) -> Result<(), WorkbenchError> {
        let transition = self.transition.lock().map_err(|_| worker_unavailable())?;
        self.drain_generation_owned(generation, operation_id, transition)
    }

    fn drain_generation_owned(
        &self,
        generation: u64,
        operation_id: &str,
        _transition: MutexGuard<'_, ()>,
    ) -> Result<(), WorkbenchError> {
        #[cfg(test)]
        {
            let barrier = self.test_hooks.lock().unwrap().before_drain_proof.clone();
            if let Some(barrier) = barrier {
                barrier.entered.wait();
                barrier.resume.wait();
            }
        }
        let (participant, gate, mut registry_closed) = {
            let mut state = self.lock_state()?;
            if generation != state.participation_generation
                || matches!(state.phase, Phase::Drained | Phase::Closed)
                || state.shutting_down
            {
                return Ok(());
            }
            if state.phase == Phase::Closing
                && state.closing_operation_id.as_deref() != Some(operation_id)
            {
                return Ok(());
            }
            state.accepting = false;
            state.phase = Phase::Closing;
            state.closing_operation_id = Some(operation_id.to_owned());
            debug_assert_eq!(state.inflight, 0, "runtime mutex serializes admitted calls");
            let participant = state.participant.as_ref().ok_or_else(restore_busy)?;
            if state.service.is_some() {
                let proof = super::protection::participant_close_progress(
                    &self.root,
                    participant,
                    operation_id,
                )?;
                if proof == super::protection::ParticipantCloseProgress::Closed {
                    return Err(restore_busy());
                }
            }
            close_service(&mut state)?;
            let participant = state.participant.take();
            let gate = state.gate.take();
            (participant, gate, state.registry_closed)
        };
        if let Ok(hook) = self.drain_hook.lock() {
            if let Some(hook) = hook.as_ref() {
                hook();
            }
        }
        {
            if let Some(participant_value) = participant.as_ref() {
                self.test_before_close();
                if let Err(error) =
                    self.close_participation(&self.root, participant_value, Some(operation_id))
                {
                    let mut state = self.lock_state()?;
                    if state.participation_generation == generation && state.phase == Phase::Closing
                    {
                        state.participant = participant;
                        state.gate = gate;
                        state.registry_closed = false;
                        state.closing_operation_id = Some(operation_id.to_owned());
                    }
                    return Err(error);
                }
                registry_closed = true;
            }
        }
        if let Err(error) = self.unlock_gate(gate.as_ref()) {
            let mut state = self.lock_state()?;
            if state.participation_generation == generation && state.phase == Phase::Closing {
                state.participant = participant;
                state.gate = gate;
                state.registry_closed = registry_closed;
                state.closing_operation_id = Some(operation_id.to_owned());
            }
            return Err(error);
        }
        drop(gate);
        self.observe_restore_fixture("shared_gate_closed", generation);
        let mut state = self.lock_state()?;
        if state.participation_generation == generation && state.phase == Phase::Closing {
            state.participant = None;
            state.gate = None;
            state.registry_closed = false;
            state.closing_operation_id = None;
            state.phase = Phase::Drained;
        }
        Ok(())
    }

    fn mark_drained(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.accepting = false;
            state.phase = if state.shutting_down {
                Phase::Closed
            } else {
                Phase::Drained
            };
            state.participant = None;
            state.gate = None;
            state.registry_closed = false;
            state.closing_operation_id = None;
            state.service = None;
        }
    }

    #[cfg(feature = "mcp-test-support")]
    fn restore_fixture_flag(&self, name: &str, expected: &[u8]) -> bool {
        let Ok(temp) = std::env::temp_dir().canonicalize() else {
            return false;
        };
        if !self.root.starts_with(temp)
            || self.root.canonicalize().ok().as_ref() != Some(&self.root)
        {
            return false;
        }
        let Ok(mut file) = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.root.join(name))
        else {
            return false;
        };
        if !file
            .metadata()
            .is_ok_and(|m| m.is_file() && m.nlink() == 1 && m.len() == expected.len() as u64)
        {
            return false;
        }
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut file, &mut bytes).is_ok() && bytes == expected
    }

    #[cfg(feature = "mcp-test-support")]
    fn pause_restore_fixture(&self, point: &str) -> Result<(), WorkbenchError> {
        if !matches!(
            point,
            "before_reopen_resources"
                | "before_participant_commit"
                | "after_participant_commit"
                | "driver_detached"
                | "pre_switch_terminal_committed"
                | "pre_switch_pending_durable"
                | "maintenance_closed_verified"
                | "candidate_closed_verified"
        ) || !self.restore_fixture_flag(".restore-3c1-fixture", b"isolated-synthetic-3c1")
            || !self.restore_fixture_flag(
                &format!(".restore-3c1-pause-{}-{point}", self.process_kind),
                b"pause",
            )
        {
            return Ok(());
        }
        let generation = self.lock_state()?.participation_generation;
        self.observe_restore_fixture(&format!("paused_{point}"), generation);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !self.restore_fixture_flag(
            &format!(".restore-3c1-resume-{}-{point}", self.process_kind),
            b"resume",
        ) {
            if std::time::Instant::now() >= deadline {
                return Err(worker_unavailable());
            }
            thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    #[cfg(not(feature = "mcp-test-support"))]
    fn restore_fixture_flag(&self, _: &str, _: &[u8]) -> bool {
        false
    }

    #[cfg(not(feature = "mcp-test-support"))]
    fn pause_restore_fixture(&self, _: &str) -> Result<(), WorkbenchError> {
        Ok(())
    }

    #[cfg(feature = "mcp-test-support")]
    fn observe_restore_fixture(&self, point: &str, generation: u64) {
        use std::io::Write;
        static SERIAL: Mutex<()> = Mutex::new(());
        let Ok(_serial) = SERIAL.lock() else {
            return;
        };
        let Ok(temp) = std::env::temp_dir().canonicalize() else {
            return;
        };
        if !self.root.starts_with(temp)
            || self.root.canonicalize().ok().as_ref() != Some(&self.root)
        {
            return;
        }
        let marker = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.root.join(".restore-3c1-fixture"));
        let Ok(mut marker) = marker else {
            return;
        };
        if !marker
            .metadata()
            .is_ok_and(|m| m.is_file() && m.nlink() == 1 && m.len() == 22)
        {
            return;
        }
        let mut contents = String::new();
        if std::io::Read::read_to_string(&mut marker, &mut contents).is_err()
            || contents != "isolated-synthetic-3c1"
        {
            return;
        }
        let output = self.root.join(format!(
            ".restore-3c1-{}-{}.jsonl",
            self.process_kind,
            std::process::id()
        ));
        let Ok(mut file) = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(output)
        else {
            return;
        };
        if !file
            .metadata()
            .is_ok_and(|m| m.is_file() && m.nlink() == 1 && m.len() < 262_144)
        {
            return;
        }
        let event = serde_json::json!({"event":point,"generation":generation,"pid":std::process::id(),"kind":self.process_kind});
        let _ = writeln!(file, "{event}");
    }

    #[cfg(not(feature = "mcp-test-support"))]
    fn observe_restore_fixture(&self, _: &str, _: u64) {}

    fn abort_registration_for_exit(
        &self,
        transition: MutexGuard<'_, ()>,
    ) -> Result<(), WorkbenchError> {
        self.abort_current_registration_owned(transition)?;
        Err(restore_busy())
    }

    fn abort_current_registration_owned(
        &self,
        transition: MutexGuard<'_, ()>,
    ) -> Result<(), WorkbenchError> {
        let (participant, gate, mut registry_closed, watcher) = {
            let mut state = self.lock_state()?;
            state.accepting = false;
            state.phase = Phase::Closing;
            close_service(&mut state)?;
            let participant = state.participant.take();
            let gate = state.gate.take();
            let registry_closed = state.registry_closed;
            let watcher = self
                .watcher
                .lock()
                .map_err(|_| worker_unavailable())?
                .take();
            if let Some(watcher) = watcher.as_ref() {
                watcher
                    .stop
                    .store(true, std::sync::atomic::Ordering::Release);
            }
            (participant, gate, registry_closed, watcher)
        };
        if !registry_closed {
            if let Some(participant_value) = participant.as_ref() {
                if let Err(error) = self.close_participation(&self.root, participant_value, None) {
                    let mut state = self.lock_state()?;
                    state.participant = participant;
                    state.gate = gate;
                    state.registry_closed = false;
                    *self.watcher.lock().map_err(|_| worker_unavailable())? = watcher;
                    return Err(error);
                }
                registry_closed = true;
            }
        }
        if let Err(error) = self.unlock_gate(gate.as_ref()) {
            let mut state = self.lock_state()?;
            state.participant = participant;
            state.gate = gate;
            state.registry_closed = registry_closed;
            *self.watcher.lock().map_err(|_| worker_unavailable())? = watcher;
            return Err(error);
        }
        drop(gate);
        {
            let mut state = self.lock_state()?;
            state.participant = None;
            state.gate = None;
            state.registry_closed = false;
            state.closing_operation_id = None;
        }
        drop(transition);
        if let Some(watcher) = watcher {
            self.join_watcher(watcher)?;
        }
        self.mark_drained();
        Ok(())
    }

    fn lock_state(&self) -> Result<MutexGuard<'_, RuntimeState>, WorkbenchError> {
        self.state.lock().map_err(|_| worker_unavailable())
    }

    fn close_participation(
        &self,
        root: &Path,
        participant: &BusinessParticipantV1,
        operation: Option<&str>,
    ) -> Result<(), WorkbenchError> {
        #[cfg(test)]
        {
            let mut hooks = self.test_hooks.lock().map_err(|_| worker_unavailable())?;
            if hooks.fail_close_attempts > 0 {
                hooks.fail_close_attempts -= 1;
                return Err(WorkbenchError::new(
                    ErrorCode::StorageUnavailable,
                    "synthetic close transaction busy",
                ));
            }
        }
        let generation = self.lock_state()?.participation_generation;
        #[cfg(test)]
        super::protection::close_business_participant_intent_with_probe(
            root,
            participant,
            operation,
            generation,
            &mut *self.close_intent.lock().map_err(|_| worker_unavailable())?,
            &mut |point| {
                let mut hooks = self.test_hooks.lock().map_err(|_| worker_unavailable())?;
                if hooks.close_fault_point == Some(point) {
                    hooks.close_fault_point = None;
                    return Err(WorkbenchError::new(
                        ErrorCode::ResultUnknown,
                        "synthetic runtime close commit result unknown",
                    ));
                }
                Ok(())
            },
        )?;
        #[cfg(not(test))]
        super::protection::close_business_participant_intent(
            root,
            participant,
            operation,
            generation,
            &mut *self.close_intent.lock().map_err(|_| worker_unavailable())?,
        )?;
        #[cfg(test)]
        {
            let mut hooks = self.test_hooks.lock().map_err(|_| worker_unavailable())?;
            if hooks.lose_close_ack_once {
                hooks.lose_close_ack_once = false;
                return Err(WorkbenchError::new(
                    ErrorCode::ResultUnknown,
                    "synthetic lost close commit acknowledgement",
                ));
            }
        }
        Ok(())
    }

    fn unlock_gate(&self, file: Option<&File>) -> Result<(), WorkbenchError> {
        #[cfg(test)]
        {
            let mut hooks = self.test_hooks.lock().map_err(|_| worker_unavailable())?;
            if hooks.hold_unlock || hooks.fail_unlock_once {
                hooks.fail_unlock_once = false;
                return Err(WorkbenchError::new(
                    ErrorCode::StorageUnavailable,
                    "injected business gate unlock failure",
                ));
            }
        }
        unlock_gate(file)
    }

    fn shutdown_maintenance_operation(&self) -> Result<Option<String>, WorkbenchError> {
        #[cfg(test)]
        {
            let (barrier, fail) = {
                let mut hooks = self.test_hooks.lock().map_err(|_| worker_unavailable())?;
                let barrier = hooks.before_shutdown_query.clone();
                let fail = hooks.fail_shutdown_query_once;
                hooks.fail_shutdown_query_once = false;
                (barrier, fail)
            };
            if let Some(barrier) = barrier {
                barrier.entered.wait();
                barrier.resume.wait();
            }
            if fail {
                return Err(WorkbenchError::new(
                    ErrorCode::StorageUnavailable,
                    "injected shutdown maintenance query failure",
                ));
            }
        }
        active_maintenance_operation(&self.root)
    }

    fn join_watcher(&self, watcher: WatcherHandle) -> Result<(), WorkbenchError> {
        if watcher.join.thread().id() != thread::current().id() {
            watcher.join.join().map_err(|_| worker_unavailable())?;
        }
        #[cfg(test)]
        {
            let mut hooks = self.test_hooks.lock().map_err(|_| worker_unavailable())?;
            if hooks.fail_join_once {
                hooks.fail_join_once = false;
                return Err(WorkbenchError::new(
                    ErrorCode::WorkerUnavailable,
                    "injected watcher join failure",
                ));
            }
        }
        Ok(())
    }

    #[cfg(test)]
    fn test_before_reopen_resources(&self) {
        let barrier = self
            .test_hooks
            .lock()
            .ok()
            .and_then(|hooks| hooks.before_reopen_resources.clone());
        if let Some(barrier) = barrier {
            barrier.entered.wait();
            barrier.resume.wait();
        }
    }

    #[cfg(not(test))]
    fn test_before_reopen_resources(&self) {}

    #[cfg(test)]
    fn test_count_shared_gate(&self) {
        self.test_hooks
            .lock()
            .unwrap()
            .resource_counts
            .shared_gate_acquires += 1;
    }

    #[cfg(not(test))]
    fn test_count_shared_gate(&self) {}

    #[cfg(test)]
    fn test_count_participant_register(&self) {
        self.test_hooks
            .lock()
            .unwrap()
            .resource_counts
            .participant_registers += 1;
    }

    #[cfg(not(test))]
    fn test_count_participant_register(&self) {}

    #[cfg(test)]
    fn test_count_watcher(&self) {
        self.test_hooks
            .lock()
            .unwrap()
            .resource_counts
            .watcher_starts += 1;
    }

    #[cfg(not(test))]
    fn test_count_watcher(&self) {}

    #[cfg(test)]
    fn test_count_service_open(&self) {
        self.test_hooks
            .lock()
            .unwrap()
            .resource_counts
            .service_opens += 1;
    }

    #[cfg(not(test))]
    fn test_count_service_open(&self) {}

    #[cfg(test)]
    fn test_before_close(&self) {
        let barrier = self
            .test_hooks
            .lock()
            .ok()
            .and_then(|hooks| hooks.before_close.clone());
        if let Some(barrier) = barrier {
            barrier.entered.wait();
            barrier.resume.wait();
        }
    }

    #[cfg(not(test))]
    fn test_before_close(&self) {}

    #[cfg(test)]
    fn test_startup_point(&self, point: &'static str) -> Result<(), WorkbenchError> {
        let (barrier, fail) = {
            let mut hooks = self.test_hooks.lock().map_err(|_| worker_unavailable())?;
            hooks.startup_trace.push(point);
            let barrier = if hooks.startup_barrier_at == Some(point) {
                hooks.startup_barrier.clone()
            } else {
                None
            };
            let fail = hooks.fail_startup_at == Some(point);
            if fail {
                hooks.fail_startup_at = None;
            }
            (barrier, fail)
        };
        if let Some(barrier) = barrier {
            barrier.entered.wait();
            barrier.resume.wait();
        }
        if fail {
            return Err(WorkbenchError::new(
                ErrorCode::WorkerUnavailable,
                format!("injected startup failure at {point}"),
            ));
        }
        Ok(())
    }

    #[cfg(not(test))]
    fn test_startup_point(&self, point: &'static str) -> Result<(), WorkbenchError> {
        self.pause_restore_fixture(point)
    }
}

fn current_participant(process_kind: &str) -> Result<BusinessParticipantV1, WorkbenchError> {
    let process_id = std::process::id() as i64;
    let process_start_nonce = process_start_nonce(process_id as i32)?;
    let identity = format!("{process_kind}{process_id}{process_start_nonce}");
    Ok(BusinessParticipantV1 {
        instance_id: format!("{:x}", Sha256::digest(identity.as_bytes())),
        process_kind: process_kind.to_owned(),
        process_id,
        process_start_nonce,
    })
}

#[cfg(target_os = "macos")]
pub(crate) fn process_start_nonce(pid: i32) -> Result<String, WorkbenchError> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let expected = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            expected,
        )
    };
    if read != expected {
        return Err(WorkbenchError::new(
            ErrorCode::StorageUnavailable,
            "proc_pidinfo could not prove the current process start tuple",
        ));
    }
    let info = unsafe { info.assume_init() };
    Ok(format!(
        "{},{}",
        info.pbi_start_tvsec, info.pbi_start_tvusec
    ))
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn process_start_nonce(_pid: i32) -> Result<String, WorkbenchError> {
    Err(WorkbenchError::new(
        ErrorCode::StorageUnavailable,
        "the S1 process identity contract requires macOS proc_pidinfo",
    ))
}

fn acquire_shared_gate(root: &Path) -> Result<File, WorkbenchError> {
    acquire_business_gate(root, libc::LOCK_SH)
}

pub(crate) fn acquire_exclusive_gate(root: &Path) -> Result<File, WorkbenchError> {
    // A NEW FD, never an upgrade of the participant's shared descriptor.
    acquire_business_gate(root, libc::LOCK_EX)
}

fn open_gate_bounded<T>(
    mut open: impl FnMut(i32) -> std::io::Result<T>,
) -> Result<T, (&'static str, std::io::Error)> {
    let existing = libc::O_RDWR | libc::O_CLOEXEC | libc::O_NOFOLLOW;
    match open(existing) {
        Ok(file) => Ok(file),
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => {
            match open(existing | libc::O_CREAT | libc::O_EXCL) {
                Ok(file) => Ok(file),
                Err(error) if error.raw_os_error() == Some(libc::EEXIST) => {
                    open(existing).map_err(|error| ("openat_gate_final", error))
                }
                Err(error) => Err(("openat_gate_create", error)),
            }
        }
        Err(error) => Err(("openat_gate_existing", error)),
    }
}

fn acquire_business_gate(root: &Path, mode: i32) -> Result<File, WorkbenchError> {
    let data = root.join("data");
    fs::create_dir_all(&data).map_err(|e| gate_io_error(root, "create_data", e))?;
    let metadata = fs::symlink_metadata(&data).map_err(|e| gate_io_error(root, "stat_data", e))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(WorkbenchError::new(
            ErrorCode::UnsafeStoreRoot,
            "business data directory is not stable",
        ));
    }
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(&data)
        .map_err(|e| gate_io_error(root, "open_data", e))?;
    let directory_metadata = directory
        .metadata()
        .map_err(|e| gate_io_error(root, "fstat_data", e))?;
    if directory_metadata.dev() != metadata.dev() || directory_metadata.ino() != metadata.ino() {
        return Err(storage(
            "business data directory changed while opening its gate",
        ));
    }
    // SAFETY: a live directory FD and fixed, NUL-terminated single basename.
    // O_CLOEXEC prevents inheritance; each owner opens its own descriptor.
    let file = open_gate_bounded(|flags| {
        let raw = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                c".business-write-gate".as_ptr(),
                flags,
                0o600,
            )
        };
        if raw < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(unsafe { File::from_raw_fd(raw) })
        }
    })
    .map_err(|(stage, error)| gate_io_error(root, stage, error))?;
    let fd_meta = file
        .metadata()
        .map_err(|e| gate_io_error(root, "fstat_gate", e))?;
    let mut named = std::mem::MaybeUninit::<libc::stat>::zeroed();
    if unsafe {
        libc::fstatat(
            directory.as_raw_fd(),
            c".business-write-gate".as_ptr(),
            named.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(gate_io_error(
            root,
            "fstatat_gate",
            std::io::Error::last_os_error(),
        ));
    }
    let named = unsafe { named.assume_init() };
    if !fd_meta.is_file()
        || named.st_mode & libc::S_IFMT != libc::S_IFREG
        || fd_meta.nlink() != 1
        || fd_meta.uid() != unsafe { libc::geteuid() }
        || fd_meta.dev() != directory_metadata.dev()
        || fd_meta.dev() != named.st_dev as u64
        || fd_meta.ino() != named.st_ino
    {
        return Err(WorkbenchError::new(
            ErrorCode::UnsafeStoreRoot,
            "business gate is not a stable owned regular file",
        ));
    }
    if unsafe { libc::flock(file.as_raw_fd(), mode | libc::LOCK_NB) } != 0 {
        let error = std::io::Error::last_os_error();
        return Err(if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
            restore_busy()
        } else {
            gate_io_error(root, "flock_gate", error)
        });
    }
    Ok(file)
}

fn gate_io_error(root: &Path, stage: &str, error: std::io::Error) -> WorkbenchError {
    #[cfg(feature = "mcp-test-support")]
    {
        let isolated = root
            .canonicalize()
            .ok()
            .zip(std::env::temp_dir().canonicalize().ok())
            .is_some_and(|(r, t)| r.starts_with(t));
        if isolated {
            if let Ok(mut file) = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(root.join(".restore-3c1-fixture"))
            {
                if file.metadata().is_ok_and(|m| m.is_file() && m.len() == 22) {
                    let mut contents = Vec::new();
                    if std::io::Read::read_to_end(&mut file, &mut contents).is_ok()
                        && contents == b"isolated-synthetic-3c1"
                    {
                        eprintln!(
                            "JISI_SYNTHETIC_GATE stage={stage} errno={:?}",
                            error.raw_os_error()
                        );
                    }
                }
            }
        }
    }
    #[cfg(not(feature = "mcp-test-support"))]
    let _ = (root, stage);
    storage(error)
}

fn close_service(state: &mut RuntimeState) -> Result<(), WorkbenchError> {
    if let Some(service) = state.service.take() {
        let super::store::Store { connection, root } = service.store;
        if let Err((connection, error)) = connection.close() {
            state.service = Some(D2Service::from_store(super::store::Store {
                connection,
                root,
            }));
            return Err(storage(error));
        }
    }
    Ok(())
}

fn unlock_gate(file: Option<&File>) -> Result<(), WorkbenchError> {
    if let Some(file) = file {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) } != 0 {
            return Err(storage(std::io::Error::last_os_error()));
        }
    }
    Ok(())
}

fn unlock_unowned_gate(file: File) -> Result<(), WorkbenchError> {
    if let Err(error) = unlock_gate(Some(&file)) {
        std::mem::forget(file);
        return Err(error);
    }
    drop(file);
    Ok(())
}

fn restore_busy() -> WorkbenchError {
    WorkbenchError::new(
        ErrorCode::RestoreBusy,
        "business runtime is unavailable during maintenance",
    )
}

fn worker_unavailable() -> WorkbenchError {
    WorkbenchError::new(
        ErrorCode::WorkerUnavailable,
        "business runtime lifecycle lock is unavailable",
    )
}

fn storage(error: impl std::fmt::Display) -> WorkbenchError {
    WorkbenchError::new(ErrorCode::StorageUnavailable, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::store::{StoreBootstrap, TestStoreRoot};
    use rusqlite::{params, Connection};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;
    use uuid::Uuid;

    fn fixture() -> (TestStoreRoot, Arc<BusinessRuntime>, Arc<AtomicUsize>) {
        let root = TestStoreRoot::new();
        let path = root.path().to_path_buf();
        let opens = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&opens);
        let opener_path = path.clone();
        let runtime = BusinessRuntime::start(path, "gui", move || {
            observed.fetch_add(1, Ordering::SeqCst);
            StoreBootstrap::open_d2_at_root(&opener_path)
        })
        .unwrap();
        (root, runtime, opens)
    }

    fn begin_maintenance(root: &Path) -> String {
        let operation_id = Uuid::new_v4().hyphenated().to_string();
        let mut connection = Connection::open(root.join("protection/protection.sqlite3")).unwrap();
        let tx = connection.transaction().unwrap();
        tx.execute(
            "INSERT INTO maintenance_sessions(operation_id,state,leader_epoch,leader_id,leader_process_id,leader_process_start_nonce,leader_lease_token,leader_boot_id,leader_lease_until_continuous_ns,handoff_ack_at,requested_at,updated_at) VALUES(?1,'requested',1,'test-leader',?2,'test-start','test-token','test-boot',1,NULL,'2026-09-05T00:00:00.000000Z','2026-09-05T00:00:00.000000Z')",
            params![operation_id, std::process::id() as i64],
        ).unwrap();
        tx.execute(
            "INSERT INTO maintenance_participant_acks(operation_id,instance_id,process_id,process_start_nonce,state,inflight_count,close_ack_at) SELECT ?1,instance_id,process_id,process_start_nonce,'draining',0,NULL FROM business_participants WHERE state='active'",
            [&operation_id],
        ).unwrap();
        tx.commit().unwrap();
        operation_id
    }

    fn finish_maintenance(root: &Path, operation_id: &str) {
        Connection::open(root.join("protection/protection.sqlite3"))
            .unwrap()
            .execute(
                "UPDATE maintenance_sessions SET state='rolled_back' WHERE operation_id=?1",
                [operation_id],
            )
            .unwrap();
    }

    fn wait_for_phase(runtime: &BusinessRuntime, expected: Phase) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if runtime.state.lock().unwrap().phase == expected {
                return;
            }
            assert!(Instant::now() < deadline, "runtime phase did not converge");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn participant_row(root: &Path) -> (String, String, String) {
        Connection::open(root.join("protection/protection.sqlite3"))
            .unwrap()
            .query_row(
                "SELECT instance_id,state,registered_at FROM business_participants",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
    }

    fn stop_watcher(runtime: &BusinessRuntime) {
        if let Some(watcher) = runtime.watcher.lock().unwrap().take() {
            watcher.stop.store(true, Ordering::Release);
            watcher.join.join().unwrap();
        }
    }

    fn set_ack_state(root: &Path, operation_id: &str, state: &str) {
        Connection::open(root.join("protection/protection.sqlite3"))
            .unwrap()
            .execute(
                "UPDATE maintenance_participant_acks SET state=?1 WHERE operation_id=?2",
                params![state, operation_id],
            )
            .unwrap();
    }

    fn active_participant_count(root: &Path) -> i64 {
        Connection::open(root.join("protection/protection.sqlite3"))
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM business_participants WHERE state='active'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }

    #[test]
    fn g1_runtime_startup_stage_order_and_each_failure_prefix_are_real_and_bounded() {
        const POINTS: [&str; 12] = [
            "before_shared_gate",
            "after_shared_gate",
            "before_identity",
            "after_identity",
            "before_participant_commit",
            "after_participant_commit",
            "before_watcher_ready",
            "after_watcher_ready",
            "before_session_recheck",
            "after_session_recheck",
            "before_business_open",
            "after_business_open",
        ];

        for (index, point) in POINTS.iter().enumerate() {
            let root = TestStoreRoot::new();
            let initial = StoreBootstrap::open_d2_at_root(root.path()).unwrap();
            initial.protection_overview_v1().unwrap();
            drop(initial);
            let opener_root = root.path().to_path_buf();
            let (runtime, result) = BusinessRuntime::start_with_startup_failure(
                root.path().to_path_buf(),
                "gui",
                true,
                point,
                move || StoreBootstrap::open_d2_at_root(&opener_root),
            );
            let error = result.expect_err("the named startup point must fail");
            assert_eq!(error.code, ErrorCode::WorkerUnavailable, "{point}");
            let hooks = runtime.test_hooks.lock().unwrap();
            assert_eq!(hooks.startup_trace, POINTS[..=index], "{point}");
            drop(hooks);
            let state = runtime.state.lock().unwrap();
            assert!(!state.accepting, "{point}");
            assert_eq!(state.inflight, 0, "{point}");
            assert!(state.participant.is_none(), "{point}");
            assert!(state.gate.is_none(), "{point}");
            assert!(state.service.is_none(), "{point}");
            drop(state);
            assert!(runtime.watcher.lock().unwrap().is_none(), "{point}");
            assert_eq!(active_participant_count(root.path()), 0, "{point}");
        }

        let (root, runtime, _) = fixture();
        assert_eq!(runtime.test_hooks.lock().unwrap().startup_trace, POINTS);
        assert_eq!(active_participant_count(root.path()), 1);
        runtime.shutdown().unwrap();
    }

    #[test]
    fn g2_control_status_six_row_projection_preserves_generation_and_zero_open_failures() {
        // G2-01 normal + Some: return the existing generation without another open.
        let (root_one, normal_some, opens_one) = fixture();
        let generation_one = normal_some.status_generation().unwrap();
        assert_eq!(opens_one.load(Ordering::SeqCst), 1);
        assert_eq!(normal_some.status_generation().unwrap(), generation_one);
        assert_eq!(opens_one.load(Ordering::SeqCst), 1);
        normal_some.shutdown().unwrap();
        drop(root_one);

        // G2-02 normal + None: status is the admission point and lazy-opens exactly once.
        let root_two = TestStoreRoot::new();
        let opens_two = Arc::new(AtomicUsize::new(0));
        let observed_two = Arc::clone(&opens_two);
        let opener_two = root_two.path().to_path_buf();
        let normal_none =
            BusinessRuntime::start_lazy(root_two.path().to_path_buf(), "mcp", move || {
                observed_two.fetch_add(1, Ordering::SeqCst);
                StoreBootstrap::open_d2_at_root(&opener_two)
            })
            .unwrap();
        let generation_two = normal_none.status_generation().unwrap();
        assert_eq!(opens_two.load(Ordering::SeqCst), 1);
        assert_eq!(normal_none.status_generation().unwrap(), generation_two);
        assert_eq!(opens_two.load(Ordering::SeqCst), 1);
        normal_none.shutdown().unwrap();

        // G2-03 maintenance + current Some: return the frozen generation, no open.
        let (root_three, maintenance_some, opens_three) = fixture();
        let frozen = maintenance_some.status_generation().unwrap();
        let operation_three = begin_maintenance(root_three.path());
        assert_eq!(maintenance_some.status_generation().unwrap(), frozen);
        assert_eq!(opens_three.load(Ordering::SeqCst), 1);
        wait_for_phase(&maintenance_some, Phase::Drained);
        finish_maintenance(root_three.path(), &operation_three);
        maintenance_some.shutdown().unwrap();

        // G2-04 maintenance + None: reject without opening business.
        let root_four = TestStoreRoot::new();
        let initial_four = StoreBootstrap::open_d2_at_root(root_four.path()).unwrap();
        initial_four.protection_overview_v1().unwrap();
        drop(initial_four);
        let opens_four = Arc::new(AtomicUsize::new(0));
        let observed_four = Arc::clone(&opens_four);
        let opener_four = root_four.path().to_path_buf();
        let maintenance_none =
            BusinessRuntime::start_lazy(root_four.path().to_path_buf(), "mcp", move || {
                observed_four.fetch_add(1, Ordering::SeqCst);
                StoreBootstrap::open_d2_at_root(&opener_four)
            })
            .unwrap();
        let operation_four = begin_maintenance(root_four.path());
        assert_eq!(
            maintenance_none.status_generation().unwrap_err().code,
            ErrorCode::RestoreBusy
        );
        assert_eq!(opens_four.load(Ordering::SeqCst), 0);
        finish_maintenance(root_four.path(), &operation_four);
        maintenance_none.shutdown().unwrap();

        // G2-05 terminal/reopening: old cache is hidden until the new service verifies.
        let (root_five, reopening, opens_five) = fixture();
        let old_generation = reopening.status_generation().unwrap();
        let operation_five = begin_maintenance(root_five.path());
        wait_for_phase(&reopening, Phase::Drained);
        finish_maintenance(root_five.path(), &operation_five);
        let reopen_barrier = Arc::new(TestCloseBarrier {
            entered: std::sync::Barrier::new(2),
            resume: std::sync::Barrier::new(2),
        });
        reopening.test_hooks.lock().unwrap().before_reopen_resources =
            Some(Arc::clone(&reopen_barrier));
        let reopening_status = Arc::clone(&reopening);
        let verified = thread::spawn(move || reopening_status.status_generation());
        reopen_barrier.entered.wait();
        assert_eq!(reopening.state.lock().unwrap().phase, Phase::Reopening);
        assert_eq!(
            reopening.status_generation().unwrap_err().code,
            ErrorCode::RestoreBusy
        );
        assert_eq!(opens_five.load(Ordering::SeqCst), 1);
        reopen_barrier.resume.wait();

        // G2-06 verified reopen: only the new participation/cache generation is visible.
        let new_generation = verified.join().unwrap().unwrap();
        assert_eq!(new_generation, old_generation);
        assert_eq!(opens_five.load(Ordering::SeqCst), 2);
        let state = reopening.state.lock().unwrap();
        assert_eq!(state.participation_generation, 2);
        assert_eq!(
            state.cached_store_generation.as_ref().map(|value| value.0),
            Some(2)
        );
        drop(state);
        reopening.shutdown().unwrap();
    }

    #[test]
    fn g2_starting_and_closing_status_use_reachable_production_barriers() {
        let starting_root = TestStoreRoot::new();
        let initial = StoreBootstrap::open_d2_at_root(starting_root.path()).unwrap();
        initial.protection_overview_v1().unwrap();
        drop(initial);
        let starting_opens = Arc::new(AtomicUsize::new(0));
        let observed_starting_opens = Arc::clone(&starting_opens);
        let opener_root = starting_root.path().to_path_buf();
        let (starting, startup_barrier, startup_worker) =
            BusinessRuntime::start_with_startup_barrier(
                starting_root.path().to_path_buf(),
                "gui",
                true,
                "before_business_open",
                move || {
                    observed_starting_opens.fetch_add(1, Ordering::SeqCst);
                    StoreBootstrap::open_d2_at_root(&opener_root)
                },
            );
        startup_barrier.entered.wait();
        assert_eq!(starting.state.lock().unwrap().phase, Phase::Starting);
        assert_eq!(
            starting.status_generation().unwrap_err().code,
            ErrorCode::RestoreBusy
        );
        assert_eq!(starting_opens.load(Ordering::SeqCst), 0);
        startup_barrier.resume.wait();
        startup_worker.join().unwrap().unwrap();
        assert_eq!(starting_opens.load(Ordering::SeqCst), 1);
        starting.shutdown().unwrap();

        let (closing_root, closing, closing_opens) = fixture();
        let frozen = closing.status_generation().unwrap();
        stop_watcher(&closing);
        let operation_id = begin_maintenance(closing_root.path());
        let close_barrier = Arc::new(TestCloseBarrier {
            entered: std::sync::Barrier::new(2),
            resume: std::sync::Barrier::new(2),
        });
        closing.test_hooks.lock().unwrap().before_close = Some(Arc::clone(&close_barrier));
        let drain_runtime = Arc::clone(&closing);
        let drain_operation = operation_id.clone();
        let drain = thread::spawn(move || drain_runtime.drain_generation(1, &drain_operation));
        close_barrier.entered.wait();
        assert_eq!(closing.state.lock().unwrap().phase, Phase::Closing);
        let status_runtime = Arc::clone(&closing);
        let (status_tx, status_rx) = std::sync::mpsc::sync_channel(1);
        let status_worker = thread::spawn(move || {
            let _ = status_tx.send(status_runtime.status_generation());
        });
        assert!(
            status_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "closing status must wait for the current transition owner"
        );
        assert_eq!(closing_opens.load(Ordering::SeqCst), 1);
        close_barrier.resume.wait();
        drain.join().unwrap().unwrap();
        assert_eq!(status_rx.recv().unwrap().unwrap(), frozen);
        status_worker.join().unwrap();
        assert_eq!(closing_opens.load(Ordering::SeqCst), 1);
        finish_maintenance(closing_root.path(), &operation_id);
        closing.shutdown().unwrap();
    }

    #[test]
    fn participant_first_drains_then_reopens_same_identity_with_new_generation_and_resources() {
        let (root, runtime, opens) = fixture();
        let (identity, state, _) = participant_row(root.path());
        assert_eq!(state, "active");
        assert_eq!(opens.load(Ordering::SeqCst), 1);

        let operation_id = begin_maintenance(root.path());
        wait_for_phase(&runtime, Phase::Drained);
        let (_, state, _) = participant_row(root.path());
        assert_eq!(state, "closed");
        let ack: (String, i64) = Connection::open(
            root.path().join("protection/protection.sqlite3"),
        )
        .unwrap()
        .query_row(
            "SELECT state,inflight_count FROM maintenance_participant_acks WHERE operation_id=?1",
            [&operation_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
        assert_eq!(ack, ("closed".into(), 0));

        finish_maintenance(root.path(), &operation_id);
        drop(runtime.service().unwrap());
        let (reopened_identity, state, _) = participant_row(root.path());
        assert_eq!(reopened_identity, identity);
        assert_eq!(state, "active");
        assert_eq!(runtime.state.lock().unwrap().participation_generation, 2);
        assert_eq!(opens.load(Ordering::SeqCst), 2);

        runtime.drain_generation(1, &operation_id).unwrap();
        assert_eq!(participant_row(root.path()).1, "active");
        assert_eq!(
            Connection::open(root.path().join("protection/protection.sqlite3"))
                .unwrap()
                .query_row(
                    "SELECT state FROM maintenance_participant_acks WHERE operation_id=?1",
                    [&operation_id],
                    |row| row.get::<_, String>(0),
                )
                .unwrap(),
            "closed"
        );
        runtime.shutdown().unwrap();
    }

    #[test]
    fn session_first_and_unknown_active_never_open_business() {
        let root = TestStoreRoot::new();
        let initial = StoreBootstrap::open_d2_at_root(root.path()).unwrap();
        initial.protection_overview_v1().unwrap();
        drop(initial);
        let operation_id = begin_maintenance(root.path());
        let opens = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&opens);
        let opener_root = root.path().to_path_buf();
        let runtime = BusinessRuntime::start(root.path().to_path_buf(), "gui", move || {
            observed.fetch_add(1, Ordering::SeqCst);
            StoreBootstrap::open_d2_at_root(&opener_root)
        })
        .unwrap();
        assert_eq!(opens.load(Ordering::SeqCst), 0);
        assert_eq!(
            runtime.service().err().unwrap().code,
            ErrorCode::RestoreBusy
        );
        finish_maintenance(root.path(), &operation_id);
        drop(runtime.service().unwrap());
        assert_eq!(opens.load(Ordering::SeqCst), 1);

        let duplicate_opens = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&duplicate_opens);
        let duplicate_root = root.path().to_path_buf();
        let duplicate = BusinessRuntime::start(root.path().to_path_buf(), "gui", move || {
            observed.fetch_add(1, Ordering::SeqCst);
            StoreBootstrap::open_d2_at_root(&duplicate_root)
        })
        .unwrap();
        assert_eq!(duplicate_opens.load(Ordering::SeqCst), 0);
        assert_eq!(
            duplicate.service().err().unwrap().code,
            ErrorCode::RestoreBusy
        );
        runtime.shutdown().unwrap();
    }

    #[test]
    fn release_3c1_cold_gate_concurrent_native_open_is_not_enoent() {
        for round in 0..16 {
            let root = TestStoreRoot::new();
            fs::create_dir_all(root.path().join("data")).unwrap();
            let barrier = Arc::new(std::sync::Barrier::new(8));
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    let barrier = Arc::clone(&barrier);
                    let root = root.path().to_path_buf();
                    thread::spawn(move || {
                        barrier.wait();
                        acquire_business_gate(&root, libc::LOCK_SH)
                    })
                })
                .collect();
            let outcomes: Vec<_> = workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect();
            if outcomes.iter().any(Result::is_err) {
                let failures: Vec<_> = outcomes
                    .iter()
                    .filter_map(|v| {
                        v.as_ref()
                            .err()
                            .map(|e| (e.code.as_str(), e.detail.clone()))
                    })
                    .collect();
                eprintln!(
                    "synthetic gate first failure round={round} failures={failures:?} retained={}",
                    root.path().display()
                );
                std::mem::forget(root);
                panic!("concurrent cold SH gate acquisition failed");
            }
            let mut files: Vec<_> = outcomes.into_iter().map(Result::unwrap).collect();
            let identity = files[0].metadata().unwrap();
            for file in &files {
                let metadata = file.metadata().unwrap();
                assert_eq!(
                    (metadata.dev(), metadata.ino()),
                    (identity.dev(), identity.ino())
                );
            }
            assert_eq!(
                acquire_exclusive_gate(root.path()).unwrap_err().code,
                ErrorCode::RestoreBusy
            );
            let last = files.pop().unwrap();
            drop(files);
            assert_eq!(
                acquire_exclusive_gate(root.path()).unwrap_err().code,
                ErrorCode::RestoreBusy
            );
            drop(last);
            let exclusive = acquire_exclusive_gate(root.path()).unwrap();
            let metadata = exclusive.metadata().unwrap();
            assert_eq!(
                (metadata.dev(), metadata.ino()),
                (identity.dev(), identity.ino())
            );
            assert_eq!(
                acquire_shared_gate(root.path()).unwrap_err().code,
                ErrorCode::RestoreBusy
            );
        }
    }

    #[test]
    fn release_3c1_gate_open_protocol_is_bounded_and_preserves_exact_errno() {
        let existing = libc::O_RDWR | libc::O_CLOEXEC | libc::O_NOFOLLOW;
        let creating = existing | libc::O_CREAT | libc::O_EXCL;
        for (errors, expected_flags, expected_stage, expected_errno) in [
            (
                vec![libc::EACCES],
                vec![existing],
                "openat_gate_existing",
                libc::EACCES,
            ),
            (
                vec![libc::ENOENT, libc::ENOENT],
                vec![existing, creating],
                "openat_gate_create",
                libc::ENOENT,
            ),
            (
                vec![libc::ENOENT, libc::EACCES],
                vec![existing, creating],
                "openat_gate_create",
                libc::EACCES,
            ),
            (
                vec![libc::ENOENT, libc::EEXIST, libc::ENOENT],
                vec![existing, creating, existing],
                "openat_gate_final",
                libc::ENOENT,
            ),
            (
                vec![libc::ENOENT, libc::EEXIST, libc::ELOOP],
                vec![existing, creating, existing],
                "openat_gate_final",
                libc::ELOOP,
            ),
        ] {
            let mut errors = errors.into_iter();
            let mut flags = Vec::new();
            let (stage, error) = open_gate_bounded::<()>(|value| {
                flags.push(value);
                Err(std::io::Error::from_raw_os_error(
                    errors.next().expect("unbounded gate retry"),
                ))
            })
            .unwrap_err();
            assert_eq!(flags, expected_flags);
            assert_eq!(stage, expected_stage);
            assert_eq!(error.raw_os_error(), Some(expected_errno));
            assert_eq!(errors.next(), None);
        }
        for prior_errors in [vec![], vec![libc::ENOENT], vec![libc::ENOENT, libc::EEXIST]] {
            let count = prior_errors.len() + 1;
            let mut errors = prior_errors.into_iter();
            let mut calls = 0;
            assert_eq!(
                open_gate_bounded(|_| {
                    calls += 1;
                    errors.next().map_or(Ok(37), |error| {
                        Err(std::io::Error::from_raw_os_error(error))
                    })
                })
                .unwrap(),
                37
            );
            assert_eq!(calls, count);
        }
    }

    #[test]
    fn release_3c1_gate_existing_identity_and_unsafe_files_are_not_replaced() {
        for kind in ["regular", "symlink", "directory", "fifo", "hardlink"] {
            let root = TestStoreRoot::new();
            let data = root.path().join("data");
            fs::create_dir_all(&data).unwrap();
            let path = data.join(".business-write-gate");
            match kind {
                "regular" => fs::write(&path, b"synthetic-existing-gate").unwrap(),
                "symlink" => std::os::unix::fs::symlink("absent-synthetic-target", &path).unwrap(),
                "directory" => fs::create_dir(&path).unwrap(),
                "fifo" => {
                    use std::os::unix::ffi::OsStrExt;
                    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
                    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
                }
                "hardlink" => {
                    let other = data.join("synthetic-hardlink");
                    fs::write(&other, b"synthetic-existing-gate").unwrap();
                    fs::hard_link(other, &path).unwrap();
                }
                _ => unreachable!(),
            }
            let before = fs::symlink_metadata(&path).unwrap();
            let result = acquire_shared_gate(root.path());
            if kind == "regular" {
                drop(result.unwrap());
                assert_eq!(fs::read(&path).unwrap(), b"synthetic-existing-gate");
            } else {
                assert!(result.is_err(), "unsafe gate admitted: {kind}");
            }
            let after = fs::symlink_metadata(&path).unwrap();
            assert_eq!(
                (before.dev(), before.ino(), before.nlink(), before.mode()),
                (after.dev(), after.ino(), after.nlink(), after.mode())
            );
        }
    }

    #[test]
    fn release_3c1_guard_old_owner_cannot_clear_replacement_token() {
        let root = TestStoreRoot::new();
        let old = LocalReleaseGuard::install(root.path(), "op-a").unwrap();
        assert!(LocalReleaseGuard::install(root.path(), "op-b").is_err());
        assert!(check_local_release(root.path()).is_err());
        old.clear().unwrap();
        let new = LocalReleaseGuard::install(root.path(), "op-b").unwrap();
        assert!(old.clear().is_err());
        assert!(check_local_release(root.path()).is_err());
        new.clear().unwrap();
        assert!(check_local_release(root.path()).is_ok());
    }

    #[test]
    fn release_3c1_guard_second_check_blocks_sh_race_without_registration() {
        for kind in ["gui", "mcp"] {
            let root = TestStoreRoot::new();
            let path = root.path().to_path_buf();
            let (runtime, barrier, worker) = BusinessRuntime::start_with_startup_barrier(
                path.clone(),
                kind,
                kind == "gui",
                "before_shared_gate",
                move || StoreBootstrap::open_d2_at_root(&path),
            );
            barrier.entered.wait();
            let ex = acquire_exclusive_gate(root.path()).unwrap();
            let guard = LocalReleaseGuard::install(root.path(), "synthetic-race").unwrap();
            assert_eq!(unsafe { libc::flock(ex.as_raw_fd(), libc::LOCK_UN) }, 0);
            drop(ex);
            barrier.resume.wait();
            assert_eq!(
                worker.join().unwrap().unwrap_err().code,
                ErrorCode::RestoreBusy
            );
            assert_eq!(
                runtime.test_resource_state(),
                (false, false, false, false, 0, false)
            );
            assert_eq!(runtime.state.lock().unwrap().phase, Phase::Drained);
            assert_eq!(
                runtime.test_hooks.lock().unwrap().resource_counts,
                TestResourceCounts {
                    shared_gate_acquires: 1,
                    ..TestResourceCounts::default()
                }
            );
            assert!(acquire_exclusive_gate(root.path()).is_ok());
            guard.clear().unwrap();
            runtime.test_hooks.lock().unwrap().startup_barrier = None;
            drop(runtime.service().unwrap());
            runtime.shutdown().unwrap();
        }
    }

    #[test]
    fn maintenance_status_uses_frozen_cache_and_exit_wins_over_reopen() {
        let (root, runtime, opens) = fixture();
        let generation = runtime.status_generation().unwrap();
        let operation_id = begin_maintenance(root.path());
        assert_eq!(runtime.status_generation().unwrap(), generation);
        wait_for_phase(&runtime, Phase::Drained);
        runtime.shutdown().unwrap();
        finish_maintenance(root.path(), &operation_id);
        assert_eq!(
            runtime.service().err().unwrap().code,
            ErrorCode::RestoreBusy
        );
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        assert_eq!(runtime.state.lock().unwrap().phase, Phase::Closed);
    }

    #[test]
    fn lazy_mcp_registration_opens_business_only_for_the_first_admitted_lease() {
        let root = TestStoreRoot::new();
        let opens = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&opens);
        let opener_root = root.path().to_path_buf();
        let runtime = BusinessRuntime::start_lazy(root.path().to_path_buf(), "mcp", move || {
            observed.fetch_add(1, Ordering::SeqCst);
            StoreBootstrap::open_d2_at_root(&opener_root)
        })
        .unwrap();
        assert_eq!(opens.load(Ordering::SeqCst), 0);
        assert!(runtime
            .state
            .lock()
            .unwrap()
            .cached_store_generation
            .is_none());
        drop(runtime.service().unwrap());
        drop(runtime.service().unwrap());
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        runtime.shutdown().unwrap();
    }

    #[test]
    fn abnormal_drop_does_not_forge_graceful_registry_or_ack_writes() {
        let (root, runtime, _) = fixture();
        stop_watcher(&runtime);
        let operation_id = begin_maintenance(root.path());
        let before: (String, String) = Connection::open(
            root.path().join("protection/protection.sqlite3"),
        )
        .unwrap()
        .query_row(
            "SELECT bp.state,ack.state FROM business_participants bp JOIN maintenance_participant_acks ack ON ack.instance_id=bp.instance_id WHERE ack.operation_id=?1",
            [&operation_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
        assert_eq!(before, ("active".into(), "draining".into()));

        drop(runtime);

        let after: (String, String) = Connection::open(
            root.path().join("protection/protection.sqlite3"),
        )
        .unwrap()
        .query_row(
            "SELECT bp.state,ack.state FROM business_participants bp JOIN maintenance_participant_acks ack ON ack.instance_id=bp.instance_id WHERE ack.operation_id=?1",
            [&operation_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
        assert_eq!(after, before);
    }

    #[test]
    fn watcher_3c0_first_long_failure_reports_at_its_return_point() {
        let (root, runtime, _) = fixture();
        {
            let mut hooks = runtime.test_hooks.lock().unwrap();
            hooks.fail_close_attempts = 1;
            hooks.drain_clock_advance_once = Some(Duration::from_secs(31));
        }
        let operation = begin_maintenance(root.path());
        wait_for_phase(&runtime, Phase::Drained);
        let diagnostic = runtime
            .maintenance_drain_diagnostic()
            .expect("first blocked attempt must report before the third failure");
        assert_eq!(diagnostic.consecutive_failures, 1);
        assert!(diagnostic.stalled_ms >= 30_000);
        assert_eq!(diagnostic.operation_id.as_deref(), Some(operation.as_str()));
        finish_maintenance(root.path(), &operation);
        runtime.shutdown().unwrap();
    }

    #[test]
    fn watcher_3c0_terminal_release_proof_only_closes_original_resources() {
        use crate::data::protection::{
            CreateManualBackupV1Request, PreviewRestoreBackupV1Request, RestoreBackupV1Request,
        };
        for case in [
            "released",
            "pending",
            "mismatch",
            "shutdown",
            "watcher_terminal",
        ] {
            let (root, runtime, opens) = fixture();
            if case == "watcher_terminal" {
                runtime.test_hooks.lock().unwrap().hold_unlock = true;
            } else {
                stop_watcher(&runtime);
            }
            let lease = runtime.service().unwrap();
            let generation = lease.store_generation().unwrap();
            let backup = lease
                .create_manual_backup_v1(&CreateManualBackupV1Request {
                    schema_version: 1,
                    operation_id: Uuid::new_v4().to_string(),
                    store_generation: generation.clone(),
                })
                .unwrap()
                .backup;
            let preview = lease
                .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
                    schema_version: 1,
                    backup_id: backup.backup_id.clone(),
                    artifact_digest: backup.artifact_digest.clone().unwrap(),
                    store_generation: generation.clone(),
                })
                .unwrap();
            let request = RestoreBackupV1Request {
                schema_version: 1,
                operation_id: Uuid::new_v4().to_string(),
                backup_id: backup.backup_id,
                artifact_digest: backup.artifact_digest.unwrap(),
                store_generation: generation,
                preview_token: preview.preview_token,
            };
            let connection =
                Connection::open(root.path().join("protection/protection.sqlite3")).unwrap();
            let pid = std::process::id() as i32;
            connection.execute("INSERT INTO business_participants VALUES('synthetic-unresponsive','mcp',?1,?2,'active','fixture',NULL)", params![pid,process_start_nonce(pid).unwrap()]).unwrap();
            let mut coordinator = lease.detach_restore(&request, "local_ui").unwrap();
            runtime.test_fail_unlock_once();
            assert!(runtime.drain_generation(1, &request.operation_id).is_err());
            let old_fd = runtime
                .state
                .lock()
                .unwrap()
                .gate
                .as_ref()
                .unwrap()
                .as_raw_fd();
            connection.execute("UPDATE maintenance_sessions SET requested_at='2020-01-01T00:00:00.000000Z' WHERE operation_id=?1", [&request.operation_id]).unwrap();
            assert_eq!(
                coordinator.drain().unwrap(),
                crate::data::protection::restore_coordination::DrainProgress::Aborted
            );
            let marker_path = root.path().join("protection").join(format!(
                ".maintenance-release-{}.json",
                request.operation_id
            ));
            if matches!(case, "pending" | "mismatch") {
                let mut marker: serde_json::Value =
                    serde_json::from_slice(&fs::read(&marker_path).unwrap()).unwrap();
                if case == "pending" {
                    marker["state"] = "pending".into();
                } else {
                    marker["payloadDigest"] = "f".repeat(64).into();
                }
                fs::write(&marker_path, serde_json::to_vec(&marker).unwrap()).unwrap();
                let before = fs::read(&marker_path).unwrap();
                assert!(runtime.drain_generation(1, &request.operation_id).is_err());
                assert_eq!(
                    runtime
                        .state
                        .lock()
                        .unwrap()
                        .gate
                        .as_ref()
                        .unwrap()
                        .as_raw_fd(),
                    old_fd
                );
                assert_eq!(runtime.state.lock().unwrap().phase, Phase::Closing);
                assert_eq!(fs::read(&marker_path).unwrap(), before);
                assert!(acquire_exclusive_gate(root.path()).is_err());
            } else if case == "shutdown" {
                runtime.shutdown().unwrap();
                assert_eq!(runtime.state.lock().unwrap().phase, Phase::Closed);
                runtime.drain_generation(1, &request.operation_id).unwrap();
                assert_eq!(opens.load(Ordering::SeqCst), 1);
            } else if case == "watcher_terminal" {
                runtime.test_hooks.lock().unwrap().hold_unlock = false;
                wait_for_phase(&runtime, Phase::Drained);
                assert_eq!(
                    runtime
                        .test_hooks
                        .lock()
                        .unwrap()
                        .resource_counts
                        .watcher_starts,
                    1
                );
                assert_eq!(opens.load(Ordering::SeqCst), 1);
                runtime.shutdown().unwrap();
            } else {
                runtime.drain_generation(1, &request.operation_id).unwrap();
                assert_eq!(runtime.state.lock().unwrap().phase, Phase::Drained);
                assert!(acquire_exclusive_gate(root.path()).is_ok());
                assert_eq!(opens.load(Ordering::SeqCst), 1);
                runtime.shutdown().unwrap();
            }
        }
    }

    #[test]
    fn watcher_3c0_retries_busy_and_lost_commit_without_reopening_or_new_watcher() {
        let (root, runtime, opens) = fixture();
        {
            let mut hooks = runtime.test_hooks.lock().unwrap();
            hooks.fail_close_attempts = 4;
            hooks.lose_close_ack_once = true;
        }
        let operation = begin_maintenance(root.path());
        wait_for_phase(&runtime, Phase::Drained);
        let diagnostic = runtime.maintenance_drain_diagnostic().unwrap();
        assert_eq!(diagnostic.operation_id.as_deref(), Some(operation.as_str()));
        assert_eq!(diagnostic.participation_generation, 1);
        assert!(diagnostic.consecutive_failures >= 3);
        assert_eq!(diagnostic.stage, "close_registry");
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        assert_eq!(
            runtime
                .test_hooks
                .lock()
                .unwrap()
                .resource_counts
                .watcher_starts,
            1
        );
        finish_maintenance(root.path(), &operation);
        drop(runtime.service().unwrap());
        let counts = runtime.test_hooks.lock().unwrap().resource_counts;
        runtime.drain_generation(1, &operation).unwrap();
        assert_eq!(runtime.test_hooks.lock().unwrap().resource_counts, counts);
        assert_eq!(participant_row(root.path()).1, "active");
        runtime.shutdown().unwrap();
    }

    #[test]
    fn watcher_3c0_mixed_missing_or_terminal_unpublished_evidence_retains_old_gate() {
        for case in [
            "ack_only",
            "registry_only",
            "missing_session",
            "terminal_unpublished",
            "recovery_required",
            "tuple",
        ] {
            let (root, runtime, _) = fixture();
            stop_watcher(&runtime);
            let operation = begin_maintenance(root.path());
            let connection =
                Connection::open(root.path().join("protection/protection.sqlite3")).unwrap();
            match case {
                "ack_only" => {
                    connection.execute("UPDATE maintenance_participant_acks SET state='closed',close_ack_at='fixture'", []).unwrap();
                }
                "registry_only" => {
                    connection
                        .execute(
                            "UPDATE business_participants SET state='closed',closed_at='fixture'",
                            [],
                        )
                        .unwrap();
                }
                "missing_session" => {}
                "terminal_unpublished" => {
                    finish_maintenance(root.path(), &operation);
                }
                "recovery_required" => {
                    connection
                        .execute(
                            "UPDATE maintenance_sessions SET state='recovery_required'",
                            [],
                        )
                        .unwrap();
                }
                _ => {
                    connection
                        .execute(
                            "UPDATE maintenance_participant_acks SET process_start_nonce='wrong'",
                            [],
                        )
                        .unwrap();
                }
            }
            let inspected_operation = if case == "missing_session" {
                Uuid::new_v4().to_string()
            } else {
                operation.clone()
            };
            assert!(
                runtime.drain_generation(1, &inspected_operation).is_err(),
                "{case}"
            );
            let state = runtime.state.lock().unwrap();
            assert_eq!(state.phase, Phase::Closing);
            assert!(state.gate.is_some());
            assert!(!state.accepting);
            drop(state);
            assert!(acquire_exclusive_gate(root.path()).is_err());
            // Deliberately leave inconsistent synthetic authority untouched.
            drop(runtime);
        }
    }

    #[test]
    fn watcher_3c0_idle_unlock_failure_retries_same_watcher() {
        let (root, runtime, opens) = fixture();
        runtime.test_hooks.lock().unwrap().fail_unlock_once = true;
        let operation = begin_maintenance(root.path());
        wait_for_phase(&runtime, Phase::Drained);
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        assert_eq!(
            runtime
                .test_hooks
                .lock()
                .unwrap()
                .resource_counts
                .watcher_starts,
            1
        );
        assert_eq!(participant_row(root.path()).1, "closed");
        assert!(acquire_exclusive_gate(root.path()).is_ok());
        finish_maintenance(root.path(), &operation);
        runtime.shutdown().unwrap();
    }

    #[test]
    fn watcher_3c0_committed_close_ack_unobserved_reconciles_without_second_write() {
        let (root, runtime, _) = fixture();
        stop_watcher(&runtime);
        let operation = begin_maintenance(root.path());
        let participant = runtime.state.lock().unwrap().participant.clone().unwrap();
        // The close transaction committed, but its acknowledgement never
        // reached the runtime: local registry_closed is deliberately false.
        close_service(&mut runtime.state.lock().unwrap()).unwrap();
        close_business_participant(root.path(), &participant, Some(&operation)).unwrap();
        let read_times = || {
            Connection::open(root.path().join("protection/protection.sqlite3")).unwrap().query_row(
            "SELECT p.closed_at,a.close_ack_at FROM business_participants p JOIN maintenance_participant_acks a USING(instance_id) WHERE a.operation_id=?1",
            [&operation], |r| Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?))).unwrap()
        };
        let before = read_times();
        runtime.drain_generation(1, &operation).unwrap();
        assert_eq!(runtime.state.lock().unwrap().phase, Phase::Drained);
        assert_eq!(read_times(), before);
        finish_maintenance(root.path(), &operation);
        runtime.shutdown().unwrap();
    }

    #[test]
    fn missing_or_wrong_ack_rolls_back_registry_close_and_retains_gate() {
        let (root, runtime, _) = fixture();
        stop_watcher(&runtime);
        let operation_id = begin_maintenance(root.path());
        set_ack_state(root.path(), &operation_id, "closed");

        let error = runtime
            .drain_generation(1, &operation_id)
            .expect_err("wrong-state ACK must fail closed");
        assert_eq!(error.code, ErrorCode::InvariantViolation);
        assert_eq!(participant_row(root.path()).1, "active");
        let state = runtime.state.lock().unwrap();
        assert_eq!(state.phase, Phase::Closing);
        assert!(state.participant.is_some());
        assert!(state.gate.is_some());
        assert!(!state.registry_closed);
        drop(state);

        set_ack_state(root.path(), &operation_id, "draining");
        runtime.drain_generation(1, &operation_id).unwrap();
        assert_eq!(participant_row(root.path()).1, "closed");
        finish_maintenance(root.path(), &operation_id);
        runtime.shutdown().unwrap();
    }

    #[test]
    fn drain_and_shutdown_have_one_transition_owner_and_never_publish_false_closed() {
        let (root, runtime, _) = fixture();
        stop_watcher(&runtime);
        let operation_id = begin_maintenance(root.path());
        let barrier = Arc::new(TestCloseBarrier {
            entered: std::sync::Barrier::new(2),
            resume: std::sync::Barrier::new(2),
        });
        runtime.test_hooks.lock().unwrap().before_close = Some(Arc::clone(&barrier));

        let drain_runtime = Arc::clone(&runtime);
        let drain_operation = operation_id.clone();
        let drain = thread::spawn(move || drain_runtime.drain_generation(1, &drain_operation));
        barrier.entered.wait();
        // Change the authority after the initial read proof but before the
        // close transaction; its own recheck must still reject mixed state.
        set_ack_state(root.path(), &operation_id, "closed");

        let shutdown_runtime = Arc::clone(&runtime);
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::sync_channel(1);
        let shutdown = thread::spawn(move || {
            let _ = shutdown_tx.send(shutdown_runtime.shutdown());
        });
        assert!(shutdown_rx
            .recv_timeout(Duration::from_millis(100))
            .is_err());
        barrier.resume.wait();
        assert_eq!(
            drain.join().unwrap().unwrap_err().code,
            ErrorCode::InvariantViolation
        );
        assert_eq!(
            shutdown_rx.recv().unwrap().unwrap_err().code,
            ErrorCode::InvariantViolation
        );
        shutdown.join().unwrap();

        let state = runtime.state.lock().unwrap();
        assert_eq!(state.phase, Phase::Closing);
        assert!(state.participant.is_some());
        assert!(state.gate.is_some());
        assert!(!state.registry_closed);
        drop(state);
        assert_eq!(participant_row(root.path()).1, "active");

        runtime.test_hooks.lock().unwrap().before_close = None;
        set_ack_state(root.path(), &operation_id, "draining");
        runtime.shutdown().unwrap();
        finish_maintenance(root.path(), &operation_id);
        assert_eq!(runtime.state.lock().unwrap().phase, Phase::Closed);
    }

    #[test]
    fn unlock_and_join_failures_do_not_publish_closed_and_are_retryable() {
        let (root, runtime, _) = fixture();
        stop_watcher(&runtime);
        let operation_id = begin_maintenance(root.path());
        runtime.test_hooks.lock().unwrap().fail_unlock_once = true;

        let error = runtime
            .drain_generation(1, &operation_id)
            .expect_err("unlock failure must stay fail closed");
        assert_eq!(error.code, ErrorCode::StorageUnavailable);
        let state = runtime.state.lock().unwrap();
        assert_eq!(state.phase, Phase::Closing);
        assert!(state.gate.is_some());
        assert!(state.registry_closed);
        drop(state);
        assert_eq!(participant_row(root.path()).1, "closed");
        runtime.drain_generation(1, &operation_id).unwrap();
        finish_maintenance(root.path(), &operation_id);
        runtime.shutdown().unwrap();

        let (second_root, second_runtime, _) = fixture();
        second_runtime.test_hooks.lock().unwrap().fail_join_once = true;
        let error = second_runtime
            .shutdown()
            .expect_err("join failure must not publish closed");
        assert_eq!(error.code, ErrorCode::WorkerUnavailable);
        assert_eq!(second_runtime.state.lock().unwrap().phase, Phase::Closing);
        assert_eq!(participant_row(second_root.path()).1, "closed");
        second_runtime.shutdown().unwrap();
        assert_eq!(second_runtime.state.lock().unwrap().phase, Phase::Closed);
    }

    #[test]
    fn admitted_inflight_lease_drains_before_participant_and_gate_close() {
        let (root, runtime, _) = fixture();
        let lease = runtime.service().unwrap();
        let operation_id = begin_maintenance(root.path());
        thread::sleep(Duration::from_millis(150));
        assert_eq!(participant_row(root.path()).1, "active");
        drop(lease);
        wait_for_phase(&runtime, Phase::Drained);
        assert_eq!(participant_row(root.path()).1, "closed");
        finish_maintenance(root.path(), &operation_id);
        runtime.shutdown().unwrap();
    }

    #[test]
    fn sqlite_close_busy_never_acknowledges_or_releases_the_shared_gate() {
        let (root, runtime, _) = fixture();
        stop_watcher(&runtime);
        let mut statement = std::ptr::null_mut();
        // A deliberately outstanding native statement makes sqlite3_close
        // return SQLITE_BUSY. It is finalized before retry, on this thread.
        {
            let lease = runtime.service().unwrap();
            assert_eq!(
                unsafe {
                    rusqlite::ffi::sqlite3_prepare_v2(
                        lease.store.connection.handle(),
                        c"SELECT 1".as_ptr(),
                        -1,
                        &mut statement,
                        std::ptr::null_mut(),
                    )
                },
                rusqlite::ffi::SQLITE_OK
            );
        }
        let operation_id = begin_maintenance(root.path());
        let result = runtime.drain_generation(1, &operation_id);
        unsafe {
            rusqlite::ffi::sqlite3_finalize(statement);
        }
        assert!(
            result.is_err(),
            "close=BUSY must not be treated as a closed participant"
        );
        assert_eq!(participant_row(root.path()).1, "active");
        let state = runtime.state.lock().unwrap();
        assert!(state.service.is_some());
        assert!(state.gate.is_some());
        drop(state);
        runtime.drain_generation(1, &operation_id).unwrap();
        assert_eq!(participant_row(root.path()).1, "closed");
        finish_maintenance(root.path(), &operation_id);
        runtime.shutdown().unwrap();
    }

    #[test]
    fn eager_opener_failure_closes_registration_before_returning_error() {
        let root = TestStoreRoot::new();
        let initial = StoreBootstrap::open_d2_at_root(root.path()).unwrap();
        initial.protection_overview_v1().unwrap();
        drop(initial);
        let error = match BusinessRuntime::start(root.path().to_path_buf(), "gui", || {
            Err(WorkbenchError::new(
                ErrorCode::StorageUnavailable,
                "injected eager opener failure",
            ))
        }) {
            Ok(_) => panic!("startup must return the opener failure"),
            Err(error) => error,
        };
        assert_eq!(error.code, ErrorCode::StorageUnavailable);
        assert_eq!(participant_row(root.path()).1, "closed");
    }

    #[test]
    fn graceful_shutdown_discovers_a_concurrent_session_inside_close_transaction() {
        let (root, runtime, _) = fixture();
        stop_watcher(&runtime);
        let operation_id = begin_maintenance(root.path());

        runtime.shutdown().unwrap();

        let facts: (String, String, i64) = Connection::open(
            root.path().join("protection/protection.sqlite3"),
        )
        .unwrap()
        .query_row(
            "SELECT bp.state,ack.state,ack.inflight_count FROM business_participants bp JOIN maintenance_participant_acks ack ON ack.instance_id=bp.instance_id WHERE ack.operation_id=?1",
            [&operation_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
        assert_eq!(facts, ("closed".into(), "closed".into(), 0));
        assert_eq!(runtime.state.lock().unwrap().phase, Phase::Closed);
    }

    #[test]
    fn shutdown_stops_admission_before_a_paused_or_failed_protection_query() {
        let (_root, runtime, _) = fixture();
        let resource_counts_before = runtime.test_hooks.lock().unwrap().resource_counts;
        runtime.test_hooks.lock().unwrap().fail_shutdown_query_once = true;
        let error = runtime
            .shutdown()
            .expect_err("query failure must remain visible");
        assert_eq!(error.code, ErrorCode::StorageUnavailable);
        let state = runtime.state.lock().unwrap();
        assert!(state.shutting_down);
        assert!(!state.accepting);
        assert!(state.participant.is_some());
        assert!(state.gate.is_some());
        assert_eq!(state.inflight, 0);
        drop(state);
        assert_eq!(
            runtime.service().err().unwrap().code,
            ErrorCode::RestoreBusy
        );
        assert_eq!(runtime.state.lock().unwrap().inflight, 0);
        assert_eq!(
            runtime.test_hooks.lock().unwrap().resource_counts,
            resource_counts_before
        );
        runtime.shutdown().unwrap();

        let (_second_root, second, _) = fixture();
        let barrier = Arc::new(TestCloseBarrier {
            entered: std::sync::Barrier::new(2),
            resume: std::sync::Barrier::new(2),
        });
        second.test_hooks.lock().unwrap().before_shutdown_query = Some(Arc::clone(&barrier));
        let shutdown_runtime = Arc::clone(&second);
        let shutdown = thread::spawn(move || shutdown_runtime.shutdown());
        barrier.entered.wait();
        assert_eq!(second.service().err().unwrap().code, ErrorCode::RestoreBusy);
        barrier.resume.wait();
        shutdown.join().unwrap().unwrap();
        assert_eq!(second.state.lock().unwrap().phase, Phase::Closed);
    }

    #[test]
    fn reopen_first_then_exit_never_publishes_accepting_or_leaves_new_resources() {
        let root = TestStoreRoot::new();
        let path = root.path().to_path_buf();
        let block_reopen = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(std::sync::Barrier::new(2));
        let resume = Arc::new(std::sync::Barrier::new(2));
        let opener_path = path.clone();
        let opener_block = Arc::clone(&block_reopen);
        let opener_entered = Arc::clone(&entered);
        let opener_resume = Arc::clone(&resume);
        let runtime = BusinessRuntime::start(path, "gui", move || {
            if opener_block.load(Ordering::SeqCst) == 1 {
                opener_entered.wait();
                opener_resume.wait();
            }
            StoreBootstrap::open_d2_at_root(&opener_path)
        })
        .unwrap();
        let operation_id = begin_maintenance(root.path());
        wait_for_phase(&runtime, Phase::Drained);
        finish_maintenance(root.path(), &operation_id);
        block_reopen.store(1, Ordering::SeqCst);

        let service_runtime = Arc::clone(&runtime);
        let service = thread::spawn(move || service_runtime.service().map(|_| ()));
        entered.wait();
        let shutdown_runtime = Arc::clone(&runtime);
        let shutdown = thread::spawn(move || shutdown_runtime.shutdown());
        resume.wait();
        if let Err(error) = service.join().unwrap() {
            assert_eq!(error.code, ErrorCode::RestoreBusy);
        }
        shutdown.join().unwrap().unwrap();

        let state = runtime.state.lock().unwrap();
        assert_eq!(state.phase, Phase::Closed);
        assert!(!state.accepting);
        assert_eq!(state.inflight, 0);
        assert!(state.service.is_none());
        assert!(state.participant.is_none());
        assert!(state.gate.is_none());
        drop(state);
        assert_eq!(participant_row(root.path()).1, "closed");
        assert!(runtime.watcher.lock().unwrap().is_none());
    }

    #[test]
    fn exit_linearized_after_reopening_publish_adds_zero_new_resources() {
        let (root, runtime, _) = fixture();
        let operation_id = begin_maintenance(root.path());
        wait_for_phase(&runtime, Phase::Drained);
        finish_maintenance(root.path(), &operation_id);
        let barrier = Arc::new(TestCloseBarrier {
            entered: std::sync::Barrier::new(2),
            resume: std::sync::Barrier::new(2),
        });
        let before = {
            let mut hooks = runtime.test_hooks.lock().unwrap();
            hooks.before_reopen_resources = Some(Arc::clone(&barrier));
            hooks.resource_counts
        };

        let service_runtime = Arc::clone(&runtime);
        let service = thread::spawn(move || service_runtime.service().map(|_| ()));
        barrier.entered.wait();
        assert_eq!(runtime.state.lock().unwrap().phase, Phase::Reopening);
        let shutdown_runtime = Arc::clone(&runtime);
        let shutdown = thread::spawn(move || shutdown_runtime.shutdown());
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if runtime.state.lock().unwrap().shutting_down {
                break;
            }
            assert!(Instant::now() < deadline, "exit did not linearize");
            thread::yield_now();
        }
        let at_exit = runtime.test_hooks.lock().unwrap().resource_counts;
        assert_eq!(at_exit, before);
        barrier.resume.wait();

        assert_eq!(
            service.join().unwrap().unwrap_err().code,
            ErrorCode::RestoreBusy
        );
        shutdown.join().unwrap().unwrap();
        let after = runtime.test_hooks.lock().unwrap().resource_counts;
        assert_eq!(after, at_exit, "post-exit resource opens must remain zero");
        let state = runtime.state.lock().unwrap();
        assert_eq!(state.phase, Phase::Closed);
        assert_eq!(state.inflight, 0);
        assert!(state.service.is_none());
        assert!(state.participant.is_none());
        assert!(state.gate.is_none());
        drop(state);
        assert!(runtime.watcher.lock().unwrap().is_none());
    }
}
