//! T033: explicit launch consent and the local-execution disclosure.

use aveloop::application::launch::{LaunchConsent, DISCLOSURE};
use aveloop::presentation::workspace::Workspace;
use gpui_kit::{
    px, size, AppContext as _, Bounds, Point, TestAppContext, WindowBounds, WindowOptions,
};

#[test]
fn the_gate_blocks_until_consent_is_granted() {
    let mut consent = LaunchConsent::new();
    assert!(!consent.is_granted());
    assert_eq!(consent.require(), Err(DISCLOSURE));

    consent.grant();

    assert!(consent.is_granted());
    assert_eq!(consent.require(), Ok(()));
}

#[test]
fn the_disclosure_states_local_execution_and_the_absence_of_a_sandbox() {
    let text = DISCLOSURE.to_lowercase();

    assert!(text.contains("locally"), "{DISCLOSURE}");
    assert!(text.contains("permissions"), "{DISCLOSURE}");
    assert!(text.contains("not a sandbox"), "{DISCLOSURE}");
}

#[gpui_kit::test]
fn the_workspace_starts_without_consent_and_records_it(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);

    let bounds = Bounds {
        origin: Point::default(),
        size: size(px(900.), px(600.)),
    };
    let (window_handle, workspace) = cx.update(|cx| {
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            cx,
            |window, cx| cx.new(|cx| Workspace::new(window, cx)),
        )
        .expect("open test window")
    });

    cx.update_window(window_handle, |_, _, cx| {
        workspace.read_with(cx, |workspace, _| {
            assert!(!workspace.launch_consent().is_granted());
        });

        workspace.update(cx, |workspace, cx| {
            workspace.grant_launch_consent(cx);
        });

        workspace.read_with(cx, |workspace, _| {
            assert!(workspace.launch_consent().is_granted());
        });
    })
    .unwrap();
}
