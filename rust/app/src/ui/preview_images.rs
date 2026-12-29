//! Opt-in local images for the file drawer. Never resolve arbitrary chat text as files.
use crate::workspace::Workspace;
use gpui_kit::{component::text::TextView, *};
use markdown::mdast::Node;
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::Arc,
};

struct Photo {
    path: PathBuf,
    key: String,
}

#[derive(Default)]
struct Preview {
    text: String,
    photos: Vec<Photo>,
}

fn resolve(url: &str, roots: &[PathBuf]) -> Option<Photo> {
    let url = url
        .strip_prefix("file://localhost")
        .filter(|p| p.starts_with('/'))
        .or_else(|| url.strip_prefix("file://").filter(|p| p.starts_with('/')))
        .unwrap_or(url);
    if url.starts_with("//") || url.contains(':') {
        return None;
    }
    let decoded = percent_encoding::percent_decode_str(url)
        .decode_utf8()
        .ok()?;
    // macOS exposes /private/tmp under both names.
    let path = match decoded.strip_prefix("/tmp/") {
        Some(rel) if cfg!(target_os = "macos") => Path::new("/private/tmp").join(rel),
        _ => roots.first()?.join(decoded.as_ref()),
    };
    let raster = |p: &Path| {
        matches!(
            p.extension()?.to_str()?.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp"
        )
        .then_some(())
    };
    raster(&path)?;
    // Do not probe arbitrary absolute paths. Check again after following symlinks.
    if !roots.iter().any(|root| path.starts_with(root)) {
        return None;
    }
    let path = path.canonicalize().ok()?;
    if !roots.iter().any(|root| path.starts_with(root)) {
        return None;
    }
    raster(&path)?;
    let meta = path.metadata().ok()?;
    if !meta.is_file() || meta.len() > 16 * 1024 * 1024 {
        return None;
    }
    let dim = imagesize::size(&path).ok()?;
    if dim.width.saturating_mul(dim.height) > 24_000_000 {
        return None;
    }
    let key = format!(
        "md:{}:{:?}:{}",
        path.display(),
        meta.modified().ok(),
        meta.len()
    );
    Some(Photo { path, key })
}

impl Preview {
    fn parse(text: &str, doc: &Path) -> Self {
        let mut out = Self::default();
        let Some(parent) = doc.parent().and_then(|p| p.canonicalize().ok()) else {
            return out;
        };
        let mut roots = vec![parent];
        for home in [
            std::env::var_os("AGENT_BOX_HOME").map(PathBuf::from),
            std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".agent-box")),
        ]
        .into_iter()
        .flatten()
        {
            for dir in ["browser-shots", "uploads"] {
                if let Ok(p) = home.join(dir).canonicalize() {
                    roots.push(p);
                }
            }
        }
        let Ok(ast) = markdown::to_mdast(text, &markdown::ParseOptions::gfm()) else {
            return out;
        };
        let mut cursor = 0;
        let mut stack = vec![&ast];
        // Bound thumbnail memory and filesystem lookups even for a generated index of links.
        let mut attempts = 0;
        'walk: while let Some(node) = stack.pop() {
            let Node::Paragraph(para) = node else {
                if let Some(children) = node.children() {
                    stack.extend(children.iter().rev());
                }
                continue;
            };
            let indent = para
                .position
                .as_ref()
                .map_or(0, |p| p.start.column.saturating_sub(1))
                .min(32);
            for child in &para.children {
                let url = match child {
                    Node::Image(image) => &image.url,
                    Node::Link(link) if matches!(link.children.as_slice(), [Node::Text(t)] if t.value.trim().eq_ignore_ascii_case("screenshot")) => {
                        &link.url
                    }
                    _ => continue,
                };
                let Some(pos) = child.position() else {
                    continue;
                };
                attempts += 1;
                if attempts > 96 {
                    break 'walk;
                }
                let Some(photo) = resolve(url, &roots) else {
                    continue;
                };
                // An image mixed with prose is laid out at emoji size. Give it its own
                // paragraph inside the same list item, preserving the list numbering.
                let gap = format!("\n\n{}", " ".repeat(indent));
                out.text.push_str(&text[cursor..pos.start.offset]);
                if para.children.first().and_then(Node::position) != Some(pos) {
                    out.text.push_str(&gap);
                }
                let id = format!("preview-image:{}", out.photos.len());
                out.text.push_str(&format!("[![Screenshot]({id})]({id})"));
                if para.children.last().and_then(Node::position) != Some(pos) {
                    out.text.push_str(&gap);
                }
                out.photos.push(photo);
                cursor = pos.end.offset;
                if out.photos.len() >= 24 {
                    break 'walk;
                }
            }
        }
        if cursor > 0 {
            out.text.push_str(&text[cursor..]);
        }
        out
    }
}

fn data_image(url: &str) -> Option<ImageSource> {
    let data = data_url::DataUrl::process(url).ok()?;
    let mime = data.mime_type();
    let format = ImageFormat::from_mime_type(&format!("{}/{}", mime.type_, mime.subtype))?;
    Some(Arc::new(Image::from_bytes(format, data.decode_to_vec().ok()?.0)).into())
}

impl Workspace {
    pub(super) fn preview_images(
        &mut self,
        path: &str,
        text: &mut String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl FnOnce(TextView) -> TextView {
        let mut sources = HashMap::new();
        let mut links = HashMap::new();
        let mut hash = DefaultHasher::new();
        (path, &*text).hash(&mut hash);
        let key = SharedString::from(format!("preview-{}", hash.finish()));
        let state = window.use_keyed_state(key, cx, |_, _| {
            Arc::new(Preview::parse(text, Path::new(path)))
        });
        let preview = state.read(cx).clone();
        if !preview.photos.is_empty() {
            text.clone_from(&preview.text);
            for (i, photo) in preview.photos.iter().enumerate() {
                let id = format!("preview-image:{i}");
                links.insert(
                    id.clone(),
                    SharedString::from(photo.path.to_string_lossy().into_owned()),
                );
                if let Some(image) = self.thumb(
                    &photo.key,
                    || super::thumbs::Source::File(photo.path.clone()),
                    (790., 640.),
                    window,
                    cx,
                ) {
                    sources.insert(id, image);
                }
            }
        }
        move |view| {
            if links.is_empty() {
                return view;
            }
            view.with_base(move |v| {
                v.image_source(move |uri| {
                    if let Some(img) = sources.get(uri.as_str()) {
                        return ImageSource::Render(img.clone());
                    }
                    if uri.starts_with("data:") {
                        if let Some(img) = data_image(uri) {
                            return img;
                        }
                    }
                    uri.clone().into()
                })
            })
            .on_link_click(move |url, event, window, cx| {
                crate::workspace::on_markdown_link(
                    links.get(url.as_str()).unwrap_or(url),
                    event,
                    window,
                    cx,
                );
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Node, Preview};
    use std::fs;
    #[test]
    fn inline_evidence_stays_in_its_list_and_code_is_untouched() {
        let root = std::env::temp_dir().join(format!("turtwig-md-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let file = root.join("my screenshot.png");
        image::RgbaImage::new(10, 8).save(&file).unwrap();
        let doc = root.join("guide.md");
        let raw = "1. Result [Screenshot](my%20screenshot.png)\n\n2. Next [Open](my%20screenshot.png)\n\n![Capture](my%20screenshot.png)\n\n`[Screenshot](my%20screenshot.png)`\n\n```md\n![Capture](my%20screenshot.png)\n```\n\n[Screenshot](gone.png)";
        let preview = Preview::parse(raw, &doc);
        assert_eq!(preview.photos.len(), 2);
        assert_eq!(preview.photos[0].path, file.canonicalize().unwrap());
        assert!(preview.text.contains("1. Result \n\n   [![Screenshot]"));
        assert!(preview.text.contains("2. Next [Open](my%20screenshot.png)"));
        assert!(preview.text.ends_with(&raw[raw.find('`').unwrap()..]));
        let ast = markdown::to_mdast(&preview.text, &markdown::ParseOptions::gfm()).unwrap();
        let Node::List(list) = &ast.children().unwrap()[0] else {
            panic!("list lost")
        };
        assert_eq!(list.children.len(), 2);
        assert_eq!(list.children[0].children().unwrap().len(), 2);
        let subdir = root.join("docs");
        fs::create_dir(&subdir).unwrap();
        let nested = subdir.join("foo.md");
        assert!(
            Preview::parse("![outside](../my%20screenshot.png)", &nested)
                .photos
                .is_empty()
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&file, subdir.join("escape.png")).unwrap();
            assert!(Preview::parse("![outside](escape.png)", &nested)
                .photos
                .is_empty());
            fs::remove_file(subdir.join("escape.png")).unwrap();
        }
        fs::remove_dir(subdir).unwrap();
        fs::remove_file(file).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
