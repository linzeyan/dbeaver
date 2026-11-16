//! V7 finding 5: the Settings window follows the main window's theme. A window of its own reads
//! "light" from a fresh `Palette`, so `System` under a dark main window used to open light.
mod ui_common;
use dbclient_desktop::app::Theme;
use slint::ComponentHandle;
use ui_common::*;

#[test]
fn settings_opens_dark_when_the_main_window_is_dark_under_system() {
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    // The stored setting is System (0); the system the main window saw is dark.
    ui.global::<Theme>().set_system_dark(true);
    settle();
    assert!(
        ui.global::<Theme>().get_dark(),
        "precondition: main is dark"
    );
    ui.invoke_show_settings();
    settle();
    assert_eq!(started.settings_window_dark(), Some(true));
}
