// A local AppKit monitor sees the wheel before the native browser, a terminal,
// or a transcript consumes it. Its lifetime is the enclosing scroll element's.
use block2::RcBlock;
use gpui_kit::{point, px, App, Context, ScrollHandle, SharedString, Subscription, Window};
use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
use objc2_core_foundation::CGPoint;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

const KEY_DOWN: usize = 10;
const KEY_UP: usize = 11;
const WHEEL: usize = 22;
const ESCAPE: u16 = 53;
const F18: u16 = 79;

const SHORTCUT_FLAGS: usize = 0x1e0000; // shift, control, option, command

#[derive(Default)]
struct Gesture<T> {
    down: Option<T>,
    scrolled: bool,
    momentum: bool,
}
impl<T> Gesture<T> {
    fn press(&mut self, event: T) {
        self.down = Some(event);
        self.scrolled = false;
    }
    // A fresh gesture after release belongs to the tile. Keep the inertial
    // tail of a page flick with the page so it can't scroll a second view.
    fn wheel(&mut self, inside: bool, dy: f32, momentum: bool) -> bool {
        if momentum {
            return self.momentum;
        }
        if dy == 0. {
            return self.down.is_some() && inside;
        }
        self.momentum = self.down.is_some() && inside;
        self.scrolled |= self.momentum;
        self.momentum
    }
    fn release(&mut self) -> Option<T> {
        self.down.take().filter(|_| !self.scrolled)
    }
}

type Press = (Retained<AnyObject>, usize);
struct Monitor {
    token: Option<Retained<AnyObject>>,
    enabled: Rc<Cell<bool>>,
    gesture: Rc<RefCell<Gesture<Press>>>,
    _activation: Subscription,
}

impl Drop for Monitor {
    fn drop(&mut self) {
        if let Some(token) = &self.token {
            unsafe {
                let _: () = msg_send![class!(NSEvent), removeMonitor: &**token];
            }
        }
    }
}

fn next_y(y: f32, delta: f32, max: f32) -> f32 {
    (y + delta).clamp(-max.max(0.), 0.)
}

pub fn bind(
    id: &str,
    key: &str,
    handle: &ScrollHandle,
    enabled: bool,
    window: &mut Window,
    cx: &mut App,
) {
    // Caps Lock itself is latched in AppKit. Use the key sent by the Mac's
    // modifier mapping so we can distinguish press from release.
    let code = match key {
        "escape" => ESCAPE,
        "f18" => F18,
        _ => return,
    };
    let key = SharedString::from(format!("hold-scroll:{id}:{code}"));
    let state = window.use_keyed_state(key, cx, |window, cx| {
        install(code, handle.clone(), window, cx)
    });
    state.read(cx).enabled.set(enabled);
}

fn install(
    code: u16,
    handle: ScrollHandle,
    window: &mut Window,
    cx: &mut Context<Monitor>,
) -> Monitor {
    let enabled = Rc::new(Cell::new(false));
    let gesture = Rc::new(RefCell::new(Gesture::<Press> {
        down: None,
        scrolled: false,
        momentum: false,
    }));
    let activation = cx.observe_window_activation(window, |m, window, _| {
        if !window.is_window_active() {
            let mut g = m.gesture.borrow_mut();
            g.down = None;
            g.momentum = false;
        }
    });
    let mut monitor = Monitor {
        token: None,
        enabled: enabled.clone(),
        gesture: gesture.clone(),
        _activation: activation,
    };
    let Some(host) = crate::webview::host_view(window) else {
        return monitor;
    };
    let native: *mut AnyObject = unsafe { msg_send![host, window] };
    if native.is_null() {
        return monitor;
    }
    let line = f32::from(window.line_height());
    let view = cx.weak_entity();
    let app = cx.to_async();
    let handler = RcBlock::new(move |ev: *mut AnyObject| -> *mut AnyObject {
        unsafe {
            let win: *mut AnyObject = msg_send![ev, window];
            if win != native {
                return ev;
            }
            let kind: usize = msg_send![ev, type];
            if kind == KEY_DOWN || kind == KEY_UP {
                let key: u16 = msg_send![ev, keyCode];
                if key != code {
                    return ev;
                }
                if kind == KEY_DOWN {
                    let repeat: bool = msg_send![ev, isARepeat];
                    if repeat {
                        return if gesture.borrow().down.is_some() {
                            std::ptr::null_mut()
                        } else {
                            ev
                        };
                    }
                    let flags: usize = msg_send![ev, modifierFlags];
                    if flags & SHORTCUT_FLAGS != 0 {
                        return ev;
                    }
                    let responder: *mut AnyObject = msg_send![win, firstResponder];
                    if let Some(event) = Retained::retain(ev) {
                        gesture.borrow_mut().press((event, responder as usize));
                        return std::ptr::null_mut();
                    }
                    return ev;
                }
                if gesture.borrow().down.is_none() {
                    return ev;
                }
                let tap = gesture.borrow_mut().release();
                if let Some((down, original)) = tap {
                    let responder: *mut AnyObject = msg_send![win, firstResponder];
                    if key == ESCAPE && original == responder as usize {
                        // Deliver the original down before this up. Sending to
                        // NSWindow directly skips the NSApplication monitor.
                        let _: () = msg_send![win, sendEvent: &*down];
                        return ev;
                    }
                }
                return std::ptr::null_mut();
            }
            if kind != WHEEL || (gesture.borrow().down.is_none() && !gesture.borrow().momentum) {
                return ev;
            }
            let at: CGPoint = msg_send![ev, locationInWindow];
            let content: *mut AnyObject = msg_send![win, contentView];
            if content.is_null() {
                return ev;
            }
            let frame: objc2_core_foundation::CGRect = msg_send![content, bounds];
            let pos = point(px(at.x as f32), px((frame.size.height - at.y) as f32));
            let delta: f64 = msg_send![ev, scrollingDeltaY];
            let precise: bool = msg_send![ev, hasPreciseScrollingDeltas];
            let inertia: usize = msg_send![ev, momentumPhase];
            let dy = delta as f32 * if precise { 1. } else { line };
            if !gesture
                .borrow_mut()
                .wheel(handle.bounds().contains(&pos), dy, inertia != 0)
            {
                return ev;
            }
            // Consume even at the edge or while locked, without redrawing.
            if enabled.get() {
                let mut offset = handle.offset();
                let y = px(next_y(offset.y.into(), dy, handle.max_offset().y.into()));
                if y != offset.y {
                    offset.y = y;
                    handle.set_offset(offset);
                    let view = view.clone();
                    app.spawn(async move |cx| {
                        let _ = view.update(cx, |_, cx| cx.notify());
                    })
                    .detach();
                }
            }
            std::ptr::null_mut()
        }
    });
    let mask: u64 = (1 << KEY_DOWN) | (1 << KEY_UP) | (1 << WHEEL);
    monitor.token = unsafe {
        msg_send![class!(NSEvent), addLocalMonitorForEventsMatchingMask: mask, handler: &*handler]
    };
    monitor
}

#[cfg(test)]
mod tests {
    use super::{next_y, Gesture};
    #[test]
    fn taps_are_escape_and_only_real_scrolling_cancels_them() {
        let mut g = Gesture::default();
        assert!(!g.wheel(true, 10., false));
        g.press(1);
        assert!(g.wheel(true, 0., false));
        assert!(!g.wheel(false, 12., false));
        assert_eq!(g.release(), Some(1));
        g.press(2);
        assert!(g.wheel(true, -2.5, false));
        assert!(g.wheel(true, -1., false));
        assert_eq!(g.release(), None);
        assert!(g.wheel(true, -2., true));
        assert!(!g.wheel(true, -2., false));
        assert!(!g.wheel(true, -2., true));
        g.press(3);
        assert_eq!(g.release(), Some(3));
    }
    #[test]
    fn page_limits_and_fractional_trackpad_motion() {
        assert_eq!(next_y(0., -3.5, 50.), -3.5);
        assert_eq!(next_y(-20., -60., 50.), -50.);
        assert_eq!(next_y(-30., 60., 50.), 0.);
        assert_eq!(next_y(0., -3., 0.), 0.);
    }
}
