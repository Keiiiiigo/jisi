use tauri::{Builder, Runtime};

#[cfg(target_os = "macos")]
use tauri::menu::{Menu, MenuEvent, MenuItem, MenuItemKind, PredefinedMenuItem};

#[cfg(target_os = "macos")]
pub(crate) const GUARDED_QUIT_ID: &str = "jisi.guarded-quit";

pub(crate) fn configure<R: Runtime>(builder: Builder<R>) -> Builder<R> {
    #[cfg(target_os = "macos")]
    let builder = builder.menu(build_menu).on_menu_event(|app, event| {
        route_menu_event(&event, |code| app.exit(code));
    });
    builder
}

#[cfg(target_os = "macos")]
pub(crate) fn build_menu<R: Runtime>(app: &tauri::AppHandle<R>) -> tauri::Result<Menu<R>> {
    let menu = Menu::default(app)?;
    replace_predefined_quit(app, &menu)?;
    Ok(menu)
}

#[cfg(target_os = "macos")]
pub(crate) fn replace_predefined_quit<R: Runtime>(
    app: &tauri::AppHandle<R>,
    menu: &Menu<R>,
) -> tauri::Result<()> {
    // macOS's predefined Quit sends `terminate:` directly, bypassing Tauri's
    // ExitRequested (and our draft-flush gate). Keep every other default item.
    // A fresh predefined item supplies the platform's localized/default label;
    // it is never attached to the menu.
    let quit_text = PredefinedMenuItem::quit(app, None)?.text()?;
    let mut candidates = Vec::new();
    for item in menu.items()? {
        if let MenuItemKind::Submenu(submenu) = item {
            for (position, child) in submenu.items()?.into_iter().enumerate() {
                if let MenuItemKind::Predefined(predefined) = child {
                    if predefined.text()? == quit_text {
                        candidates.push((submenu.clone(), position, predefined));
                    }
                }
            }
        }
    }
    if candidates.len() != 1 {
        // Do not silently ship an unguarded exit if the framework menu changes.
        return Err(std::io::Error::other("expected one native Quit menu item").into());
    }
    let (submenu, position, predefined) = candidates.remove(0);
    let quit = MenuItem::with_id(app, GUARDED_QUIT_ID, quit_text, true, Some("CmdOrCtrl+Q"))?;
    submenu.remove(&predefined)?;
    submenu.insert(&quit, position)?;
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) fn route_menu_event(event: &MenuEvent, request_exit: impl FnOnce(i32)) {
    if event.id().as_ref() == GUARDED_QUIT_ID {
        // AppHandle::exit emits ExitRequested; only the existing gate may
        // approve it after all live windows acknowledge their final revision.
        request_exit(0);
    }
}
