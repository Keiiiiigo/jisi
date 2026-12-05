use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};

pub(crate) struct S1IoProbe {
    root: PathBuf,
    kind: &'static str,
    pub(crate) observed: Barrier,
    pub(crate) resume: Barrier,
    handles: AtomicUsize,
}

static ACTIVE: Mutex<Vec<Arc<S1IoProbe>>> = Mutex::new(Vec::new());

pub(crate) fn install(root: &Path, kind: &'static str) -> Arc<S1IoProbe> {
    let probe = Arc::new(S1IoProbe {
        root: root.to_path_buf(),
        kind,
        observed: Barrier::new(2),
        resume: Barrier::new(2),
        handles: AtomicUsize::new(0),
    });
    ACTIVE.lock().unwrap().push(Arc::clone(&probe));
    probe
}

pub(crate) fn wait(root: &Path, kind: &'static str, handles: usize) {
    let probe = ACTIVE.lock().ok().and_then(|slots| {
        slots
            .iter()
            .rev()
            .find(|probe| probe.root == root && probe.kind == kind)
            .cloned()
    });
    let Some(probe) = probe else {
        return;
    };
    probe.handles.store(handles, Ordering::Release);
    probe.observed.wait();
    probe.resume.wait();
}

impl S1IoProbe {
    pub(crate) fn handle_count(&self) -> usize {
        self.handles.load(Ordering::Acquire)
    }
}
