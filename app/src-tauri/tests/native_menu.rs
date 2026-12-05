// A native NSMenu must be constructed on macOS's main thread, hence no libtest
// harness. MockRuntime only supplies an AppHandle: these are real menu objects.
// No production setup, event loop, window, StoreRoot or application data access.
#[path = "../src/native_menu.rs"]
mod native_menu;

#[cfg(target_os = "macos")]
fn main() {
    use native_menu::{replace_predefined_quit, route_menu_event, GUARDED_QUIT_ID};
    use tauri::menu::{Menu, MenuEvent, MenuItemKind};

    fn entries<R: tauri::Runtime>(menu: &Menu<R>) -> Vec<(String, String, &'static str)> {
        fn collect<R: tauri::Runtime>(
            items: Vec<MenuItemKind<R>>,
            result: &mut Vec<(String, String, &'static str)>,
        ) {
            for item in items {
                let (text, kind) = match &item {
                    MenuItemKind::MenuItem(item) => (item.text().unwrap(), "normal"),
                    MenuItemKind::Submenu(item) => (item.text().unwrap(), "submenu"),
                    MenuItemKind::Predefined(item) => (item.text().unwrap(), "predefined"),
                    _ => panic!("unexpected item in the framework's default menu"),
                };
                result.push((item.id().as_ref().to_owned(), text, kind));
                if let MenuItemKind::Submenu(submenu) = item {
                    collect(submenu.items().unwrap(), result);
                }
            }
        }
        let mut result = Vec::new();
        collect(menu.items().unwrap(), &mut result);
        result
    }

    let app = tauri::test::mock_app();
    let menu = Menu::default(app.handle()).unwrap();
    let before = entries(&menu);
    replace_predefined_quit(app.handle(), &menu).unwrap();
    let after = entries(&menu);
    assert_eq!(before.len(), after.len());
    let differences: Vec<_> = before.iter().zip(&after).filter(|(a, b)| a != b).collect();
    assert_eq!(differences.len(), 1, "only Quit may change");
    let (original, guarded) = differences[0];
    assert_eq!(original.2, "predefined", "reproduce the bypassing original");
    assert_eq!(
        guarded.2, "normal",
        "a listener on predefined Quit is NOT a fix"
    );
    assert_eq!(original.1, guarded.1, "preserve the native Quit label");
    assert_eq!(guarded.0, GUARDED_QUIT_ID);

    let mut exits = Vec::new();
    for (id, _, _) in &after {
        route_menu_event(
            &MenuEvent {
                id: id.as_str().into(),
            },
            |code| exits.push(code),
        );
    }
    assert_eq!(
        exits,
        [0],
        "exactly the constructed Quit routes to request_exit"
    );
    route_menu_event(
        &MenuEvent {
            id: original.0.as_str().into(),
        },
        |_| panic!("the old predefined ID must not be a second exit route"),
    );
    assert!(
        replace_predefined_quit(app.handle(), &menu).is_err(),
        "missing predefined Quit fails closed"
    );

    let production_menu = native_menu::build_menu(app.handle()).unwrap();
    assert_eq!(
        entries(&production_menu)
            .iter()
            .filter(|(id, _, kind)| id == GUARDED_QUIT_ID && *kind == "normal")
            .count(),
        1
    );
    // Compile-check the actual production builder wiring without installing its
    // menu or running it. Source routing and real menu construction share code.
    let _builder = native_menu::configure(tauri::test::mock_builder());
    println!("native_menu: real default counterexample, guarded construction, preserved items, route and fail-closed checks PASS");
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("native_menu: macOS-only native constructor probe skipped");
}
