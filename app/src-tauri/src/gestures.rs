//! Three-finger touchpad swipes.
//!
//! Webviews only see two-finger swipes (as wheel events), so a three-finger
//! swipe has to be caught by the native window. GTK delivers it as a touchpad
//! swipe event on Wayland when the desktop doesn't claim three fingers for
//! itself; we total the travel and emit `hex://swipe3` with `{dx, dy}` once it
//! passes a threshold (either axis). macOS and Windows keep three-finger swipes for the system, so
//! there's nothing to catch there.

use tauri::WebviewWindow;

#[cfg(target_os = "linux")]
pub fn install(window: &WebviewWindow) {
    use gtk::gdk::{EventMask, EventTouchpadSwipe, EventType};
    use gtk::glib::Propagation;
    use gtk::prelude::*;
    use std::cell::Cell;
    use tauri::Emitter;

    /// Travel (GDK touchpad units, roughly px) before the swipe fires.
    const THRESHOLD: f64 = 80.0;

    let Ok(gtk_window) = window.gtk_window() else {
        return;
    };
    gtk_window.add_events(EventMask::TOUCHPAD_GESTURE_MASK);
    let handle = window.clone();
    // Travel so far, and whether this gesture already fired.
    let travel = Cell::new((0.0f64, 0.0f64));
    let fired = Cell::new(false);
    gtk_window.connect_event(move |_, ev| {
        if ev.event_type() != EventType::TouchpadSwipe {
            return Propagation::Proceed;
        }
        let Some(swipe) = ev.downcast_ref::<EventTouchpadSwipe>() else {
            return Propagation::Proceed;
        };
        if swipe.n_fingers() != 3 {
            return Propagation::Proceed;
        }
        // gdk 0.18 only exposes "phase != BEGIN" (`is_phase`), which is all we
        // need: reset on begin, fire once mid-gesture, ignore end/cancel.
        if !swipe.is_phase() {
            travel.set((0.0, 0.0));
            fired.set(false);
            return Propagation::Stop;
        }
        let (x, y) = travel.get();
        let (dx, dy) = swipe.delta();
        let (x, y) = (x + dx, y + dy);
        travel.set((x, y));
        if !fired.get() && x.abs().max(y.abs()) >= THRESHOLD {
            fired.set(true);
            let _ = handle.emit("hex://swipe3", serde_json::json!({ "dx": x, "dy": y }));
        }
        Propagation::Stop
    });
}

#[cfg(not(target_os = "linux"))]
pub fn install(_window: &WebviewWindow) {}
