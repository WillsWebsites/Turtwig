// The UI context is one large json! literal.
#![recursion_limit = "256"]

mod baseline;
mod behavior;
mod chromium;
mod completions;
mod designer;
mod diff;
mod jsonc_edit;
mod live_markdown;
mod logo;
mod mermaid;
#[cfg(target_os = "macos")]
#[allow(deprecated)]
mod macos;
#[cfg(target_os = "macos")]
mod video;
mod webview;
mod remote;
#[cfg(target_os = "macos")]
mod spelling;
mod script;
mod settings;
mod terminal;
mod transcript;
mod usage;
mod ui;
mod workspace;

use gpui_kit::*;

/** Settings `window`: title, width, height, traffic_lights {x, y}, appearance ("dark" | "light" | "system"),
remember_frame, activate_on_start. */
fn window_setting(key: &str) -> Option<serde_json::Value> {
    settings::load().ok().and_then(|s| s.get(&format!("window.{key}")).cloned())
}

fn open_main(cx: &mut App) {
    let num = |k: &str, d: f32| window_setting(k).and_then(|v| v.as_f64()).map(|v| v as f32).unwrap_or(d);
    let lights = window_setting("traffic_lights");
    let light = |k: &str, d: f32| lights.as_ref().and_then(|l| l.get(k)).and_then(|v| v.as_f64()).map(|v| v as f32).unwrap_or(d);
    let title = window_setting("title").and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| "Turtwig".into());
    let saved = remembered_frame(cx);
    let options = WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(light("x", 20.)), px(light("y", 15.)))),
        }),
        display_id: saved.as_ref().map(|(id, _)| *id),
        window_bounds: Some(saved.map(|(_, frame)| frame).unwrap_or_else(|| WindowBounds::Windowed(Bounds::centered(None, size(px(num("width", 1500.)), px(num("height", 940.))), cx)))),
        // The app drags and zooms the window itself (window.move / window.zoom on its header rows); left to AppKit,
        // a double click anywhere in the titlebar strip zooms, buttons included. window.native_titlebar: true
        // hands the strip back to AppKit.
        app_owns_titlebar_drag: window_setting("native_titlebar").and_then(|v| v.as_bool()) != Some(true),
        // window.activate_on_start: false opens the window without taking focus (Turtwig Dev beside the real one).
        focus: window_setting("activate_on_start").and_then(|v| v.as_bool()) != Some(false),
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, |window, cx| {
        let ws = cx.new(|cx| workspace::Workspace::new(window, cx));
        let anim = cx.new(|_| ui::anim::AnimLayer::default());
        cx.new(|_| Shell { ws, anim })
    })
    .expect("open the main window");
    if window_setting("activate_on_start").and_then(|v| v.as_bool()) != Some(false) {
        cx.activate(true);
    }
}

/** The window's content: the workspace, drawn again only when it (or something in it) changed, and the
spinners turning over it. */
struct Shell {
    ws: Entity<workspace::Workspace>,
    anim: Entity<ui::anim::AnimLayer>,
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let started = std::time::Instant::now();
        let perf = self.ws.read(cx).perf.clone();
        let ws = self.ws.clone();
        let frame_end = canvas(|_, _, _| {}, move |_, _, _, cx| {
            // Browser tabs nothing drew this frame are hidden (their pages stay loaded).
            webview::sweep(&ws.read(cx).regions_placed);
            perf.borrow_mut().record(started)
        }).absolute().size_0();
        let mut full = StyleRefinement::default();
        full.size.width = Some(relative(1.).into());
        full.size.height = Some(relative(1.).into());
        div().relative().size_full().child(AnyView::from(self.ws.clone()).cached(full).reuse_nested()).child(self.anim.clone()).child(frame_end)
    }
}

/** Starts Chromium for the browser tile and keeps giving it its turns on this (the main) thread. Settings
`browser`: `profile_dir` (cookies, storage, cache; default "browser" in the app's home folder) and
`debug_port` (the DevTools port outside tools attach to; 0: none), `keychain` (false: no Keychain item). */
fn start_chromium(settings: &settings::Settings, cx: &mut App) {
    let home = std::env::var("AGENT_BOX_HOME").ok().filter(|h| !h.is_empty()).unwrap_or_else(|| script::expand("~/.agent-box"));
    let profile = match settings.get("browser.profile_dir").and_then(|v| v.as_str()).filter(|p| !p.is_empty()) {
        Some(p) => std::path::PathBuf::from(script::expand(p)),
        None => std::path::PathBuf::from(home).join("browser"),
    };
    let port = settings.get("browser.debug_port").and_then(|v| v.as_u64()).unwrap_or(0).min(65535) as u16;
    let title = settings.get("window.title").and_then(|v| v.as_str()).unwrap_or("Turtwig").to_string();
    // `browser.keychain` (default true): the cookie key lives in the Keychain, in an item of the app's own.
    let keychain = (settings.get("browser.keychain").and_then(|v| v.as_bool()) != Some(false)).then(|| format!("{title} Browser Safe Storage"));
    if !chromium::init(&profile, port, keychain.as_deref()) {
        return;
    }
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(std::time::Duration::from_millis(4)).await;
        chromium::pump();
    })
    .detach();
    cx.on_app_quit(|_| async { chromium::shutdown() }).detach();
}

/** Where the window was when it last moved or resized (`window.remember_frame`, on by default). */
fn remembered_frame(cx: &App) -> Option<(DisplayId, WindowBounds)> {
    if window_setting("remember_frame").and_then(|v| v.as_bool()) == Some(false) {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(settings::dir().join("window.json")).ok()?).ok()?;
    // GPUI stores coordinates relative to the owning display. macOS can
    // reassign numeric IDs on reconnect, so resolve the UUID at each launch.
    let target = v.get("display_uuid").and_then(|id| id.as_str()).and_then(|id| {
        cx.displays().into_iter().find(|d| d.uuid().is_ok_and(|u| u.to_string().eq_ignore_ascii_case(id)))
    }).or_else(|| cx.primary_display())?;
    Some((target.id(), restore_bounds(&v, target.visible_bounds())?))
}

fn restore_bounds(v: &serde_json::Value, screen: Bounds<Pixels>) -> Option<WindowBounds> {
    let n = |k: &str| v.get(k).and_then(|x| x.as_f64()).map(|x| x as f32);
    let (w, h) = (n("width")?, n("height")?);
    if w < 200. || h < 150. {
        return None;
    }
    // Shrink only if necessary, then slide the whole frame into view.
    let axis = |pos: f32, len: f32, start: Pixels, available: Pixels| {
        let len = px(len).min(available);
        (px(pos).max(start).min(start + (available - len)), len)
    };
    let (x, width) = axis(n("x")?, w, screen.origin.x, screen.size.width);
    let (y, height) = axis(n("y")?, h, screen.origin.y, screen.size.height);
    let b = Bounds { origin: point(x, y), size: size(width, height) };
    Some(if v.get("fullscreen").and_then(|x| x.as_bool()) == Some(true) { WindowBounds::Fullscreen(b) } else { WindowBounds::Windowed(b) })
}

#[cfg(test)]
mod window_restore_tests {
    use super::{point, px, restore_bounds, size, Bounds, Pixels, WindowBounds};

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn external_monitor_preserves_both_halves_and_full_width() {
        let screen = rect(0., 30., 3440., 1410.);
        for (x, width) in [(0, 1720), (1720, 1720), (0, 3440)] {
            let v = serde_json::json!({"x":x,"y":30,"width":width,"height":1410});
            let result = restore_bounds(&v, screen).unwrap();
            assert_eq!(result.get_bounds(), rect(x as f32, 30., width as f32, 1410.));
        }
    }

    #[test]
    fn missing_monitor_repositions_and_fits_the_frame_on_the_laptop() {
        let v = serde_json::json!({"x":1720,"y":30,"width":1720,"height":1410,"fullscreen":true});
        let result = restore_bounds(&v, rect(0., 33., 1728., 1084.)).unwrap();
        assert!(matches!(result, WindowBounds::Fullscreen(_)));
        assert_eq!(result.get_bounds(), rect(8., 33., 1720., 1084.));
    }
}

/** The built-in icon set, plus `icons/NAME.svg` from the settings folder (which wins) and a few brand marks it lacks. */
struct Assets;

const GITLAB_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><path d="m23.6 9.6-.03-.09-3.27-8.52a.85.85 0 0 0-1.62.09l-2.2 6.75H7.53L5.32 1.08a.85.85 0 0 0-1.62-.09L.43 9.51l-.03.09a6.07 6.07 0 0 0 2.01 7.01l.01.01.03.02 4.98 3.73 2.46 1.86 1.5 1.13a1 1 0 0 0 1.22 0l1.5-1.13 2.46-1.86 5.01-3.75.01-.01a6.07 6.07 0 0 0 2.01-7.01z"/></svg>"#;

impl gpui_kit::AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if let Some(name) = path.strip_prefix("icons/") {
            if let Ok(bytes) = std::fs::read(settings::dir().join("icons").join(name)) {
                return Ok(Some(bytes.into()));
            }
            if let Some(svg) = usage::gauge_svg(name) {
                return Ok(Some(svg.into_bytes().into()));
            }
            if name == "gitlab.svg" {
                return Ok(Some(GITLAB_SVG.into()));
            }
        }
        gpui_kit::AssetSource::load(&gpui_kit::assets::AllAssets, path)
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        gpui_kit::AssetSource::list(&gpui_kit::assets::AllAssets, path)
    }
}

fn main() {
    // `--iconset DIR` writes the bundle icon's PNGs from the settings' logo (bundle.sh turns them into AppIcon.icns).
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--render-mermaid") {
        let ok = mermaid::run(args.get(2).is_some_and(|arg| arg == "dark"));
        std::process::exit(if ok.is_some() { 0 } else { 1 });
    }
    #[cfg(debug_assertions)]
    if args.get(1).map(String::as_str) == Some("--check-browser-focus") {
        if let Err(error) = webview::check_focus_handoff() {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if args.get(1).map(String::as_str) == Some("--check-settings") {
        if let Err(error) = settings::load() {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        println!("settings valid");
        return;
    }
    if args.get(1).map(String::as_str) == Some("--iconset") {
        if let Err(e) = logo::write_iconset(std::path::Path::new(args.get(2).map(String::as_str).unwrap_or("AppIcon.iconset"))) {
            eprintln!("{e:#}");
            std::process::exit(1);
        }
        return;
    }
    // The browser tile's engine, when this app bundle carries Chromium (else pages use the system's WebKit).
    let chromium = chromium::load();
    let app = gpui_kit::application().with_assets(Assets);
    // Clicking the Dock icon (or opening the app again) after closing the window brings it back.
    app.on_reopen(|cx| {
        if cx.windows().is_empty() {
            open_main(cx);
        }
    });
    app.run(move |cx: &mut App| {
        gpui_kit::init(cx);
        terminal::init(cx);
        // A fresh install starts from the built-in baseline (settings, scripts, UI state); nothing present is touched.
        baseline::seed_at_launch();
        // The component kit's light or dark look (the app's own colors are `theme`).
        let settings = settings::load().unwrap_or_default();
        let os = cx.window_appearance();
        workspace::apply_appearance(&settings, os, cx);
        if chromium {
            start_chromium(&settings, cx);
        }
        cx.on_action(|_: &workspace::Quit, cx| cx.quit());
        workspace::set_menu_bar(&settings, cx);
        open_main(cx);
    });
}
