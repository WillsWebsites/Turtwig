/*! Web pages inside the window: each browser tab is a native view laid over the spot its `webview` node
is drawn at. The engine is Chromium when the app bundle carries it (`chromium`), else the system's WebKit.
Tabs live until `browser.close`, so one that isn't drawn (another tab is showing, its tile is on another
Turtwig tab) keeps its page, scroll position and session. Chromium tabs stay warm briefly after use,
then hide until selected or driven. WebKit tabs hide immediately.

The view is a child of the window's own view, above everything the app draws: a `webview` node should
not be drawn while a menu or dialog has to appear over it.

Keys typed in a page go to the page. The app's own shortcuts are taken back first (`reserved`): any
chord with ⌃ and another modifier, and the browser ones (⌘T, ⌘W, ⌘L, ⌘R, ⌘N, ⌘[, ⌘], ⌘1…9, ⌘,). */

pub(crate) mod popup;
pub(crate) mod detached;
use block2::RcBlock;
use gpui_kit::*;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{class, define_class, msg_send, MainThreadMarker, MainThreadOnly};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSString;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

#[link(name = "WebKit", kind = "framework")]
unsafe extern "C" {}

enum Engine {
    WebKit(Retained<AnyObject>),
    Chromium(crate::chromium::Page),
}

struct Tab {
    /** Clips the page to the part of its node that shows (a tile scrolled half out of view). */
    clip: Retained<AnyObject>,
    engine: Engine,
    /** The frames last given to `clip` and the page's view, so an unchanged frame costs nothing. */
    frames: Option<(CGRect, CGRect)>,
    radius: f64,
    bottom_corners: bool,
    shown: bool,
    parked_at: Option<std::time::Instant>,
    hidden: bool,
    /** The page's size when last drawn: a parked page keeps it. */
    size: CGSize,
    /** Where the page was last drawn, in window points from the top left: the part showing, and the whole page. */
    placed: Option<([f64; 4], [f64; 4])>,
}

impl Tab {
    /** The view the page is drawn in. */
    fn view(&self) -> *mut AnyObject {
        match &self.engine {
            Engine::WebKit(web) => Retained::as_ptr(web) as *mut AnyObject,
            Engine::Chromium(page) => page.view().cast(),
        }
    }

    // Keep the last viewport while a sequence of background browser actions runs.
    // A grace period also avoids hiding/showing the native view on quick switches.
    fn put_away(&mut self) {
        if !self.shown {
            return;
        }
        self.shown = false;
        unsafe {
            match &self.engine {
                Engine::WebKit(_) => {
                    let _: () = msg_send![&*self.clip, setHidden: true];
                }
                Engine::Chromium(_) => {
                    self.parked_at = Some(std::time::Instant::now());
                    let _: () = msg_send![&*self.clip, setAlphaValue: 0.0f64];
                    let _: () = msg_send![&*self.clip, setFrame: CGRect::new(CGPoint::new(0., 0.), CGSize::new(1., 1.))];
                    let view = self.view();
                    if !view.is_null() {
                        let _: () = msg_send![view, setFrame: CGRect::new(CGPoint::new(0., 0.), self.size)];
                    }
                    self.frames = None;
                }
            }
        }
    }

    fn bring_out(&mut self) {
        if self.shown {
            return;
        }
        self.shown = true;
        self.hidden = false;
        self.parked_at = None;
        unsafe {
            let _: () = msg_send![&*self.clip, setHidden: false];
            let _: () = msg_send![&*self.clip, setAlphaValue: 1.0f64];
        }
    }
}

thread_local! {
    static TABS: RefCell<HashMap<String, Tab>> = RefCell::new(HashMap::new());
    /** The tabs drawn, by the region that drew them ("" for the window's own). */
    static SLOTS: RefCell<HashMap<String, HashSet<String>>> = RefCell::new(HashMap::new());
    /** What happened in the pages since the app last asked: (event, fields). */
    static EVENTS: RefCell<Vec<(String, Value)>> = const { RefCell::new(vec![]) };
    static DELEGATE: RefCell<Option<Retained<Delegate>>> = const { RefCell::new(None) };
    static MONITORING: Cell<bool> = const { Cell::new(false) };
    /** The tab whose page has the keyboard. */
    static FOCUSED: RefCell<Option<String>> = const { RefCell::new(None) };
    static NEXT_REQUEST: Cell<u64> = const { Cell::new(1) };
    /** Extra chords the app takes back from a page (`browser.reserved_keys`), as (modifier bits, key). */
    static RESERVED: RefCell<Vec<(usize, String)>> = const { RefCell::new(vec![]) };
    /** The window's view as last seen, for tabs made before they are drawn. */
    static HOST: Cell<*mut AnyObject> = const { Cell::new(std::ptr::null_mut()) };
    /** Tabs asked for while Chromium was still starting: (id, url). */
    static PENDING: RefCell<Vec<(String, String)>> = const { RefCell::new(vec![]) };
    /** Messages shown over the pages (`toast_over`): the view, and when it goes. */
    static TOASTS: RefCell<Vec<(Retained<AnyObject>, std::time::Instant)>> = const { RefCell::new(vec![]) };
    /** Closed Chromium tabs' views, kept until their pages are gone. */
    static CLOSING: RefCell<Vec<(crate::chromium::Page, Retained<AnyObject>, std::time::Instant)>> = const { RefCell::new(vec![]) };
}

const SHIFT: usize = 1 << 17;
const CONTROL: usize = 1 << 18;
const OPTION: usize = 1 << 19;
const COMMAND: usize = 1 << 20;

pub(crate) fn event(name: &str, fields: Value) {
    EVENTS.with(|e| e.borrow_mut().push((name.to_string(), fields)));
}

/** What the pages reported since the last call. */
pub fn take_events() -> Vec<(String, Value)> {
    EVENTS.with(|e| std::mem::take(&mut *e.borrow_mut()))
}

pub fn any() -> bool {
    detached::active() || TABS.with(|t| !t.borrow().is_empty()) || PENDING.with(|p| !p.borrow().is_empty()) || CLOSING.with(|c| !c.borrow().is_empty()) || TOASTS.with(|t| !t.borrow().is_empty())
}

pub(crate) fn tab_shown(id: &str) -> bool {
    TABS.with(|t| t.try_borrow().is_ok_and(|tabs| tabs.get(id).is_some_and(|tab| tab.shown)))
}

/** A page is on screen now. */
pub fn showing() -> bool {
    !detached::active() && TABS.with(|t| t.borrow().values().any(|tab| tab.shown))
}

/** Shows `text` for `secs` in the window's top right corner, over the pages: the app's own notifications
are drawn under a page (pages are native views above everything the app draws), so while a page shows they
are put up this way. False: no window to show it in. */
pub fn toast_over(text: &str, secs: f64) -> bool {
    let host = HOST.with(|h| h.get());
    if host.is_null() {
        return false;
    }
    unsafe {
        let host_bounds: CGRect = msg_send![host, bounds];
        let flipped: bool = msg_send![host, isFlipped];
        let (width, pad, margin) = (380.0f64, 14.0f64, 16.0f64);
        let label: Retained<AnyObject> = msg_send![class!(NSTextField), wrappingLabelWithString: &*NSString::from_str(text)];
        let font: *mut AnyObject = msg_send![class!(NSFont), systemFontOfSize: 13.0f64];
        let _: () = msg_send![&*label, setFont: font];
        let color: *mut AnyObject = msg_send![class!(NSColor), colorWithSRGBRed: 0.89f64, green: 0.94f64, blue: 0.98f64, alpha: 1.0f64];
        let _: () = msg_send![&*label, setTextColor: color];
        let _: () = msg_send![&*label, setSelectable: false];
        let _: () = msg_send![&*label, setPreferredMaxLayoutWidth: width - 2. * pad];
        let fit: CGSize = msg_send![&*label, sizeThatFits: CGSize::new(width - 2. * pad, 600.)];
        let height = (fit.height + 2. * pad).clamp(44., 320.);
        // Below the ones already up.
        let taken: f64 = TOASTS.with(|t| t.borrow().iter().map(|(v, _)| { let f: CGRect = msg_send![&**v, frame]; f.size.height + 8. }).sum());
        let top = 52. + taken;
        let frame = CGRect::new(CGPoint::new(host_bounds.size.width - width - margin, if flipped { top } else { host_bounds.size.height - top - height }), CGSize::new(width, height));
        let card: Retained<AnyObject> = {
            let a: Allocated<AnyObject> = msg_send![class!(NSView), alloc];
            msg_send![a, initWithFrame: frame]
        };
        let _: () = msg_send![&*card, setWantsLayer: true];
        let layer: *mut AnyObject = msg_send![&*card, layer];
        if !layer.is_null() {
            let back: *mut AnyObject = msg_send![class!(NSColor), colorWithSRGBRed: 0.07f64, green: 0.08f64, blue: 0.10f64, alpha: 0.97f64];
            let cg: *mut std::ffi::c_void = msg_send![back, CGColor];
            let _: () = msg_send![layer, setBackgroundColor: cg];
            let _: () = msg_send![layer, setCornerRadius: 10.0f64];
            let line: *mut AnyObject = msg_send![class!(NSColor), colorWithSRGBRed: 1.0f64, green: 1.0f64, blue: 1.0f64, alpha: 0.14f64];
            let cg: *mut std::ffi::c_void = msg_send![line, CGColor];
            let _: () = msg_send![layer, setBorderColor: cg];
            let _: () = msg_send![layer, setBorderWidth: 1.0f64];
        }
        let _: () = msg_send![&*label, setFrame: CGRect::new(CGPoint::new(pad, pad), CGSize::new(width - 2. * pad, height - 2. * pad))];
        let _: () = msg_send![&*card, addSubview: &*label];
        // Last added is on top: over every page.
        let _: () = msg_send![host, addSubview: &*card];
        TOASTS.with(|t| t.borrow_mut().push((card, std::time::Instant::now() + std::time::Duration::from_secs_f64(secs.max(1.)))));
    }
    true
}

fn text(s: *mut AnyObject) -> String {
    if s.is_null() {
        return String::new();
    }
    unsafe { (*(s as *const NSString)).to_string() }
}

fn tab_of(web: *const AnyObject) -> Option<String> {
    TABS.with(|t| t.borrow().iter().find(|(_, tab)| matches!(&tab.engine, Engine::WebKit(w) if Retained::as_ptr(w) == web)).map(|(id, _)| id.clone()))
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TurtwigWebDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    impl Delegate {
        /** A link that wants a new window (target=_blank, window.open): reported, for a new tab. */
        #[unsafe(method(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create(&self, web: *mut AnyObject, _conf: *mut AnyObject, action: *mut AnyObject, _features: *mut AnyObject) -> *mut AnyObject {
            unsafe {
                let request: *mut AnyObject = msg_send![action, request];
                let url: *mut AnyObject = msg_send![request, URL];
                let s: *mut AnyObject = if url.is_null() { std::ptr::null_mut() } else { msg_send![url, absoluteString] };
                event("browser.new_window", json!({"tab": tab_of(web), "url": text(s)}));
            }
            std::ptr::null_mut()
        }

        /** alert(): shown by the app (`browser.dialog`), answered at once so the page carries on. */
        #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn alert(&self, web: *mut AnyObject, message: *mut AnyObject, _frame: *mut AnyObject, done: &block2::DynBlock<dyn Fn()>) {
            event("browser.dialog", json!({"tab": tab_of(web), "kind": "alert", "message": text(message)}));
            done.call(());
        }

        /** confirm(): accepted (a page asking "leave without saving?" shouldn't trap the tab). */
        #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn confirm(&self, web: *mut AnyObject, message: *mut AnyObject, _frame: *mut AnyObject, done: &block2::DynBlock<dyn Fn(objc2::runtime::Bool)>) {
            event("browser.dialog", json!({"tab": tab_of(web), "kind": "confirm", "message": text(message)}));
            done.call((objc2::runtime::Bool::YES,));
        }
    }
);

fn delegate() -> Option<Retained<Delegate>> {
    let mtm = MainThreadMarker::new()?;
    Some(DELEGATE.with(|d| d.borrow_mut().get_or_insert_with(|| unsafe { msg_send![Delegate::alloc(mtm), init] }).clone()))
}

/** The window's own view (GPUI draws into it); pages are added to it. */
pub(crate) fn host_view(window: &Window) -> Option<*mut AnyObject> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::AppKit(h) => Some(h.ns_view.as_ptr() as *mut AnyObject),
        _ => None,
    }
}

/** `text` as an address: a URL as given, a host ("localhost:3000", "redo.com/x") with its scheme, anything
else a web search (`search`, with `{q}`). */
pub fn address(text: &str, search: &str) -> String {
    let t = text.trim();
    if t.is_empty() {
        return "about:blank".into();
    }
    let lower = t.to_lowercase();
    if ["http://", "https://", "file://", "about:", "data:"].iter().any(|p| lower.starts_with(p)) {
        return t.to_string();
    }
    let host = t.split(['/', '?', '#']).next().unwrap_or("");
    let name = host.split(':').next().unwrap_or("");
    let local = name == "localhost" || name.ends_with(".localhost") || name.parse::<std::net::Ipv4Addr>().is_ok();
    if !t.contains(' ') && (local || (name.contains('.') && !name.ends_with('.'))) {
        return format!("{}://{t}", if local { "http" } else { "https" });
    }
    let q: String = url_escape(t);
    search.replace("{q}", &q)
}

fn url_escape(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn load(web: &AnyObject, url: &str) {
    unsafe {
        let s = NSString::from_str(url);
        let u: *mut AnyObject = msg_send![class!(NSURL), URLWithString: &*s];
        if u.is_null() {
            return;
        }
        let request: *mut AnyObject = msg_send![class!(NSURLRequest), requestWithURL: u];
        let _: *mut AnyObject = msg_send![web, loadRequest: request];
    }
}

fn new_clip(host: *mut AnyObject) -> Retained<AnyObject> {
    unsafe {
        let frame = CGRect::new(CGPoint::new(0., 0.), CGSize::new(1., 1.));
        let clip: Retained<AnyObject> = {
            let a: Allocated<AnyObject> = msg_send![class!(NSView), alloc];
            msg_send![a, initWithFrame: frame]
        };
        let _: () = msg_send![&*clip, setWantsLayer: true];
        let _: () = msg_send![&*clip, setClipsToBounds: true];
        let _: () = msg_send![host, addSubview: &*clip];
        clip
    }
}

fn webkit_page(clip: &AnyObject, size: CGSize, url: &str) -> Retained<AnyObject> {
    unsafe {
        let frame = CGRect::new(CGPoint::new(0., 0.), size);
        let conf: Retained<AnyObject> = msg_send![class!(WKWebViewConfiguration), new];
        // A Safari user agent: sites serve their full pages, not a fallback for an unknown browser.
        let _: () = msg_send![&*conf, setApplicationNameForUserAgent: &*NSString::from_str("Version/18.4 Safari/605.1.15")];
        let prefs: Retained<AnyObject> = msg_send![&*conf, preferences];
        let yes: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithBool: true];
        // Right-click, Inspect Element opens Web Inspector.
        let _: () = msg_send![&*prefs, setValue: &*yes, forKey: &*NSString::from_str("developerExtrasEnabled")];
        let web: Retained<AnyObject> = {
            let a: Allocated<AnyObject> = msg_send![class!(WKWebView), alloc];
            msg_send![a, initWithFrame: frame, configuration: &*conf]
        };
        let responds: bool = msg_send![&*web, respondsToSelector: objc2::sel!(setInspectable:)];
        if responds {
            let _: () = msg_send![&*web, setInspectable: true];
        }
        let _: () = msg_send![&*web, setAllowsBackForwardNavigationGestures: true];
        let _: () = msg_send![&*web, setAllowsMagnification: true];
        if let Some(d) = delegate() {
            let _: () = msg_send![&*web, setUIDelegate: &*d];
        }
        let _: () = msg_send![clip, addSubview: &*web];
        load(&web, url);
        web
    }
}

/** Makes tab `id` (out of sight until drawn) showing `url`, unless it exists. False: not yet (Chromium is
still starting; the tab is made once it has). */
fn ensure(id: &str, url: &str, host: *mut AnyObject) -> bool {
    if TABS.with(|t| t.borrow().contains_key(id)) {
        return true;
    }
    HOST.with(|h| {
        if h.get() != host {
            // Kept alive from here on (one extra hold per window): the pointer is used after the window may have closed.
            unsafe {
                let _: *mut AnyObject = msg_send![host, retain];
            }
            h.set(host);
        }
    });
    install_monitor();
    // A page made before it is drawn gets a plausible size, so it lays out and can be pictured.
    let size = CGSize::new(1280., 800.);
    let (clip, engine) = if crate::chromium::available() {
        if !crate::chromium::ready() {
            PENDING.with(|p| {
                let mut p = p.borrow_mut();
                p.retain(|(i, _)| i != id);
                p.push((id.to_string(), url.to_string()));
            });
            return false;
        }
        let clip = new_clip(host);
        let Some(page) = crate::chromium::create(id, Retained::as_ptr(&clip) as *mut std::ffi::c_void, size.width as i32, size.height as i32, url) else {
            unsafe {
                let _: () = msg_send![&*clip, removeFromSuperview];
            }
            return false;
        };
        (clip, Engine::Chromium(page))
    } else {
        let clip = new_clip(host);
        let web = webkit_page(&clip, size, url);
        (clip, Engine::WebKit(web))
    };
    PENDING.with(|p| p.borrow_mut().retain(|(i, _)| i != id));
    let mut tab = Tab { clip, engine, frames: None, radius: -1., bottom_corners: false, shown: true, parked_at: None, hidden: false, size, placed: None };
    tab.put_away();
    TABS.with(|t| t.borrow_mut().insert(id.to_string(), tab));
    true
}

// Renew only the tab used by this command. Never reveal it or transfer keyboard focus.
pub fn wake(id: &str) {
    TABS.with(|tabs| {
        let mut tabs = tabs.borrow_mut();
        let Some(tab) = tabs.get_mut(id) else { return };
        if tab.shown || !matches!(tab.engine, Engine::Chromium(_)) { return; }
        tab.parked_at = Some(std::time::Instant::now());
        if tab.hidden {
            tab.hidden = false;
            unsafe { let _: () = msg_send![&*tab.clip, setHidden: false]; }
        }
    });
}

/** A few times a second: makes the tabs that waited for Chromium to start, and lets go of closed ones. */
pub fn tick() {
    let host = HOST.with(|h| h.get());
    if !host.is_null() && crate::chromium::ready() {
        for (id, url) in PENDING.with(|p| std::mem::take(&mut *p.borrow_mut())) {
            ensure(&id, &url, host);
        }
    }
    let now = std::time::Instant::now();
    TABS.with(|tabs| {
        for tab in tabs.borrow_mut().values_mut() {
            if !tab.shown && !tab.hidden && tab.parked_at.is_some_and(|at| now.duration_since(at).as_secs() >= 30) {
                tab.hidden = true;
                unsafe { let _: () = msg_send![&*tab.clip, setHidden: true]; }
            }
        }
    });
    TOASTS.with(|t| {
        t.borrow_mut().retain(|(card, until)| {
            if now < *until {
                return true;
            }
            unsafe {
                let _: () = msg_send![&**card, removeFromSuperview];
            }
            false
        })
    });
    CLOSING.with(|c| {
        c.borrow_mut().retain(|(_, clip, at)| {
            // Long enough for Chromium to have told the page it is closing; taking its view out of the
            // window is what lets the close finish.
            if at.elapsed().as_millis() < 400 {
                return true;
            }
            unsafe {
                let _: () = msg_send![&**clip, removeFromSuperview];
            }
            false
        })
    });
}

/** Puts tab `id` over `full` (window points, top-left origin), showing only `visible` of it. */
fn show(id: &str, url: &str, full: Bounds<Pixels>, visible: Bounds<Pixels>, radius: f32, bottom_corners: bool, window: &mut Window) {
    if detached::active() { return; }
    let Some(host) = host_view(window) else { return };
    if !ensure(id, url, host) {
        // Chromium is still starting: look again next frame.
        window.request_animation_frame();
        return;
    }
    TABS.with(|t| {
        let mut tabs = t.borrow_mut();
        let Some(tab) = tabs.get_mut(id) else { return };
        unsafe {
            let parent: *mut AnyObject = msg_send![&*tab.clip, superview];
            if parent != host {
                // The window was closed and opened again: move over to the new one.
                let _: () = msg_send![host, addSubview: &*tab.clip];
                tab.frames = None;
            }
            let (vx, vy, vw, vh) = (f64::from(f32::from(visible.origin.x)), f64::from(f32::from(visible.origin.y)), f64::from(f32::from(visible.size.width)), f64::from(f32::from(visible.size.height)));
            let (fx, fy, fw, fh) = (f64::from(f32::from(full.origin.x)), f64::from(f32::from(full.origin.y)), f64::from(f32::from(full.size.width)), f64::from(f32::from(full.size.height)));
            if vw < 1. || vh < 1. {
                tab.put_away();
                return;
            }
            let view = tab.view();
            if view.is_null() {
                return;
            }
            tab.placed = Some(([vx, vy, vw, vh], [fx, fy, fw, fh]));
            let host_bounds: CGRect = msg_send![host, bounds];
            let flipped: bool = msg_send![host, isFlipped];
            let clip = CGRect::new(CGPoint::new(vx, if flipped { vy } else { host_bounds.size.height - (vy + vh) }), CGSize::new(vw, vh));
            // Inside the clip: the whole page, shifted so the visible part lines up.
            let clip_flipped: bool = msg_send![&*tab.clip, isFlipped];
            let web = CGRect::new(CGPoint::new(fx - vx, if clip_flipped { fy - vy } else { (vy + vh) - (fy + fh) }), CGSize::new(fw, fh));
            if tab.frames != Some((clip, web)) {
                let _: () = msg_send![&*tab.clip, setFrame: clip];
                let _: () = msg_send![view, setFrame: web];
                let resized = tab.size != web.size;
                tab.frames = Some((clip, web));
                tab.size = web.size;
                if let (Engine::Chromium(page), true) = (&tab.engine, resized) {
                    page.resized();
                }
            }
            if (tab.radius - f64::from(radius)).abs() > 0.01 || tab.bottom_corners != bottom_corners {
                tab.radius = f64::from(radius);
                tab.bottom_corners = bottom_corners;
                let layer: *mut AnyObject = msg_send![&*tab.clip, layer];
                if !layer.is_null() {
                    let flipped: bool = msg_send![layer, isGeometryFlipped];
                    let corners: usize = if !bottom_corners { 15 } else if flipped { 12 } else { 3 };
                    let _: () = msg_send![layer, setMaskedCorners: corners];
                    let _: () = msg_send![layer, setCornerRadius: tab.radius];
                    let _: () = msg_send![layer, setMasksToBounds: true];
                }
            }
            tab.bring_out();
        }
    });
}

/** Region `owner` is drawing again: what it drew before no longer counts. */
pub fn clear(owner: &str) {
    SLOTS.with(|s| {
        s.borrow_mut().remove(owner);
    });
}

/** A `webview` node: tab `id` drawn in its box (made on first draw, showing `url`). */
pub fn element(owner: String, id: String, url: String, radius: f32, bottom_corners: bool) -> AnyElement {
    SLOTS.with(|s| s.borrow_mut().entry(owner).or_default().insert(id.clone()));
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let visible = bounds.intersect(&window.content_mask().bounds);
            show(&id, &url, bounds, visible, radius, bottom_corners, window);
        },
    )
    .size_full()
    .into_any_element()
}

/** After a frame: hides every tab no placed region (or the window itself) drew. */
pub fn sweep(placed: &HashSet<String>) {
    if detached::active() || !any() {
        return;
    }
    let live: HashSet<String> = SLOTS.with(|s| s.borrow().iter().filter(|(o, _)| o.is_empty() || placed.contains(*o)).flat_map(|(_, ids)| ids.iter().cloned()).collect());
    TABS.with(|t| {
        for (id, tab) in t.borrow_mut().iter_mut() {
            if !live.contains(id) {
                tab.put_away();
            }
        }
    });
    // A hidden page can't keep the keyboard.
    let lost = focused().filter(|id| !live.contains(id));
    if let Some(id) = lost {
        blur();
        event("browser.blurred", json!({"tab": id}));
    }
}

fn with_tab<R>(id: &str, f: impl FnOnce(&Tab) -> R) -> Option<R> {
    TABS.with(|t| t.borrow().get(id).map(f))
}

/** Opens `url` in tab `id`, making the tab (out of sight until drawn) when the window is known. */
pub fn navigate(id: &str, url: &str, window: &Window) {
    let loaded = with_tab(id, |tab| match &tab.engine {
        Engine::WebKit(web) => load(web, url),
        Engine::Chromium(page) => page.load(url),
    });
    if loaded.is_none() {
        if let Some(host) = host_view(window) {
            ensure(id, url, host);
        }
    }
}

/** `what`: back | forward | reload | hard_reload | stop. */
pub fn go(id: &str, what: &str) {
    with_tab(id, |tab| match &tab.engine {
        Engine::Chromium(page) => page.go(what),
        Engine::WebKit(web) => unsafe {
            match what {
                "back" => { let _: *mut AnyObject = msg_send![&**web, goBack]; }
                "forward" => { let _: *mut AnyObject = msg_send![&**web, goForward]; }
                "reload" => { let _: *mut AnyObject = msg_send![&**web, reload]; }
                "hard_reload" => { let _: *mut AnyObject = msg_send![&**web, reloadFromOrigin]; }
                "stop" => { let _: () = msg_send![&**web, stopLoading]; }
                _ => {}
            }
        },
    });
}

/** Page zoom: `to` sets it (1 = 100%), `by` multiplies it. */
pub fn zoom(id: &str, to: Option<f64>, by: Option<f64>) {
    with_tab(id, |tab| match &tab.engine {
        Engine::Chromium(page) => page.set_zoom(to.unwrap_or(page.zoom() * by.unwrap_or(1.)).clamp(0.25, 5.)),
        Engine::WebKit(web) => unsafe {
            let now: f64 = msg_send![&**web, pageZoom];
            let next = to.unwrap_or(now * by.unwrap_or(1.)).clamp(0.25, 5.);
            let _: () = msg_send![&**web, setPageZoom: next];
        },
    });
}

pub fn close(id: &str) {
    if focused().as_deref() == Some(id) {
        blur();
    }
    PENDING.with(|p| p.borrow_mut().retain(|(i, _)| i != id));
    if let Some(mut tab) = TABS.with(|t| t.borrow_mut().remove(id)) {
        tab.put_away();
        match &tab.engine {
            Engine::WebKit(web) => unsafe {
                let _: () = msg_send![&**web, stopLoading];
                let _: () = msg_send![&*tab.clip, removeFromSuperview];
            },
            // Chromium closes the page in its own time: its view stays (out of sight) until then.
            Engine::Chromium(page) => {
                page.close();
                CLOSING.with(|c| c.borrow_mut().push((*page, tab.clip.clone(), std::time::Instant::now())));
            }
        }
    }
    FOCUSED.with(|f| {
        if f.borrow().as_deref() == Some(id) {
            *f.borrow_mut() = None;
        }
    });
}

/** An editing command on the tab's focused field (`undo` `redo` `cut` `copy` `paste` `select_all`). */
pub fn edit(id: &str, what: &str) -> bool {
    with_tab(id, |tab| matches!(&tab.engine, Engine::Chromium(page) if page.edit(what))).unwrap_or(false)
}

/** Find in page (Chromium only). `text` empty stops it. */
pub fn find(id: &str, text: &str, forward: bool, next: bool) {
    with_tab(id, |tab| {
        if let Engine::Chromium(page) = &tab.engine {
            if text.is_empty() {
                page.stop_find();
            } else {
                page.find(text, forward, false, next);
            }
        }
    });
}

/** Chrome's DevTools for the tab, in their own window (Chromium only). */
pub fn devtools(id: &str) {
    with_tab(id, |tab| {
        if let Engine::Chromium(page) = &tab.engine {
            page.devtools();
        }
    });
}

/** Gives the page of tab `id` the keyboard. */
pub fn focus(id: &str) {
    let ok = with_tab(id, |tab| unsafe {
        let view = tab.view();
        if view.is_null() || !tab.shown {
            return false;
        }
        let window: *mut AnyObject = msg_send![view, window];
        if window.is_null() {
            return false;
        }
        let _: bool = msg_send![window, makeFirstResponder: view];
        if let Engine::Chromium(page) = &tab.engine {
            page.focus(true);
        }
        true
    });
    if ok == Some(true) {
        FOCUSED.with(|f| *f.borrow_mut() = Some(id.to_string()));
    }
}

fn native_focused() -> Option<String> {
    let window = TABS.with(|t| t.borrow().values().filter(|tab| tab.shown).find_map(|tab| unsafe {
        let window: *mut AnyObject = msg_send![&*tab.clip, window];
        (!window.is_null()).then_some(window)
    }))?;
    unsafe {
        let responder: *mut AnyObject = msg_send![window, firstResponder];
        tab_holding(responder)
    }
}

/** Takes the keyboard back from whichever page has it. */
pub fn blur() {
    // A native page can become first responder without updating our focus cache.
    // In particular, clicking a GPUI input does not itself reclaim AppKit focus.
    let native = native_focused();
    let tracked = FOCUSED.with(|f| f.borrow_mut().take());
    let Some(id) = native.or(tracked) else { return };
    with_tab(&id, |tab| unsafe {
        let window: *mut AnyObject = msg_send![&*tab.clip, window];
        let host: *mut AnyObject = msg_send![&*tab.clip, superview];
        if let Engine::Chromium(page) = &tab.engine {
            page.focus(false);
        }
        if !window.is_null() && !host.is_null() {
            let _: bool = msg_send![window, makeFirstResponder: host];
        }
    });
}

pub fn focused() -> Option<String> {
    native_focused().or_else(|| FOCUSED.with(|f| f.borrow().clone()))
}

/** Every tab's page: {url, title, loading, progress, back, forward, zoom, shown, engine, target?}, which
has the keyboard, the engine in use, and the DevTools port outside tools can attach to (Chromium). */
pub fn state() -> Value {
    let tabs: serde_json::Map<String, Value> = TABS.with(|t| {
        t.borrow()
            .iter()
            .map(|(id, tab)| {
                let mut v = match &tab.engine {
                    Engine::Chromium(page) => {
                        let mut v = page.state();
                        v["zoom"] = json!((page.zoom() * 100.).round() / 100.);
                        v["engine"] = json!("chromium");
                        v
                    }
                    Engine::WebKit(web) => unsafe {
                        let url: *mut AnyObject = msg_send![&**web, URL];
                        let url: *mut AnyObject = if url.is_null() { url } else { msg_send![url, absoluteString] };
                        let title: *mut AnyObject = msg_send![&**web, title];
                        let loading: bool = msg_send![&**web, isLoading];
                        let progress: f64 = msg_send![&**web, estimatedProgress];
                        let back: bool = msg_send![&**web, canGoBack];
                        let forward: bool = msg_send![&**web, canGoForward];
                        let zoom: f64 = msg_send![&**web, pageZoom];
                        json!({"url": text(url), "title": text(title), "loading": loading, "progress": (progress * 100.).round() / 100., "back": back, "forward": forward, "zoom": (zoom * 100.).round() / 100., "engine": "webkit"})
                    },
                };
                v["shown"] = json!(tab.shown);
                if matches!(tab.engine, Engine::Chromium(_)) {
                    v["idle_hidden"] = json!(tab.hidden);
                }
                (id.clone(), v)
            })
            .collect()
    });
    // The tab whose page really has the keyboard (the window's first responder is in it).
    // (Asked of a tab's own view, which this holds: the window's view may be gone once the window closes.)
    let window = TABS.with(|t| t.borrow().values().find(|tab| tab.shown).map(|tab| unsafe { let w: *mut AnyObject = msg_send![&*tab.clip, window]; w }));
    let responder = window.filter(|w| !w.is_null()).and_then(|w| unsafe {
        let first: *mut AnyObject = msg_send![w, firstResponder];
        tab_holding(first)
    });
    json!({"tabs": tabs, "detached": detached::active(), "window": detached::info(), "focused": focused(), "responder": responder, "engine": if crate::chromium::available() { "chromium" } else { "webkit" }, "debug_port": crate::chromium::debug_port()})
}

fn next_request() -> u64 {
    NEXT_REQUEST.with(|n| {
        let v = n.get();
        n.set(v + 1);
        v
    })
}

fn no_tab(request: u64, id: &str) {
    event("browser.result", json!({"request": request, "error": format!("no browser tab {id}")}));
}

/** Runs `js` (a function body: `return` what you want back; `await` works) in tab `id`'s page. The answer
comes as a `browser.result` event {request, value | error}. Returns the request's number. */
pub fn eval(id: &str, js: &str) -> u64 {
    let request = next_request();
    let sent = with_tab(id, |tab| match &tab.engine {
        Engine::Chromium(page) => page.eval(js, request),
        Engine::WebKit(web) => unsafe {
            let body = format!("const __r = await (async () => {{\n{js}\n}})(); return JSON.stringify(__r === undefined ? null : __r);");
            let done = RcBlock::new(move |result: *mut AnyObject, error: *mut AnyObject| {
                if !error.is_null() {
                    let d: *mut AnyObject = msg_send![error, localizedDescription];
                    let info: *mut AnyObject = msg_send![error, userInfo];
                    let detail: *mut AnyObject = if info.is_null() { info } else { msg_send![info, objectForKey: &*NSString::from_str("WKJavaScriptExceptionMessage")] };
                    let why = if detail.is_null() { text(d) } else { text(detail) };
                    event("browser.result", json!({"request": request, "error": why}));
                } else {
                    let is_text: bool = if result.is_null() { false } else { msg_send![result, isKindOfClass: class!(NSString)] };
                    let value = if is_text { serde_json::from_str(&text(result)).unwrap_or(Value::Null) } else { Value::Null };
                    event("browser.result", json!({"request": request, "value": value}));
                }
            });
            let world: *mut AnyObject = msg_send![class!(WKContentWorld), pageWorld];
            let nil: *mut AnyObject = std::ptr::null_mut();
            let _: () = msg_send![&**web, callAsyncJavaScript: &*NSString::from_str(&body), arguments: nil, inFrame: nil, inContentWorld: world, completionHandler: &*done];
            true
        },
    });
    match sent {
        None => no_tab(request, id),
        Some(false) => event("browser.result", json!({"request": request, "error": "the page isn't taking commands"})),
        Some(true) => {}
    }
    request
}

/** A Chrome DevTools Protocol method on tab `id`'s page (Chromium only); answers like `eval`. */
pub fn cdp(id: &str, method: &str, params: Value) -> u64 {
    let request = next_request();
    let sent = with_tab(id, |tab| match &tab.engine {
        Engine::Chromium(page) => page.cdp(method, params, request),
        Engine::WebKit(_) => false,
    });
    match sent {
        None => no_tab(request, id),
        Some(false) => event("browser.result", json!({"request": request, "error": "this tab doesn't take DevTools commands"})),
        Some(true) => {}
    }
    request
}

/** Puts the cookies in `file` (a JSON list of DevTools Network.CookieParam objects) in the browser's cookie
store, then deletes the file: cookies are logins, so they come by file and never as an action's arguments
(actions are logged). Chromium only. Answers like `eval` (value: {set, refused}). */
pub fn set_cookies(file: &std::path::Path) -> u64 {
    let request = next_request();
    let text = std::fs::read_to_string(file);
    let _ = std::fs::remove_file(file);
    let cookies: Result<Vec<Value>, String> = text.map_err(|e| e.to_string()).and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()));
    let cookies = match cookies {
        Ok(c) => c,
        Err(e) => {
            event("browser.result", json!({"request": request, "error": format!("couldn't read the cookies: {e}")}));
            return request;
        }
    };
    let page = TABS.with(|t| t.borrow().values().find_map(|tab| match &tab.engine { Engine::Chromium(page) => Some(*page), Engine::WebKit(_) => None }));
    match page {
        Some(page) => {
            page.set_cookies(cookies, request);
        }
        None => event("browser.result", json!({"request": request, "error": "open a browser tab first (cookies need the Chromium engine)"})),
    }
    request
}

/** Saves what tab `id` shows as a PNG at `path`; answers like `eval` (value: the path). */
pub fn snapshot(id: &str, path: &str) -> u64 {
    let request = next_request();
    let out = path.to_string();
    let sent = with_tab(id, |tab| match &tab.engine {
        Engine::Chromium(page) => page.snapshot(path, request),
        Engine::WebKit(web) => unsafe {
            let done = RcBlock::new(move |image: *mut AnyObject, error: *mut AnyObject| {
                if image.is_null() {
                    let d: *mut AnyObject = if error.is_null() { error } else { msg_send![error, localizedDescription] };
                    event("browser.result", json!({"request": request, "error": if d.is_null() { "no picture".to_string() } else { text(d) }}));
                    return;
                }
                let tiff: *mut AnyObject = msg_send![image, TIFFRepresentation];
                let rep: *mut AnyObject = if tiff.is_null() { tiff } else { msg_send![class!(NSBitmapImageRep), imageRepWithData: tiff] };
                let props: Retained<AnyObject> = msg_send![class!(NSDictionary), new];
                // 4: NSBitmapImageFileTypePNG.
                let png: *mut AnyObject = if rep.is_null() { rep } else { msg_send![rep, representationUsingType: 4usize, properties: &*props] };
                let ok: bool = if png.is_null() { false } else { msg_send![png, writeToFile: &*NSString::from_str(&out), atomically: true] };
                if ok {
                    event("browser.result", json!({"request": request, "value": out}));
                } else {
                    event("browser.result", json!({"request": request, "error": format!("couldn't write {out}")}));
                }
            });
            let nil: *mut AnyObject = std::ptr::null_mut();
            let _: () = msg_send![&**web, takeSnapshotWithConfiguration: nil, completionHandler: &*done];
            true
        },
    });
    match sent {
        None => no_tab(request, id),
        Some(false) => event("browser.result", json!({"request": request, "error": "the page isn't taking commands"})),
        Some(true) => {}
    }
    request
}

/** A Chromium page showing in the window, for the window's snapshot: the window server leaves Chromium's
pages out of the app's capture of its own window (another process draws them), so each is asked for its
own picture, which is then laid over its spot. */
pub struct Showing {
    /** `chromium::take_capture(key)` gives the page's PNG once it has answered. */
    pub key: u64,
    /** In window points from the top left: the part showing, and the whole page. */
    pub visible: [f64; 4],
    pub full: [f64; 4],
}

/** Asks every Chromium page that shows for its picture. */
pub fn capture_showing() -> Vec<Showing> {
    TABS.with(|t| {
        t.borrow()
            .values()
            .filter(|tab| tab.shown)
            .filter_map(|tab| {
                let Engine::Chromium(page) = &tab.engine else { return None };
                let (visible, full) = tab.placed?;
                let key = next_request();
                page.capture(key).then_some(Showing { key, visible, full })
            })
            .collect()
    })
}

/** Lays each page's picture (`pages`: where it shows, its PNG) over the window's snapshot at `path`.
`points_wide`: the window's width in points (the snapshot may be at twice that in pixels). */
pub fn lay_over(path: &std::path::Path, points_wide: f64, pages: &[(Showing, Vec<u8>)]) -> Result<(), String> {
    if pages.is_empty() {
        return Ok(());
    }
    let mut shot = image::open(path).map_err(|e| e.to_string())?.to_rgba8();
    let scale = f64::from(shot.width()) / points_wide.max(1.);
    for (at, png) in pages {
        let page = image::load_from_memory(png).map_err(|e| e.to_string())?.to_rgba8();
        // The page's picture has its own scale (the display's, or 1 when Chromium says so).
        let own = f64::from(page.width()) / at.full[2].max(1.);
        let (cx, cy) = (((at.visible[0] - at.full[0]) * own).round().max(0.) as u32, ((at.visible[1] - at.full[1]) * own).round().max(0.) as u32);
        let (cw, ch) = ((at.visible[2] * own).round() as u32, (at.visible[3] * own).round() as u32);
        let (cw, ch) = (cw.min(page.width().saturating_sub(cx)), ch.min(page.height().saturating_sub(cy)));
        if cw == 0 || ch == 0 {
            continue;
        }
        let part = image::imageops::crop_imm(&page, cx, cy, cw, ch).to_image();
        let (w, h) = ((at.visible[2] * scale).round().max(1.) as u32, (at.visible[3] * scale).round().max(1.) as u32);
        let part = if (w, h) == (cw, ch) { part } else { image::imageops::resize(&part, w, h, image::imageops::FilterType::Triangle) };
        image::imageops::replace(&mut shot, &part, (at.visible[0] * scale).round() as i64, (at.visible[1] * scale).round() as i64);
    }
    shot.save(path).map_err(|e| e.to_string())
}

/** `browser.reserved_keys`: more chords the app takes back from a page, like "cmd-k". */
pub fn set_reserved(keys: &[String]) {
    let parsed = keys
        .iter()
        .filter_map(|k| {
            let mut parts: Vec<&str> = k.split('-').collect();
            let key = parts.pop()?.to_lowercase();
            let mods = parts.iter().fold(0usize, |m, p| m | match *p { "cmd" => COMMAND, "ctrl" => CONTROL, "alt" => OPTION, "shift" => SHIFT, _ => 0 });
            Some((mods, key))
        })
        .collect();
    RESERVED.with(|r| *r.borrow_mut() = parsed);
}

fn reserved(flags: usize, key: &str) -> bool {
    let mods = flags & (SHIFT | CONTROL | OPTION | COMMAND);
    if mods & CONTROL != 0 && mods != CONTROL {
        return true;
    }
    if mods == COMMAND && (matches!(key, "t" | "w" | "l" | "r" | "n" | "f" | "[" | "]" | "," | "=" | "-" | "0") || (key.len() == 1 && key.as_bytes()[0].is_ascii_digit() && key != "0")) {
        return true;
    }
    if mods == COMMAND | SHIFT && matches!(key, "r" | "[" | "]" | "{" | "}" | "t" | "+" | "=") {
        return true;
    }
    RESERVED.with(|r| r.borrow().iter().any(|(m, k)| *m == mods && k == key))
}

/** The editing command a key means in a page: ⌘Z undo, ⇧⌘Z redo, ⌘X cut, ⌘C copy, ⌘V paste, ⌘A select all. */
fn edit_command(flags: usize, key: &str) -> Option<&'static str> {
    let mods = flags & (SHIFT | CONTROL | OPTION | COMMAND);
    match (mods, key) {
        (COMMAND, "z") => Some("undo"),
        (m, "z") if m == COMMAND | SHIFT => Some("redo"),
        (COMMAND, "x") => Some("cut"),
        (COMMAND, "c") => Some("copy"),
        (COMMAND, "v") => Some("paste"),
        (COMMAND, "a") => Some("select_all"),
        _ => None,
    }
}

/** The tab whose page holds view `view` (a first responder or a clicked view). */
fn tab_holding(view: *mut AnyObject) -> Option<String> {
    if view.is_null() {
        return None;
    }
    unsafe {
        let is_view: bool = msg_send![view, isKindOfClass: class!(NSView)];
        if !is_view {
            return None;
        }
        TABS.with(|t| {
            t.borrow().iter().find(|(_, tab)| { let inside: bool = msg_send![view, isDescendantOf: &*tab.clip]; inside }).map(|(id, _)| id.clone())
        })
    }
}

fn page_mouse_down(tab: Option<String>) {
    let before = focused();
    if tab.is_none() {
        // Release native focus before forgetting which page held it.
        blur();
    }
    if tab != before {
        FOCUSED.with(|f| *f.borrow_mut() = tab.clone());
        if let Some(id) = before {
            event("browser.blurred", json!({"tab": id}));
        }
        if let Some(id) = tab {
            event("browser.focused", json!({"tab": id}));
        }
    }
}

/** Watches the app's own key and mouse presses: which page (if any) has the keyboard, and the app's
shortcuts typed while a page has it. */
fn install_monitor() {
    if MONITORING.with(|m| m.replace(true)) {
        return;
    }
    let handler = RcBlock::new(move |ev: *mut AnyObject| -> *mut AnyObject {
        unsafe {
            let kind: usize = msg_send![ev, type];
            let window: *mut AnyObject = msg_send![ev, window];
            if window.is_null() {
                return ev;
            }
            if kind == 1 {
                // A click: in a page, that page has the keyboard from now on; anywhere else, none does.
                let content: *mut AnyObject = msg_send![window, contentView];
                let at: CGPoint = msg_send![ev, locationInWindow];
                let hit: *mut AnyObject = if content.is_null() { content } else { msg_send![content, hitTest: at] };
                page_mouse_down(tab_holding(hit));
            } else if kind == 10 {
                let responder: *mut AnyObject = msg_send![window, firstResponder];

                let flags: usize = msg_send![ev, modifierFlags];
                let chars: *mut AnyObject = msg_send![ev, charactersIgnoringModifiers];
                let key = text(chars).to_lowercase();
                if detached::handle_key(window, flags, &key) { return std::ptr::null_mut(); }
                let Some(tab) = tab_holding(responder) else { return ev };
                if !detached::active() && reserved(flags, &key) {
                    // The app's own view takes this key (and the keyboard); the event carries on to it.
                    blur();
                    event("browser.blurred", json!({"tab": tab, "key": true}));
                } else if let Some(what) = edit_command(flags, &key) {
                    // ⌘V ⌘C ⌘X ⌘A ⌘Z: Chromium gets them from an Edit menu this app doesn't have, so the
                    // page is told directly (and the key is used up, so nothing else acts on it too).
                    let done = TABS.with(|t| t.borrow().get(&tab).is_some_and(|tab| matches!(&tab.engine, Engine::Chromium(page) if page.edit(what))));
                    if done {
                        return std::ptr::null_mut();
                    }
                }
            }
        }
        ev
    });
    unsafe {
        // 1 << 1: left mouse down; 1 << 10: key down.
        let mask: u64 = (1 << 1) | (1 << 10);
        let _: *mut AnyObject = msg_send![class!(NSEvent), addLocalMonitorForEventsMatchingMask: mask, handler: &*handler];
    }
    // The monitor lives as long as the app.
    std::mem::forget(handler);
}

// AppKit must run on a process's main thread. The integration test invokes this
// through a debug-only CLI flag, without opening or activating a visible window.
#[cfg(debug_assertions)]
pub(crate) fn check_focus_handoff() -> Result<(), String> {
    let _main = MainThreadMarker::new().ok_or("AppKit focus check must run on the main thread")?;
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let _: bool = msg_send![app, setActivationPolicy: 2isize];
        popup::check(_main)?;
        let frame = CGRect::new(CGPoint::new(0., 0.), CGSize::new(200., 200.));
        let window: Retained<AnyObject> = {
            let allocated: Allocated<AnyObject> = msg_send![class!(NSWindow), alloc];
            msg_send![allocated, initWithContentRect: frame, styleMask: 0usize, backing: 2usize, defer: false]
        };
        let _: () = msg_send![&*window, setReleasedWhenClosed: false];
        // Real responder-capable native views stand in for GPUI and a browser
        // page; no browser processes, network, or user's app state are involved.
        let host: Retained<AnyObject> = {
            let allocated: Allocated<AnyObject> = msg_send![class!(NSTextView), alloc];
            msg_send![allocated, initWithFrame: frame]
        };
        let _: () = msg_send![&*window, setContentView: &*host];
        let clip = new_clip(Retained::as_ptr(&host) as *mut AnyObject);
        let page: Retained<AnyObject> = {
            let allocated: Allocated<AnyObject> = msg_send![class!(NSTextView), alloc];
            msg_send![allocated, initWithFrame: frame]
        };
        let _: () = msg_send![&*clip, addSubview: &*page];
        let id = "focus-regression".to_string();
        TABS.with(|tabs| tabs.borrow_mut().insert(id.clone(), Tab {
            clip, engine: Engine::WebKit(page.clone()), frames: None, radius: 0., bottom_corners: false,
            shown: true, hidden: false, parked_at: None, size: frame.size, placed: None,
        }));
        for tracked in [Some(id.clone()), None] {
            let accepted: bool = msg_send![&*window, makeFirstResponder: &*page];
            if !accepted { return Err("Native test page could not become first responder".into()); }
            FOCUSED.with(|f| *f.borrow_mut() = tracked.clone());
            page_mouse_down(None);
            let responder: *mut AnyObject = msg_send![&*window, firstResponder];
            if responder != Retained::as_ptr(&host) as *mut AnyObject {
                return Err(format!("Clicking outside the browser left its native keyboard focus active (cached focus: {tracked:?})"));
            }
            if focused().is_some() { return Err("Browser focus was not cleared".into()); }
        }
        detached::check(Retained::as_ptr(&host) as *mut AnyObject, &id)?;
        TABS.with(|tabs| tabs.borrow_mut().clear());
        let _: () = msg_send![&*window, close];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    // Not `super::*`: gpui's own `test` attribute would shadow the standard one.
    use super::{address, edit_command, reserved, set_reserved, COMMAND, CONTROL, OPTION, SHIFT};

    #[test]
    fn addresses_get_a_scheme_and_words_search() {
        let s = "https://www.google.com/search?q={q}";
        assert_eq!(address("https://redo.com/a b", s), "https://redo.com/a b");
        assert_eq!(address("redo.com/x", s), "https://redo.com/x");
        assert_eq!(address("localhost:3000", s), "http://localhost:3000");
        assert_eq!(address("ui-x.redo.localhost:3680/apps", s), "http://ui-x.redo.localhost:3680/apps");
        assert_eq!(address("127.0.0.1:9200", s), "http://127.0.0.1:9200");
        assert_eq!(address("how do tiles work", s), "https://www.google.com/search?q=how%20do%20tiles%20work");
        assert_eq!(address("tiles", s), "https://www.google.com/search?q=tiles");
        assert_eq!(address("", s), "about:blank");
    }

    #[test]
    fn editing_keys_mean_editing_commands() {
        assert_eq!(edit_command(COMMAND, "v"), Some("paste"));
        assert_eq!(edit_command(COMMAND | SHIFT, "z"), Some("redo"));
        assert_eq!(edit_command(COMMAND, "a"), Some("select_all"));
        assert_eq!(edit_command(0, "v"), None);
        assert_eq!(edit_command(COMMAND | OPTION, "v"), None);
        assert_eq!(edit_command(CONTROL, "c"), None);
    }

    #[test]
    fn the_apps_chords_are_taken_back_from_a_page() {
        assert!(reserved(CONTROL | COMMAND, "\u{f702}"));
        assert!(reserved(CONTROL | SHIFT, "a"));
        assert!(reserved(COMMAND, "l"));
        assert!(reserved(COMMAND, "3"));
        assert!(!reserved(COMMAND, "k"));
        assert!(!reserved(COMMAND, "c"));
        assert!(!reserved(CONTROL, "a"));
        assert!(!reserved(0, "a"));
        set_reserved(&["cmd-k".to_string()]);
        assert!(reserved(COMMAND, "k"));
    }
}
