// AppKit requires the process main thread, hence harness=false. Each scenario
// owns a fresh child process: no Tauri production setup, windows, data or roots.
#[allow(dead_code)]
#[path = "../src/native_dock_exit.rs"]
mod native_dock_exit;

#[cfg(target_os = "macos")]
fn main() {
    use objc2::{
        class, msg_send,
        rc::Retained,
        runtime::{AnyObject, ClassBuilder, Sel},
        sel,
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    let scenario = std::env::args().nth(1);
    if scenario.is_none() {
        for (name, marker) in [
            ("unguarded", false),
            ("selector-conflict", true),
            ("guarded", true),
            ("dispatch-failed", true),
        ] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .arg(name)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{name}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&output.stdout).contains("SCENARIO_PASS"), marker,
                "{name}: unguarded terminate must exit before its marker; guarded terminate must return");
            println!("native_dock_exit: {name} PASS");
        }
        return;
    }

    extern "C" fn inherited_probe(_: &AnyObject, _: Sel) -> usize {
        777
    }
    extern "C" fn existing_policy(_: &AnyObject, _: Sel, _: *mut AnyObject) -> usize {
        0
    }

    // SAFETY: this synthetic process's main thread owns NSApplication and
    // retains its delegate; signatures match the declared Cocoa selectors.
    unsafe {
        let application: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let nil: *mut AnyObject = std::ptr::null_mut();
        let _: () = msg_send![application, setDelegate: nil];
        assert!(
            native_dock_exit::macos::install_route(|| Ok(())).is_err(),
            "missing delegate fails closed"
        );
        let unrelated: Retained<AnyObject> = msg_send![class!(NSObject), new];
        let _: () = msg_send![application, setDelegate: &*unrelated];
        assert!(
            native_dock_exit::macos::install_route(|| Ok(())).is_err(),
            "unknown delegate fails closed"
        );
        assert_eq!(
            unrelated.class(),
            class!(NSObject),
            "do not mutate unknown delegate"
        );

        let mut builder = ClassBuilder::new(c"TaoAppDelegateParent", class!(NSResponder)).unwrap();
        builder.add_ivar::<usize>(c"syntheticState");
        builder.add_method(
            sel!(jisiSyntheticProbe),
            inherited_probe as extern "C" fn(_, _) -> _,
        );
        if scenario.as_deref() == Some("selector-conflict") {
            builder.add_method(
                sel!(applicationShouldTerminate:),
                existing_policy as extern "C" fn(_, _, _) -> _,
            );
        }
        let original = builder.register();
        let delegate: Retained<AnyObject> = msg_send![original, new];
        let _: () = msg_send![application, setDelegate: &*delegate];
        if scenario.as_deref() == Some("selector-conflict") {
            assert!(native_dock_exit::macos::install_route(|| Ok(())).is_err());
            assert_eq!(
                delegate.class(),
                original,
                "preexisting policy must not be replaced"
            );
            println!("SCENARIO_PASS");
            return;
        }
        if scenario.as_deref() == Some("unguarded") {
            let _: () = msg_send![application, terminate: nil];
            println!("SCENARIO_PASS"); // Must never be reached without a gate.
            return;
        }

        assert!(
            std::thread::spawn(|| native_dock_exit::macos::install_route(|| Ok(())).is_err())
                .join()
                .unwrap(),
            "installation off the main thread must fail before touching Cocoa"
        );
        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        native_dock_exit::macos::install_route(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            if scenario.as_deref() == Some("dispatch-failed") {
                return Err(std::io::Error::other("synthetic queue failure"));
            }
            Ok(())
        })
        .unwrap();
        let installed: *const AnyObject = msg_send![application, delegate];
        assert_eq!(
            installed, &*delegate as *const AnyObject,
            "same instance and ivars retained"
        );
        assert_eq!(delegate.class().superclass(), Some(original));
        assert_eq!(delegate.class().instance_size(), original.instance_size());
        assert!(
            original
                .instance_method(sel!(applicationShouldTerminate:))
                .is_none(),
            "no global Tao swizzle"
        );
        let inherited: usize = msg_send![&*delegate, jisiSyntheticProbe];
        assert_eq!(inherited, 777, "all unrelated delegate behavior inherited");
        assert!(native_dock_exit::macos::install_route(|| panic!("duplicate route")).is_err());

        // Calling NSApplication's REAL terminate (not just our Rust handler)
        // must return, including repeated Dock requests. AppKit has cached the
        // delegate since before installation, exercising selector-cache refresh.
        for expected in 1..=2 {
            let _: () = msg_send![application, terminate: nil];
            assert_eq!(count.load(Ordering::SeqCst), expected);
        }
        let cancelled: usize = msg_send![&*delegate, applicationShouldTerminate: nil];
        assert_eq!(cancelled, 0);
        assert_eq!(
            count.load(Ordering::SeqCst),
            2,
            "wrong application must not dispatch"
        );
        let _: () = msg_send![application, setDelegate: nil];
        println!("SCENARIO_PASS");
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("native_dock_exit: macOS-only AppKit probe skipped");
}
