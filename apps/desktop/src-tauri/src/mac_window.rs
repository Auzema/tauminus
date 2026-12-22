// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The main window's frame on macOS. The window keeps the system frame, with
//! a transparent title bar under the page (`titleBarStyle: Overlay` in
//! `tauri.macos.conf.json`), so it has the rounded corners and shadow of
//! every Mac window. Its traffic lights are hidden: the header draws its own,
//! which follow the Close and Minimize settings (spec 10-R11).

#![expect(
    unsafe_code,
    reason = "AppKit through objc2, whose window handle is a raw pointer"
)]

use objc2_app_kit::{NSWindow, NSWindowButton, NSWindowCollectionBehavior};
use tauri::menu::{Menu, MenuBuilder, MenuItemBuilder, SubmenuBuilder, WINDOW_SUBMENU_ID};
use tauri::{App, AppHandle, Manager, Runtime, WebviewWindow};

/// The app menu: macOS's usual one without Close Window. With the system
/// frame its Cmd+W would hide the window to the tray (the close request),
/// where the frameless window never answered it. Edit stays, so copy, paste
/// and undo keep their shortcuts in the page. Quit is a plain item that asks
/// first ([`crate::lifecycle::on_app_menu_event`]): `AppKit`'s own `terminate:`
/// would end the app with no Quit confirmation. Window carries Tauri's id, so
/// macOS treats it as the Window menu. No Full Screen either: see
/// [`hide_main_traffic_lights`].
///
/// # Errors
/// A menu item could not be built.
pub(crate) fn app_menu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
    let app_name = &app.package_info().name;
    let quit =
        MenuItemBuilder::with_id(crate::lifecycle::APP_MENU_QUIT, format!("Quit {app_name}"))
            .accelerator("CmdOrCtrl+Q")
            .build(app)?;
    let name = SubmenuBuilder::new(app, app_name)
        .about(None)
        .separator()
        .services()
        .separator()
        .hide()
        .hide_others()
        .show_all()
        .separator()
        .item(&quit)
        .build()?;
    let edit = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()?;
    let window = SubmenuBuilder::with_id(app, WINDOW_SUBMENU_ID, "Window")
        .minimize()
        .maximize()
        .build()?;
    MenuBuilder::new(app)
        .items(&[&name, &edit, &window])
        .build()
}

/// Hides the main window's traffic lights once setup has built it, and keeps
/// it out of full screen. Hiding to the tray orders a full-screen window out
/// without leaving its Space, which stays behind black. Only setup creates
/// the main window (the tray and a second launch show it), and setup runs on
/// the main thread `AppKit` needs.
pub(crate) fn hide_main_traffic_lights<R: Runtime>(app: &App<R>) {
    if let Some(window) = app.get_webview_window("main") {
        hide_traffic_lights(&window);
        no_full_screen(&window);
    }
}

/// Refuses native full screen, so a system shortcut such as Ctrl+Cmd+F
/// leaves the window as it is.
fn no_full_screen<R: Runtime>(window: &WebviewWindow<R>) {
    let Ok(ns_window) = window.ns_window() else {
        return;
    };
    // SAFETY: as in `hide_traffic_lights`: the live window, on the main thread.
    let ns_window = unsafe { &*ns_window.cast::<NSWindow>() };
    let behavior = ns_window.collectionBehavior();
    ns_window.setCollectionBehavior(
        (behavior - NSWindowCollectionBehavior::FullScreenPrimary)
            | NSWindowCollectionBehavior::FullScreenNone,
    );
}

/// Hides the traffic lights again on a resize, after which macOS can show them.
pub(crate) fn on_event<R: Runtime>(window: &WebviewWindow<R>, event: &tauri::WindowEvent) {
    if let tauri::WindowEvent::Resized(_) = event {
        hide_traffic_lights(window);
    }
}

/// Hides the window's close, minimize and zoom buttons. macOS shows them
/// again after some changes, such as leaving full screen, so this runs on
/// each resize as well as once the window is built.
pub(crate) fn hide_traffic_lights<R: Runtime>(window: &WebviewWindow<R>) {
    let Ok(ns_window) = window.ns_window() else {
        return;
    };
    // SAFETY: Tauri returns the window's live `NSWindow`, and window events
    // and setup run on the main thread, where AppKit may be used.
    let ns_window = unsafe { &*ns_window.cast::<NSWindow>() };
    for kind in [
        NSWindowButton::CloseButton,
        NSWindowButton::MiniaturizeButton,
        NSWindowButton::ZoomButton,
    ] {
        if let Some(button) = ns_window.standardWindowButton(kind) {
            button.setHidden(true);
        }
    }
}
