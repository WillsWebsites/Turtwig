/*! Chromium (the Chromium Embedded Framework) as the browser tabs' engine.

The framework and its helper apps live in the app bundle's Frameworks folder (rust/app/bundle.sh puts them
there); a binary run outside a bundle has no Chromium and `webview` falls back to the system's WebKit.

Chromium's work runs on the app's own main thread: it says when it next needs time
(`on_schedule_message_pump_work`) and `pump` (called from a timer the app keeps) gives it that time.

Every page answers the Chrome DevTools Protocol two ways: from inside the app (`cdp`, used for
`browser.eval`, `browser.snapshot` and `browser.cdp`), and for outside tools on a local port
(`browser.debug_port`; Playwright's connectOverCDP, chrome://inspect), where each tab is a page target. */

use cef::*;
mod fastpass;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

/** The framework loaded (`load`), and Chromium started (`init`). */
static LOADED: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
/** Chromium can make pages now (its start-up finished). */
static READY: AtomicBool = AtomicBool::new(false);
/** When Chromium next wants time, in ms since `EPOCH` (i64::MAX: not asked). */
static PUMP_DUE: AtomicI64 = AtomicI64::new(0);
static PUMPING: AtomicBool = AtomicBool::new(false);
static EPOCH: OnceLock<Instant> = OnceLock::new();
/** `browser.keychain: false`: cookies are encrypted with a fixed key, not one kept in the Keychain. */
static MOCK_KEYCHAIN: AtomicBool = AtomicBool::new(false);
/** `-[NSApplication isHandlingSendEvent]`, which Chromium asks the app for. */
static HANDLING_SEND_EVENT: AtomicBool = AtomicBool::new(false);
static SEND_EVENT: OnceLock<usize> = OnceLock::new();
static DEBUG_PORT: AtomicI64 = AtomicI64::new(0);
static SOCKET_PROTECTED: AtomicBool = AtomicBool::new(false);
static NEXT_SCAN: AtomicI64 = AtomicI64::new(0);
/** Where pages' icons are kept as PNG files (by their address), for the tab strip. */
static FAVICONS: OnceLock<std::path::PathBuf> = OnceLock::new();

fn now_ms() -> i64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as i64
}

/** One tab's page as Chromium last reported it. */
#[derive(Default, Clone)]
struct PageState {
    tab: String,
    url: String,
    title: String,
    loading: bool,
    back: bool,
    forward: bool,
    progress: f64,
    /** Its DevTools target id (the page's name on the debug port). */
    target: String,
    /** The address that didn't load, while the "didn't load" page stands in for it. */
    failed: Option<String>,
    /** The page's icon as a PNG file (in the profile's `favicons` folder), once Chromium has fetched it. */
    favicon: String,
    /** Find in page: how many matches, and which is active (0: none). */
    find_count: i32,
    find_active: i32,
}

/** What a DevTools answer is for. */
enum Waiting {
    /** `browser.eval`: the request to answer. */
    Eval(u64),
    /** `browser.snapshot`: the request, and where the PNG goes. */
    Snapshot(u64, String),
    /** `browser.cdp`: the raw result. */
    Raw(u64),
    /** The page's own target id. */
    Target(i32),
    /** A picture of the page for the window's snapshot (`take_capture`). */
    Capture(u64),
    /** One cookie of a `set_cookies` job (the request). */
    Cookie(u64),
}

thread_local! {
    /** Pages by Chromium's browser id. */
    static PAGES: RefCell<HashMap<i32, PageState>> = RefCell::new(HashMap::new());
    static BROWSERS: RefCell<HashMap<i32, Browser>> = RefCell::new(HashMap::new());
    static OBSERVERS: RefCell<HashMap<i32, Registration>> = RefCell::new(HashMap::new());
    static WAITING: RefCell<HashMap<i32, Waiting>> = RefCell::new(HashMap::new());
    static NEXT_MESSAGE: Cell<i32> = const { Cell::new(1) };
    static CLIENT: RefCell<Option<Client>> = const { RefCell::new(None) };
    static LOADER: RefCell<Option<library_loader::LibraryLoader>> = const { RefCell::new(None) };
    /** `set_cookies` jobs under way, by request: cookies (set, refused, still to answer). */
    static COOKIE_JOBS: RefCell<HashMap<u64, (usize, usize, usize)>> = RefCell::new(HashMap::new());
    /** Pages' pictures asked for with `Page::capture`, by key: the PNG, or None when it failed. */
    static CAPTURES: RefCell<HashMap<u64, Option<Vec<u8>>>> = RefCell::new(HashMap::new());
}

fn id_of(browser: Option<&mut Browser>) -> Option<i32> {
    browser.map(|b| b.identifier())
}

fn with_page(browser: Option<&mut Browser>, f: impl FnOnce(&mut PageState)) {
    if let Some(id) = id_of(browser) {
        PAGES.with(|p| {
            if let Some(page) = p.borrow_mut().get_mut(&id) {
                f(page);
            }
        });
    }
}

fn tab_of(id: i32) -> Option<String> {
    PAGES.with(|p| p.borrow().get(&id).map(|s| s.tab.clone()))
}

wrap_app! {
    struct TurtwigApp;

    impl App {
        fn on_before_command_line_processing(&self, process_type: Option<&CefString>, command_line: Option<&mut CommandLine>) {
            // The browser process only (helpers get their switches from it).
            if process_type.is_some_and(|t| !t.to_string().is_empty()) {
                return;
            }
            let Some(line) = command_line else { return };
            // Use Chromium's normal throttling for idle hidden tabs. Browser commands
            // unhide the target's clipped view without showing it to the user.
            // No Keychain: macOS asks to allow the access (a system dialog over everything) whenever it
            // doesn't recognise the build that made the item.
            if MOCK_KEYCHAIN.load(Ordering::SeqCst) {
                line.append_switch(Some(&CefString::from("use-mock-keychain")));
            }
            // No web notifications: macOS would ask to allow them for "Turtwig Helper" as the app starts.
            line.append_switch(Some(&CefString::from("disable-notifications")));
            // Tools on this Mac may attach to the debug port (Playwright, chrome://inspect).
            line.append_switch_with_value(Some(&CefString::from("remote-allow-origins")), Some(&CefString::from("*")));
        }

        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(TurtwigProcessHandler::new())
        }
    }
}

wrap_browser_process_handler! {
    struct TurtwigProcessHandler;

    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            READY.store(true, Ordering::SeqCst);
        }

        /// May come from any thread: only notes when the next turn is due.
        fn on_schedule_message_pump_work(&self, delay_ms: i64) {
            PUMP_DUE.store(now_ms() + delay_ms.max(0), Ordering::SeqCst);
        }
    }
}

wrap_client! {
    struct TurtwigClient;

    impl Client {
        fn permission_handler(&self) -> Option<PermissionHandler> {
            Some(fastpass::FastPassPermissions::new())
        }
        fn request_handler(&self) -> Option<RequestHandler> {
            Some(fastpass::FastPassNavigation::new())
        }

        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(TurtwigDisplay::new())
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(TurtwigLifeSpan::new())
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(TurtwigLoad::new())
        }

        fn focus_handler(&self) -> Option<FocusHandler> {
            Some(TurtwigFocus::new())
        }

        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(TurtwigDownload::new())
        }

        fn find_handler(&self) -> Option<FindHandler> {
            Some(TurtwigFind::new())
        }
    }
}

wrap_find_handler! {
    struct TurtwigFind;

    impl FindHandler {
        fn on_find_result(&self, browser: Option<&mut Browser>, _identifier: ::std::os::raw::c_int, count: ::std::os::raw::c_int, _rect: Option<&Rect>, active: ::std::os::raw::c_int, _final_update: ::std::os::raw::c_int) {
            with_page(browser, |p| {
                p.find_count = count;
                p.find_active = active;
            });
        }
    }
}

/** A file name that isn't taken in `dir`: "report.pdf", then "report (1).pdf", "report (2).pdf"... */
fn free_name(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let clean: String = name.chars().map(|c| if c == '/' || c == '\\' || c == ':' || c.is_control() { '_' } else { c }).collect();
    let clean = if clean.trim().is_empty() || clean.starts_with('.') { format!("download{clean}") } else { clean };
    let path = std::path::Path::new(&clean);
    let (stem, ext) = (path.file_stem().and_then(|s| s.to_str()).unwrap_or("download").to_string(), path.extension().and_then(|s| s.to_str()).map(|e| format!(".{e}")).unwrap_or_default());
    let mut n = 0;
    loop {
        let candidate = dir.join(if n == 0 { format!("{stem}{ext}") } else { format!("{stem} ({n}){ext}") });
        if !candidate.exists() {
            return candidate;
        }
        n += 1;
    }
}

wrap_download_handler! {
    struct TurtwigDownload;

    impl DownloadHandler {
        /// Downloads are allowed (the wrapper's default answer is no).
        fn can_download(&self, _browser: Option<&mut Browser>, _url: Option<&CefString>, _method: Option<&CefString>) -> ::std::os::raw::c_int {
            1
        }

        /// A download goes to ~/Downloads without asking (the name made unique); the app is told, to say so.
        fn on_before_download(&self, browser: Option<&mut Browser>, _item: Option<&mut DownloadItem>, suggested_name: Option<&CefString>, callback: Option<&mut BeforeDownloadCallback>) -> ::std::os::raw::c_int {
            let name = suggested_name.map(CefString::to_string).unwrap_or_default();
            let dir = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("Downloads");
            let _ = std::fs::create_dir_all(&dir);
            let path = free_name(&dir, &name);
            if let Some(cb) = callback {
                cb.cont(Some(&CefString::from(path.to_string_lossy().as_ref())), 0);
            }
            let tab = id_of(browser).and_then(tab_of);
            crate::webview::event("browser.download", json!({"tab": tab, "state": "started", "name": path.file_name().and_then(|n| n.to_str()).unwrap_or(""), "path": path.to_string_lossy()}));
            1
        }

        fn on_download_updated(&self, browser: Option<&mut Browser>, item: Option<&mut DownloadItem>, _callback: Option<&mut DownloadItemCallback>) {
            let Some(item) = item else { return };
            let state = if item.is_complete() != 0 {
                "done"
            } else if item.is_canceled() != 0 || item.is_interrupted() != 0 {
                "failed"
            } else {
                return;
            };
            let path = CefString::from(&item.full_path()).to_string();
            let name = std::path::Path::new(&path).file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
            let tab = id_of(browser).and_then(tab_of);
            crate::webview::event("browser.download", json!({"tab": tab, "state": state, "name": name, "path": path}));
        }
    }
}

wrap_focus_handler! {
    struct TurtwigFocus;

    impl FocusHandler {
        /// A page that loads (a new tab, a navigation) doesn't take the keyboard from wherever the user is
        /// typing (the address field, a message box): only a click in it, or the app, gives it the keyboard.
        fn on_set_focus(&self, _browser: Option<&mut Browser>, source: FocusSource) -> ::std::os::raw::c_int {
            (sys::cef_focus_source_t::from(source) == sys::cef_focus_source_t::FOCUS_SOURCE_NAVIGATION) as _
        }
    }
}

wrap_download_image_callback! {
    struct TurtwigFavicon {
        id: i32,
        path: String,
    }

    impl DownloadImageCallback {
        fn on_download_image_finished(&self, _image_url: Option<&CefString>, _http_status_code: ::std::os::raw::c_int, image: Option<&mut Image>) {
            let Some(image) = image else { return };
            let (mut w, mut h) = (0, 0);
            // At twice its size in points: sharp on a Retina display.
            let Some(png) = image.as_png(2., 1, Some(&mut w), Some(&mut h)).or_else(|| image.as_png(1., 1, Some(&mut w), Some(&mut h))) else { return };
            let mut bytes = vec![0u8; png.size()];
            if bytes.is_empty() || png.data(Some(&mut bytes), 0) == 0 {
                return;
            }
            let path = std::path::Path::new(&self.path);
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if std::fs::write(path, bytes).is_ok() {
                let id = self.id;
                PAGES.with(|p| {
                    if let Some(page) = p.borrow_mut().get_mut(&id) {
                        page.favicon = self.path.clone();
                    }
                });
            }
        }
    }
}

wrap_display_handler! {
    struct TurtwigDisplay;

    impl DisplayHandler {
        fn on_address_change(&self, browser: Option<&mut Browser>, frame: Option<&mut Frame>, url: Option<&CefString>) {
            if frame.is_some_and(|f| f.is_main() != 0) {
                let url = url.map(CefString::to_string).unwrap_or_default();
                with_page(browser, |p| {
                    // The "didn't load" page stands in for the address that failed: that address stays shown.
                    if url.starts_with("data:text/html;base64,") && p.failed.is_some() {
                        p.url = p.failed.clone().unwrap_or_default();
                    } else {
                        p.failed = None;
                        p.url = url;
                    }
                });
            }
        }

        /// The page's icon: fetched by Chromium (any format a page may use), kept as a PNG file the tab strip shows.
        fn on_favicon_urlchange(&self, browser: Option<&mut Browser>, icon_urls: Option<&mut CefStringList>) {
            let Some(browser) = browser else { return };
            let id = browser.identifier();
            let first = icon_urls.and_then(|list| {
                let raw: *mut sys::_cef_string_list_t = list.into();
                // A copy of the list, which this owns (the original is Chromium's).
                let copy = unsafe { sys::cef_string_list_copy(raw) };
                (!copy.is_null()).then(|| CefStringList::from(copy)).and_then(|l| l.into_iter().find(|u| !u.is_empty()))
            });
            let (Some(url), Some(dir)) = (first, FAVICONS.get()) else { return };
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            url.hash(&mut hasher);
            let path = dir.join(format!("{:016x}.png", hasher.finish()));
            let file = path.to_string_lossy().into_owned();
            if path.exists() {
                PAGES.with(|p| {
                    if let Some(page) = p.borrow_mut().get_mut(&id) {
                        page.favicon = file.clone();
                    }
                });
                return;
            }
            if let Some(host) = browser.host() {
                let mut done = TurtwigFavicon::new(id, file);
                host.download_image(Some(&CefString::from(url.as_str())), 1, 64, 0, Some(&mut done));
            }
        }

        fn on_title_change(&self, browser: Option<&mut Browser>, title: Option<&CefString>) {
            let title = title.map(CefString::to_string).unwrap_or_default();
            with_page(browser, |p| p.title = title);
        }

        fn on_loading_progress_change(&self, browser: Option<&mut Browser>, progress: f64) {
            with_page(browser, |p| p.progress = progress);
        }
    }
}

wrap_load_handler! {
    struct TurtwigLoad;

    impl LoadHandler {
        fn on_loading_state_change(&self, browser: Option<&mut Browser>, is_loading: ::std::os::raw::c_int, can_go_back: ::std::os::raw::c_int, can_go_forward: ::std::os::raw::c_int) {
            with_page(browser, |p| {
                p.loading = is_loading != 0;
                p.back = can_go_back != 0;
                p.forward = can_go_forward != 0;
            });
        }

        fn on_load_error(&self, browser: Option<&mut Browser>, frame: Option<&mut Frame>, error_code: Errorcode, error_text: Option<&CefString>, failed_url: Option<&CefString>) {
            // A cancelled load (another navigation took over) is not an error.
            if sys::cef_errorcode_t::from(error_code) == sys::cef_errorcode_t::ERR_ABORTED {
                return;
            }
            let Some(frame) = frame.filter(|f| f.is_main() != 0) else { return };
            let why = error_text.map(CefString::to_string).unwrap_or_default();
            let url = failed_url.map(CefString::to_string).unwrap_or_default();
            let id = id_of(browser);
            if let Some(tab) = id.and_then(tab_of) {
                crate::webview::event("browser.load_failed", json!({"tab": tab, "url": url, "error": why}));
            }
            if let Some(id) = id {
                PAGES.with(|p| {
                    if let Some(page) = p.borrow_mut().get_mut(&id) {
                        page.failed = Some(url.clone());
                    }
                });
            }
            let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
            let page = format!("<html><head><title>Didn't load</title></head><body style=\"font: 14px -apple-system; color: #a6accd; background: #1b1e28; padding: 48px\"><h3 style=\"color: #e4f0fb\">This page didn't load</h3><p>{}</p><p style=\"opacity: .7\">{}</p></body></html>", esc(&url), esc(&why));
            use base64::Engine as _;
            let data = format!("data:text/html;base64,{}", base64::engine::general_purpose::STANDARD.encode(page));
            frame.load_url(Some(&CefString::from(data.as_str())));
        }
    }
}

wrap_life_span_handler! {
    struct TurtwigLifeSpan;

    impl LifeSpanHandler {
        /// A link that wants a new window (target=_blank, window.open): reported, for a new tab; no window is made.
        fn on_before_popup(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: ::std::os::raw::c_int,
            target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            _target_disposition: WindowOpenDisposition,
            _user_gesture: ::std::os::raw::c_int,
            _popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            let url = target_url.map(CefString::to_string).unwrap_or_default();
            let mut browser = browser;
            if fastpass::handoff(browser.as_deref_mut(), _frame, &url) { return 1; }
            let tab = id_of(browser).and_then(tab_of);
            crate::webview::event("browser.new_window", json!({"tab": tab, "url": url}));
            1
        }

        /// The tab is closing. True: the app sees to it itself (webview::close takes the page's view out of the
        /// window). Chromium's default is to tell the page's top-level window to close, and that window is
        /// the app's own: closing a tab closed Turtwig.
        fn do_close(&self, _browser: Option<&mut Browser>) -> ::std::os::raw::c_int {
            1
        }

        fn on_before_close(&self, browser: Option<&mut Browser>) {
            if let Some(id) = id_of(browser) {
                fastpass::close(id);
                PAGES.with(|p| p.borrow_mut().remove(&id));
                BROWSERS.with(|b| b.borrow_mut().remove(&id));
                OBSERVERS.with(|o| o.borrow_mut().remove(&id));
            }
        }
    }
}

wrap_dev_tools_message_observer! {
    struct TurtwigDevTools;

    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(&self, browser: Option<&mut Browser>, message_id: ::std::os::raw::c_int, success: ::std::os::raw::c_int, result: Option<&[u8]>) {
            let Some(waiting) = WAITING.with(|w| w.borrow_mut().remove(&message_id)) else { return };
            let value: Value = result.and_then(|r| serde_json::from_slice(r).ok()).unwrap_or(Value::Null);
            let failed = |v: &Value| v["message"].as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
            match waiting {
                Waiting::Target(id) => {
                    if let Some(target) = value["targetInfo"]["targetId"].as_str() {
                        PAGES.with(|p| {
                            if let Some(page) = p.borrow_mut().get_mut(&id) {
                                page.target = target.to_string();
                            }
                        });
                    }
                }
                Waiting::Cookie(request) => {
                    let set = success != 0 && value["success"].as_bool() != Some(false);
                    let done = COOKIE_JOBS.with(|j| {
                        let mut jobs = j.borrow_mut();
                        let job = jobs.get_mut(&request)?;
                        if set { job.0 += 1 } else { job.1 += 1 }
                        job.2 = job.2.saturating_sub(1);
                        if job.2 == 0 { jobs.remove(&request) } else { None }
                    });
                    if let Some((set, refused, _)) = done {
                        crate::webview::event("browser.result", json!({"request": request, "value": {"set": set, "refused": refused}}));
                    }
                }
                Waiting::Capture(key) => {
                    use base64::Engine as _;
                    let png = value["data"].as_str().filter(|_| success != 0).and_then(|d| base64::engine::general_purpose::STANDARD.decode(d).ok());
                    CAPTURES.with(|c| c.borrow_mut().insert(key, png));
                }
                Waiting::Raw(request) => {
                    let fields = if success != 0 { json!({"request": request, "value": value}) } else { json!({"request": request, "error": failed(&value)}) };
                    crate::webview::event("browser.result", fields);
                }
                Waiting::Eval(request) => {
                    let fields = if success == 0 {
                        json!({"request": request, "error": failed(&value)})
                    } else if let Some(e) = value.get("exceptionDetails") {
                        let why = e["exception"]["description"].as_str().or(e["text"].as_str()).unwrap_or("the script threw").to_string();
                        json!({"request": request, "error": why})
                    } else {
                        json!({"request": request, "value": value["result"]["value"]})
                    };
                    crate::webview::event("browser.result", fields);
                }
                Waiting::Snapshot(request, path) => {
                    use base64::Engine as _;
                    let png = value["data"].as_str().and_then(|d| base64::engine::general_purpose::STANDARD.decode(d).ok());
                    let fields = match png {
                        Some(bytes) if success != 0 => match std::fs::write(&path, bytes) {
                            Ok(()) => json!({"request": request, "value": path}),
                            Err(e) => json!({"request": request, "error": format!("couldn't write {path}: {e}")}),
                        },
                        _ => json!({"request": request, "error": if success != 0 { "no picture".to_string() } else { failed(&value) }}),
                    };
                    crate::webview::event("browser.result", fields);
                }
            }
            let _ = browser;
        }
    }
}

/** Chromium is in this app bundle. */
fn framework() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let p = exe.parent()?.join("../Frameworks/Chromium Embedded Framework.framework/Chromium Embedded Framework");
    p.exists().then_some(p)
}

fn helper() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let frameworks = exe.parent()?.join("../Frameworks");
    let found = std::fs::read_dir(&frameworks).ok()?.flatten().map(|e| e.path()).find(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(" Helper.app")))?;
    let name = found.file_stem()?.to_str()?.to_string();
    let bin = found.join("Contents/MacOS").join(name);
    bin.exists().then(|| bin.canonicalize().unwrap_or(bin))
}

/** First thing in `main`: loads Chromium when the app bundle has it. False: no Chromium here. */
pub fn load() -> bool {
    if framework().is_none() || helper().is_none() {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    let loader = library_loader::LibraryLoader::new(&exe, false);
    if !loader.load() {
        return false;
    }
    LOADER.with(|l| *l.borrow_mut() = Some(loader));
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    LOADED.store(true, Ordering::SeqCst);
    true
}

pub fn available() -> bool {
    STARTED.load(Ordering::SeqCst)
}

pub fn ready() -> bool {
    READY.load(Ordering::SeqCst)
}

pub fn debug_port() -> Option<u16> {
    Some(DEBUG_PORT.load(Ordering::SeqCst)).filter(|p| *p > 0 && available()).map(|p| p as u16)
}

type Imp = unsafe extern "C-unwind" fn();

extern "C-unwind" fn is_handling_send_event(_this: *mut objc2::runtime::AnyObject, _cmd: objc2::runtime::Sel) -> objc2::runtime::Bool {
    objc2::runtime::Bool::new(HANDLING_SEND_EVENT.load(Ordering::SeqCst))
}

extern "C-unwind" fn set_handling_send_event(_this: *mut objc2::runtime::AnyObject, _cmd: objc2::runtime::Sel, handling: objc2::runtime::Bool) {
    HANDLING_SEND_EVENT.store(handling.as_bool(), Ordering::SeqCst);
}

extern "C-unwind" fn send_event(this: *mut objc2::runtime::AnyObject, cmd: objc2::runtime::Sel, event: *mut objc2::runtime::AnyObject) {
    let was = HANDLING_SEND_EVENT.swap(true, Ordering::SeqCst);
    if let Some(original) = SEND_EVENT.get() {
        let original: extern "C-unwind" fn(*mut objc2::runtime::AnyObject, objc2::runtime::Sel, *mut objc2::runtime::AnyObject) = unsafe { std::mem::transmute(*original) };
        original(this, cmd, event);
    }
    if !was {
        HANDLING_SEND_EVENT.store(false, Ordering::SeqCst);
    }
}

/** Chromium needs the application object to say whether it is inside `sendEvent:` (CefAppProtocol): the
app's own NSApplication class (GPUI's) gets those two methods, and its `sendEvent:` keeps the flag. */
fn teach_application() -> bool {
    use objc2::ffi::{class_addMethod, class_getInstanceMethod, method_getImplementation, method_getTypeEncoding, method_setImplementation, object_getClass};
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send, sel};
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return false;
        }
        let cls = object_getClass(app.cast()) as *mut objc2::runtime::AnyClass;
        if cls.is_null() {
            return false;
        }
        let already: bool = msg_send![app, respondsToSelector: sel!(isHandlingSendEvent)];
        if already {
            return true;
        }
        class_addMethod(cls, sel!(isHandlingSendEvent), std::mem::transmute::<_, Imp>(is_handling_send_event as extern "C-unwind" fn(_, _) -> _), c"B@:".as_ptr());
        class_addMethod(cls, sel!(setHandlingSendEvent:), std::mem::transmute::<_, Imp>(set_handling_send_event as extern "C-unwind" fn(_, _, _)), c"v@:B".as_ptr());
        let selector = sel!(sendEvent:);
        let method = class_getInstanceMethod(cls, selector);
        if method.is_null() {
            return false;
        }
        let Some(original) = method_getImplementation(method) else { return false };
        let _ = SEND_EVENT.set(original as usize);
        let ours = std::mem::transmute::<_, Imp>(send_event as extern "C-unwind" fn(_, _, _));
        // Its own override when the class only inherits `sendEvent:`; else the class's method is replaced.
        if !class_addMethod(cls, selector, ours, method_getTypeEncoding(method)).as_bool() {
            let own = class_getInstanceMethod(cls, selector);
            method_setImplementation(own as *mut _, ours);
        }
        true
    }
}

/** Starts Chromium (once the application object exists). `profile`: where its cookies, storage and cache
live; `port`: the DevTools port for outside tools (0: none). False: no Chromium (the reason is logged). */
pub fn init(profile: &std::path::Path, port: u16, keychain: Option<&str>) -> bool {
    if !LOADED.load(Ordering::SeqCst) || STARTED.load(Ordering::SeqCst) {
        return STARTED.load(Ordering::SeqCst);
    }
    MOCK_KEYCHAIN.store(keychain.is_none(), Ordering::SeqCst);
    let keychain = keychain.unwrap_or("Turtwig Browser Safe Storage");
    let Some(helper) = helper() else { return false };
    if !teach_application() {
        eprintln!("chromium: the application object can't take CefAppProtocol");
        return false;
    }
    let _ = std::fs::create_dir_all(profile);
    let _ = FAVICONS.set(profile.join("favicons"));
    let args = args::Args::new();
    let path = |p: &std::path::Path| CefString::from(p.to_string_lossy().as_ref());
    let settings = Settings {
        no_sandbox: 1,
        external_message_pump: 1,
        browser_subprocess_path: path(&helper),
        root_cache_path: path(profile),
        cache_path: path(&profile.join("Default")),
        persist_session_cookies: 1,
        remote_debugging_port: port as _,
        log_file: path(&profile.join("chromium.log")),
        log_severity: LogSeverity::WARNING,
        background_color: 0xff1b1e28,
        // Its own Keychain item for cookie encryption (never Chrome's).
        keychain_service_name: CefString::from(keychain),
        keychain_account_name: CefString::from(keychain),
        ..Default::default()
    };
    let mut app = TurtwigApp::new();
    PUMP_DUE.store(now_ms(), Ordering::SeqCst);
    if initialize(Some(args.as_main_args()), Some(&settings), Some(&mut app), std::ptr::null_mut()) != 1 {
        eprintln!("chromium: didn't start");
        return false;
    }
    DEBUG_PORT.store(port as i64, Ordering::SeqCst);
    // open_main starts daemon connectors before the pump's first timer tick.
    protect_before_spawn();
    STARTED.store(true, Ordering::SeqCst);
    stay_awake();
    true
}

/** Tells macOS the app has work to do while its window is covered or in the background: without this
App Nap slows the whole process to a crawl, and agents' pages (and the tools driving them) stall. The
Mac may still sleep when idle. */
fn stay_awake() {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    unsafe {
        let info: *mut AnyObject = msg_send![class!(NSProcessInfo), processInfo];
        // NSActivityUserInitiatedAllowingIdleSystemSleep.
        let options: u64 = 0x00FF_FFFF & !(1 << 20);
        let reason = objc2_foundation::NSString::from_str("Browser tabs keep running for agents");
        let token: *mut AnyObject = msg_send![info, beginActivityWithOptions: options, reason: &*reason];
        if !token.is_null() {
            // Held for the life of the app.
            let _: *mut AnyObject = msg_send![token, retain];
        }
    }
}

/** Chromium's DevTools port is a listening socket every program this app starts would inherit (the
daemon outlives the app, so it kept the port after the app quit and the next app couldn't take it back on
IPv4). Marks it close-on-exec, as soon as Chromium has opened it. */
pub(crate) fn protect_before_spawn() {
    let port = DEBUG_PORT.load(Ordering::SeqCst);
    if port > 0 && !SOCKET_PROTECTED.load(Ordering::SeqCst) && protect_debug_socket(port as u16) {
        SOCKET_PROTECTED.store(true, Ordering::SeqCst);
    }
}

fn protect_debug_socket(port: u16) -> bool {
    let mut found = false;
    for fd in 3..512 {
        unsafe {
            // Darwin returns ENOPROTOOPT for getsockopt(SO_ACCEPTCONN).
            // Identify the loopback TCP endpoint by its bound address instead.
            let mut addr: libc::sockaddr_storage = std::mem::zeroed();
            let mut alen = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
            if libc::getsockname(fd, (&mut addr as *mut libc::sockaddr_storage).cast(), &mut alen) != 0 {
                continue;
            }
            let at = match addr.ss_family as libc::c_int {
                libc::AF_INET => {
                    let v4 = &*(&addr as *const libc::sockaddr_storage as *const libc::sockaddr_in);
                    if !std::net::Ipv4Addr::from(v4.sin_addr.s_addr.to_ne_bytes()).is_loopback() {
                        continue;
                    }
                    u16::from_be(v4.sin_port)
                }
                libc::AF_INET6 => {
                    let v6 = &*(&addr as *const libc::sockaddr_storage as *const libc::sockaddr_in6);
                    if !std::net::Ipv6Addr::from(v6.sin6_addr.s6_addr).is_loopback() {
                        continue;
                    }
                    u16::from_be(v6.sin6_port)
                }
                _ => continue,
            };
            if at == port {
                let mut kind: libc::c_int = 0;
                let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
                if libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_TYPE, (&mut kind as *mut libc::c_int).cast(), &mut len) != 0 || kind != libc::SOCK_STREAM {
                    continue;
                }
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags >= 0 && libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) == 0 {
                    found = true;
                }
            }
        }
    }
    found
}

#[cfg(test)]
mod debug_socket_tests {
    use std::os::fd::AsRawFd;

    #[test]
    fn marks_both_loopback_families_close_on_exec() {
        for addr in ["127.0.0.1:0", "[::1]:0"] {
            let listener = std::net::TcpListener::bind(addr).unwrap();
            let fd = listener.as_raw_fd();
            let port = listener.local_addr().unwrap().port();
            // Simulate the descriptor Chromium creates without close-on-exec.
            assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFD, 0) }, 0);
            assert!(super::protect_debug_socket(port));
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            assert!(flags >= 0 && flags & libc::FD_CLOEXEC != 0);
        }
    }
}

/** Gives Chromium its turn when it asked for one (and at least every 50 ms). Called often, from the main thread. */
pub fn pump() {
    if !STARTED.load(Ordering::SeqCst) {
        return;
    }
    let now = now_ms();
    // Chromium opens its DevTools port a moment after start: looked for until it is found.
    if !SOCKET_PROTECTED.load(Ordering::SeqCst) && now >= NEXT_SCAN.load(Ordering::SeqCst) {
        // Twice a second, for half a minute at most (a port that never opened isn't worth more).
        NEXT_SCAN.store(now + 500, Ordering::SeqCst);
        protect_before_spawn();
        if now > 30_000 || DEBUG_PORT.load(Ordering::SeqCst) == 0 {
            NEXT_SCAN.store(i64::MAX, Ordering::SeqCst);
        }
    }
    if now < PUMP_DUE.load(Ordering::SeqCst) {
        return;
    }
    if PUMPING.swap(true, Ordering::SeqCst) {
        return;
    }
    // Chromium asks again (on_schedule_message_pump_work) while it works; without that, soon anyway.
    PUMP_DUE.store(now + 50, Ordering::SeqCst);
    do_message_loop_work();
    PUMPING.store(false, Ordering::SeqCst);
}

/** Before the app quits: pages close and Chromium stops (its helpers exit, the profile is left clean). */
pub fn shutdown() {
    if !STARTED.swap(false, Ordering::SeqCst) {
        return;
    }
    let all: Vec<Browser> = BROWSERS.with(|b| b.borrow().values().cloned().collect());
    for b in all {
        if let Some(host) = b.host() {
            host.close_browser(1);
        }
    }
    for _ in 0..40 {
        do_message_loop_work();
        if BROWSERS.with(|b| b.borrow().is_empty()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    OBSERVERS.with(|o| o.borrow_mut().clear());
    CLIENT.with(|c| *c.borrow_mut() = None);
    cef::shutdown();
}

fn client() -> Client {
    CLIENT.with(|c| c.borrow_mut().get_or_insert_with(TurtwigClient::new).clone())
}

fn next_message() -> i32 {
    NEXT_MESSAGE.with(|n| {
        let v = n.get();
        n.set(if v >= i32::MAX - 1 { 1 } else { v + 1 });
        v
    })
}

/** The picture asked for with `Page::capture(key)`: None while Chromium hasn't answered; Some(None) when it failed. */
pub fn take_capture(key: u64) -> Option<Option<Vec<u8>>> {
    CAPTURES.with(|c| c.borrow_mut().remove(&key))
}

/** One page: Chromium's browser id. */
#[derive(Clone, Copy, PartialEq)]
pub struct Page(pub i32);

/** Makes tab `tab`'s page inside `parent` (an NSView), `width` × `height` points, showing `url`. */
pub fn create(tab: &str, parent: *mut std::ffi::c_void, width: i32, height: i32, url: &str) -> Option<Page> {
    if !ready() {
        return None;
    }
    let info = WindowInfo { runtime_style: RuntimeStyle::ALLOY, ..Default::default() }.set_as_child(parent.cast(), &Rect { x: 0, y: 0, width: width.max(1), height: height.max(1) });
    let settings = BrowserSettings { background_color: 0xff1b1e28, ..Default::default() };
    let mut client = client();
    let browser = browser_host_create_browser_sync(Some(&info), Some(&mut client), Some(&CefString::from(url)), Some(&settings), None, None)?;
    let id = browser.identifier();
    PAGES.with(|p| p.borrow_mut().insert(id, PageState { tab: tab.to_string(), url: url.to_string(), loading: true, ..Default::default() }));
    if let Some(host) = browser.host() {
        let mut observer = TurtwigDevTools::new();
        if let Some(registration) = host.add_dev_tools_message_observer(Some(&mut observer)) {
            OBSERVERS.with(|o| o.borrow_mut().insert(id, registration));
        }
    }
    BROWSERS.with(|b| b.borrow_mut().insert(id, browser));
    let page = Page(id);
    page.send("Target.getTargetInfo", json!({}), Waiting::Target(id));
    Some(page)
}

impl Page {
    fn browser(&self) -> Option<Browser> {
        BROWSERS.with(|b| b.borrow().get(&self.0).cloned())
    }

    /** The NSView Chromium draws this page in. */
    pub fn view(&self) -> *mut std::ffi::c_void {
        self.browser().and_then(|b| b.host()).map(|h| h.window_handle().cast()).unwrap_or(std::ptr::null_mut())
    }

    pub fn load(&self, url: &str) {
        if let Some(frame) = self.browser().and_then(|b| b.main_frame()) {
            frame.load_url(Some(&CefString::from(url)));
        }
    }

    pub fn go(&self, what: &str) {
        let Some(b) = self.browser() else { return };
        match what {
            "back" => b.go_back(),
            "forward" => b.go_forward(),
            "reload" => b.reload(),
            "hard_reload" => b.reload_ignore_cache(),
            "stop" => b.stop_load(),
            _ => {}
        }
    }

    /** Page zoom as a factor (1 = 100%). Chromium counts in steps of 20%. */
    pub fn zoom(&self) -> f64 {
        self.browser().and_then(|b| b.host()).map(|h| 1.2f64.powf(h.zoom_level())).unwrap_or(1.)
    }

    pub fn set_zoom(&self, factor: f64) {
        if let Some(h) = self.browser().and_then(|b| b.host()) {
            h.set_zoom_level(factor.max(0.01).ln() / 1.2f64.ln());
        }
    }

    /** An editing command on the focused field of the page (`undo` `redo` `cut` `copy` `paste` `select_all`):
    Chromium takes these from the app's Edit menu, which this app doesn't have, so keys are sent here. */
    pub fn edit(&self, what: &str) -> bool {
        let Some(b) = self.browser() else { return false };
        let Some(frame) = b.focused_frame().or_else(|| b.main_frame()) else { return false };
        match what {
            "undo" => frame.undo(),
            "redo" => frame.redo(),
            "cut" => frame.cut(),
            "copy" => frame.copy(),
            "paste" => frame.paste(),
            "select_all" => frame.select_all(),
            _ => return false,
        }
        true
    }

    /** Find in page: highlights `text` and goes to the next (or, `forward` false, previous) match;
    `.browser.tabs[id].find` has the count. */
    pub fn find(&self, text: &str, forward: bool, match_case: bool, next: bool) {
        if let Some(h) = self.browser().and_then(|b| b.host()) {
            h.find(Some(&CefString::from(text)), forward as _, match_case as _, next as _);
        }
    }

    pub fn stop_find(&self) {
        if let Some(h) = self.browser().and_then(|b| b.host()) {
            h.stop_finding(1);
        }
        PAGES.with(|p| {
            if let Some(page) = p.borrow_mut().get_mut(&self.0) {
                page.find_count = 0;
                page.find_active = 0;
            }
        });
    }

    pub fn resized(&self) {
        if let Some(h) = self.browser().and_then(|b| b.host()) {
            h.was_resized();
        }
    }

    pub fn focus(&self, on: bool) {
        if let Some(h) = self.browser().and_then(|b| b.host()) {
            h.set_focus(on as _);
        }
    }

    pub fn close(&self) {
        if let Some(h) = self.browser().and_then(|b| b.host()) {
            h.close_browser(1);
        }
        OBSERVERS.with(|o| o.borrow_mut().remove(&self.0));
    }

    /** Chrome's own DevTools for this page, in a window of its own. */
    pub fn devtools(&self) {
        if let Some(h) = self.browser().and_then(|b| b.host()) {
            let info = WindowInfo { runtime_style: RuntimeStyle::DEFAULT, ..Default::default() };
            h.show_dev_tools(Some(&info), None, Some(&BrowserSettings::default()), None);
        }
    }

    fn send(&self, method: &str, params: Value, waiting: Waiting) -> bool {
        let Some(host) = self.browser().and_then(|b| b.host()) else { return false };
        let id = next_message();
        let message = json!({"id": id, "method": method, "params": params}).to_string();
        WAITING.with(|w| w.borrow_mut().insert(id, waiting));
        if host.send_dev_tools_message(Some(message.as_bytes())) == 0 {
            WAITING.with(|w| w.borrow_mut().remove(&id));
            return false;
        }
        true
    }

    /** Runs `js` (a function body) in the page; `browser.result` {request, value | error} answers. */
    pub fn eval(&self, js: &str, request: u64) -> bool {
        let expression = format!("(async () => {{\n{js}\n}})()");
        self.send("Runtime.evaluate", json!({"expression": expression, "awaitPromise": true, "returnByValue": true, "userGesture": true}), Waiting::Eval(request))
    }

    pub fn snapshot(&self, path: &str, request: u64) -> bool {
        self.send("Page.captureScreenshot", json!({"format": "png"}), Waiting::Snapshot(request, path.to_string()))
    }

    /** Puts `cookies` (DevTools Network.CookieParam objects) in the browser's cookie store, which every
    tab shares. `browser.result` {request, value: {set, refused}} answers once all are in. */
    pub fn set_cookies(&self, cookies: Vec<Value>, request: u64) -> bool {
        if cookies.is_empty() {
            crate::webview::event("browser.result", json!({"request": request, "value": {"set": 0, "refused": 0}}));
            return true;
        }
        COOKIE_JOBS.with(|j| j.borrow_mut().insert(request, (0, 0, cookies.len())));
        let mut refused = 0;
        for cookie in cookies {
            if !self.send("Network.setCookie", cookie, Waiting::Cookie(request)) {
                refused += 1;
            }
        }
        // Those that couldn't even be sent count as answered.
        if refused > 0 {
            let done = COOKIE_JOBS.with(|j| {
                let mut jobs = j.borrow_mut();
                let job = jobs.get_mut(&request)?;
                job.1 += refused;
                job.2 = job.2.saturating_sub(refused);
                if job.2 == 0 { jobs.remove(&request) } else { None }
            });
            if let Some((set, refused, _)) = done {
                crate::webview::event("browser.result", json!({"request": request, "value": {"set": set, "refused": refused}}));
            }
        }
        true
    }

    /** Asks for a picture of the page as it shows; `take_capture(key)` has it once Chromium answers. */
    pub fn capture(&self, key: u64) -> bool {
        self.send("Page.captureScreenshot", json!({"format": "png"}), Waiting::Capture(key))
    }

    /** Any DevTools Protocol method; `browser.result` {request, value | error} answers. */
    pub fn cdp(&self, method: &str, params: Value, request: u64) -> bool {
        self.send(method, params, Waiting::Raw(request))
    }

    /** {url, title, loading, progress, back, forward, target}. */
    pub fn state(&self) -> Value {
        let s = PAGES.with(|p| p.borrow().get(&self.0).cloned()).unwrap_or_default();
        json!({"url": s.url, "title": s.title, "loading": s.loading, "progress": (s.progress * 100.).round() / 100., "back": s.back, "forward": s.forward, "target": s.target, "favicon": s.favicon, "find": {"count": s.find_count, "active": s.find_active}})
    }
}
