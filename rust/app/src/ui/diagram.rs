// Mermaid in a fenced Markdown block. Use the Markdown parser's actual span
// so quoted text, ordinary code and unfinished streaming fences stay intact.
use crate::workspace::Workspace;
use gpui_kit::base::text::CodeBlock;
use gpui_kit::component::{h_flex, tooltip::Tooltip, Icon};
use gpui_kit::*;
use std::{
    collections::VecDeque,
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
};

fn closed(raw: &str) -> bool {
    let Some((first, rest)) = raw.trim().split_once('\n') else {
        return false;
    };
    let Some(marker @ ('`' | '~')) = first.chars().next() else {
        return false;
    };
    let n = first.chars().take_while(|&c| c == marker).count();
    let last = rest
        .lines()
        .last()
        .unwrap_or_default()
        .trim_start_matches([' ', '\t', '>'])
        .trim_end();
    n >= 3 && last.len() >= n && last.chars().all(|c| c == marker)
}

#[derive(Default)]
struct CodeViews(VecDeque<u64>);
impl Global for CodeViews {}

struct Preview {
    source: bool,
    // None while rendering, Some(None) for a failed or unsupported diagram.
    result: Option<Option<(Arc<RenderImage>, f32)>>,
}

fn start(id: u64, code: SharedString, dark: bool, cx: &mut Context<Preview>) -> Preview {
    let source = cx.default_global::<CodeViews>().0.contains(&id);
    // Keyed state ends when a virtualized row leaves the screen. Keep only
    // the bounded PNG cache, not a GPU texture for every diagram ever seen.
    cx.on_release(|v, cx| {
        if let Some(Some((image, _))) = v.result.take() {
            cx.drop_image(image, None);
        }
    })
    .detach();
    cx.spawn(async move |this, cx| {
        let result = cx
            .background_spawn(async move {
                let bytes = crate::mermaid::render(&code, dark)?;
                let size = imagesize::blob_size(&bytes).ok()?;
                let image = super::thumbs::decode(&bytes, (2400, 2400))?;
                Some((Arc::new(image), size.width as f32 / size.height as f32))
            })
            .await;
        let _ = this.update(cx, |v, cx| {
            v.result = Some(result);
            cx.notify();
        });
    })
    .detach();
    Preview {
        source,
        result: None,
    }
}

fn toggle(state: &Entity<Preview>, id: u64, cx: &mut App) {
    state.update(cx, |v, cx| {
        v.source = !v.source;
        let remembered = &mut cx.default_global::<CodeViews>().0;
        remembered.retain(|key| *key != id);
        if v.source {
            remembered.push_front(id);
            remembered.truncate(256);
        }
        cx.notify();
    });
}

pub(super) struct Diagram {
    pub key: String,
    pub markdown: SharedString,
    pub dark: bool,
    pub muted: Hsla,
    pub hover: Hsla,
    pub view: Option<WeakEntity<Workspace>>,
}

pub(crate) fn picture(image: Arc<RenderImage>) -> impl IntoElement + Styled {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let target = ObjectFit::Contain.get_bounds(bounds, image.size(0));
            let _ = window.paint_image(bounds, target, Default::default(), image, 0, false);
        },
    )
}

impl Diagram {
    pub fn present(
        &self,
        block: &CodeBlock,
        source: AnyElement,
        actions: AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) -> (AnyElement, AnyElement) {
        if !block
            .lang()
            .is_some_and(|lang| lang.eq_ignore_ascii_case("mermaid"))
        {
            return (source, actions);
        }
        let Some(span) = block.span else {
            return (source, actions);
        };
        let code = block.code();
        if code.trim().is_empty() || !self.markdown.get(span.start..span.end).is_some_and(closed) {
            return (source, actions);
        }
        let mut hash = DefaultHasher::new();
        (&self.key, span.start, &code).hash(&mut hash);
        let id = hash.finish();
        let key = SharedString::from(format!("mermaid-{id}-{}", self.dark));
        let state = window.use_keyed_state(key, cx, |_, cx| start(id, code, self.dark, cx));
        let p = state.read(cx);
        let (muted, hover) = (self.muted, self.hover);
        let toolbar = h_flex()
            .gap(px(9.))
            .items_center()
            .text_color(muted)
            .text_size(px(11.))
            .line_height(px(16.));
        let source = div()
            .pt(px(21.))
            .min_w_0()
            .w_full()
            .child(source)
            .into_any_element();
        let Some(Some((image, ratio))) = &p.result else {
            let hint = if p.result.is_none() {
                "Rendering…"
            } else {
                "Preview unavailable"
            };
            return (
                source,
                toolbar.child(hint).child(actions).into_any_element(),
            );
        };
        let (name, label, tip) = if p.source {
            ("workflow", "Diagram", "Show diagram")
        } else {
            ("code", "Code", "Show code")
        };
        let button = h_flex()
            .id("mermaid-toggle")
            .cursor_pointer()
            .gap(px(4.))
            .px(px(5.))
            .py(px(2.))
            .rounded(px(4.))
            .hover(move |s| s.bg(hover))
            .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
            .child(
                Icon::empty()
                    .path(format!("icons/{name}.svg"))
                    .size(px(13.))
                    .text_color(muted),
            )
            .child(label)
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                gpui_kit::base::GlobalState::suppress_text_selection(cx)
            })
            .on_click({
                let state = state.clone();
                move |_, _, cx| {
                    cx.stop_propagation();
                    toggle(&state, id, cx)
                }
            });
        let toolbar = toolbar.child(button).child(actions).into_any_element();
        if p.source {
            return (source, toolbar);
        }
        let view = self.view.clone();
        let image = image.clone();
        let preview = div()
            .id("mermaid-expand")
            .w_full()
            .cursor_pointer()
            .tooltip(|w, cx| Tooltip::new("Expand diagram").build(w, cx))
            .child(
                picture(image.clone())
                    .w_full()
                    .aspect_ratio(*ratio)
                    .max_h(px(560.)),
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                gpui_kit::base::GlobalState::suppress_text_selection(cx)
            })
            .on_click(move |_, _, cx| {
                if let Some(v) = view.as_ref().and_then(|v| v.upgrade()) {
                    v.update(cx, |ws, cx| {
                        ws.image_view =
                            Some((format!("mermaid-{id}"), ImageSource::Render(image.clone())));
                        ws.ctx_rev += 1;
                        cx.notify();
                    });
                }
            });
        // Only the image is clickable. Keep the toolbar outside its hit area.
        (
            div().w_full().pt(px(23.)).child(preview).into_any_element(),
            toolbar,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::closed;
    #[test]
    fn wait_for_the_end_of_the_fence() {
        assert!(!closed("```mermaid\nflowchart TD\n A-->B"));
        assert!(!closed("````mermaid\nflowchart TD\n A-->B\n```"));
        assert!(closed("```mermaid\nflowchart TD\n A-->B\n```"));
        assert!(closed("~~~mermaid\r\nflowchart LR\r\n > ~~~"));
    }
}
