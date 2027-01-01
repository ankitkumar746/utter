use std::time::{Duration, Instant};

use super::guide::{
    DOWN, Front, GAP, Look, Next, PAD, WIDTH, Watch, beside, has, main_window, screen, screen_of,
};
use super::layout::{Piece, Rect};
use super::screen::place_screen;
use super::setup::{Line, Part, Screen};
use super::tests::{FakeRuler, tidy};
use super::{Permission, Press};

const SCREEN: Rect = rect(0.0, 25.0, 1470.0, 860.0);
const BOX: (f64, f64) = (WIDTH, 300.0);

const fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect { x, y, w, h }
}

fn words(s: &Screen) -> String {
    format!("{s:?}")
}

fn numbered(s: &Screen) -> Vec<&'static str> {
    let lines = s.parts.iter().flat_map(|p| match p {
        Part::Lines(l) => l.clone(),
        _ => Vec::new(),
    });
    lines
        .filter_map(|l| match l {
            Line::Numbered(steps) => Some(steps),
            _ => None,
        })
        .flatten()
        .collect()
}

/// The one button of the box.
fn button(s: &Screen) -> &'static str {
    let Some(Part::Lines(lines)) = s.parts.last() else {
        panic!("{s:?}");
    };
    let Some(Line::Buttons(buttons)) = lines.last() else {
        panic!("{lines:?}");
    };
    assert_eq!(buttons.len(), 1);
    buttons[0].label
}

#[test]
fn only_the_two_that_need_clicks_in_settings_have_a_box() {
    assert!(!has(Permission::Mic), "macOS has its own window for it");
    assert!(has(Permission::Keys) && has(Permission::Paste));
}

#[test]
fn the_steps_name_what_is_on_screen() {
    let keys = screen(Permission::Keys, true, false);
    assert!(words(&keys).contains("Input Monitoring"));
    let paste = numbered(&screen(Permission::Paste, true, false));
    assert!(paste[0].contains("**+**"), "{paste:?}");
    assert!(paste.iter().any(|s| s.contains("**Choose Apps**")));
    assert!(paste.last().expect("steps").contains("**Always**"));
    // Before macOS 27.3 there is only a switch.
    let old = screen(Permission::Paste, false, false);
    assert!(words(&old).contains("Accessibility"));
    assert!(!words(&old).contains("Choose Apps"));
}

#[test]
fn each_app_can_stay_at_ask_first() {
    let paste = numbered(&screen(Permission::Paste, true, false));
    let choice = paste.last().expect("steps");
    // macOS starts with this one. It asks nothing then: utter can only copy.
    assert!(choice.contains("**Ask First**") && choice.contains("press ⌘V yourself"));
    assert!(choice.contains("**Always**") && choice.contains("utter pastes"));
}

#[test]
fn once_allowed_the_steps_stay_with_a_tick_below() {
    for what in [Permission::Keys, Permission::Paste] {
        for chosen_apps in [true, false] {
            let before = screen(what, chosen_apps, false);
            let done = screen(what, chosen_apps, true);
            assert_eq!(numbered(&done), numbered(&before));
            assert!(words(&done).contains("Sign(Good, \"**Done"), "{done:?}");
            assert!(!words(&done).contains("Waiting for you"));
            assert_eq!((button(&before), button(&done)), ("Close", "Done"));
        }
    }
    // One app is enough for macOS, but perhaps not for the user.
    let more = "To add more apps";
    assert!(words(&screen(Permission::Paste, true, true)).contains(more));
    assert!(!words(&screen(Permission::Paste, false, true)).contains(more));
    assert!(!words(&screen(Permission::Keys, true, true)).contains(more));
}

#[test]
fn everything_fits_in_the_box() {
    for what in [Permission::Keys, Permission::Paste] {
        for (chosen_apps, done) in [(true, false), (false, false), (true, true), (false, true)] {
            let placed = place_screen(&screen(what, chosen_apps, done), WIDTH, PAD, &FakeRuler);
            tidy(&placed.pieces, WIDTH, placed.height);
            let close = placed
                .pieces
                .iter()
                .any(|(_, p)| matches!(p, Piece::Button(b, _) if b.press == Press::Answer(false)));
            assert!(close, "it can always be closed");
        }
    }
}

#[test]
fn it_stands_beside_the_window_where_there_is_room() {
    let right = beside(rect(300.0, 100.0, 715.0, 600.0), SCREEN, BOX);
    assert_eq!(right, (300.0 + 715.0 + GAP, 100.0 + DOWN));
    let left = beside(rect(740.0, 100.0, 715.0, 600.0), SCREEN, BOX);
    assert_eq!(left, (740.0 - GAP - WIDTH, 100.0 + DOWN));
}

#[test]
fn it_never_leaves_the_screen() {
    for window in [
        rect(0.0, 25.0, 1470.0, 860.0),
        rect(300.0, 800.0, 715.0, 600.0),
        rect(-400.0, -50.0, 715.0, 600.0),
        rect(1300.0, 700.0, 715.0, 600.0),
    ] {
        let (x, y) = beside(window, SCREEN, BOX);
        assert!(x >= SCREEN.x && x + BOX.0 <= SCREEN.x + SCREEN.w, "{x}");
        assert!(y >= SCREEN.y && y + BOX.1 <= SCREEN.y + SCREEN.h, "{y}");
    }
}

#[test]
fn it_goes_to_the_screen_that_settings_is_on() {
    let second = rect(1470.0, 0.0, 1920.0, 1080.0);
    let screens = [SCREEN, second];
    assert_eq!(
        screen_of(rect(1400.0, 100.0, 715.0, 600.0), &screens),
        Some(second)
    );
    assert_eq!(
        screen_of(rect(100.0, 100.0, 715.0, 600.0), &screens),
        Some(SCREEN)
    );
    // Somewhere else, as while screens change.
    assert_eq!(
        screen_of(rect(9000.0, 9000.0, 10.0, 10.0), &screens),
        Some(SCREEN)
    );
    assert_eq!(screen_of(SCREEN, &[]), None);
}

#[test]
fn of_several_windows_the_big_ordinary_one_counts() {
    let main = rect(300.0, 100.0, 715.0, 600.0);
    let windows = [
        (25, rect(0.0, 0.0, 1470.0, 900.0)),
        (0, rect(400.0, 200.0, 260.0, 180.0)),
        (0, main),
    ];
    assert_eq!(main_window(&windows), Some(main));
    assert_eq!(main_window(&windows[..1]), None);
}

const WINDOW: Rect = rect(300.0, 100.0, 715.0, 600.0);

fn there(front: Front) -> Look {
    Look {
        runs: true,
        window: Some(WINDOW),
        front,
        allowed: false,
    }
}

fn after(start: Instant, secs: u64) -> Instant {
    start + Duration::from_secs(secs)
}

#[test]
fn it_waits_for_settings_to_open_but_not_for_ever() {
    let start = Instant::now();
    let mut w = Watch::new(Permission::Keys, start);
    let nothing = Look {
        runs: false,
        window: None,
        ..there(Front::Other)
    };
    assert_eq!(w.look(after(start, 3), nothing), Next::Hide);
    assert_eq!(
        w.look(after(start, 4), there(Front::Settings)),
        Next::Show(WINDOW)
    );
    let mut w = Watch::new(Permission::Keys, start);
    // The user may read macOS's own question first.
    assert_eq!(w.look(after(start, 50), nothing), Next::Hide);
    assert_eq!(w.look(after(start, 60), nothing), Next::Close);
}

#[test]
fn it_is_there_only_while_settings_is_in_front() {
    let start = Instant::now();
    let mut w = Watch::new(Permission::Paste, start);
    assert_eq!(w.look(start, there(Front::Settings)), Next::Show(WINDOW));
    assert_eq!(w.look(start, there(Front::Other)), Next::Hide);
    // macOS asks for the password: the steps stay.
    assert_eq!(w.look(start, there(Front::Settings)), Next::Show(WINDOW));
    assert_eq!(w.look(start, there(Front::System)), Next::Show(WINDOW));
    // A question that came up in another app is not about these steps.
    assert_eq!(w.look(start, there(Front::Other)), Next::Hide);
    assert_eq!(w.look(start, there(Front::System)), Next::Hide);
    // In the Dock or on another desktop, for however long.
    let away = Look {
        window: None,
        ..there(Front::Other)
    };
    assert_eq!(w.look(after(start, 600), away), Next::Hide);
    assert_eq!(
        w.look(after(start, 601), there(Front::Settings)),
        Next::Show(WINDOW)
    );
}

#[test]
fn it_goes_when_settings_quits() {
    let start = Instant::now();
    let mut w = Watch::new(Permission::Paste, start);
    w.look(start, there(Front::Settings));
    let quit = Look {
        runs: false,
        window: None,
        ..there(Front::Other)
    };
    assert_eq!(w.look(after(start, 1), quit), Next::Close);
}

#[test]
fn once_allowed_it_stays_while_settings_is_in_front() {
    let start = Instant::now();
    let mut w = Watch::new(Permission::Paste, start);
    let allowed = |front| Look {
        allowed: true,
        ..there(front)
    };
    assert_eq!(w.look(start, allowed(Front::Settings)), Next::Show(WINDOW));
    // The user may add more apps, however long that takes, and try one in between.
    for (secs, front) in [(3600, Front::Settings), (3601, Front::System)] {
        assert_eq!(
            w.look(after(start, secs), allowed(front)),
            Next::Show(WINDOW)
        );
    }
    assert_eq!(
        w.look(after(start, 3610), allowed(Front::Other)),
        Next::Hide
    );
    assert_eq!(
        w.look(after(start, 3660), allowed(Front::Other)),
        Next::Hide
    );
    assert_eq!(
        w.look(after(start, 3665), allowed(Front::Settings)),
        Next::Show(WINDOW)
    );
    // The minute starts anew.
    assert_eq!(
        w.look(after(start, 3670), allowed(Front::Other)),
        Next::Hide
    );
    assert_eq!(
        w.look(after(start, 3729), allowed(Front::Other)),
        Next::Hide
    );
}

#[test]
fn once_allowed_it_is_over_when_the_user_went_on() {
    let start = Instant::now();
    let away = [
        there(Front::Other),
        // In the Dock.
        Look {
            window: None,
            ..there(Front::Settings)
        },
    ];
    for away in away {
        let mut w = Watch::new(Permission::Paste, start);
        w.look(start, there(Front::Settings));
        // Not allowed yet: the user may still come back to the steps.
        assert_eq!(w.look(after(start, 1), away), Next::Hide);
        assert_eq!(w.look(after(start, 900), away), Next::Hide);
        // Allowed: utter does not go on looking for ever.
        let away = Look {
            allowed: true,
            ..away
        };
        assert_eq!(w.look(after(start, 901), away), Next::Hide);
        assert_eq!(w.look(after(start, 961), away), Next::Close);
    }
}
