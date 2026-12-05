//! Route normal macOS Dock termination to the same asynchronous exit gate as
//! the application menu. Never approve termination inside Cocoa's callback.
use tauri::{AppHandle, Runtime};

pub(crate) fn install<R: Runtime>(
    app: &AppHandle<R>,
    request_exit: impl Fn() -> std::io::Result<()> + Send + Sync + 'static,
) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let _ = app;
        macos::install_route(request_exit)?;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, request_exit);
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) mod macos {
    use objc2::{
        class, msg_send,
        runtime::{AnyClass, AnyObject, ClassBuilder, Sel},
        sel,
    };
    use std::{io, panic::AssertUnwindSafe, sync::OnceLock};

    const TERMINATE_CANCEL: usize = 0; // AppKit NSTerminateCancel (NSUInteger).
    const DELEGATE_CLASS: &std::ffi::CStr = c"TaoAppDelegateParent";
    const GUARDED_CLASS: &std::ffi::CStr = c"JisiGuardedTaoAppDelegate";

    struct Route {
        // Identity only, never dereferenced. Cocoa owns the application, and Tao
        // retains this exact delegate until its event loop is destroyed.
        application: usize,
        delegate: usize,
        request_exit: Box<dyn Fn() -> io::Result<()> + Send + Sync>,
    }

    // One native application/event loop per process. No global method swizzle,
    // class-wide mutation of Tao, or replacement delegate with lost ivars.
    static ROUTE: OnceLock<Route> = OnceLock::new();

    extern "C" fn should_terminate(
        delegate: &AnyObject,
        _selector: Sel,
        application: *mut AnyObject,
    ) -> usize {
        if let Some(route) = ROUTE.get() {
            if route.delegate == delegate as *const AnyObject as usize
                && route.application == application as usize
                // SAFETY: pthread_main_np has no preconditions.
                && unsafe { libc::pthread_main_np() } == 1
            {
                // No Rust unwind may cross Cocoa. This callback only dispatches
                // a request; GuiExitGate remains the sole approval authority.
                match std::panic::catch_unwind(AssertUnwindSafe(|| (route.request_exit)())) {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        eprintln!("Dock exit request was not delivered: {error}");
                    }
                    Err(_) => {
                        eprintln!("Dock exit request panicked; native termination cancelled");
                    }
                }
            }
        }
        TERMINATE_CANCEL
    }

    pub(crate) fn install_route(
        request_exit: impl Fn() -> io::Result<()> + Send + Sync + 'static,
    ) -> io::Result<()> {
        // SAFETY: querying the current thread does not access AppKit.
        if unsafe { libc::pthread_main_np() } != 1 {
            return Err(io::Error::other(
                "Dock exit protection requires the main thread",
            ));
        }
        // SAFETY: AppKit is linked by Tauri. GUI setup runs after Tao creates
        // NSApplication and its retained delegate, on this main thread.
        unsafe {
            let application: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let application_ref = application.as_ref().ok_or_else(|| {
                io::Error::other("Dock exit protection: NSApplication is unavailable")
            })?;
            let delegate: *mut AnyObject = msg_send![application_ref, delegate];
            let delegate_ref = delegate.as_ref().ok_or_else(|| {
                io::Error::other("Dock exit protection: application delegate is missing")
            })?;
            let original = delegate_ref.class();
            // Locked Tao 0.35.3 has this exact class and no terminate decision.
            // A framework/delegate change must be reviewed, never silently
            // override somebody else's termination policy.
            if original.name() != DELEGATE_CLASS
                || original
                    .instance_method(sel!(applicationShouldTerminate:))
                    .is_some()
                || ROUTE.get().is_some()
            {
                return Err(io::Error::other(
                    "Dock exit protection: unsupported delegate or termination selector",
                ));
            }
            let mut builder = ClassBuilder::new(GUARDED_CLASS, original).ok_or_else(|| {
                io::Error::other("Dock exit protection: guarded class already exists")
            })?;
            // NSUInteger applicationShouldTerminate:(NSApplication *). No
            // ivars, other overrides, or new ownership/deallocation behavior.
            builder.add_method(
                sel!(applicationShouldTerminate:),
                should_terminate as extern "C" fn(_, _, _) -> _,
            );
            let guarded = builder.register();
            validate_layout(original, guarded)?;
            ROUTE
                .set(Route {
                    application: application as usize,
                    delegate: delegate as usize,
                    request_exit: Box::new(request_exit),
                })
                .map_err(|_| io::Error::other("Dock exit protection is already installed"))?;
            // SAFETY: verified subclass, identical layout, sole new compatible
            // selector; this instance is only mutated on the AppKit thread.
            let previous = AnyObject::set_class(delegate_ref, guarded);
            assert_eq!(
                previous, original,
                "application delegate changed during installation"
            );
            // Refresh AppKit's optional-delegate-selector cache. Tao continues
            // to own the SAME retained instance throughout this synchronous
            // main-thread operation; no replacement delegate is allocated.
            let nil: *mut AnyObject = std::ptr::null_mut();
            let _: () = msg_send![application_ref, setDelegate: nil];
            let _: () = msg_send![application_ref, setDelegate: delegate];
        }
        Ok(())
    }

    fn validate_layout(original: &AnyClass, guarded: &AnyClass) -> io::Result<()> {
        if guarded.superclass() != Some(original)
            || guarded.instance_size() != original.instance_size()
        {
            return Err(io::Error::other(
                "Dock exit protection: incompatible delegate layout",
            ));
        }
        Ok(())
    }
}
