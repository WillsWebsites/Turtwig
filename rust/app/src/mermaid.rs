// Isolate the parser and layout engine from the UI. A malformed graph, a slow
// layout or a crash in a renderer must leave the original code accessible.
use mermaid_rs_renderer::{compute_layout, parse_mermaid_strict, render_svg, RenderOptions, Theme};
use resvg::{tiny_skia, usvg};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

pub const LIMIT: usize = 16 * 1024;

fn png(source: &str, dark: bool) -> Option<Vec<u8>> {
    if source.trim().is_empty() || source.len() > LIMIT || source.lines().count() > 256 {
        return None;
    }
    let parsed = parse_mermaid_strict(source).ok()?;
    if matches!(
        parsed.graph.kind,
        mermaid_rs_renderer::DiagramKind::Flowchart
    ) {
        // The parser tolerates partial node labels. Don't silently drop them.
        let mut quoted = false;
        let mut brackets = 0;
        for line in source.lines().filter(|l| !l.trim_start().starts_with("%%")) {
            for c in line.chars() {
                match c {
                    '"' => quoted = !quoted,
                    '[' if !quoted => brackets += 1,
                    ']' if !quoted => brackets -= 1,
                    _ => {}
                }
            }
        }
        if brackets != 0 || quoted || parsed.graph.nodes.is_empty() {
            return None;
        }
    }
    if parsed.graph.nodes.len() > 150 || parsed.graph.edges.len() > 250 {
        return None;
    }
    let mut theme = if dark { Theme::dark() } else { Theme::modern() };
    theme.font_family = "Arial".into();
    if dark {
        theme.background = "#252525".into();
        theme.primary_color = "#223b37".into();
        theme.primary_border_color = "#75b7a3".into();
        theme.primary_text_color = "#eefbf7".into();
        theme.line_color = "#a3b7c7".into();
        theme.text_color = "#e3e9ef".into();
        theme.edge_label_background = theme.background.clone();
    }
    let opts = RenderOptions::default()
        .with_node_spacing(30.)
        .with_rank_spacing(42.);
    let graph = compute_layout(&parsed.graph, &theme, &opts.layout);
    let svg = render_svg(&graph, &theme, &opts.layout);
    let mut options = usvg::Options {
        font_family: "Arial".into(),
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    options.fontdb_mut().load_system_fonts();
    options.fontdb_mut().set_sans_serif_family("Arial");
    let tree = usvg::Tree::from_str(&svg, &options).ok()?;
    let (w, h) = (tree.size().width(), tree.size().height());
    let scale = (2400.0 / w.max(h)).min(2.5);
    if scale < 0.15 {
        return None;
    }
    let mut pixels = tiny_skia::Pixmap::new((w * scale).ceil() as u32, (h * scale).ceil() as u32)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixels.as_mut(),
    );
    pixels.encode_png().ok()
}

pub fn run(dark: bool) -> Option<()> {
    // Only this short-lived child has a deadline. No app, browser or daemon starts here.
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(8));
        std::process::exit(1);
    });
    let mut source = String::new();
    std::io::stdin()
        .take(LIMIT as u64 + 1)
        .read_to_string(&mut source)
        .ok()?;
    std::io::stdout().write_all(&png(&source, dark)?).ok()
}

fn child(source: &str, dark: bool) -> Option<Vec<u8>> {
    let mut process = Command::new(std::env::current_exe().ok()?)
        .args(["--render-mermaid", if dark { "dark" } else { "light" }])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let sent = process.stdin.take()?.write_all(source.as_bytes());
    let result = process.wait_with_output().ok()?;
    (sent.is_ok() && result.status.success()).then_some(result.stdout)
}

// Background only. Cache compact PNGs (including failures), so scrolling a
// long transcript back into view doesn't spawn new processes for old blocks.
type Entry = (String, bool, Option<Arc<[u8]>>);
static CACHE: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());
pub fn render(source: &str, dark: bool) -> Option<Arc<[u8]>> {
    if source.len() > LIMIT {
        return None;
    }
    let mut cache = CACHE.lock().ok()?;
    let entry = if let Some(i) = cache.iter().position(|(s, d, _)| s == source && *d == dark) {
        cache.remove(i)?
    } else {
        (source.to_owned(), dark, child(source, dark).map(Arc::from))
    };
    let bytes = entry.2.clone();
    cache.push_front(entry);
    while cache.len() > 32
        || cache
            .iter()
            .filter_map(|e| e.2.as_ref())
            .map(|x| x.len())
            .sum::<usize>()
            > 16 * 1024 * 1024
    {
        cache.pop_back();
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn renders_branching_flow_and_dotted_updates() {
        let source="flowchart TD\n A[Publisher] --> C[Marketplace]\n B[Customers] --> C\n C --> D[Review and approval]\n D --> E[Versioned releases]\n E --> F[App library]\n F --> G[Workspace A]\n F --> H[Workspace B]\n G --> I[Customized app]\n H --> J[Customized app]\n E -. Updates .-> I\n E -. Updates .-> J";
        let parsed = parse_mermaid_strict(source).unwrap();
        assert_eq!(parsed.graph.nodes.len(), 10);
        assert_eq!(parsed.graph.edges.len(), 11);
        for dark in [true, false] {
            let bytes = png(source, dark).unwrap();
            let size = imagesize::blob_size(&bytes).unwrap();
            assert!(size.width > 100 && size.height > 100 && size.width.max(size.height) <= 2400);
        }
    }
    #[test]
    fn invalid_or_oversized_source_stays_code() {
        for s in ["", "flowchart TD\nA[Oops", &"x".repeat(LIMIT + 1)] {
            assert!(png(s, true).is_none());
        }
    }
}
