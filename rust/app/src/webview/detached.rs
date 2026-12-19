// One independent AppKit window for the browser tile. Only the clip view moves.
// The original Tab still owns the page, its Chromium target and the agent connection.
use super::*;
use objc2::sel;

type View = Retained<AnyObject>;
const BAR: f64 = 44.;
thread_local! {
    static PANEL: RefCell<Option<Panel>> = const { RefCell::new(None) };
    static DOCK: Cell<bool> = const { Cell::new(false) };
}

struct Panel {
    window: View,
    _target: Retained<Controls>,
    address: View,
    picker: View,
    back: View,
    forward: View,
    entries: Vec<(String, String)>,
    current: String,
    last_url: String,
    size: CGSize,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TurtwigBrowserControls"]
    struct Controls;
    unsafe impl NSObjectProtocol for Controls {}
    impl Controls {
        // Don't release the window or reparent a page inside an AppKit callback.
        #[unsafe(method(windowShouldClose:))]
        fn close_requested(&self, _window: &AnyObject) -> bool {
            DOCK.with(|d| d.set(true));
            false
        }
        #[unsafe(method(performBrowserAction:))]
        fn perform(&self, sender: &AnyObject) {
            let tag: isize = unsafe { msg_send![sender, tag] };
            match tag {
                1 => command("back"),
                2 => command("forward"),
                3 => command("reload"),
                4 => command("new"),
                5 => command("close"),
                6 => DOCK.with(|d| d.set(true)),
                7 => {
                    let value: *mut AnyObject = unsafe { msg_send![sender, stringValue] };
                    event("browser.window_command", json!({"op":"go","text":text(value)}));
                }
                8 => {
                    let index: isize = unsafe { msg_send![sender, indexOfSelectedItem] };
                    PANEL.with_borrow(|p| {
                        if let Some((id,_)) = p.as_ref().and_then(|p|p.entries.get(index as usize)) {
                            event("browser.window_command", json!({"op":"select","id":id}));
                        }
                    });
                }
                _ => {}
            }
        }
    }
);

fn command(op: &str) {
    event("browser.window_command", json!({"op":op}));
}

pub fn active() -> bool {
    PANEL.with_borrow(Option::is_some)
}

pub fn address_focus() {
    PANEL.with_borrow(|slot| {
        if let Some(p) = slot {
            unsafe {
                let _: () = msg_send![&*p.address, selectText: std::ptr::null::<AnyObject>()];
            }
        }
    });
}

pub fn handle_key(window: *mut AnyObject, flags: usize, key: &str) -> bool {
    if flags & (COMMAND | SHIFT | CONTROL | OPTION) != COMMAND
        || !PANEL.with_borrow(|p| {
            p.as_ref()
                .is_some_and(|p| Retained::as_ptr(&p.window) == window)
        })
    {
        return false;
    }
    match key {
        "l" => address_focus(),
        "t" => command("new"),
        "w" => command("close"),
        "r" => command("reload"),
        "[" => command("back"),
        "]" => command("forward"),
        _ => return false,
    }
    true
}

pub fn open() -> bool {
    create(true)
}
fn create(show: bool) -> bool {
    if active() {
        return false;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    blur();
    unsafe {
        let target: Retained<Controls> = msg_send![Controls::alloc(mtm), init];
        let screen: *mut AnyObject = msg_send![class!(NSScreen), mainScreen];
        if screen.is_null() {
            return false;
        }
        let visible: CGRect = msg_send![screen, visibleFrame];
        let w = (visible.size.width - 80.).clamp(680., 1280.);
        let h = (visible.size.height - 100.).clamp(360., 840.);
        let bounds = CGRect::new(CGPoint::new(0., 0.), CGSize::new(w, h));
        let alloc: Allocated<AnyObject> = msg_send![class!(NSWindow), alloc];
        // Titled, closable, miniaturizable and resizable. A normal window can move to its own Space.
        let window: View = msg_send![alloc, initWithContentRect: bounds, styleMask: 15usize, backing: 2usize, defer: false];
        let _: () = msg_send![&*window, setReleasedWhenClosed: false];
        let _: () = msg_send![&*window, setContentMinSize: CGSize::new(680.,280.)];
        let _: () = msg_send![&*window, setTitle: &*NSString::from_str("Turtwig Browser")];
        let _: () = msg_send![&*window, setDelegate: &*target];
        let _: () = msg_send![&*window, setTabbingMode: 2isize];
        let _: () = msg_send![&*window, center];
        let content: *mut AnyObject = msg_send![&*window, contentView];
        let control = |v: &AnyObject, tag: isize, x: f64, width: f64, mask: usize, tip: &str| {
            let frame = CGRect::new(CGPoint::new(x, h - 36.), CGSize::new(width, 28.));
            let _: () = msg_send![v, setFrame: frame];
            let _: () = msg_send![v, setAutoresizingMask: mask | 8usize];
            let _: () = msg_send![v, setTag: tag];
            let _: () = msg_send![v, setToolTip: &*NSString::from_str(tip)];
            let _: () = msg_send![v, setTarget: &*target];
            let _: () = msg_send![v, setAction: sel!(performBrowserAction:)];
            let _: () = msg_send![content, addSubview: v];
        };
        let button = |tag, x, label: &str, tip: &str| {
            let b: View = msg_send![class!(NSButton), buttonWithTitle: &*NSString::from_str(label), target: &*target, action: sel!(performBrowserAction:)];
            control(
                &b,
                tag,
                x,
                if tag == 6 { 76. } else { 34. },
                if tag >= 4 { 1 } else { 0 },
                tip,
            );
            b
        };
        let back = button(1, 8., "‹", "Back");
        let forward = button(2, 43., "›", "Forward");
        button(3, 78., "↻", "Reload");
        let picker: View = msg_send![class!(NSPopUpButton), new];
        control(&picker, 8, 118., 196., 0, "Switch tabs and agent groups");
        let address: View = msg_send![class!(NSTextField), new];
        let _: () = msg_send![&*address, setBezeled:true];
        let _: () = msg_send![&*address, setBezelStyle:1usize];
        let _: () = msg_send![&*address, setUsesSingleLineMode:true];
        let _: () = msg_send![&*address, setPlaceholderString:&*NSString::from_str("Search or enter address")];
        control(&address, 7, 320., w - 484., 2, "Address  ⌘L");
        button(4, w - 158., "+", "New tab  ⌘T");
        button(5, w - 123., "×", "Close tab  ⌘W");
        button(6, w - 84., "Dock", "Return browser to the tile grid");
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let front: bool = msg_send![app, isActive];
        if !show { /* AppKit regression test, off screen */
        } else if front {
            let _: () = msg_send![&*window, makeKeyAndOrderFront: std::ptr::null::<AnyObject>()];
        } else {
            let _: () = msg_send![&*window, orderBack: std::ptr::null::<AnyObject>()];
        }
        PANEL.set(Some(Panel {
            window,
            _target: target,
            address,
            picker,
            back,
            forward,
            entries: vec![],
            current: String::new(),
            last_url: String::new(),
            size: CGSize::new(0., 0.),
        }));
    }
    true
}

pub fn dock(window: &Window) -> bool {
    return_to(host_view(window))
}
fn return_to(host: Option<*mut AnyObject>) -> bool {
    DOCK.with(|d| d.set(false));
    let Some(panel) = PANEL.take() else {
        return false;
    };
    blur();
    unsafe {
        let content: *mut AnyObject = msg_send![&*panel.window, contentView];
        TABS.with_borrow_mut(|tabs| {
            for tab in tabs.values_mut() {
                let parent: *mut AnyObject = msg_send![&*tab.clip, superview];
                if parent != content {
                    continue;
                }
                tab.put_away();
                tab.frames = None;
                if let Some(host) = host {
                    let _: () = msg_send![host, addSubview: &*tab.clip];
                }
            }
        });
        let _: () = msg_send![&*panel.window, setDelegate:std::ptr::null::<AnyObject>()];
        let _: () = msg_send![&*panel.window, close];
    }
    event("browser.docked", json!({}));
    true
}

pub fn sync(
    window: &Window,
    state: &serde_json::Map<String, Value>,
    pages: &Value,
    name: impl Fn(&str) -> String,
) {
    if !active() {
        return;
    }
    if DOCK.with(Cell::get) {
        dock(window);
        return;
    }
    let Some(host) = host_view(window) else {
        return;
    };
    present(host, state, pages, name);
}
fn present(
    host: *mut AnyObject,
    state: &serde_json::Map<String, Value>,
    pages: &Value,
    name: impl Fn(&str) -> String,
) {
    let id = state
        .get("browser_cur")
        .and_then(Value::as_str)
        .unwrap_or("");
    let list = state
        .get("browser_tabs")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let item = list.iter().find(|t| t["id"].as_str() == Some(id));
    if let Some(t) = item {
        if !ensure(
            id,
            t["last"]
                .as_str()
                .or(t["url"].as_str())
                .unwrap_or("about:blank"),
            host,
        ) {
            return;
        }
    }
    let entries: Vec<_> = list
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            let key = t["id"].as_str()?;
            let page = &pages["tabs"][key];
            let group = t["chat"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(&name)
                .unwrap_or_else(|| "Yours".into());
            let title = page["title"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or(page["url"].as_str())
                .or(t["last"].as_str())
                .or(t["url"].as_str())
                .unwrap_or("New tab");
            Some((
                key.to_string(),
                format!(
                    "{}   {}   ·   {}",
                    i + 1,
                    group.chars().take(26).collect::<String>(),
                    title.chars().take(72).collect::<String>()
                ),
            ))
        })
        .collect();
    PANEL.with_borrow_mut(|slot| unsafe {
        let Some(p) = slot else { return };
        let content: *mut AnyObject = msg_send![&*p.window, contentView];
        let bounds: CGRect = msg_send![content, bounds];
        p.size = CGSize::new(bounds.size.width, (bounds.size.height - BAR).max(1.));
        let changed = p.current != id;
        if changed || p.entries != entries {
            if p.entries != entries {
                let _: () = msg_send![&*p.picker, removeAllItems];
                for (_, title) in &entries {
                    let _: () = msg_send![&*p.picker,addItemWithTitle:&*NSString::from_str(title)];
                }
                p.entries = entries;
            }
            if let Some(index) = p.entries.iter().position(|(k, _)| k == id) {
                let _: () = msg_send![&*p.picker,selectItemAtIndex:index as isize];
            }
        }
        let page = &pages["tabs"][id];
        let url = page["url"]
            .as_str()
            .filter(|s| *s != "about:blank")
            .unwrap_or("");
        let editor: *mut AnyObject = msg_send![&*p.address, currentEditor];
        if changed || (editor.is_null() && p.last_url != url) {
            let _: () = msg_send![&*p.address,setStringValue:&*NSString::from_str(url)];
            p.last_url = url.to_string();
        }
        for (button, k) in [(&p.back, "back"), (&p.forward, "forward")] {
            let enabled: bool = msg_send![&**button, isEnabled];
            if enabled != (page[k] == true) {
                let _: () = msg_send![&**button,setEnabled:!enabled];
            }
        }
        if changed {
            blur();
            p.current = id.to_string();
        }
        TABS.with_borrow_mut(|tabs| {
            for (key, tab) in tabs.iter_mut() {
                if key != id {
                    tab.put_away();
                    let parent: *mut AnyObject = msg_send![&*tab.clip, superview];
                    if parent == content {
                        let _: () = msg_send![host,addSubview:&*tab.clip];
                        tab.frames = None;
                    }
                    continue;
                }
                let view = tab.view();
                if view.is_null() {
                    continue;
                }
                let parent: *mut AnyObject = msg_send![&*tab.clip, superview];
                if parent != content {
                    let _: () = msg_send![content,addSubview:&*tab.clip];
                    tab.frames = None;
                    tab.placed = None;
                    let layer: *mut AnyObject = msg_send![&*tab.clip, layer];
                    if !layer.is_null() {
                        let _: () = msg_send![layer,setCornerRadius:0.0f64];
                    }
                    tab.radius = -1.;
                }
                let frame = CGRect::new(CGPoint::new(0., 0.), p.size);
                if tab.frames != Some((frame, frame)) {
                    let _: () = msg_send![&*tab.clip,setFrame:frame];
                    let _: () = msg_send![view,setFrame:frame];
                    tab.frames = Some((frame, frame));
                    tab.size = p.size;
                    if let Engine::Chromium(page) = &tab.engine {
                        page.resized();
                    }
                }
                tab.bring_out();
            }
        });
    });
}

pub fn info() -> Value {
    PANEL.with_borrow(|p| {
        p.as_ref().map_or(Value::Null, |p| {
            json!({
                "tab":p.current,"width":p.size.width,"height":p.size.height,
                "number":unsafe {let n:isize=msg_send![&*p.window,windowNumber];n}
            })
        })
    })
}

// Run inside the existing main-thread AppKit integration check.
#[cfg(debug_assertions)]
pub(super) fn check(host: *mut AnyObject, id: &str) -> Result<(), String> {
    let state = json!({"browser_cur":id,"browser_tabs":[{"id":id,"url":"about:blank"}]});
    for _ in 0..2 {
        if !create(false) || open() {
            return Err("Expected exactly one detached browser".into());
        }
        present(host, state.as_object().unwrap(), &json!({}), str::to_owned);
        let parent = || {
            with_tab(id, |tab| unsafe {
                let v: *mut AnyObject = msg_send![&*tab.clip, superview];
                v
            })
            .unwrap()
        };
        if parent() == host || info()["tab"] != id {
            return Err("Page stayed in the tile".into());
        }
        PANEL.with_borrow(|slot| unsafe {
            let panel = slot.as_ref().unwrap();
            let _: () = msg_send![&*panel.window,performClose:std::ptr::null::<AnyObject>()];
        });
        if !DOCK.with(Cell::get) || !return_to(Some(host)) || parent() != host || active() {
            return Err("Closing the detached window did not restore the same page".into());
        }
    }
    Ok(())
}
