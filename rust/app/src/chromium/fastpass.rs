//! Alloy has no Chrome permission UI. Only the visible Okta page can ask, and
//! the decision is a real AppKit sheet, never a page or script action.
use super::*;
use block2::RcBlock;
use objc2::{rc::Retained, MainThreadMarker};
use objc2_app_kit::{NSAlert, NSAlertSecondButtonReturn, NSWindow, NSWorkspace, NSWorkspaceOpenConfiguration};
use objc2_foundation::{NSArray, NSString, NSURL};

fn okta(url: &str) -> bool {
    // Chromium supplies canonical URLs. Require an authority boundary, never a suffix match.
    url == "https://redo.okta.com" || url.starts_with("https://redo.okta.com/")
}

fn network_request(origin: &str, bits: u32) -> bool {
    let network = PermissionRequestTypes::LOOPBACK_NETWORK.get_raw()
        | PermissionRequestTypes::LOCAL_NETWORK.get_raw()
        | PermissionRequestTypes::LOCAL_NETWORK_ACCESS_DEPRECATED.get_raw();
    okta(origin) && bits != 0 && bits & !network == 0
}

fn visible_window(id: i32) -> Option<Retained<NSWindow>> {
    let tab = tab_of(id)?;
    if !crate::webview::tab_shown(&tab) { return None; }
    let page = Page(id);
    if !okta(&CefString::from(&page.browser()?.main_frame()?.url()).to_string()) { return None; }
    // SAFETY: the CEF window handle on macOS is an NSView, owned by this live browser.
    let view = unsafe { page.view().cast::<objc2::runtime::AnyObject>().as_ref()? };
    let window: Option<Retained<NSWindow>> = unsafe { objc2::msg_send![view, window] };
    window.filter(|w| w.isVisible())
}

thread_local! {
    static SHEETS: RefCell<HashMap<(i32, Option<u64>), Retained<NSWindow>>> = RefCell::new(HashMap::new());
}

pub(super) fn close(id: i32) {
    let prompts: Vec<_> = SHEETS.with(|s| s.borrow().keys().filter(|k| k.0 == id).copied().collect());
    for (_, prompt) in prompts { dismiss(id, prompt); }
}

fn dismiss(id: i32, prompt: Option<u64>) {
    let sheet = SHEETS.with(|s| s.borrow_mut().remove(&(id, prompt)));
    if let Some(sheet) = sheet {
        if let Some(window) = sheet.sheetParent() { window.endSheet(&sheet); }
    }
}

fn ask(id: i32, prompt: Option<u64>, message: &str, detail: &str, button: &str, answer: impl Fn(bool) + 'static) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let Some(window) = visible_window(id) else { return false };
    if window.attachedSheet().is_some() { return false; }
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(message));
    alert.setInformativeText(&NSString::from_str(detail));
    let _ = alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    let _ = alert.addButtonWithTitle(&NSString::from_str(button));
    SHEETS.with(|s| s.borrow_mut().insert((id, prompt), alert.window()));
    let sheet = alert.window();
    let done = RcBlock::new(move |choice: isize| {
        let current = SHEETS.with(|s| {
            let mut sheets = s.borrow_mut();
            if sheets.get(&(id, prompt)).is_some_and(|w| std::ptr::eq(&**w, &*sheet)) {
                sheets.remove(&(id, prompt))
            } else { None }
        });
        if current.is_some() {
            answer(choice == NSAlertSecondButtonReturn && visible_window(id).is_some());
        }
    });
    alert.beginSheetModalForWindow_completionHandler(&window, Some(&done));
    true
}

wrap_permission_handler! {
    pub(super) struct FastPassPermissions;
    impl PermissionHandler {
        fn on_show_permission_prompt(&self, browser: Option<&mut Browser>, prompt_id: u64,
            requesting_origin: Option<&CefString>, requested_permissions: u32,
            callback: Option<&mut PermissionPromptCallback>) -> ::std::os::raw::c_int {
            let (Some(id), Some(origin), Some(cb)) = (id_of(browser), requesting_origin, callback) else { return 0 };
            if !network_request(&origin.to_string(), requested_permissions) { return 0; }
            let cb = cb.clone();
            let scope = if requested_permissions == PermissionRequestTypes::LOOPBACK_NETWORK.get_raw() {
                "FastPass needs to reach Okta Verify. This permission lets the site connect to services on this Mac."
            } else {
                "FastPass needs to reach Okta Verify. This permission lets the site connect to services on this Mac or your local network."
            };
            ask(id, Some(prompt_id), "Allow network access for redo.okta.com?", scope, "Allow", move |yes| {
                cb.cont(if yes { PermissionRequestResult::ACCEPT } else { PermissionRequestResult::DISMISS });
            }) as i32
        }
        fn on_dismiss_permission_prompt(&self, browser: Option<&mut Browser>, prompt_id: u64, _result: PermissionRequestResult) {
            if let Some(id) = id_of(browser) { dismiss(id, Some(prompt_id)); }
        }
    }
}

fn verify_link(url: &str) -> bool {
    url.starts_with("com-okta-authenticator:") && !url.chars().any(char::is_control)
}

// Never send the challenge URL to browser history, the address bar, shell commands or logs.
pub(super) fn handoff(browser: Option<&mut Browser>, frame: Option<&mut Frame>, url: &str) -> bool {
    if !verify_link(url) { return false; }
    let (Some(id), Some(frame)) = (id_of(browser), frame) else { return true };
    if !okta(&CefString::from(&frame.url()).to_string()) { return true; }
    let Some(link) = NSURL::URLWithString(&NSString::from_str(url)) else { return true };
    ask(id, None, "Open Okta Verify?", "Only continue if you started this sign-in at redo.okta.com.", "Open Okta Verify", move |yes| {
        if !yes { return; }
        let app = NSURL::fileURLWithPath(&NSString::from_str("/Applications/Okta Verify.app"));
        let urls = NSArray::from_slice(&[&*link]);
        NSWorkspace::sharedWorkspace().openURLs_withApplicationAtURL_configuration_completionHandler(
            &urls, &app, &NSWorkspaceOpenConfiguration::configuration(), None);
    });
    true
}

wrap_request_handler! {
    pub(super) struct FastPassNavigation;
    impl RequestHandler {
        fn on_before_browse(&self, browser: Option<&mut Browser>, frame: Option<&mut Frame>, request: Option<&mut Request>,
            _user_gesture: ::std::os::raw::c_int, _is_redirect: ::std::os::raw::c_int) -> ::std::os::raw::c_int {
            let Some(request) = request else { return 0 };
            let url = CefString::from(&request.url()).to_string();
            if verify_link(&url) { handoff(browser, frame, &url); return 1; }
            if frame.is_some_and(|f| f.is_main() != 0) {
                if let Some(id) = id_of(browser) { dismiss(id, None); }
            }
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_okta_network_prompts_and_verify_links_are_handled() {
        let bit = PermissionRequestTypes::LOOPBACK_NETWORK.get_raw();
        assert!(network_request("https://redo.okta.com/", bit));
        assert!(network_request("https://redo.okta.com", PermissionRequestTypes::LOCAL_NETWORK_ACCESS_DEPRECATED.get_raw()));
        for url in ["http://redo.okta.com", "https://redo.okta.com.attacker.com/", "https://redo.okta.com@elsewhere.com/", "https://redo.okta.com:444/", "https://other.okta.com"] {
            assert!(!network_request(url, bit));
        }
        assert!(!network_request("https://redo.okta.com", 0));
        assert!(!network_request("https://redo.okta.com", bit | 1));
        assert!(verify_link("com-okta-authenticator://verify/placeholder"));
        assert!(!verify_link("com-okta-authenticator-fake://verify"));
        assert!(!verify_link("https://redo.okta.com/"));
    }
}
