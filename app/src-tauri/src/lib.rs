pub mod control;
pub mod data;
pub mod mcp;
mod native_dock_exit;
mod native_menu;
pub mod pairing;
pub mod transport;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Condvar, Mutex,
};
use std::time::Duration;
use tauri::{Emitter, Manager};

type AutomaticBackupCheck = dyn Fn() -> Result<AutomaticBackupCheckOutcome, data::error::WorkbenchError>
    + Send
    + Sync
    + 'static;

enum AutomaticBackupCheckOutcome {
    Ready,
    RetentionPending(Vec<String>),
}

enum ExitShutdownDecision {
    Allow,
    Prevent(String),
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GuiExitRequest {
    listener_token: u64,
    request_revision: u64,
    phase: GuiExitPhase,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum GuiExitPhase {
    Flush,
    Finalize,
}

#[derive(Debug, PartialEq, Eq)]
enum GuiExitApproval {
    Rejected,
    Pending,
    ApplicationExit,
    HideWindow,
}

#[derive(Default)]
struct GuiExitGateState {
    next_listener_token: u64,
    next_request_revision: u64,
    listeners: BTreeMap<String, u64>,
    pending: Option<GuiExitPending>,
    approved_after_draft_flush: bool,
    cancelled_requests: BTreeMap<(u64, u64), Vec<u64>>,
    window_closes: BTreeMap<(u64, u64), WindowCloseState>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum WindowCloseOutcome {
    Hidden,
    HideFailed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct WindowCloseCompletion {
    request: GuiExitRequest,
    outcome: WindowCloseOutcome,
    message: Option<String>,
}

enum WindowCloseState {
    InFlight(GuiExitRequest),
    Completed(WindowCloseCompletion),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GuiExitConfirmation {
    accepted: bool,
    window_close: Option<WindowCloseCompletion>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GuiExitCancellation {
    cancelled: bool,
    request_revisions: Vec<u64>,
    window_close: Option<WindowCloseCompletion>,
}

impl GuiExitGateState {
    fn window_close(&self, request: GuiExitRequest) -> Option<&WindowCloseState> {
        self.window_closes
            .get(&(request.listener_token, request.request_revision))
            .filter(|state| match state {
                WindowCloseState::InFlight(original) => *original == request,
                WindowCloseState::Completed(receipt) => receipt.request == request,
            })
    }

    fn window_close_completion(&self, request: GuiExitRequest) -> Option<WindowCloseCompletion> {
        match self.window_close(request) {
            Some(WindowCloseState::Completed(receipt)) => Some(receipt.clone()),
            _ => None,
        }
    }

    fn cancel_pending(&mut self) -> Vec<u64> {
        let Some(pending) = self.pending.take() else {
            return Vec::new();
        };
        let revisions: Vec<_> = BTreeSet::from([pending.flush_revision, pending.request_revision])
            .into_iter()
            .collect();
        for token in pending.required.values() {
            for revision in &revisions {
                self.cancelled_requests
                    .insert((*token, *revision), revisions.clone());
            }
        }
        revisions
    }
}

#[derive(Clone, Debug)]
struct GuiExitPending {
    flush_revision: u64,
    request_revision: u64,
    required: BTreeMap<String, u64>,
    approved: BTreeSet<String>,
    application_exit: bool,
    phase: GuiExitPhase,
    finalize_announced: bool,
}

#[derive(Default)]
struct GuiExitGate {
    state: Mutex<GuiExitGateState>,
}

impl GuiExitGate {
    fn window_label_for(&self, listener_token: u64) -> Option<String> {
        self.state
            .lock()
            .expect("gui exit gate poisoned")
            .listeners
            .iter()
            .find(|(_, token)| **token == listener_token)
            .map(|(label, _)| label.clone())
    }
    #[cfg(test)]
    fn approve_once(&self, request: GuiExitRequest) -> bool {
        self.approve_request(request) != GuiExitApproval::Rejected
    }

    fn approve_request(&self, request: GuiExitRequest) -> GuiExitApproval {
        let mut state = self.state.lock().expect("gui exit gate poisoned");
        let Some(pending) = state.pending.as_mut() else {
            return GuiExitApproval::Rejected;
        };
        if pending.request_revision != request.request_revision {
            return GuiExitApproval::Rejected;
        }
        if pending.phase != request.phase {
            return GuiExitApproval::Rejected;
        }
        let Some((label, _)) = pending
            .required
            .iter()
            .find(|(_, token)| **token == request.listener_token)
        else {
            return GuiExitApproval::Rejected;
        };
        let label = label.clone();
        if !pending.approved.insert(label) {
            return GuiExitApproval::Rejected;
        }
        if pending.approved.len() < pending.required.len() {
            return GuiExitApproval::Pending;
        }
        if pending.application_exit && pending.phase == GuiExitPhase::Flush {
            state.next_request_revision = state.next_request_revision.saturating_add(1).max(1);
            let next_revision = state.next_request_revision;
            let pending = state.pending.as_mut().expect("pending exit request");
            pending.request_revision = next_revision;
            pending.approved.clear();
            pending.phase = GuiExitPhase::Finalize;
            pending.finalize_announced = false;
            return GuiExitApproval::Pending;
        }
        let application_exit = pending.application_exit;
        state.pending = None;
        state.approved_after_draft_flush = application_exit;
        if application_exit {
            GuiExitApproval::ApplicationExit
        } else {
            // Claim the side effect before releasing the mutex. Other confirms
            // cannot hide again; cancellation cannot claim an in-flight hide ended.
            state.window_closes.insert(
                (request.listener_token, request.request_revision),
                WindowCloseState::InFlight(request),
            );
            GuiExitApproval::HideWindow
        }
    }

    fn confirm_with_hide(
        &self,
        request: GuiExitRequest,
        hide: impl FnOnce() -> Result<(), String>,
    ) -> (GuiExitApproval, GuiExitConfirmation) {
        let approval = self.approve_request(request);
        if approval == GuiExitApproval::HideWindow {
            // Window dispatch may wait on the main thread. Never hold the gate
            // mutex across it; the per-request claim already owns this action.
            let result = hide();
            let completion = WindowCloseCompletion {
                request,
                outcome: if result.is_ok() {
                    WindowCloseOutcome::Hidden
                } else {
                    WindowCloseOutcome::HideFailed
                },
                message: result.err(),
            };
            self.state
                .lock()
                .expect("gui exit gate poisoned")
                .window_closes
                .insert(
                    (request.listener_token, request.request_revision),
                    WindowCloseState::Completed(completion),
                );
        }
        let state = self.state.lock().expect("gui exit gate poisoned");
        let confirmation = GuiExitConfirmation {
            accepted: approval != GuiExitApproval::Rejected
                || state.window_close(request).is_some(),
            window_close: state.window_close_completion(request),
        };
        (approval, confirmation)
    }

    fn register_listener_with_invalidation(&self, window_label: &str) -> (u64, Vec<u64>) {
        let mut state = self.state.lock().expect("gui exit gate poisoned");
        state.next_listener_token = state.next_listener_token.saturating_add(1).max(1);
        let token = state.next_listener_token;
        state.listeners.insert(window_label.to_owned(), token);
        let invalidated = state.pending.as_ref().is_some_and(|pending| {
            pending.application_exit || pending.required.contains_key(window_label)
        });
        let invalidated = if invalidated {
            state.cancel_pending()
        } else {
            Vec::new()
        };
        state.approved_after_draft_flush = false;
        (token, invalidated)
    }

    #[cfg(test)]
    fn register_listener(&self, window_label: &str) -> u64 {
        self.register_listener_with_invalidation(window_label).0
    }

    fn unregister_listener(&self, listener_token: u64) -> bool {
        let mut state = self.state.lock().expect("gui exit gate poisoned");
        let Some(label) = state
            .listeners
            .iter()
            .find(|(_, token)| **token == listener_token)
            .map(|(label, _)| label.clone())
        else {
            return false;
        };
        state.listeners.remove(&label);
        if state
            .pending
            .as_ref()
            .is_some_and(|pending| pending.required.get(&label) == Some(&listener_token))
        {
            state.cancel_pending();
        }
        state.approved_after_draft_flush = false;
        true
    }

    fn cancel_request(&self, request: GuiExitRequest) -> bool {
        let mut state = self.state.lock().expect("gui exit gate poisoned");
        if state
            .cancelled_requests
            .contains_key(&(request.listener_token, request.request_revision))
        {
            return true;
        }
        let Some(pending) = state.pending.as_ref() else {
            return false;
        };
        if (pending.request_revision != request.request_revision
            && pending.flush_revision != request.request_revision)
            || !pending
                .required
                .values()
                .any(|token| *token == request.listener_token)
        {
            return false;
        }
        state.cancel_pending();
        true
    }

    fn cancellation(&self, request: GuiExitRequest) -> GuiExitCancellation {
        self.cancel_request(request);
        let state = self.state.lock().expect("gui exit gate poisoned");
        let revisions = state
            .cancelled_requests
            .get(&(request.listener_token, request.request_revision));
        GuiExitCancellation {
            cancelled: revisions.is_some(),
            request_revisions: revisions.cloned().unwrap_or_default(),
            window_close: state.window_close_completion(request),
        }
    }

    fn begin_request(&self, live_window_labels: &[String]) -> Vec<GuiExitRequest> {
        self.begin_request_with(live_window_labels, false)
    }

    fn begin_dock_request(&self, live_window_labels: &[String]) -> Vec<GuiExitRequest> {
        self.begin_request_with(live_window_labels, true)
    }

    fn begin_request_with(
        &self,
        live_window_labels: &[String],
        require_every_window: bool,
    ) -> Vec<GuiExitRequest> {
        let mut state = self.state.lock().expect("gui exit gate poisoned");
        if state.pending.is_some() {
            return Vec::new();
        }
        let required: BTreeMap<_, _> = state
            .listeners
            .iter()
            .filter(|(label, _)| live_window_labels.contains(label))
            .map(|(label, token)| (label.clone(), *token))
            .collect();
        if required.is_empty()
            || (require_every_window
                && (required.len() != live_window_labels.len() || !required.contains_key("main")))
        {
            return Vec::new();
        }
        state.next_request_revision = state.next_request_revision.saturating_add(1).max(1);
        let request_revision = state.next_request_revision;
        let requests = required
            .values()
            .map(|listener_token| GuiExitRequest {
                listener_token: *listener_token,
                request_revision,
                phase: GuiExitPhase::Flush,
            })
            .collect();
        state.pending = Some(GuiExitPending {
            flush_revision: request_revision,
            request_revision,
            required,
            approved: BTreeSet::new(),
            application_exit: true,
            phase: GuiExitPhase::Flush,
            finalize_announced: false,
        });
        requests
    }

    fn begin_request_for(
        &self,
        listener_token: u64,
        window_exists: bool,
    ) -> Option<GuiExitRequest> {
        self.begin_request_for_with(listener_token, window_exists, || {})
    }

    fn begin_request_for_with(
        &self,
        listener_token: u64,
        window_exists: bool,
        after_token_match: impl FnOnce(),
    ) -> Option<GuiExitRequest> {
        let mut state = self.state.lock().expect("gui exit gate poisoned");
        if !window_exists || state.pending.is_some() {
            return None;
        }
        let (window_label, _) = state
            .listeners
            .iter()
            .find(|(_, token)| **token == listener_token)?;
        let window_label = window_label.clone();
        after_token_match();
        state.next_request_revision = state.next_request_revision.saturating_add(1).max(1);
        let request = GuiExitRequest {
            listener_token,
            request_revision: state.next_request_revision,
            phase: GuiExitPhase::Flush,
        };
        state.pending = Some(GuiExitPending {
            flush_revision: request.request_revision,
            request_revision: request.request_revision,
            required: BTreeMap::from([(window_label.clone(), listener_token)]),
            approved: BTreeSet::new(),
            application_exit: window_label == "main",
            phase: GuiExitPhase::Flush,
            finalize_announced: false,
        });
        Some(request)
    }

    fn is_request_pending(&self) -> bool {
        self.state
            .lock()
            .expect("gui exit gate poisoned")
            .pending
            .is_some()
    }

    fn take_approval(&self) -> bool {
        let mut state = self.state.lock().expect("gui exit gate poisoned");
        std::mem::take(&mut state.approved_after_draft_flush)
    }

    #[cfg(test)]
    fn approval_ready(&self) -> bool {
        self.state
            .lock()
            .expect("gui exit gate poisoned")
            .approved_after_draft_flush
    }

    fn take_finalize_requests(&self) -> Vec<GuiExitRequest> {
        let mut state = self.state.lock().expect("gui exit gate poisoned");
        let Some(pending) = state.pending.as_mut() else {
            return Vec::new();
        };
        if pending.phase != GuiExitPhase::Finalize || pending.finalize_announced {
            return Vec::new();
        }
        pending.finalize_announced = true;
        pending
            .required
            .values()
            .map(|listener_token| GuiExitRequest {
                listener_token: *listener_token,
                request_revision: pending.request_revision,
                phase: GuiExitPhase::Finalize,
            })
            .collect()
    }
}

fn decide_exit_shutdown(
    shutdown: impl FnOnce() -> Result<(), transport::CommandError>,
) -> ExitShutdownDecision {
    match shutdown() {
        Ok(()) => ExitShutdownDecision::Allow,
        Err(error) => ExitShutdownDecision::Prevent(format!(
            "工作台未能安全关闭（{}）：业务写入已停止，请保留窗口并重试退出。",
            error.code
        )),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GuiBootstrapState {
    Pending,
    InFlight,
    Done,
}

#[derive(Clone)]
struct GuiBusinessBootstrap {
    state: Arc<Mutex<GuiBootstrapState>>,
    #[cfg(test)]
    tail_barrier: Arc<Mutex<Option<Arc<GuiBootstrapTestBarrier>>>>,
}

#[cfg(test)]
struct GuiBootstrapTestBarrier {
    entered: std::sync::Barrier,
    resume: std::sync::Barrier,
}

impl GuiBusinessBootstrap {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(GuiBootstrapState::Pending)),
            #[cfg(test)]
            tail_barrier: Arc::new(Mutex::new(None)),
        }
    }

    fn is_done(&self) -> bool {
        self.state
            .lock()
            .map(|state| *state == GuiBootstrapState::Done)
            .unwrap_or(false)
    }

    fn attempt(
        &self,
        runtime: &Arc<data::runtime::BusinessRuntime>,
        restore_shortcut: &dyn Fn(&data::domain::D2Service) -> Result<(), String>,
        trigger_startup_scheduler: &dyn Fn(),
    ) -> Result<bool, String> {
        {
            let mut state = self.state.lock().map_err(|_| "worker_unavailable")?;
            match *state {
                GuiBootstrapState::Done | GuiBootstrapState::InFlight => return Ok(false),
                GuiBootstrapState::Pending => *state = GuiBootstrapState::InFlight,
            }
        }
        let result = (|| {
            let service = runtime
                .service()
                .map_err(|error| error.code.as_str().to_owned())?;
            restore_shortcut(&service)?;
            self.wait_at_test_tail_barrier();
            trigger_startup_scheduler();
            let mut state = self.state.lock().map_err(|_| "worker_unavailable")?;
            *state = GuiBootstrapState::Done;
            drop(state);
            drop(service);
            Ok(())
        })();
        if result.is_err() {
            let mut state = self.state.lock().map_err(|_| "worker_unavailable")?;
            *state = GuiBootstrapState::Pending;
        }
        result.map(|_| true)
    }

    #[cfg(test)]
    fn install_tail_barrier(&self) -> Arc<GuiBootstrapTestBarrier> {
        let barrier = Arc::new(GuiBootstrapTestBarrier {
            entered: std::sync::Barrier::new(2),
            resume: std::sync::Barrier::new(2),
        });
        *self.tail_barrier.lock().unwrap() = Some(Arc::clone(&barrier));
        barrier
    }

    #[cfg(test)]
    fn wait_at_test_tail_barrier(&self) {
        let barrier = self.tail_barrier.lock().unwrap().clone();
        if let Some(barrier) = barrier {
            barrier.entered.wait();
            barrier.resume.wait();
        }
    }

    #[cfg(not(test))]
    fn wait_at_test_tail_barrier(&self) {}
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct GuiBootstrapFeedbackSnapshot {
    error: Option<String>,
    revision: u64,
}

enum GuiBootstrapWorkerOwner {
    Vacant,
    Running(std::thread::JoinHandle<()>),
    Joining,
    Joined,
    TerminatedWithError(transport::CommandError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuiShutdownPhase {
    Entered,
    AdmissionStopAttempt,
    AdmissionStopped,
    Linearized,
    JoinComplete,
}

#[cfg(test)]
struct GuiShutdownTestProbe {
    events: std::sync::mpsc::SyncSender<GuiShutdownPhase>,
    acknowledgements: Mutex<std::sync::mpsc::Receiver<()>>,
}

#[cfg(test)]
struct GuiShutdownTestHarness {
    events: std::sync::mpsc::Receiver<GuiShutdownPhase>,
    acknowledgements: std::sync::mpsc::SyncSender<()>,
}

#[cfg(test)]
impl GuiShutdownTestHarness {
    fn next(&self) -> GuiShutdownPhase {
        self.events.recv_timeout(Duration::from_secs(3)).unwrap()
    }

    fn acknowledge(&self) {
        self.acknowledgements.send(()).unwrap();
    }
}

struct GuiBootstrapLifecycleInner {
    stop: AtomicBool,
    worker: Mutex<GuiBootstrapWorkerOwner>,
    worker_changed: Condvar,
    feedback: Mutex<GuiBootstrapFeedbackSnapshot>,
    #[cfg(test)]
    fail_before_join_once: AtomicBool,
    #[cfg(test)]
    shutdown_probe: Mutex<Option<Arc<GuiShutdownTestProbe>>>,
}

#[derive(Clone)]
struct GuiBootstrapLifecycle {
    inner: Arc<GuiBootstrapLifecycleInner>,
}

impl GuiBootstrapLifecycle {
    fn new() -> Self {
        Self {
            inner: Arc::new(GuiBootstrapLifecycleInner {
                stop: AtomicBool::new(false),
                worker: Mutex::new(GuiBootstrapWorkerOwner::Vacant),
                worker_changed: Condvar::new(),
                feedback: Mutex::new(GuiBootstrapFeedbackSnapshot {
                    error: None,
                    revision: 0,
                }),
                #[cfg(test)]
                fail_before_join_once: AtomicBool::new(false),
                #[cfg(test)]
                shutdown_probe: Mutex::new(None),
            }),
        }
    }

    fn should_stop(&self) -> bool {
        self.inner.stop.load(Ordering::Acquire)
    }

    fn set_worker(&self, worker: std::thread::JoinHandle<()>) {
        let mut slot = self
            .inner
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(
            matches!(*slot, GuiBootstrapWorkerOwner::Vacant),
            "GUI bootstrap worker already has an owner"
        );
        *slot = GuiBootstrapWorkerOwner::Running(worker);
    }

    fn set_error(&self, error: Option<String>) -> Option<GuiBootstrapFeedbackSnapshot> {
        let mut feedback = self.inner.feedback.lock().ok()?;
        if feedback.error == error {
            return None;
        }
        feedback.error = error;
        feedback.revision = feedback.revision.saturating_add(1);
        Some(feedback.clone())
    }

    fn snapshot(&self) -> GuiBootstrapFeedbackSnapshot {
        self.inner
            .feedback
            .lock()
            .map(|snapshot| snapshot.clone())
            .unwrap_or(GuiBootstrapFeedbackSnapshot {
                error: Some("worker_unavailable".into()),
                revision: u64::MAX,
            })
    }

    fn stop_and_join(&self) -> Result<(), transport::CommandError> {
        self.inner.stop.store(true, Ordering::Release);
        let worker = loop {
            let mut owner = self
                .inner
                .worker
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &*owner {
                GuiBootstrapWorkerOwner::Vacant | GuiBootstrapWorkerOwner::Joined => return Ok(()),
                GuiBootstrapWorkerOwner::TerminatedWithError(error) => {
                    // The JoinHandle was consumed only because the thread is known to
                    // be terminated. Preserve its terminal diagnostic while a later
                    // ExitRequested safely acknowledges that no live owner remains.
                    let _terminal_diagnostic = &error.code;
                    return Ok(());
                }
                GuiBootstrapWorkerOwner::Joining => {
                    drop(
                        self.inner
                            .worker_changed
                            .wait(owner)
                            .unwrap_or_else(|poisoned| poisoned.into_inner()),
                    );
                }
                GuiBootstrapWorkerOwner::Running(_) => {
                    #[cfg(test)]
                    if self
                        .inner
                        .fail_before_join_once
                        .swap(false, Ordering::AcqRel)
                    {
                        return Err(transport::CommandError {
                            code: "worker_join_deferred".into(),
                            detail: "injected failure before consuming GUI bootstrap worker".into(),
                        });
                    }
                    let GuiBootstrapWorkerOwner::Running(worker) =
                        std::mem::replace(&mut *owner, GuiBootstrapWorkerOwner::Joining)
                    else {
                        unreachable!();
                    };
                    break worker;
                }
            }
        };
        let result = worker.join().map_err(|_| transport::CommandError {
            code: "worker_unavailable".into(),
            detail: "GUI bootstrap worker terminated with panic while joining".into(),
        });
        let mut owner = self
            .inner
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &result {
            Ok(()) => *owner = GuiBootstrapWorkerOwner::Joined,
            Err(error) => {
                *owner = GuiBootstrapWorkerOwner::TerminatedWithError(error.clone());
            }
        }
        self.inner.worker_changed.notify_all();
        result
    }

    #[cfg(test)]
    fn has_worker(&self) -> bool {
        let owner = self
            .inner
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        matches!(
            *owner,
            GuiBootstrapWorkerOwner::Running(_) | GuiBootstrapWorkerOwner::Joining
        )
    }

    #[cfg(test)]
    fn terminal_join_error(&self) -> Option<transport::CommandError> {
        let owner = self
            .inner
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*owner {
            GuiBootstrapWorkerOwner::TerminatedWithError(error) => Some(error.clone()),
            _ => None,
        }
    }

    #[cfg(test)]
    fn fail_before_join_once(&self) {
        self.inner
            .fail_before_join_once
            .store(true, Ordering::Release);
    }

    #[cfg(test)]
    fn install_shutdown_probe(&self) -> GuiShutdownTestHarness {
        let (event_tx, event_rx) = std::sync::mpsc::sync_channel(0);
        let (ack_tx, ack_rx) = std::sync::mpsc::sync_channel(0);
        *self.inner.shutdown_probe.lock().unwrap() = Some(Arc::new(GuiShutdownTestProbe {
            events: event_tx,
            acknowledgements: Mutex::new(ack_rx),
        }));
        GuiShutdownTestHarness {
            events: event_rx,
            acknowledgements: ack_tx,
        }
    }

    #[cfg(test)]
    fn observe_shutdown(&self, phase: GuiShutdownPhase) {
        let probe = self.inner.shutdown_probe.lock().unwrap().clone();
        if let Some(probe) = probe {
            probe.events.send(phase).unwrap();
            probe.acknowledgements.lock().unwrap().recv().unwrap();
        }
    }

    #[cfg(not(test))]
    fn observe_shutdown(&self, _phase: GuiShutdownPhase) {}
}

fn spawn_gui_business_bootstrap_worker(
    runtime: Arc<data::runtime::BusinessRuntime>,
    bootstrap: GuiBusinessBootstrap,
    lifecycle: GuiBootstrapLifecycle,
    restore_shortcut: Arc<
        dyn Fn(&data::domain::D2Service) -> Result<(), String> + Send + Sync + 'static,
    >,
    trigger_startup_scheduler: Arc<dyn Fn() + Send + Sync + 'static>,
    publish_feedback: Arc<dyn Fn(GuiBootstrapFeedbackSnapshot) + Send + Sync + 'static>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || loop {
        if lifecycle.should_stop() {
            return;
        }
        match bootstrap.attempt(
            &runtime,
            restore_shortcut.as_ref(),
            trigger_startup_scheduler.as_ref(),
        ) {
            Ok(true) => {
                if let Some(snapshot) = lifecycle.set_error(None) {
                    publish_feedback(snapshot);
                }
                return;
            }
            Ok(false) if bootstrap.is_done() => return,
            Ok(false) => {}
            Err(code) if code != data::error::ErrorCode::RestoreBusy.as_str() => {
                if let Some(snapshot) = lifecycle.set_error(Some(code)) {
                    publish_feedback(snapshot);
                }
            }
            Err(_) => {}
        }
        if lifecycle.should_stop() || runtime.is_shutting_down() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    })
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct AutomaticBackupSchedulerStatus {
    state: String,
    last_trigger: Option<String>,
    last_error_code: Option<String>,
    attempts: u64,
    completions: u64,
    diagnostic_persisted: bool,
}

#[derive(Clone)]
struct AutomaticBackupScheduler {
    check: Arc<AutomaticBackupCheck>,
    checking: Arc<AtomicBool>,
    status: Arc<Mutex<AutomaticBackupSchedulerStatus>>,
}

impl AutomaticBackupScheduler {
    fn production(runtime: Arc<data::runtime::BusinessRuntime>) -> Self {
        Self::with_outcome_check(move || {
            let service = runtime.service()?;
            let result = service.run_automatic_backup_if_due_v1()?;
            Ok(match result {
                Some(result) if !result.retention_cleanup_pending.is_empty() => {
                    AutomaticBackupCheckOutcome::RetentionPending(result.retention_cleanup_pending)
                }
                _ => AutomaticBackupCheckOutcome::Ready,
            })
        })
    }

    #[cfg(test)]
    fn with_check(
        check: impl Fn() -> Result<(), data::error::WorkbenchError> + Send + Sync + 'static,
    ) -> Self {
        Self::with_outcome_check(move || check().map(|()| AutomaticBackupCheckOutcome::Ready))
    }

    fn with_outcome_check(
        check: impl Fn() -> Result<AutomaticBackupCheckOutcome, data::error::WorkbenchError>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            check: Arc::new(check),
            checking: Arc::new(AtomicBool::new(false)),
            status: Arc::new(Mutex::new(AutomaticBackupSchedulerStatus {
                state: "ready".into(),
                last_trigger: None,
                last_error_code: None,
                attempts: 0,
                completions: 0,
                diagnostic_persisted: false,
            })),
        }
    }

    fn request_due_check(&self, trigger: &'static str) -> bool {
        if self.checking.swap(true, Ordering::AcqRel) {
            return false;
        }
        if let Ok(mut status) = self.status.lock() {
            status.state = "checking".into();
            status.last_trigger = Some(trigger.into());
            status.attempts += 1;
        }
        let scheduler = self.clone();
        std::thread::spawn(move || {
            let outcome = (scheduler.check)();
            if let Ok(mut status) = scheduler.status.lock() {
                status.completions += 1;
                match outcome {
                    Ok(AutomaticBackupCheckOutcome::Ready) => {
                        status.state = "ready".into();
                        status.last_error_code = None;
                    }
                    Ok(AutomaticBackupCheckOutcome::RetentionPending(ids)) => {
                        // Opaque maintenance association IDs are not a count of
                        // files to delete, nor a failed backup receipt.
                        debug_assert!(!ids.is_empty());
                        status.state = "degraded".into();
                        status.last_error_code = Some("retention_cleanup_pending".into());
                    }
                    Err(error) => {
                        status.state = "degraded".into();
                        status.last_error_code = Some(error.code.as_str().into());
                    }
                }
            }
            scheduler.checking.store(false, Ordering::Release);
        });
        true
    }

    fn trigger_startup(&self) -> bool {
        self.request_due_check("startup")
    }

    fn trigger_foreground(&self) -> bool {
        self.request_due_check("foreground")
    }

    fn trigger_periodic(&self) -> bool {
        self.request_due_check("periodic")
    }

    fn status(&self) -> AutomaticBackupSchedulerStatus {
        self.status
            .lock()
            .map(|value| value.clone())
            .unwrap_or(AutomaticBackupSchedulerStatus {
                state: "degraded".into(),
                last_trigger: None,
                last_error_code: Some("worker_unavailable".into()),
                attempts: 0,
                completions: 0,
                diagnostic_persisted: false,
            })
    }

    fn start_continuous_checks(&self) {
        let scheduler = self.clone();
        std::thread::spawn(move || loop {
            scheduler.trigger_periodic();
            // Polling is deliberately shorter than a day and each check re-reads the
            // actual local calendar. Sleep/wake, timezone changes, and clock rollback
            // therefore never depend on a fixed 24-hour deadline.
            std::thread::sleep(Duration::from_secs(60));
        });
    }
}

#[tauri::command]
fn automatic_backup_scheduler_status(
    state: tauri::State<'_, AutomaticBackupScheduler>,
) -> AutomaticBackupSchedulerStatus {
    state.status()
}

#[tauri::command]
fn gui_business_bootstrap_status(
    state: tauri::State<'_, GuiBootstrapLifecycle>,
) -> GuiBootstrapFeedbackSnapshot {
    state.snapshot()
}

#[cfg(any(test, target_os = "macos"))]
fn dispatch_dock_exit_with(
    gate: &GuiExitGate,
    live_windows: &[String],
    mut deliver: impl FnMut(&str, GuiExitRequest) -> Result<(), String>,
) -> Result<(), (String, Vec<u64>)> {
    let requests = gate.begin_dock_request(live_windows);
    if requests.is_empty() {
        return Err(("退出保护尚未就绪或已有退出请求".into(), Vec::new()));
    }
    for request in requests {
        let Some(label) = gate.window_label_for(request.listener_token) else {
            let cancelled = gate.cancellation(request);
            return Err(("退出窗口监听已变化".into(), cancelled.request_revisions));
        };
        if let Err(detail) = deliver(&label, request) {
            let cancelled = gate.cancellation(request);
            return Err((detail, cancelled.request_revisions));
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn dispatch_dock_exit(app: &tauri::AppHandle) -> std::io::Result<()> {
    let gate = app.state::<GuiExitGate>();
    let live_windows: Vec<String> = app.webview_windows().keys().cloned().collect();
    match dispatch_dock_exit_with(&gate, &live_windows, |label, request| {
        app.emit_to(label, "gui-exit-draft-flush-requested", request)
            .map_err(|error| error.to_string())
    }) {
        Ok(()) => Ok(()),
        Err((detail, revisions)) => {
            if !revisions.is_empty() {
                let _ = app.emit("gui-exit-draft-flush-invalidated", revisions);
            }
            Err(std::io::Error::other(detail))
        }
    }
}

#[tauri::command]
fn confirm_gui_exit_after_draft_flush(
    app: tauri::AppHandle,
    gate: tauri::State<'_, GuiExitGate>,
    listener_token: u64,
    request_revision: u64,
    phase: GuiExitPhase,
) -> GuiExitConfirmation {
    let window_label = gate.window_label_for(listener_token);
    let request = GuiExitRequest {
        listener_token,
        request_revision,
        phase,
    };
    let (approval, confirmation) = gate.confirm_with_hide(request, || {
        let window = window_label
            .and_then(|label| app.get_webview_window(&label))
            .ok_or_else(|| "窗口已不可用".to_owned())?;
        window.hide().map_err(|error| error.to_string())
    });
    for request in gate.take_finalize_requests() {
        if app.emit("gui-exit-draft-flush-requested", request).is_err() {
            gate.cancel_request(request);
            return GuiExitConfirmation {
                accepted: false,
                window_close: None,
            };
        }
    }
    if approval == GuiExitApproval::ApplicationExit {
        app.exit(0);
    }
    confirmation
}

#[tauri::command]
fn register_gui_exit_draft_flush_listener(
    app: tauri::AppHandle,
    gate: tauri::State<'_, GuiExitGate>,
    window_label: String,
) -> u64 {
    let (token, invalidated) = gate.register_listener_with_invalidation(&window_label);
    if !invalidated.is_empty() {
        let _ = app.emit("gui-exit-draft-flush-invalidated", invalidated);
    }
    token
}

#[tauri::command]
fn unregister_gui_exit_draft_flush_listener(
    gate: tauri::State<'_, GuiExitGate>,
    listener_token: u64,
) -> bool {
    gate.unregister_listener(listener_token)
}

#[tauri::command]
fn begin_gui_exit_draft_flush_request(
    app: tauri::AppHandle,
    gate: tauri::State<'_, GuiExitGate>,
    listener_token: u64,
) -> Option<GuiExitRequest> {
    let window_label = gate.window_label_for(listener_token)?;
    if window_label != "main" {
        return gate.begin_request_for(
            listener_token,
            app.get_webview_window(&window_label).is_some(),
        );
    }
    let live_windows: Vec<String> = app.webview_windows().keys().cloned().collect();
    let requests = gate.begin_request(&live_windows);
    let own = requests
        .iter()
        .copied()
        .find(|request| request.listener_token == listener_token);
    for request in requests
        .into_iter()
        .filter(|request| request.listener_token != listener_token)
    {
        let Some(label) = gate.window_label_for(request.listener_token) else {
            gate.cancel_request(request);
            return None;
        };
        if app
            .emit_to(label, "gui-exit-draft-flush-requested", request)
            .is_err()
        {
            gate.cancel_request(request);
            return None;
        }
    }
    own
}

#[tauri::command]
fn cancel_gui_exit_draft_flush(
    app: tauri::AppHandle,
    gate: tauri::State<'_, GuiExitGate>,
    listener_token: u64,
    request_revision: u64,
    phase: GuiExitPhase,
) -> GuiExitCancellation {
    let cancellation = gate.cancellation(GuiExitRequest {
        listener_token,
        request_revision,
        phase,
    });
    if cancellation.cancelled {
        let _ = app.emit(
            "gui-exit-draft-flush-invalidated",
            &cancellation.request_revisions,
        );
    }
    cancellation
}

fn shutdown_gui_lifecycle(
    app_state: &transport::AppState,
    bootstrap: &GuiBootstrapLifecycle,
) -> Result<(), transport::CommandError> {
    bootstrap.observe_shutdown(GuiShutdownPhase::Entered);
    let runtime_result = app_state.shutdown_observed(
        || bootstrap.observe_shutdown(GuiShutdownPhase::AdmissionStopAttempt),
        || bootstrap.observe_shutdown(GuiShutdownPhase::AdmissionStopped),
    );
    if runtime_result.is_ok() {
        bootstrap.observe_shutdown(GuiShutdownPhase::Linearized);
    }
    let worker_result = bootstrap.stop_and_join();
    if worker_result.is_ok() {
        bootstrap.observe_shutdown(GuiShutdownPhase::JoinComplete);
    }
    match (runtime_result, worker_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
        (Err(runtime), Err(worker)) => Err(transport::CommandError {
            code: runtime.code,
            detail: format!(
                "{}; bootstrap worker join failed: {}",
                runtime.detail, worker.detail
            ),
        }),
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(not(feature = "mcp-test-support"))]
    if std::env::args().nth(1).as_deref() == Some("--automatic-backup-test-root") {
        eprintln!("JISI_AUTOMATIC_BACKUP_TEST_ERROR=test_support_unavailable");
        std::process::exit(2);
    }
    #[cfg(feature = "mcp-test-support")]
    if std::env::args().nth(1).as_deref() == Some("--automatic-backup-test-root") {
        let args: Vec<String> = std::env::args().collect();
        let outcome = (|| {
            let root = std::path::Path::new(args.get(2).ok_or("missing_root".to_owned())?);
            let date = args.get(3).ok_or("missing_date".to_owned())?.clone();
            let iso_week = args.get(4).ok_or("missing_iso_week".to_owned())?.clone();
            let offset = args
                .get(5)
                .ok_or("missing_offset".to_owned())?
                .parse::<i32>()
                .map_err(|_| "invalid_offset".to_owned())?;
            let service = data::store::StoreBootstrap::open_for_mcp_test(root)
                .map_err(|error| error.code.as_str().to_owned())?;
            let result = service
                .run_automatic_backup_for_test_clock(date, iso_week, offset)
                .map_err(|error| error.code.as_str().to_owned())?;
            Ok::<_, String>(if result.is_some() {
                "published"
            } else {
                "noop"
            })
        })();
        match outcome {
            Ok(value) => println!("JISI_AUTOMATIC_BACKUP_TEST_OUTCOME={value}"),
            Err(code) => {
                eprintln!("JISI_AUTOMATIC_BACKUP_TEST_ERROR={code}");
                std::process::exit(2);
            }
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--mcp-stdio") {
        if let Err(code) = run_mcp_mode() {
            eprintln!("JISI_MCP_ERROR={code}");
        }
        return;
    }
    let application = native_menu::configure(tauri::Builder::default())
        .manage(GuiExitGate::default())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .setup(|app| {
            let dock_handle = app.handle().clone();
            native_dock_exit::install(app.handle(), move || dispatch_dock_exit(&dock_handle))?;
            let root = data::store::StoreBootstrap::production_root(app.handle())?;
            let opener_root = root.clone();
            let runtime = data::runtime::BusinessRuntime::start(root, "gui", move || {
                data::store::StoreBootstrap::open_d2_at_root(&opener_root)
            })?;
            let control = control::ControlStore::open_production(app.handle())?;
            let scheduler = AutomaticBackupScheduler::production(Arc::clone(&runtime));
            let bootstrap = GuiBusinessBootstrap::new();
            let bootstrap_lifecycle = GuiBootstrapLifecycle::new();
            let shortcut_handle = app.handle().clone();
            let restore_shortcut = Arc::new(move |service: &data::domain::D2Service| {
                transport::restore_shortcut_registration(&shortcut_handle, service)
                    .map_err(|error| error.code)
            });
            let startup_scheduler = scheduler.clone();
            let trigger_startup = Arc::new(move || {
                startup_scheduler.trigger_startup();
            });
            let feedback_handle = app.handle().clone();
            let publish_feedback = Arc::new(move |snapshot: GuiBootstrapFeedbackSnapshot| {
                if let Some(code) = snapshot.error.as_deref() {
                    eprintln!("business runtime bootstrap failed: {code}");
                }
                let _ = feedback_handle.emit("business-runtime-bootstrap-feedback", snapshot);
            });
            if let Err(code) = bootstrap.attempt(
                &runtime,
                restore_shortcut.as_ref(),
                trigger_startup.as_ref(),
            ) {
                if code != data::error::ErrorCode::RestoreBusy.as_str() {
                    if let Some(snapshot) = bootstrap_lifecycle.set_error(Some(code)) {
                        publish_feedback(snapshot);
                    }
                }
            }
            if !bootstrap.is_done() {
                let worker = spawn_gui_business_bootstrap_worker(
                    Arc::clone(&runtime),
                    bootstrap,
                    bootstrap_lifecycle.clone(),
                    restore_shortcut,
                    trigger_startup,
                    publish_feedback.clone(),
                );
                bootstrap_lifecycle.set_worker(worker);
            }
            app.manage(transport::AppState::from_runtime(runtime));
            app.manage(scheduler.clone());
            app.manage(transport::ControlState::new(control));
            app.manage(bootstrap_lifecycle);
            scheduler.start_continuous_checks();
            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::Focused(true)) {
                window
                    .app_handle()
                    .state::<AutomaticBackupScheduler>()
                    .trigger_foreground();
            }
        })
        .invoke_handler(tauri::generate_handler![
            automatic_backup_scheduler_status,
            gui_business_bootstrap_status,
            confirm_gui_exit_after_draft_flush,
            register_gui_exit_draft_flush_listener,
            unregister_gui_exit_draft_flush_listener,
            begin_gui_exit_draft_flush_request,
            cancel_gui_exit_draft_flush,
            transport::bootstrap_workbench,
            transport::bootstrap_workbench_v2,
            transport::query_home_tasks,
            transport::query_home_tasks_v2,
            transport::get_management_snapshot,
            transport::create_project,
            transport::rename_project,
            transport::reorder_projects,
            transport::archive_project,
            transport::restore_project,
            transport::retire_project,
            transport::create_category,
            transport::rename_category,
            transport::reorder_categories,
            transport::merge_category,
            transport::retire_category,
            transport::create_task,
            transport::create_task_v2,
            transport::update_task,
            transport::update_task_v2,
            transport::get_task_write_snapshot_v2,
            transport::reconcile_task_field_operation_v2,
            transport::reconcile_reference_create_operation_v1,
            transport::complete_task,
            transport::archive_task,
            transport::query_tasks_by_lifecycle_v2,
            transport::restore_task_v2,
            transport::reconcile_task_restore_operation_v2,
            transport::get_task_detail,
            transport::save_detail_draft,
            transport::discard_detail_draft,
            transport::rebase_detail_draft,
            transport::save_task_detail,
            transport::reconcile_task_detail,
            transport::list_knowledge_cards,
            transport::get_knowledge_card,
            transport::save_knowledge_draft,
            transport::discard_knowledge_draft,
            transport::rebase_knowledge_draft,
            transport::save_knowledge_card,
            transport::reconcile_knowledge_card,
            transport::archive_knowledge_card,
            transport::restore_knowledge_card,
            transport::agent_control_snapshot,
            transport::create_agent_credential,
            transport::revoke_agent_credential,
            transport::list_agent_pairing_requests,
            transport::approve_agent_pairing,
            transport::reject_agent_pairing,
            transport::agent_connection_info,
            transport::set_agent_control_lock,
            transport::get_capture_draft,
            transport::get_capture_pending_v1,
            transport::save_capture_draft,
            transport::discard_capture_draft,
            transport::commit_capture,
            transport::upload_idea_image_v1,
            transport::read_idea_image_v1,
            transport::read_image_asset_v1,
            transport::get_business_operation,
            transport::acquire_capture_slot,
            transport::renew_capture_slot,
            transport::release_capture_slot,
            transport::list_ideas,
            transport::list_trashed_ideas,
            transport::get_idea,
            transport::create_idea,
            transport::create_idea_with_image_v1,
            transport::update_idea,
            transport::set_idea_image_v1,
            transport::set_idea_status,
            transport::restore_idea,
            transport::move_idea_to_trash,
            transport::restore_idea_from_trash,
            transport::convert_idea,
            transport::get_capture_shortcut_state,
            transport::update_capture_shortcut,
            transport::open_capture_window,
            transport::list_trash_v1,
            transport::preview_project_trash_v1,
            transport::move_to_trash_v1,
            transport::restore_from_trash_v1,
            transport::create_portable_export_v1,
            transport::get_portable_export_v1,
            transport::read_portable_export_file_v1,
            transport::save_portable_export_copy_v1,
            transport::protection_overview_v1,
            transport::get_protection_operation_v1,
            transport::list_backups_v1,
            transport::get_backup_v1,
            transport::create_manual_backup_v1,
            transport::verify_backup_v1,
            transport::update_backup_policy_v1,
            transport::preview_restore_backup_v1,
            transport::restore_backup_v1,
            transport::delete_backup_v1,
        ])
        .build(app_context())
        .expect("error while building the workbench");
    application.run(|app, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event {
            let gate = app.state::<GuiExitGate>();
            if gate.take_approval() {
                // The frontend persisted the latest editor revision; continue into
                // the existing S1 shutdown sequence below.
            } else {
                let live_windows: Vec<String> = app.webview_windows().keys().cloned().collect();
                let requests = gate.begin_request(&live_windows);
                if !requests.is_empty() {
                    api.prevent_exit();
                    for request in requests {
                        if app.emit("gui-exit-draft-flush-requested", request).is_err() {
                            gate.cancel_request(request);
                            break;
                        }
                    }
                    return;
                } else if gate.is_request_pending() {
                    api.prevent_exit();
                    return;
                }
            }
            match decide_exit_shutdown(|| {
                shutdown_gui_lifecycle(
                    &app.state::<transport::AppState>(),
                    &app.state::<GuiBootstrapLifecycle>(),
                )
            }) {
                ExitShutdownDecision::Allow => {}
                ExitShutdownDecision::Prevent(message) => {
                    api.prevent_exit();
                    eprintln!("business runtime shutdown failed: {message}");
                    let _ = app.emit("business-runtime-shutdown-failed", message);
                }
            }
        }
    });
}

fn run_mcp_mode() -> Result<(), String> {
    #[cfg(feature = "mcp-test-support")]
    let test_root = {
        let args: Vec<String> = std::env::args().collect();
        args.windows(2)
            .find(|pair| pair[0] == "--mcp-test-root")
            .map(|pair| std::path::PathBuf::from(&pair[1]))
    };
    #[cfg(feature = "mcp-test-support")]
    if let Some(root) = test_root.as_ref() {
        let control = control::ControlStore::open_test_root(root)
            .map_err(|_| "control_unavailable".to_owned())?;
        let root = root.clone();
        return authenticate_and_serve(control, root.clone(), move || {
            data::store::StoreBootstrap::open_for_mcp_test(&root).map_err(|_| {
                data::error::WorkbenchError::new(
                    data::error::ErrorCode::WorkerUnavailable,
                    "business_unavailable",
                )
            })
        });
    }

    let root = mcp_app_data_dir(dirs::data_dir(), &app_context().config().identifier)
        .ok_or_else(|| "business_unavailable".to_owned())?;
    let control =
        control::ControlStore::open_root(&root).map_err(|_| "control_unavailable".to_owned())?;
    let opener_root = root.clone();
    authenticate_and_serve(control, root, move || {
        data::store::StoreBootstrap::open_d2_at_root(&opener_root)
    })
}

/// AI 助手拉起的后台进程用的数据目录：和窗口版 Tauri `app_data_dir()` 用同一个算法
/// （`dirs::data_dir()` + identifier，macOS 上是 `~/Library/Application Support/<identifier>`），
/// 但不创建 Tauri 应用——创建了系统就会把这个后台进程当成一个应用，在 Dock 里多出一个图标。
fn mcp_app_data_dir(
    data_dir: Option<std::path::PathBuf>,
    identifier: &str,
) -> Option<std::path::PathBuf> {
    Some(data_dir?.join(identifier))
}

fn app_context() -> tauri::Context<tauri::Wry> {
    tauri::generate_context!()
}

fn authenticate_and_serve(
    control: control::ControlStore,
    root: std::path::PathBuf,
    open_business: impl Fn() -> Result<data::domain::D2Service, data::error::WorkbenchError>
        + Send
        + Sync
        + 'static,
) -> Result<(), String> {
    let pairing_root = root.clone();
    authenticate_and_serve_with_token_callbacks(
        control,
        root,
        open_business,
        || std::env::var("JISI_WORKBENCH_MCP_TOKEN").unwrap_or_default(),
        || std::env::remove_var("JISI_WORKBENCH_MCP_TOKEN"),
        move |control, token, runtime| {
            tauri::async_runtime::block_on(mcp::serve_stdio(mcp::McpServer::with_pairing(
                control,
                token,
                &pairing_root,
                runtime,
            )))
        },
    )
}

fn authenticate_and_serve_with_token_callbacks(
    control: control::ControlStore,
    root: std::path::PathBuf,
    open_business: impl Fn() -> Result<data::domain::D2Service, data::error::WorkbenchError>
        + Send
        + Sync
        + 'static,
    read_token: impl FnOnce() -> String,
    remove_token: impl FnOnce(),
    serve: impl FnOnce(
        control::ControlStore,
        String,
        Arc<data::runtime::BusinessRuntime>,
    ) -> Result<(), String>,
) -> Result<(), String> {
    #[cfg(feature = "mcp-test-support")]
    let recovery_shell = data::runtime::BusinessRuntime::restore_fixture_root_qualified(&root)
        && data::protection::active_maintenance_operation(&root)
            .map_err(|error| error.code.as_str().to_owned())?
            .is_some();
    #[cfg(not(feature = "mcp-test-support"))]
    let recovery_shell = false;
    let runtime_result = if recovery_shell {
        #[cfg(feature = "mcp-test-support")]
        {
            data::runtime::BusinessRuntime::start_restore_recovery_shell(root.clone())
        }
        #[cfg(not(feature = "mcp-test-support"))]
        {
            unreachable!("default build has no isolated recovery shell")
        }
    } else {
        data::runtime::BusinessRuntime::start_lazy(root.clone(), "mcp", open_business)
    };
    #[cfg(feature = "mcp-test-support")]
    let runtime_result = match runtime_result {
        Err(error)
            if error.code == data::ErrorCode::RestoreBusy
                && data::runtime::BusinessRuntime::restore_fixture_root_qualified(&root) =>
        {
            data::runtime::BusinessRuntime::start_restore_recovery_shell(root)
        }
        other => other,
    };
    let runtime = runtime_result.map_err(|error| error.code.as_str().to_owned())?;
    let token = take_mcp_token(read_token, remove_token);
    authenticate_runtime_and_serve(control, runtime, token, serve)
}

fn take_mcp_token(read: impl FnOnce() -> String, remove: impl FnOnce()) -> String {
    let token = read();
    remove();
    token
}

fn authenticate_runtime_and_serve(
    control: control::ControlStore,
    runtime: Arc<data::runtime::BusinessRuntime>,
    token: String,
    serve: impl FnOnce(
        control::ControlStore,
        String,
        Arc<data::runtime::BusinessRuntime>,
    ) -> Result<(), String>,
) -> Result<(), String> {
    // 环境变量凭证交给配对会话认证：有效就用；没配、失效就照常服务，等握手拿到 AI 助手名字后
    // 走配对；紧急停用等暂时受阻时留着重试（见 pairing.rs）。
    serve(control, token, runtime)
}

#[cfg(test)]
mod automatic_backup_scheduler_tests {
    use super::*;
    use crate::data::error::{ErrorCode, WorkbenchError};
    use crate::data::runtime::BusinessRuntime;
    use crate::data::s1_io_probe;
    use crate::data::store::{StoreBootstrap, TestStoreRoot};
    use rusqlite::{params, Connection};
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    use std::time::{Duration, Instant};

    #[test]
    fn br26_bootstrap_gate_precedes_token_callbacks_and_business_opener() {
        for blocked in [true, false] {
            let root = tempfile::tempdir().unwrap().keep().canonicalize().unwrap();
            eprintln!("BR26 synthetic canonical root: {}", root.display());
            let initial = StoreBootstrap::open_d2_at_root(&root).unwrap();
            initial.protection_overview_v1().unwrap();
            drop(initial);
            let control = control::ControlStore::open_test_root(&root).unwrap();
            let issued = control
                .issue_credential("BR26 synthetic", &[control::Scope::Read], 1)
                .unwrap();
            let db = Connection::open(root.join("protection/protection.sqlite3")).unwrap();
            if blocked {
                db.execute("INSERT INTO maintenance_sessions(operation_id,state,leader_epoch,leader_id,leader_process_id,leader_process_start_nonce,leader_lease_token,leader_boot_id,leader_lease_until_continuous_ns,handoff_ack_at,requested_at,updated_at) VALUES(?1,'requested',1,'synthetic-owner',?2,'start','synthetic-lease','boot',1,NULL,'2026-10-08T00:00:00.000000Z','2026-10-08T00:00:00.000000Z')", params![uuid::Uuid::new_v4().to_string(),std::process::id() as i64]).unwrap();
            }
            let counts = Arc::new([
                AtomicUsize::new(0),
                AtomicUsize::new(0),
                AtomicUsize::new(0),
                AtomicUsize::new(0),
            ]);
            let open_count = Arc::clone(&counts);
            let read_count = Arc::clone(&counts);
            let remove_count = Arc::clone(&counts);
            let serve_count = Arc::clone(&counts);
            let opener_root = root.clone();
            let control_db = Connection::open(root.join("control/control.sqlite3")).unwrap();
            let audits_before: i64 = control_db
                .query_row("SELECT count(*) FROM audit_entries", [], |r| r.get(0))
                .unwrap();
            let participants_before: i64 = db
                .query_row("SELECT count(*) FROM business_participants", [], |r| {
                    r.get(0)
                })
                .unwrap();
            let result = authenticate_and_serve_with_token_callbacks(
                control,
                root.clone(),
                move || {
                    open_count[0].fetch_add(1, AtomicOrdering::SeqCst);
                    StoreBootstrap::open_d2_at_root(&opener_root)
                },
                move || {
                    read_count[1].fetch_add(1, AtomicOrdering::SeqCst);
                    issued.token
                },
                move || {
                    remove_count[2].fetch_add(1, AtomicOrdering::SeqCst);
                },
                move |_, _, runtime| {
                    serve_count[3].fetch_add(1, AtomicOrdering::SeqCst);
                    drop(runtime.service().map_err(|e| e.code.as_str().to_owned())?);
                    runtime.shutdown().map_err(|e| e.code.as_str().to_owned())
                },
            );
            let observed = counts
                .iter()
                .map(|c| c.load(AtomicOrdering::SeqCst))
                .collect::<Vec<_>>();
            if blocked {
                assert_eq!(result, Err("restore_busy".into()));
                assert_eq!(observed, vec![0, 0, 0, 0]);
                let audits_after: i64 = control_db
                    .query_row("SELECT count(*) FROM audit_entries", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(
                    audits_before, audits_after,
                    "no token authentication audit after gate failure"
                );
                let participants_after: i64 = db
                    .query_row("SELECT count(*) FROM business_participants", [], |r| {
                        r.get(0)
                    })
                    .unwrap();
                assert_eq!(participants_before, participants_after);
            } else {
                result.unwrap();
                assert_eq!(observed, vec![1, 1, 1, 1]);
            }
        }
    }

    #[tokio::test]
    #[cfg(feature = "mcp-test-support")]
    async fn daily_idea_target_projection_same_real_ipc_and_official_rmcp() {
        use data::domain::OperationContext;
        use data::ideas::{ConversionTargetType, IdeaPayload};
        use rmcp::{model::CallToolRequestParams, ServiceExt};
        let root = tempfile::tempdir().unwrap().keep().canonicalize().unwrap();
        eprintln!("daily target protocol retained root {}", root.display());
        let mut service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
        let generation = service.store_generation().unwrap();
        let mut ideas = Vec::new();
        for kind in [
            ConversionTargetType::Task,
            ConversionTargetType::Project,
            ConversionTargetType::Knowledge,
        ] {
            let id = uuid::Uuid::new_v4().to_string();
            service
                .create_idea(
                    &OperationContext {
                        operation_id: uuid::Uuid::new_v4().to_string(),
                        store_generation: generation.clone(),
                    },
                    &id,
                    &IdeaPayload {
                        title: "synthetic source".into(),
                        notes: "source".into(),
                        tags: vec![],
                    },
                )
                .unwrap();
            service
                .convert_idea(
                    &OperationContext {
                        operation_id: uuid::Uuid::new_v4().to_string(),
                        store_generation: generation.clone(),
                    },
                    &id,
                    1,
                    &uuid::Uuid::new_v4().to_string(),
                    kind,
                    &uuid::Uuid::new_v4().to_string(),
                    "synthetic target",
                    "successful content",
                    &[],
                )
                .unwrap();
            ideas.push(id);
        }
        let gui_root = root.clone();
        let gui = BusinessRuntime::start(root.clone(), "gui", move || {
            StoreBootstrap::open_for_mcp_test(&gui_root)
        })
        .unwrap();
        let app = tauri::test::mock_builder()
            .manage(transport::AppState::from_runtime(Arc::clone(&gui)))
            .invoke_handler(tauri::generate_handler![transport::get_idea])
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let control = control::ControlStore::open_test_root(&root).unwrap();
        let issued = control
            .issue_credential("synthetic projection reader", &[control::Scope::Read], 1)
            .unwrap();
        let mut token = issued.token;
        let credential = control.authenticate_token(&mut token).unwrap();
        let mcp_root = root.clone();
        let runtime = BusinessRuntime::start(root.clone(), "mcp", move || {
            StoreBootstrap::open_for_mcp_test(&mcp_root)
        })
        .unwrap();
        let server = mcp::McpServer::from_runtime(control, credential, Arc::clone(&runtime));
        let (client_io, server_io) = tokio::io::duplex(65536);
        let server_task = tokio::spawn(async move {
            server
                .serve(server_io)
                .await
                .unwrap()
                .waiting()
                .await
                .unwrap()
        });
        let client = ().serve(client_io).await.unwrap();
        for (id, route) in
            ideas
                .iter()
                .zip(["tasks.detail", "projects.management", "knowledge.editor"])
        {
            let expected = serde_json::to_value(service.get_idea(id).unwrap()).unwrap();
            assert_eq!(
                expected["conversion"]["targetSnapshot"]["openHint"]["route"],
                route
            );
            let ipc = tauri::test::get_ipc_response(
                &window,
                tauri::webview::InvokeRequest {
                    cmd: "get_idea".into(),
                    callback: tauri::ipc::CallbackFn(0),
                    error: tauri::ipc::CallbackFn(1),
                    url: "tauri://localhost".parse().unwrap(),
                    body: tauri::ipc::InvokeBody::Json(serde_json::json!({"args":{"ideaId":id}})),
                    headers: Default::default(),
                    invoke_key: tauri::test::INVOKE_KEY.into(),
                },
            )
            .unwrap()
            .deserialize::<serde_json::Value>()
            .unwrap();
            assert_eq!(ipc, expected);
            let response = client
                .call_tool(
                    CallToolRequestParams::new("workbench_idea_get_v1").with_arguments(
                        serde_json::json!({"ideaId":id})
                            .as_object()
                            .unwrap()
                            .clone(),
                    ),
                )
                .await
                .unwrap();
            assert_ne!(
                response.is_error,
                Some(true),
                "projection response {:?}",
                response.content
            );
            let envelope: serde_json::Value =
                serde_json::from_str(&response.content[0].as_text().unwrap().text).unwrap();
            assert_eq!(envelope["result"], expected);
        }
        client.cancel().await.unwrap();
        server_task.await.unwrap();
        gui.shutdown().unwrap();
        runtime.shutdown().unwrap();
    }
    #[tokio::test]
    #[cfg(feature = "mcp-test-support")]
    async fn br11_three_real_protocol_entries_equal_full_list_get_dtos() {
        use data::protection::*;
        use rmcp::{model::CallToolRequestParams, ServiceExt};
        let root = tempfile::tempdir().unwrap().keep().canonicalize().unwrap();
        eprintln!("BR11 three protocol retained root {}", root.display());
        let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
        let generation = service.store_generation().unwrap();
        let mut backups = Vec::new();
        for _ in 0..4 {
            backups.push(
                service
                    .create_manual_backup_v1(&CreateManualBackupV1Request {
                        schema_version: 1,
                        operation_id: uuid::Uuid::new_v4().to_string(),
                        store_generation: generation.clone(),
                    })
                    .unwrap()
                    .backup,
            );
        }
        let gui_root = root.clone();
        let gui = BusinessRuntime::start(root.clone(), "gui", move || {
            StoreBootstrap::open_for_mcp_test(&gui_root)
        })
        .unwrap();
        let app = tauri::test::mock_builder()
            .manage(transport::AppState::from_runtime(Arc::clone(&gui)))
            .invoke_handler(tauri::generate_handler![
                transport::list_backups_v1,
                transport::get_backup_v1
            ])
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let ipc = |command: &str, request: serde_json::Value| {
            tauri::test::get_ipc_response(
                &window,
                tauri::webview::InvokeRequest {
                    cmd: command.into(),
                    callback: tauri::ipc::CallbackFn(0),
                    error: tauri::ipc::CallbackFn(1),
                    url: "tauri://localhost".parse().unwrap(),
                    body: tauri::ipc::InvokeBody::Json(serde_json::json!({"request":request})),
                    headers: Default::default(),
                    invoke_key: tauri::test::INVOKE_KEY.into(),
                },
            )
            .map(|body| body.deserialize::<serde_json::Value>().unwrap())
        };
        let control = control::ControlStore::open_test_root(&root).unwrap();
        let issued = control
            .issue_credential("BR11 synthetic reader", &[control::Scope::Read], 1)
            .unwrap();
        let mut token = issued.token;
        let credential = control.authenticate_token(&mut token).unwrap();
        let mcp_root = root.clone();
        let mcp_runtime = BusinessRuntime::start(root.clone(), "mcp", move || {
            StoreBootstrap::open_for_mcp_test(&mcp_root)
        })
        .unwrap();
        let server = mcp::McpServer::from_runtime(control, credential, Arc::clone(&mcp_runtime));
        let (client_io, server_io) = tokio::io::duplex(65536);
        let server_task = tokio::spawn(async move {
            server
                .serve(server_io)
                .await
                .unwrap()
                .waiting()
                .await
                .unwrap()
        });
        let client = ().serve(client_io).await.unwrap();
        let mut old_cursor = None;
        for filter in ["all", "available", "invalid"] {
            let mut cursor = None;
            let mut count = 0;
            loop {
                let request = ListBackupsV1Request {
                    schema_version: 1,
                    filter: filter.into(),
                    cursor: cursor.clone(),
                    limit: 2,
                };
                let expected = service.list_backups_v1(&request).unwrap();
                let dto = serde_json::to_value(&expected).unwrap();
                assert_eq!(
                    ipc("list_backups_v1", serde_json::to_value(&request).unwrap()).unwrap(),
                    dto
                );
                let response = client
                    .call_tool(
                        CallToolRequestParams::new("workbench_backup_list_v1").with_arguments(
                            serde_json::to_value(&request)
                                .unwrap()
                                .as_object()
                                .unwrap()
                                .clone(),
                        ),
                    )
                    .await
                    .unwrap();
                assert_ne!(response.is_error, Some(true));
                let envelope: serde_json::Value =
                    serde_json::from_str(&response.content[0].as_text().unwrap().text).unwrap();
                assert_eq!(envelope["result"], dto);
                count += expected.items.len();
                if filter == "all" && old_cursor.is_none() {
                    old_cursor = expected.next_cursor.clone();
                }
                cursor = expected.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            assert_eq!(count, if filter == "invalid" { 0 } else { 4 });
        }
        for backup in &backups {
            let request = GetBackupV1Request {
                schema_version: 1,
                backup_id: backup.backup_id.clone(),
            };
            let dto = serde_json::to_value(service.get_backup_v1(&request).unwrap()).unwrap();
            assert_eq!(dto["counts"].as_object().unwrap().len(), 24);
            assert!(!dto["businessDigest"].as_str().unwrap().is_empty());
            assert!(!dto["exclusions"].as_array().unwrap().is_empty());
            assert_eq!(
                ipc("get_backup_v1", serde_json::to_value(&request).unwrap()).unwrap(),
                dto
            );
            let response = client
                .call_tool(
                    CallToolRequestParams::new("workbench_backup_get_v1").with_arguments(
                        serde_json::to_value(&request)
                            .unwrap()
                            .as_object()
                            .unwrap()
                            .clone(),
                    ),
                )
                .await
                .unwrap();
            assert_ne!(response.is_error, Some(true));
            let envelope: serde_json::Value =
                serde_json::from_str(&response.content[0].as_text().unwrap().text).unwrap();
            assert_eq!(envelope["result"], dto);
        }
        service
            .delete_backup_v1(&DeleteBackupV1Request {
                schema_version: 1,
                operation_id: uuid::Uuid::new_v4().to_string(),
                backup_id: backups[0].backup_id.clone(),
                artifact_digest: backups[0].artifact_digest.clone().unwrap(),
            })
            .unwrap();
        let stale = ListBackupsV1Request {
            schema_version: 1,
            filter: "all".into(),
            cursor: old_cursor,
            limit: 2,
        };
        assert_eq!(
            service.list_backups_v1(&stale).unwrap_err().code,
            ErrorCode::ResyncRequired
        );
        assert_eq!(
            ipc("list_backups_v1", serde_json::to_value(&stale).unwrap()).unwrap_err()["code"],
            "resync_required"
        );
        let response = client
            .call_tool(
                CallToolRequestParams::new("workbench_backup_list_v1").with_arguments(
                    serde_json::to_value(&stale)
                        .unwrap()
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .await
            .unwrap();
        assert_eq!(response.is_error, Some(true));
        // Existing MCP Result<String,String> contract returns the exact error code as tool text.
        assert_eq!(response.content.len(), 1);
        assert_eq!(
            response.content[0].as_text().unwrap().text,
            "resync_required"
        );
        client.cancel().await.unwrap();
        server_task.await.unwrap();
        mcp_runtime.shutdown().unwrap();
        gui.shutdown().unwrap();
    }

    #[test]
    #[cfg(feature = "mcp-test-support")]
    fn restore_driver_real_handler_ipc_completes_and_replays_old_generation() {
        use data::protection::*;
        let root = tempfile::tempdir().unwrap().keep().canonicalize().unwrap();
        eprintln!("restore driver IPC retained root: {}", root.display());
        std::fs::write(
            root.join(".restore-driver-fixture"),
            b"isolated-synthetic-restore-driver",
        )
        .unwrap();
        let service = StoreBootstrap::open_d2_at_root(&root).unwrap();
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
        let opener = root.clone();
        let runtime = BusinessRuntime::start(root.clone(), "gui", move || {
            StoreBootstrap::open_d2_at_root(&opener)
        })
        .unwrap();
        let app = tauri::test::mock_builder()
            .manage(transport::AppState::from_runtime(Arc::clone(&runtime)))
            .invoke_handler(tauri::generate_handler![
                transport::restore_backup_v1,
                transport::get_protection_operation_v1
            ])
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let request = serde_json::json!({"schemaVersion":1,"operationId":uuid::Uuid::new_v4().to_string(),"backupId":backup.backup_id,"artifactDigest":backup.artifact_digest.unwrap(),"storeGeneration":generation,"previewToken":preview.preview_token});
        let invoke = || {
            tauri::test::get_ipc_response(
                &window,
                tauri::webview::InvokeRequest {
                    cmd: "restore_backup_v1".into(),
                    callback: tauri::ipc::CallbackFn(0),
                    error: tauri::ipc::CallbackFn(1),
                    url: "tauri://localhost".parse().unwrap(),
                    body: tauri::ipc::InvokeBody::Json(serde_json::json!({"request":request})),
                    headers: Default::default(),
                    invoke_key: tauri::test::INVOKE_KEY.into(),
                },
            )
            .map(|r| r.deserialize::<serde_json::Value>().unwrap())
        };
        std::fs::write(root.join(".restore-3c1-fixture"), b"isolated-synthetic-3c1").unwrap();
        std::fs::write(
            root.join(".restore-3c1-pause-gui-driver_detached"),
            b"pause",
        )
        .unwrap();
        let (sender, abandoned) = std::sync::mpsc::channel();
        let callback_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = Arc::clone(&callback_count);
        let webview: &tauri::Webview<tauri::test::MockRuntime> = window.as_ref();
        webview.clone().on_message(
            tauri::webview::InvokeRequest {
                cmd: "restore_backup_v1".into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: "tauri://localhost".parse().unwrap(),
                body: tauri::ipc::InvokeBody::Json(serde_json::json!({"request":request})),
                headers: Default::default(),
                invoke_key: tauri::test::INVOKE_KEY.into(),
            },
            Box::new(move |_, _, response, _, _| {
                observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = sender.send(response);
            }),
        );
        drop(abandoned);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let receipt = runtime
                .protection_reader()
                .get_operation_for_actor(
                    &GetProtectionOperationV1Request {
                        schema_version: 1,
                        operation_id: request["operationId"].as_str().unwrap().into(),
                    },
                    "local_ui",
                )
                .unwrap();
            if receipt.is_some() && runtime.service().is_err() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "IPC worker must reach durable detach"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(callback_count.load(std::sync::atomic::Ordering::SeqCst), 0);
        std::fs::write(
            root.join(".restore-3c1-resume-gui-driver_detached"),
            b"resume",
        )
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while callback_count.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "abandoned response cannot abandon worker"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let first = invoke().unwrap();
        assert_eq!(first["outcome"], "committed");
        assert_ne!(first["newStoreGeneration"], request["storeGeneration"]);
        runtime
            .service()
            .unwrap()
            .create_idea(
                &data::domain::OperationContext {
                    operation_id: uuid::Uuid::new_v4().to_string(),
                    store_generation: first["newStoreGeneration"].as_str().unwrap().into(),
                },
                &uuid::Uuid::new_v4().to_string(),
                &data::ideas::IdeaPayload {
                    title: "legal later write".into(),
                    notes: String::new(),
                    tags: vec![],
                },
            )
            .unwrap();
        let replay = invoke().unwrap();
        assert_eq!(replay["replayed"], true);
        assert_eq!(replay["newStoreGeneration"], first["newStoreGeneration"]);
        runtime.shutdown().unwrap();
    }

    #[test]
    fn br24_real_handler_ipc_rejects_arbitrary_manual_fields_and_returns_managed_receipts() {
        let root = tempfile::tempdir().unwrap().keep().canonicalize().unwrap();
        eprintln!("BR24 IPC synthetic canonical root: {}", root.display());
        let service = StoreBootstrap::open_d2_at_root(&root).unwrap();
        let generation = service.store_generation().unwrap();
        service.protection_overview_v1().unwrap();
        let opener_root = root.clone();
        drop(service);
        let runtime = BusinessRuntime::start(root.clone(), "gui", move || {
            StoreBootstrap::open_d2_at_root(&opener_root)
        })
        .unwrap();
        let app = tauri::test::mock_builder()
            .manage(transport::AppState::from_runtime(Arc::clone(&runtime)))
            .invoke_handler(tauri::generate_handler![
                transport::create_manual_backup_v1,
                transport::get_protection_operation_v1,
                transport::verify_backup_v1,
                transport::update_backup_policy_v1,
                transport::preview_restore_backup_v1,
                transport::restore_backup_v1,
                transport::delete_backup_v1
            ])
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let invoke = |command: &str, request: serde_json::Value| {
            tauri::test::get_ipc_response(
                &window,
                tauri::webview::InvokeRequest {
                    cmd: command.into(),
                    callback: tauri::ipc::CallbackFn(0),
                    error: tauri::ipc::CallbackFn(1),
                    url: "tauri://localhost".parse().unwrap(),
                    body: tauri::ipc::InvokeBody::Json(serde_json::json!({"request":request})),
                    headers: Default::default(),
                    invoke_key: tauri::test::INVOKE_KEY.into(),
                },
            )
            .map(|body| body.deserialize::<serde_json::Value>().unwrap())
        };
        let operation = uuid::Uuid::new_v4().to_string();
        let manual = serde_json::json!({"schemaVersion":1,"operationId":operation,"storeGeneration":generation});
        let db = Connection::open(root.join("protection/protection.sqlite3")).unwrap();
        let before: (i64,i64,i64) = db.query_row("SELECT (SELECT count(*) FROM protection_operations),(SELECT count(*) FROM protection_audit),(SELECT catalog_version FROM protection_metadata WHERE id=1)",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        for field in ["path", "basename", "selector"] {
            let mut invalid = manual.clone();
            invalid[field] = serde_json::json!("synthetic-forbidden");
            let rejected = invoke("create_manual_backup_v1", invalid).unwrap_err();
            assert!(rejected
                .as_str()
                .unwrap()
                .contains(&format!("unknown field `{field}`")));
        }
        let after: (i64,i64,i64) = db.query_row("SELECT (SELECT count(*) FROM protection_operations),(SELECT count(*) FROM protection_audit),(SELECT catalog_version FROM protection_metadata WHERE id=1)",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        assert_eq!(before, after);
        let created = invoke("create_manual_backup_v1", manual.clone()).unwrap();
        assert_eq!(created["outcome"], "committed");
        assert_eq!(created["replayed"], false);
        let mut authoritative_result = serde_json::to_value(
            runtime
                .service()
                .unwrap()
                .create_manual_backup_v1_for_actor(
                    &serde_json::from_value(manual.clone()).unwrap(),
                    "local_ui",
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(authoritative_result["replayed"], true);
        authoritative_result["replayed"] = serde_json::json!(false);
        assert_eq!(created, authoritative_result);
        let actors:(String,String,i64) = db.query_row("SELECT p.actor_id,(SELECT actor_id FROM protection_audit WHERE operation_id=p.operation_id LIMIT 1),(SELECT count(*) FROM protection_audit WHERE operation_id=p.operation_id) FROM protection_operations p WHERE operation_id=?1", [&operation], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        assert_eq!(actors, ("local_ui".into(), "local_ui".into(), 1));
        let receipt = invoke(
            "get_protection_operation_v1",
            serde_json::json!({"schemaVersion":1,"operationId":operation}),
        )
        .unwrap();
        let authoritative = runtime
            .service()
            .unwrap()
            .get_protection_operation_v1_for_actor(
                &data::protection::GetProtectionOperationV1Request {
                    schema_version: 1,
                    operation_id: operation.clone(),
                },
                "local_ui",
            )
            .unwrap();
        assert_eq!(receipt, serde_json::to_value(authoritative).unwrap());
        let mut replay = invoke("create_manual_backup_v1", manual).unwrap();
        assert_eq!(replay["replayed"], true);
        replay["replayed"] = serde_json::json!(false);
        assert_eq!(replay, created);
        let id = created["backup"]["backupId"].as_str().unwrap();
        assert!(root
            .join("protection/backups")
            .join(id)
            .join("manifest.json")
            .is_file());
        for command in ["verify_backup_v1", "update_backup_policy_v1"] {
            let operation = uuid::Uuid::new_v4().to_string();
            let request = if command == "verify_backup_v1" {
                serde_json::json!({"schemaVersion":1,"operationId":operation,"backupId":id,"artifactDigest":created["backup"]["artifactDigest"]})
            } else {
                serde_json::json!({"schemaVersion":1,"operationId":operation,"enabled":false,"policyVersion":1})
            };
            let result = invoke(command, request.clone()).unwrap();
            assert_eq!(result["outcome"], "committed");
            assert_eq!(result["replayed"], false);
            let lease = runtime.service().unwrap();
            let mut authoritative_result = if command == "verify_backup_v1" {
                serde_json::to_value(
                    lease
                        .verify_backup_v1_for_actor(
                            &serde_json::from_value(request.clone()).unwrap(),
                            "local_ui",
                        )
                        .unwrap(),
                )
                .unwrap()
            } else {
                serde_json::to_value(
                    lease
                        .update_backup_policy_v1_for_actor(
                            &serde_json::from_value(request.clone()).unwrap(),
                            "local_ui",
                        )
                        .unwrap(),
                )
                .unwrap()
            };
            drop(lease);
            assert_eq!(authoritative_result["replayed"], true);
            authoritative_result["replayed"] = serde_json::json!(false);
            assert_eq!(result, authoritative_result);
            let receipt = invoke(
                "get_protection_operation_v1",
                serde_json::json!({"schemaVersion":1,"operationId":operation}),
            )
            .unwrap();
            let authoritative = runtime
                .service()
                .unwrap()
                .get_protection_operation_v1_for_actor(
                    &data::protection::GetProtectionOperationV1Request {
                        schema_version: 1,
                        operation_id: operation.clone(),
                    },
                    "local_ui",
                )
                .unwrap();
            assert_eq!(receipt, serde_json::to_value(authoritative).unwrap());
            let mut replay = invoke(command, request).unwrap();
            assert_eq!(replay["replayed"], true);
            replay["replayed"] = serde_json::json!(false);
            assert_eq!(replay, result);
            let actors:(String,String,i64) = db.query_row("SELECT p.actor_id,(SELECT actor_id FROM protection_audit WHERE operation_id=p.operation_id LIMIT 1),(SELECT count(*) FROM protection_audit WHERE operation_id=p.operation_id) FROM protection_operations p WHERE operation_id=?1", [&operation], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
            assert_eq!(actors, ("local_ui".into(), "local_ui".into(), 1));
        }
        let preview_request = serde_json::json!({"schemaVersion":1,"backupId":id,"artifactDigest":created["backup"]["artifactDigest"],"storeGeneration":generation});
        let preview = invoke("preview_restore_backup_v1", preview_request.clone()).unwrap();
        let authoritative = runtime
            .service()
            .unwrap()
            .preview_restore_backup_v1(&serde_json::from_value(preview_request).unwrap())
            .unwrap();
        assert_eq!(preview, serde_json::to_value(authoritative).unwrap());
        let rejected = invoke("restore_backup_v1",serde_json::json!({"schemaVersion":1,"operationId":uuid::Uuid::new_v4().to_string(),"backupId":id,"artifactDigest":created["backup"]["artifactDigest"],"storeGeneration":generation,"previewToken":preview["previewToken"]})).unwrap_err();
        assert_eq!(rejected["code"], "restore_busy");
        let operation = uuid::Uuid::new_v4().to_string();
        let request = serde_json::json!({"schemaVersion":1,"operationId":operation,"backupId":id,"artifactDigest":created["backup"]["artifactDigest"]});
        let deleted = invoke("delete_backup_v1", request.clone()).unwrap();
        assert_eq!(deleted["storageState"], "deleted");
        assert_eq!(deleted["replayed"], false);
        let mut authoritative_result = serde_json::to_value(
            runtime
                .service()
                .unwrap()
                .delete_backup_v1_for_actor(
                    &serde_json::from_value(request.clone()).unwrap(),
                    "local_ui",
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(authoritative_result["replayed"], true);
        authoritative_result["replayed"] = serde_json::json!(false);
        assert_eq!(deleted, authoritative_result);
        assert!(!root.join("protection/backups").join(id).exists());
        let mut replay = invoke("delete_backup_v1", request).unwrap();
        assert_eq!(replay["replayed"], true);
        replay["replayed"] = serde_json::json!(false);
        assert_eq!(replay, deleted);
        let receipt = invoke(
            "get_protection_operation_v1",
            serde_json::json!({"schemaVersion":1,"operationId":operation}),
        )
        .unwrap();
        let authoritative = runtime
            .service()
            .unwrap()
            .get_protection_operation_v1_for_actor(
                &data::protection::GetProtectionOperationV1Request {
                    schema_version: 1,
                    operation_id: operation.clone(),
                },
                "local_ui",
            )
            .unwrap();
        assert_eq!(receipt, serde_json::to_value(authoritative).unwrap());
        let actors:(String,String,i64) = db.query_row("SELECT p.actor_id,(SELECT actor_id FROM protection_audit WHERE operation_id=p.operation_id LIMIT 1),(SELECT count(*) FROM protection_audit WHERE operation_id=p.operation_id) FROM protection_operations p WHERE operation_id=?1", [&operation], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        assert_eq!(actors, ("local_ui".into(), "local_ui".into(), 1));
        runtime.shutdown().unwrap();
    }

    #[test]
    fn dock_dispatch_fails_closed_until_every_live_window_has_a_listener() {
        let gate = GuiExitGate::default();
        let labels = ["main".to_owned(), "capture".to_owned()];
        let delivered = AtomicUsize::new(0);
        assert!(dispatch_dock_exit_with(&gate, &labels, |_, _| {
            delivered.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(())
        })
        .is_err());
        gate.register_listener("main");
        assert!(dispatch_dock_exit_with(&gate, &labels, |_, _| {
            delivered.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(())
        })
        .is_err());
        assert_eq!(delivered.load(AtomicOrdering::SeqCst), 0);
        assert!(!gate.is_request_pending());
        assert!(!gate.take_approval());
    }

    #[test]
    fn dock_dispatch_failure_cancels_original_gate_request_without_exit_approval() {
        let gate = GuiExitGate::default();
        gate.register_listener("main");
        gate.register_listener("capture");
        let labels = ["main".to_owned(), "capture".to_owned()];
        let mut delivered = 0;
        let error = dispatch_dock_exit_with(&gate, &labels, |_, _| {
            delivered += 1;
            if delivered == 2 {
                Err("synthetic emit failure".into())
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert_eq!(error.0, "synthetic emit failure");
        assert!(!error.1.is_empty());
        assert!(!gate.is_request_pending());
        assert!(!gate.take_approval());
        assert_eq!(
            dispatch_dock_exit_with(&gate, &labels, |_, _| Ok(())),
            Ok(())
        );
        assert!(gate.is_request_pending());
    }

    #[test]
    fn gui_exit_gate_requires_a_fresh_frontend_draft_flush_approval_each_time() {
        let gate = GuiExitGate::default();
        assert!(!gate.take_approval());
        assert!(gate.begin_request(&["main".into()]).is_empty());
        let listener = gate.register_listener("main");
        assert!(gate.begin_request(&[]).is_empty());
        let first = gate
            .begin_request(&["main".into()])
            .pop()
            .expect("first request");
        assert_eq!(first.listener_token, listener);
        assert!(gate.is_request_pending());
        assert!(gate.begin_request(&["main".into()]).is_empty());
        assert!(gate.cancel_request(first));
        assert!(!gate.is_request_pending());
        let second = gate
            .begin_request(&["main".into()])
            .pop()
            .expect("second request");
        assert!(gate.approve_once(second));
        let final_request = gate.take_finalize_requests().pop().unwrap();
        assert!(gate.approve_once(final_request));
        assert!(gate.take_approval());
        assert!(!gate.is_request_pending());
        assert!(!gate.take_approval());
    }

    #[test]
    fn gui_exit_gate_rejects_stale_listener_and_late_ack_across_request_generations() {
        let gate = GuiExitGate::default();
        let first_listener = gate.register_listener("main");
        let first = gate
            .begin_request(&["main".into()])
            .pop()
            .expect("first request");
        assert!(gate.cancel_request(first));
        assert!(!gate.approve_once(first));

        let second = gate
            .begin_request(&["main".into()])
            .pop()
            .expect("second request");
        assert_ne!(first.request_revision, second.request_revision);
        assert!(!gate.approve_once(first));
        assert!(gate.unregister_listener(first_listener));
        assert!(!gate.approve_once(second));
        assert!(!gate.is_request_pending());

        let second_listener = gate.register_listener("main");
        assert_ne!(first_listener, second_listener);
        assert!(gate.begin_request_for(first_listener, true).is_none());
        let third = gate
            .begin_request(&["main".into()])
            .pop()
            .expect("third request");
        assert_eq!(third.listener_token, second_listener);
        assert!(gate.approve_once(third));
        let final_request = gate.take_finalize_requests().pop().unwrap();
        assert!(gate.approve_once(final_request));
        assert!(gate.take_approval());
    }

    #[test]
    fn gui_exit_gate_token_validation_and_request_creation_share_one_lock() {
        let gate = Arc::new(GuiExitGate::default());
        let listener = gate.register_listener("main");
        let entered = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(std::sync::Barrier::new(2));
        let requester = {
            let gate = Arc::clone(&gate);
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            std::thread::spawn(move || {
                gate.begin_request_for_with(listener, true, || {
                    entered.wait();
                    release.wait();
                })
            })
        };
        entered.wait();
        let registrar = {
            let gate = Arc::clone(&gate);
            std::thread::spawn(move || gate.register_listener("main"))
        };
        release.wait();
        let old_request = requester.join().expect("requester joined");
        let new_listener = registrar.join().expect("registrar joined");
        assert_eq!(old_request.expect("old request").listener_token, listener);
        assert_ne!(new_listener, listener);
        assert!(!gate.is_request_pending());
        assert!(gate.begin_request_for(listener, true).is_none());
        assert_eq!(
            gate.begin_request_for(new_listener, true)
                .expect("new request")
                .listener_token,
            new_listener
        );
    }

    #[test]
    fn gui_exit_gate_waits_for_every_live_window_and_rejects_duplicate_or_late_ack() {
        let gate = GuiExitGate::default();
        let main = gate.register_listener("main");
        let capture = gate.register_listener("capture");
        let requests = gate.begin_request(&["main".into(), "capture".into()]);
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].request_revision, requests[1].request_revision);
        let main_request = requests
            .iter()
            .copied()
            .find(|item| item.listener_token == main)
            .unwrap();
        let capture_request = requests
            .iter()
            .copied()
            .find(|item| item.listener_token == capture)
            .unwrap();
        assert!(gate.approve_once(main_request));
        assert!(gate.is_request_pending());
        assert!(!gate.take_approval());
        assert!(!gate.approve_once(main_request));
        assert!(gate.approve_once(capture_request));
        assert!(gate.is_request_pending());
        let final_requests = gate.take_finalize_requests();
        assert_eq!(final_requests.len(), 2);
        assert!(!gate.approve_once(capture_request));
        assert!(gate.approve_once(final_requests[0]));
        assert!(!gate.approval_ready());
        assert!(gate.approve_once(final_requests[1]));
        assert!(!gate.is_request_pending());
        assert!(gate.take_approval());
        assert!(!gate.approve_once(final_requests[1]));

        let next = gate.begin_request(&["main".into(), "capture".into()]);
        assert_eq!(next.len(), 2);
        assert!(gate.cancel_request(next[0]));
        assert!(!gate.approve_once(next[1]));
        assert!(!gate.take_approval());
    }

    #[test]
    fn gui_exit_gate_all_window_approval_is_consumed_only_by_exit_requested() {
        let gate = GuiExitGate::default();
        let main = gate.register_listener("main");
        let capture = gate.register_listener("capture");
        let requests = gate.begin_request(&["main".into(), "capture".into()]);
        let main_request = requests
            .iter()
            .copied()
            .find(|item| item.listener_token == main)
            .unwrap();
        let capture_request = requests
            .iter()
            .copied()
            .find(|item| item.listener_token == capture)
            .unwrap();
        assert!(gate.approve_once(main_request));
        assert!(!gate.approval_ready());
        assert!(gate.approve_once(capture_request));
        assert!(!gate.approval_ready());
        let final_requests = gate.take_finalize_requests();
        assert_eq!(final_requests.len(), 2);
        assert!(gate.approve_once(final_requests[0]));
        assert!(!gate.approval_ready());
        assert!(gate.approve_once(final_requests[1]));
        assert!(gate.approval_ready());
        assert!(!gate.is_request_pending());
        assert!(gate.take_approval());
        assert!(!gate.take_approval());
    }

    #[test]
    fn gui_exit_gate_new_window_invalidates_an_in_flight_application_exit() {
        let gate = GuiExitGate::default();
        let main = gate.register_listener("main");
        let request = gate.begin_request(&["main".into()]).pop().unwrap();
        assert_eq!(request.listener_token, main);
        let (capture, invalidated) = gate.register_listener_with_invalidation("capture");
        assert_ne!(capture, main);
        assert_eq!(invalidated, vec![request.request_revision]);
        assert!(!gate.is_request_pending());
        assert!(!gate.approve_once(request));
        assert!(!gate.approval_ready());
        assert_eq!(
            gate.begin_request(&["main".into(), "capture".into()]).len(),
            2
        );
    }

    #[test]
    fn gui_exit_gate_cancel_is_idempotent_across_lost_ack_and_new_generation() {
        let gate = GuiExitGate::default();
        gate.register_listener("main");
        gate.register_listener("capture");
        let requests = gate.begin_request(&["main".into(), "capture".into()]);
        assert!(gate.approve_once(requests[0]));
        assert!(gate.approve_once(requests[1]));
        let final_requests = gate.take_finalize_requests();
        assert!(gate.approve_once(final_requests[0]));
        // A delayed flush-phase cancellation also cancels its finalize phase.
        let receipt = gate.cancellation(requests[0]);
        assert!(receipt.cancelled);
        assert!(receipt
            .request_revisions
            .contains(&final_requests[0].request_revision));
        assert!(!gate.approve_once(final_requests[1]));
        assert!(!gate.take_approval());
        let next = gate.begin_request(&["main".into(), "capture".into()]);
        assert!(gate.cancellation(requests[0]).cancelled); // ACK-loss retry.
        assert!(gate.cancellation(final_requests[1]).cancelled); // Other window.
        assert!(gate.is_request_pending());
        assert!(gate.approve_once(next[0]));
        assert!(gate.approve_once(next[1]));
    }

    #[test]
    fn gui_exit_gate_late_cancel_cannot_claim_to_revoke_final_approval() {
        let gate = GuiExitGate::default();
        gate.register_listener("main");
        let request = gate.begin_request(&["main".into()]).pop().unwrap();
        assert!(gate.approve_once(request));
        let final_request = gate.take_finalize_requests().pop().unwrap();
        assert_eq!(
            gate.approve_request(final_request),
            GuiExitApproval::ApplicationExit
        );
        assert!(!gate.cancellation(request).cancelled);
        assert!(!gate.cancellation(final_request).cancelled);
        assert!(gate.take_approval());
    }

    #[test]
    fn gui_exit_gate_cancel_after_flush_ack_does_not_turn_pending_into_hide() {
        let gate = GuiExitGate::default();
        gate.register_listener("main");
        let request = gate.begin_request(&["main".into()]).pop().unwrap();
        let decision = gate.approve_request(request);
        assert_eq!(decision, GuiExitApproval::Pending);
        assert!(gate.cancellation(request).cancelled);
        assert!(!gate.is_request_pending());
        // The transport acts on the decision made under the gate lock, never
        // infers HideWindow from a later !pending observation after cancellation.
        assert_ne!(decision, GuiExitApproval::HideWindow);
        assert_ne!(decision, GuiExitApproval::ApplicationExit);
        assert!(!gate.take_approval());
    }

    #[test]
    fn gui_exit_gate_local_hide_receipt_is_idempotent_and_not_an_application_exit_receipt() {
        let gate = GuiExitGate::default();
        let token = gate.register_listener("capture");
        let request = gate.begin_request_for(token, true).unwrap();
        let (approval, receipt) = gate.confirm_with_hide(request, || Ok(()));
        assert_eq!(approval, GuiExitApproval::HideWindow);
        assert_eq!(
            receipt.window_close.as_ref().unwrap().outcome,
            WindowCloseOutcome::Hidden
        );
        let (_, repeated) = gate.confirm_with_hide(request, || panic!("duplicate hide"));
        assert_eq!(repeated.window_close, receipt.window_close);
        let cancelled = gate.cancellation(request);
        assert!(!cancelled.cancelled);
        assert_eq!(cancelled.window_close, receipt.window_close);
        let forged_phase = GuiExitRequest {
            phase: GuiExitPhase::Finalize,
            ..request
        };
        assert!(gate.cancellation(forged_phase).window_close.is_none());

        let app_request = gate.begin_request(&["capture".into()]).pop().unwrap();
        let (_, flush) = gate.confirm_with_hide(app_request, || panic!("app exit must not hide"));
        assert!(flush.accepted && flush.window_close.is_none());
        let final_request = gate.take_finalize_requests().pop().unwrap();
        let (approval, final_ack) =
            gate.confirm_with_hide(final_request, || panic!("app exit must not hide"));
        assert_eq!(approval, GuiExitApproval::ApplicationExit);
        assert!(final_ack.window_close.is_none());
        assert!(gate.cancellation(final_request).window_close.is_none());
        assert!(!gate.cancellation(final_request).cancelled);
    }

    #[test]
    fn gui_exit_gate_hide_claim_does_not_hold_mutex_or_erase_a_new_application_request() {
        use std::sync::Barrier;
        let gate = Arc::new(GuiExitGate::default());
        let token = gate.register_listener("capture");
        let request = gate.begin_request_for(token, true).unwrap();
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let worker_gate = Arc::clone(&gate);
        let worker_entered = Arc::clone(&entered);
        let worker_release = Arc::clone(&release);
        let worker = std::thread::spawn(move || {
            worker_gate.confirm_with_hide(request, || {
                worker_entered.wait();
                worker_release.wait();
                Ok(())
            })
        });
        entered.wait();
        let (_, duplicate) = gate.confirm_with_hide(request, || panic!("in-flight duplicate hide"));
        assert!(duplicate.accepted && duplicate.window_close.is_none());
        let cancellation = gate.cancellation(request);
        assert!(!cancellation.cancelled && cancellation.window_close.is_none());
        let next = gate.begin_request(&["capture".into()]).pop().unwrap();
        release.wait();
        let (_, completed) = worker.join().unwrap();
        assert_eq!(
            gate.cancellation(request).window_close,
            completed.window_close
        );
        assert!(gate.is_request_pending());
        assert_eq!(gate.approve_request(next), GuiExitApproval::Pending);
        assert_eq!(gate.take_finalize_requests().len(), 1);
    }

    #[test]
    fn gui_exit_gate_failed_or_missing_window_is_terminal_but_never_claims_hidden() {
        for failure in ["synthetic hide error", "window missing"] {
            let gate = GuiExitGate::default();
            let token = gate.register_listener("capture");
            let request = gate.begin_request_for(token, true).unwrap();
            let (_, receipt) = gate.confirm_with_hide(request, || Err(failure.into()));
            let completion = receipt.window_close.unwrap();
            assert_eq!(completion.outcome, WindowCloseOutcome::HideFailed);
            assert_eq!(completion.message.as_deref(), Some(failure));
            assert_eq!(gate.cancellation(request).window_close, Some(completion));
            assert!(gate.begin_request_for(token, true).is_some());
        }
    }

    #[test]
    fn g1_gui_bootstrap_orders_normal_and_reconnects_maintenance_shell_exactly_once() {
        let root = TestStoreRoot::new();
        let root_path = root.path().to_path_buf();
        let opener_root = root_path.clone();
        let runtime = BusinessRuntime::start(root_path.clone(), "gui", move || {
            StoreBootstrap::open_d2_at_root(&opener_root)
        })
        .unwrap();
        let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let shortcut_events = Arc::clone(&events);
        let scheduler_events = Arc::clone(&events);
        let bootstrap = GuiBusinessBootstrap::new();
        assert!(bootstrap
            .attempt(
                &runtime,
                &move |_| {
                    shortcut_events.lock().unwrap().push("shortcut_restore");
                    Ok(())
                },
                &move || scheduler_events.lock().unwrap().push("startup_scheduler"),
            )
            .unwrap());
        assert_eq!(
            *events.lock().unwrap(),
            vec!["shortcut_restore", "startup_scheduler"]
        );
        runtime.shutdown().unwrap();

        let maintenance_root = TestStoreRoot::new();
        let initial = StoreBootstrap::open_d2_at_root(maintenance_root.path()).unwrap();
        initial.protection_overview_v1().unwrap();
        drop(initial);
        let operation_id = uuid::Uuid::new_v4().hyphenated().to_string();
        Connection::open(maintenance_root.path().join("protection/protection.sqlite3"))
            .unwrap()
            .execute(
                "INSERT INTO maintenance_sessions(operation_id,state,leader_epoch,leader_id,leader_process_id,leader_process_start_nonce,leader_lease_token,leader_boot_id,leader_lease_until_continuous_ns,handoff_ack_at,requested_at,updated_at) VALUES(?1,'requested',1,'gui-start-test',?2,'start','token','boot',1,NULL,'2026-09-06T00:00:00.000000Z','2026-09-06T00:00:00.000000Z')",
                params![operation_id, std::process::id() as i64],
            )
            .unwrap();
        let blocked_opens = Arc::new(AtomicUsize::new(0));
        let observed_opens = Arc::clone(&blocked_opens);
        let blocked_root = maintenance_root.path().to_path_buf();
        let maintenance_shell = BusinessRuntime::start(blocked_root.clone(), "gui", move || {
            observed_opens.fetch_add(1, AtomicOrdering::SeqCst);
            StoreBootstrap::open_d2_at_root(&blocked_root)
        })
        .unwrap();
        let shell_events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let shortcut_events = Arc::clone(&shell_events);
        let scheduler_events = Arc::clone(&shell_events);
        let errors = Arc::new(AtomicUsize::new(0));
        let observed_errors = Arc::clone(&errors);
        let shell_bootstrap = GuiBusinessBootstrap::new();
        let shell_lifecycle = GuiBootstrapLifecycle::new();
        let worker = spawn_gui_business_bootstrap_worker(
            Arc::clone(&maintenance_shell),
            shell_bootstrap.clone(),
            shell_lifecycle.clone(),
            Arc::new(move |_| {
                shortcut_events.lock().unwrap().push("shortcut_restore");
                Ok(())
            }),
            Arc::new(move || scheduler_events.lock().unwrap().push("startup_scheduler")),
            Arc::new(move |snapshot| {
                if snapshot.error.is_some() {
                    observed_errors.fetch_add(1, AtomicOrdering::SeqCst);
                }
            }),
        );
        shell_lifecycle.set_worker(worker);
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(blocked_opens.load(AtomicOrdering::SeqCst), 0);
        assert!(shell_events.lock().unwrap().is_empty());
        Connection::open(
            maintenance_root
                .path()
                .join("protection/protection.sqlite3"),
        )
        .unwrap()
        .execute(
            "UPDATE maintenance_sessions SET state='rolled_back' WHERE operation_id=?1",
            [&operation_id],
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !shell_bootstrap.is_done() {
            assert!(Instant::now() < deadline, "shell bootstrap did not finish");
            std::thread::yield_now();
        }
        shell_lifecycle.stop_and_join().unwrap();
        assert_eq!(blocked_opens.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(
            *shell_events.lock().unwrap(),
            vec!["shortcut_restore", "startup_scheduler"]
        );
        assert_eq!(errors.load(AtomicOrdering::SeqCst), 0);
        assert!(shell_bootstrap.is_done());
        assert!(!shell_bootstrap
            .attempt(&maintenance_shell, &|_| Ok(()), &|| {})
            .unwrap());
        maintenance_shell.shutdown().unwrap();
    }

    #[test]
    fn g1_gui_bootstrap_failure_retries_and_exit_first_creates_zero_effects() {
        let root = TestStoreRoot::new();
        let opener_root = root.path().to_path_buf();
        let runtime = BusinessRuntime::start(root.path().to_path_buf(), "gui", move || {
            StoreBootstrap::open_d2_at_root(&opener_root)
        })
        .unwrap();
        let bootstrap = GuiBusinessBootstrap::new();
        let restore_calls = Arc::new(AtomicUsize::new(0));
        let allow_success = Arc::new(AtomicBool::new(false));
        let scheduler_calls = Arc::new(AtomicUsize::new(0));
        let retry_restore = Arc::clone(&restore_calls);
        let retry_allowed = Arc::clone(&allow_success);
        let retry_scheduler = Arc::clone(&scheduler_calls);
        let (feedback_tx, feedback_rx) = std::sync::mpsc::channel();
        let retry_lifecycle = GuiBootstrapLifecycle::new();
        let worker = spawn_gui_business_bootstrap_worker(
            Arc::clone(&runtime),
            bootstrap.clone(),
            retry_lifecycle.clone(),
            Arc::new(move |_| {
                retry_restore.fetch_add(1, AtomicOrdering::SeqCst);
                if retry_allowed.load(AtomicOrdering::SeqCst) {
                    Ok(())
                } else {
                    Err("shortcut_runtime_unavailable".to_owned())
                }
            }),
            Arc::new(move || {
                retry_scheduler.fetch_add(1, AtomicOrdering::SeqCst);
            }),
            Arc::new(move |snapshot| feedback_tx.send(snapshot).unwrap()),
        );
        retry_lifecycle.set_worker(worker);
        let failure = feedback_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(
            failure,
            GuiBootstrapFeedbackSnapshot {
                error: Some("shortcut_runtime_unavailable".to_owned()),
                revision: 1,
            }
        );
        assert_eq!(retry_lifecycle.snapshot(), failure);
        allow_success.store(true, AtomicOrdering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !bootstrap.is_done() {
            assert!(Instant::now() < deadline, "retry bootstrap did not finish");
            std::thread::yield_now();
        }
        let recovered = feedback_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(
            recovered,
            GuiBootstrapFeedbackSnapshot {
                error: None,
                revision: 2,
            }
        );
        assert_eq!(retry_lifecycle.snapshot(), recovered);
        retry_lifecycle.stop_and_join().unwrap();
        assert!(restore_calls.load(AtomicOrdering::SeqCst) >= 2);
        assert_eq!(scheduler_calls.load(AtomicOrdering::SeqCst), 1);
        assert!(!retry_lifecycle.has_worker());
        assert!(bootstrap.is_done());
        runtime.shutdown().unwrap();

        let blocked_root = TestStoreRoot::new();
        let initial = StoreBootstrap::open_d2_at_root(blocked_root.path()).unwrap();
        initial.protection_overview_v1().unwrap();
        drop(initial);
        let operation_id = uuid::Uuid::new_v4().to_string();
        Connection::open(blocked_root.path().join("protection/protection.sqlite3"))
            .unwrap()
            .execute(
                "INSERT INTO maintenance_sessions(operation_id,state,leader_epoch,leader_id,leader_process_id,leader_process_start_nonce,leader_lease_token,leader_boot_id,leader_lease_until_continuous_ns,handoff_ack_at,requested_at,updated_at) VALUES(?1,'requested',1,'gui-exit-test',?2,'start','token','boot',1,NULL,'2026-09-06T00:00:00.000000Z','2026-09-06T00:00:00.000000Z')",
                params![operation_id, std::process::id() as i64],
            )
            .unwrap();
        let blocked_opener_root = blocked_root.path().to_path_buf();
        let blocked_opens = Arc::new(AtomicUsize::new(0));
        let observed_opens = Arc::clone(&blocked_opens);
        let shell = BusinessRuntime::start(blocked_root.path().to_path_buf(), "gui", move || {
            observed_opens.fetch_add(1, AtomicOrdering::SeqCst);
            StoreBootstrap::open_d2_at_root(&blocked_opener_root)
        })
        .unwrap();
        let effects = Arc::new(AtomicUsize::new(0));
        let shortcut_effects = Arc::clone(&effects);
        let scheduler_effects = Arc::clone(&effects);
        let exit_lifecycle = GuiBootstrapLifecycle::new();
        let worker = spawn_gui_business_bootstrap_worker(
            Arc::clone(&shell),
            GuiBusinessBootstrap::new(),
            exit_lifecycle.clone(),
            Arc::new(move |_| {
                shortcut_effects.fetch_add(1, AtomicOrdering::SeqCst);
                Ok(())
            }),
            Arc::new(move || {
                scheduler_effects.fetch_add(1, AtomicOrdering::SeqCst);
            }),
            Arc::new(|_| {}),
        );
        exit_lifecycle.set_worker(worker);
        let app_state = transport::AppState::from_runtime(Arc::clone(&shell));
        shutdown_gui_lifecycle(&app_state, &exit_lifecycle).unwrap();
        assert_eq!(blocked_opens.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(effects.load(AtomicOrdering::SeqCst), 0);
        assert!(!exit_lifecycle.has_worker());
    }

    #[test]
    fn g1_gui_bootstrap_tail_is_continuously_qualified_and_exit_joins_owner() {
        let root = TestStoreRoot::new();
        let opener_root = root.path().to_path_buf();
        let runtime = BusinessRuntime::start(root.path().to_path_buf(), "gui", move || {
            StoreBootstrap::open_d2_at_root(&opener_root)
        })
        .unwrap();
        let bootstrap = GuiBusinessBootstrap::new();
        let tail = bootstrap.install_tail_barrier();
        let shortcut_calls = Arc::new(AtomicUsize::new(0));
        let scheduler_calls = Arc::new(AtomicUsize::new(0));
        let observed_shortcuts = Arc::clone(&shortcut_calls);
        let observed_scheduler = Arc::clone(&scheduler_calls);
        let lifecycle = GuiBootstrapLifecycle::new();
        let worker = spawn_gui_business_bootstrap_worker(
            Arc::clone(&runtime),
            bootstrap.clone(),
            lifecycle.clone(),
            Arc::new(move |_| {
                observed_shortcuts.fetch_add(1, AtomicOrdering::SeqCst);
                Ok(())
            }),
            Arc::new(move || {
                observed_scheduler.fetch_add(1, AtomicOrdering::SeqCst);
            }),
            Arc::new(|_| {}),
        );
        lifecycle.set_worker(worker);
        let shutdown_probe = lifecycle.install_shutdown_probe();

        tail.entered.wait();
        assert_eq!(shortcut_calls.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(scheduler_calls.load(AtomicOrdering::SeqCst), 0);
        let app_state = transport::AppState::from_runtime(Arc::clone(&runtime));
        let shutdown_lifecycle = lifecycle.clone();
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            shutdown_tx
                .send(shutdown_gui_lifecycle(&app_state, &shutdown_lifecycle))
                .unwrap();
        });
        assert_eq!(shutdown_probe.next(), GuiShutdownPhase::Entered);
        shutdown_probe.acknowledge();
        assert_eq!(
            shutdown_probe.next(),
            GuiShutdownPhase::AdmissionStopAttempt
        );
        shutdown_probe.acknowledge();
        assert_eq!(scheduler_calls.load(AtomicOrdering::SeqCst), 0);

        tail.resume.wait();
        assert_eq!(shutdown_probe.next(), GuiShutdownPhase::AdmissionStopped);
        shutdown_probe.acknowledge();
        assert_eq!(shutdown_probe.next(), GuiShutdownPhase::Linearized);
        shutdown_probe.acknowledge();
        assert_eq!(shutdown_probe.next(), GuiShutdownPhase::JoinComplete);
        shutdown_probe.acknowledge();
        shutdown_rx
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        assert!(bootstrap.is_done());
        assert_eq!(shortcut_calls.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(scheduler_calls.load(AtomicOrdering::SeqCst), 1);
        assert!(!lifecycle.has_worker());
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(shortcut_calls.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(scheduler_calls.load(AtomicOrdering::SeqCst), 1);
    }

    #[test]
    fn g1_gui_bootstrap_join_failures_retain_recoverable_terminal_evidence() {
        let root = TestStoreRoot::new();
        let opener_root = root.path().to_path_buf();
        let runtime = BusinessRuntime::start(root.path().to_path_buf(), "gui", move || {
            StoreBootstrap::open_d2_at_root(&opener_root)
        })
        .unwrap();
        let lifecycle = GuiBootstrapLifecycle::new();
        let worker_lifecycle = lifecycle.clone();
        lifecycle.set_worker(std::thread::spawn(move || {
            while !worker_lifecycle.should_stop() {
                std::thread::yield_now();
            }
        }));
        lifecycle.fail_before_join_once();
        let app_state = transport::AppState::from_runtime(runtime);
        assert!(matches!(
            decide_exit_shutdown(|| shutdown_gui_lifecycle(&app_state, &lifecycle)),
            ExitShutdownDecision::Prevent(message) if message.contains("worker_join_deferred")
        ));
        assert!(lifecycle.has_worker());
        assert!(lifecycle.terminal_join_error().is_none());
        assert!(matches!(
            decide_exit_shutdown(|| shutdown_gui_lifecycle(&app_state, &lifecycle)),
            ExitShutdownDecision::Allow
        ));
        assert!(!lifecycle.has_worker());

        let panic_root = TestStoreRoot::new();
        let panic_opener_root = panic_root.path().to_path_buf();
        let panic_runtime =
            BusinessRuntime::start(panic_root.path().to_path_buf(), "gui", move || {
                StoreBootstrap::open_d2_at_root(&panic_opener_root)
            })
            .unwrap();
        let panic_lifecycle = GuiBootstrapLifecycle::new();
        let side_effects = Arc::new(AtomicUsize::new(0));
        let observed_effects = Arc::clone(&side_effects);
        panic_lifecycle.set_worker(std::thread::spawn(move || {
            observed_effects.fetch_add(1, AtomicOrdering::SeqCst);
            panic!("injected GUI bootstrap worker panic");
        }));
        let panic_state = transport::AppState::from_runtime(Arc::clone(&panic_runtime));
        assert!(matches!(
            decide_exit_shutdown(|| shutdown_gui_lifecycle(&panic_state, &panic_lifecycle)),
            ExitShutdownDecision::Prevent(message) if message.contains("worker_unavailable")
        ));
        let terminal_error = panic_lifecycle.terminal_join_error().unwrap();
        assert_eq!(terminal_error.code, "worker_unavailable");
        assert!(!panic_lifecycle.has_worker());
        assert_eq!(side_effects.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(
            panic_runtime.test_resource_state(),
            (false, false, false, false, 0, true)
        );
        assert!(matches!(
            decide_exit_shutdown(|| shutdown_gui_lifecycle(&panic_state, &panic_lifecycle)),
            ExitShutdownDecision::Allow
        ));
        assert_eq!(panic_lifecycle.terminal_join_error(), Some(terminal_error));
        assert_eq!(side_effects.load(AtomicOrdering::SeqCst), 1);

        let concurrent = GuiBootstrapLifecycle::new();
        let worker_owner = concurrent.clone();
        concurrent.set_worker(std::thread::spawn(move || {
            while !worker_owner.should_stop() {
                std::thread::yield_now();
            }
        }));
        let left = concurrent.clone();
        let right = concurrent.clone();
        let (joined_tx, joined_rx) = std::sync::mpsc::channel();
        let left_tx = joined_tx.clone();
        std::thread::spawn(move || left_tx.send(left.stop_and_join()).unwrap());
        std::thread::spawn(move || joined_tx.send(right.stop_and_join()).unwrap());
        joined_rx
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        joined_rx
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        assert!(!concurrent.has_worker());
        assert!(concurrent.terminal_join_error().is_none());
    }

    #[test]
    fn g1_mcp_token_auth_server_prefix_and_failure_cleanup_use_production_helpers() {
        let token_events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let read_events = Arc::clone(&token_events);
        let remove_events = Arc::clone(&token_events);
        let token = take_mcp_token(
            move || {
                read_events.lock().unwrap().push("token_read");
                "synthetic".to_owned()
            },
            move || remove_events.lock().unwrap().push("token_remove"),
        );
        assert_eq!(token, "synthetic");
        assert_eq!(
            *token_events.lock().unwrap(),
            vec!["token_read", "token_remove"]
        );

        let root = TestStoreRoot::new();
        let control = control::ControlStore::open_test_root(root.path()).unwrap();
        let issued = control
            .issue_credential("g1-mcp", &[control::Scope::Read], 1)
            .unwrap();
        let business_opens = Arc::new(AtomicUsize::new(0));
        let observed_opens = Arc::clone(&business_opens);
        let opener_root = root.path().to_path_buf();
        let runtime = BusinessRuntime::start_lazy(root.path().to_path_buf(), "mcp", move || {
            observed_opens.fetch_add(1, AtomicOrdering::SeqCst);
            StoreBootstrap::open_d2_at_root(&opener_root)
        })
        .unwrap();
        let server_calls = Arc::new(AtomicUsize::new(0));
        let observed_server = Arc::clone(&server_calls);
        authenticate_runtime_and_serve(
            control,
            Arc::clone(&runtime),
            issued.token,
            move |_, _, runtime| {
                observed_server.fetch_add(1, AtomicOrdering::SeqCst);
                runtime
                    .shutdown()
                    .map_err(|error| error.code.as_str().to_owned())
            },
        )
        .unwrap();
        assert_eq!(server_calls.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(business_opens.load(AtomicOrdering::SeqCst), 0);

        let failed_root = TestStoreRoot::new();
        let failed_control = control::ControlStore::open_test_root(failed_root.path()).unwrap();
        let failed_server_calls = Arc::new(AtomicUsize::new(0));
        let observed_failed_server = Arc::clone(&failed_server_calls);
        let failed_business_opens = Arc::new(AtomicUsize::new(0));
        let observed_failed_opens = Arc::clone(&failed_business_opens);
        let failed_opener_root = failed_root.path().to_path_buf();
        let failed_runtime =
            BusinessRuntime::start_lazy(failed_root.path().to_path_buf(), "mcp", move || {
                observed_failed_opens.fetch_add(1, AtomicOrdering::SeqCst);
                StoreBootstrap::open_d2_at_root(&failed_opener_root)
            })
            .unwrap();
        // 认证交给配对会话：这里不再因凭证无效退出；业务库仍然不打开。
        authenticate_runtime_and_serve(
            failed_control,
            Arc::clone(&failed_runtime),
            "invalid-token".to_owned(),
            move |_, token, runtime| {
                assert_eq!(token, "invalid-token");
                observed_failed_server.fetch_add(1, AtomicOrdering::SeqCst);
                runtime
                    .shutdown()
                    .map_err(|error| error.code.as_str().to_owned())
            },
        )
        .unwrap();
        assert_eq!(failed_server_calls.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(failed_business_opens.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(
            failed_runtime
                .service()
                .err()
                .expect("shut down runtime refuses service")
                .code,
            ErrorCode::RestoreBusy
        );
    }

    #[test]
    fn exit_shutdown_failure_is_prevented_with_a_stable_visible_message() {
        let decision = decide_exit_shutdown(|| {
            Err(transport::CommandError {
                code: "storage_unavailable".into(),
                detail: "injected close failure".into(),
            })
        });
        match decision {
            ExitShutdownDecision::Prevent(message) => {
                assert!(message.contains("storage_unavailable"));
                assert!(message.contains("业务写入已停止"));
            }
            ExitShutdownDecision::Allow => panic!("shutdown failure must prevent GUI exit"),
        }
        assert!(matches!(
            decide_exit_shutdown(|| Ok(())),
            ExitShutdownDecision::Allow
        ));
    }

    fn wait_for_completions(scheduler: &AutomaticBackupScheduler, expected: u64) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while scheduler.status().completions < expected
            || scheduler.checking.load(Ordering::Acquire)
        {
            assert!(Instant::now() < deadline, "scheduler completion timed out");
            std::thread::yield_now();
        }
    }

    #[test]
    fn production_scheduler_path_maps_startup_foreground_and_periodic_triggers() {
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&calls);
        let scheduler = AutomaticBackupScheduler::with_check(move || {
            observed.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(())
        });
        assert!(scheduler.trigger_startup());
        wait_for_completions(&scheduler, 1);
        assert!(scheduler.trigger_foreground());
        wait_for_completions(&scheduler, 2);
        assert!(scheduler.trigger_periodic());
        wait_for_completions(&scheduler, 3);
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 3);
        assert_eq!(scheduler.status().last_trigger.as_deref(), Some("periodic"));
    }

    #[test]
    fn production_scheduler_published_slot_keeps_retention_warning_until_real_cleanup() {
        let root = tempfile::tempdir().unwrap().keep();
        eprintln!("scheduler retention retained root: {}", root.display());
        let opener_root = root.clone();
        let runtime = BusinessRuntime::start(root.clone(), "gui", move || {
            StoreBootstrap::open_d2_at_root(&opener_root)
        })
        .unwrap();
        let scheduler = AutomaticBackupScheduler::production(Arc::clone(&runtime));
        assert!(scheduler.trigger_startup());
        wait_for_completions(&scheduler, 1);
        let connection = Connection::open(root.join("protection/protection.sqlite3")).unwrap();
        let (id, operation): (String, String) = connection
            .query_row(
                "SELECT backup_id,operation_id FROM automatic_backup_slots WHERE state='published'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let history = || {
            connection.query_row("SELECT outcome,result_canonical,(SELECT count(*) FROM protection_audit WHERE operation_id=?1) FROM protection_operations WHERE operation_id=?1", [&operation], |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?))).unwrap()
        };
        let before = history();
        // This is a durable prepared-state fixture, not a claimed OS exit.
        connection
            .execute(
                "UPDATE backup_artifacts SET storage_state='prune_prepared' WHERE backup_id=?1",
                [&id],
            )
            .unwrap();
        let artifact = root.join("protection/backups").join(&id);
        std::fs::write(
            artifact.join("foreign-object"),
            b"synthetic unknown identity",
        )
        .unwrap();
        for completed in [2, 3] {
            assert!(scheduler.trigger_foreground());
            wait_for_completions(&scheduler, completed);
            assert_eq!(scheduler.status().state, "degraded");
            assert_eq!(
                scheduler.status().last_error_code.as_deref(),
                Some("retention_cleanup_pending")
            );
            assert_eq!(
                history(),
                before,
                "maintenance warning must not rewrite saved receipt or audit"
            );
        }
        std::fs::rename(
            artifact.join("foreign-object"),
            root.join("preserved-foreign-object"),
        )
        .unwrap();
        assert!(scheduler.trigger_periodic());
        wait_for_completions(&scheduler, 4);
        assert_eq!(scheduler.status().state, "ready");
        assert_eq!(scheduler.status().last_error_code, None);
        assert_eq!(
            connection
                .query_row(
                    "SELECT storage_state FROM backup_artifacts WHERE backup_id=?1",
                    [&id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "pruned"
        );
        assert_eq!(history(), before);
        runtime.shutdown().unwrap();
    }

    #[test]
    fn production_scheduler_real_online_backup_drains_before_maintenance_ack() {
        let root = TestStoreRoot::new();
        let root_path = root.path().to_path_buf();
        let opener_root = root_path.clone();
        let runtime = BusinessRuntime::start(root_path.clone(), "gui", move || {
            StoreBootstrap::open_d2_at_root(&opener_root)
        })
        .unwrap();
        let scheduler = AutomaticBackupScheduler::production(Arc::clone(&runtime));
        let probe = s1_io_probe::install(&root_path, "automatic_backup");
        assert!(scheduler.trigger_startup());
        probe.observed.wait();
        assert_eq!(probe.handle_count(), 3);

        let operation_id = uuid::Uuid::new_v4().hyphenated().to_string();
        let mut connection =
            Connection::open(root_path.join("protection/protection.sqlite3")).unwrap();
        let tx = connection.transaction().unwrap();
        tx.execute(
            "INSERT INTO maintenance_sessions(operation_id,state,leader_epoch,leader_id,leader_process_id,leader_process_start_nonce,leader_lease_token,leader_boot_id,leader_lease_until_continuous_ns,handoff_ack_at,requested_at,updated_at) VALUES(?1,'requested',1,'scheduler-probe',?2,'scheduler-start','scheduler-token','scheduler-boot',1,NULL,'2026-09-06T00:00:00.000000Z','2026-09-06T00:00:00.000000Z')",
            params![operation_id, std::process::id() as i64],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO maintenance_participant_acks(operation_id,instance_id,process_id,process_start_nonce,state,inflight_count,close_ack_at) SELECT ?1,instance_id,process_id,process_start_nonce,'draining',0,NULL FROM business_participants WHERE state='active'",
            [&operation_id],
        )
        .unwrap();
        tx.commit().unwrap();
        let before: (String, String) = connection
            .query_row(
                "SELECT bp.state,ack.state FROM business_participants bp JOIN maintenance_participant_acks ack ON ack.instance_id=bp.instance_id WHERE ack.operation_id=?1",
                [&operation_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(before, ("active".into(), "draining".into()));
        probe.resume.wait();
        wait_for_completions(&scheduler, 1);

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let after: (String, String, i64) = connection
                .query_row(
                    "SELECT bp.state,ack.state,ack.inflight_count FROM business_participants bp JOIN maintenance_participant_acks ack ON ack.instance_id=bp.instance_id WHERE ack.operation_id=?1",
                    [&operation_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
            if after == ("closed".into(), "closed".into(), 0) {
                break;
            }
            assert!(Instant::now() < deadline, "scheduler I/O did not drain");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(scheduler.status().state, "ready");
        connection
            .execute(
                "UPDATE maintenance_sessions SET state='rolled_back' WHERE operation_id=?1",
                [&operation_id],
            )
            .unwrap();
        runtime.shutdown().unwrap();
    }

    #[test]
    fn production_scheduler_path_releases_gate_after_error_and_reports_degraded_state() {
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&calls);
        let scheduler = AutomaticBackupScheduler::with_check(move || {
            if observed.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
                Err(WorkbenchError::new(
                    ErrorCode::StorageUnavailable,
                    "synthetic scheduler peer failure",
                ))
            } else {
                Ok(())
            }
        });
        assert!(scheduler.trigger_startup());
        wait_for_completions(&scheduler, 1);
        assert_eq!(scheduler.status().state, "degraded");
        assert_eq!(
            scheduler.status().last_error_code.as_deref(),
            Some("storage_unavailable")
        );
        assert!(!scheduler.status().diagnostic_persisted);
        assert!(scheduler.trigger_foreground());
        wait_for_completions(&scheduler, 2);
        assert_eq!(scheduler.status().state, "ready");
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 2);
    }

    #[test]
    fn production_scheduler_path_rejects_reentry_while_one_check_is_in_flight() {
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let receiver = Arc::new(Mutex::new(release_rx));
        let observed = Arc::clone(&receiver);
        let scheduler = AutomaticBackupScheduler::with_check(move || {
            observed.lock().unwrap().recv().unwrap();
            Ok(())
        });
        assert!(scheduler.trigger_startup());
        assert!(!scheduler.trigger_foreground());
        release_tx.send(()).unwrap();
        wait_for_completions(&scheduler, 1);
        assert_eq!(scheduler.status().attempts, 1);
    }
}

#[cfg(test)]
mod mcp_app_data_dir_tests {
    use super::mcp_app_data_dir;
    use std::path::PathBuf;

    #[test]
    fn uses_the_same_folder_as_the_window_app() {
        let context = super::app_context();
        let identifier = &context.config().identifier;
        assert_eq!(
            mcp_app_data_dir(dirs::data_dir(), identifier),
            dirs::data_dir().map(|dir| dir.join("com.jisi.workbench"))
        );
        assert_eq!(
            mcp_app_data_dir(
                Some(PathBuf::from("/Users/x/Library/Application Support")),
                "id"
            ),
            Some(PathBuf::from("/Users/x/Library/Application Support/id"))
        );
        assert_eq!(mcp_app_data_dir(None, "id"), None);
    }
}
