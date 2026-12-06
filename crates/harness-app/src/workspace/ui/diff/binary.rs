//! The body of a binary file: the image itself for a picture (Before and
//! After when it changed), otherwise one line saying it is not shown.

use super::*;

/// Extensions shown as a picture. SVG is text to git and stays a text diff.
const IMAGE_EXTENSIONS: [&str; 7] = ["png", "jpg", "jpeg", "gif", "webp", "bmp", "ico"];

/// The tallest an image preview is drawn.
const IMAGE_MAX_H: f32 = 360.0;

/// Whether `path` names an image the body can show, by its extension.
pub(crate) fn is_image_path(path: &str) -> bool {
    let name = path.rsplit_once('/').map_or(path, |(_, n)| n);
    name.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty() && IMAGE_EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e))
    })
}

/// A byte count as the caption shows it: `512 bytes`, `214 KB`, `3.4 MB`.
pub(crate) fn human_size(bytes: usize) -> String {
    const KB: usize = 1024;
    if bytes < KB {
        format!("{bytes} byte{}", if bytes == 1 { "" } else { "s" })
    } else if bytes < KB * KB {
        format!("{} KB", (bytes + KB / 2) / KB)
    } else {
        format!("{:.1} MB", bytes as f64 / (KB * KB) as f64)
    }
}

/// One side of a binary file: its size, and the decoded picture when it is
/// an image that decodes.
pub(crate) struct BinarySide {
    pub size: usize,
    pub image: Option<(Arc<gpui::RenderImage>, u32, u32)>,
}

/// Both sides as far as they exist: `old` from the base, `new` from the
/// worktree.
pub(crate) struct BinarySides {
    pub old: Option<BinarySide>,
    pub new: Option<BinarySide>,
}

/// A file's binary body in its cache, like [`FileRows`] for text.
pub(crate) enum BinaryBody {
    Loading,
    Ready(Arc<BinarySides>),
}

/// Decode `bytes` for display: gpui wants BGRA, the decoder gives RGBA.
fn decode_image(bytes: &[u8]) -> Option<(Arc<gpui::RenderImage>, u32, u32)> {
    let mut rgba = image::load_from_memory(bytes).ok()?.into_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    let frame = image::Frame::new(rgba);
    Some((Arc::new(gpui::RenderImage::new(vec![frame])), w, h))
}

fn side(bytes: Option<Vec<u8>>, as_image: bool) -> Option<BinarySide> {
    let bytes = bytes?;
    Some(BinarySide {
        size: bytes.len(),
        image: if as_image { decode_image(&bytes) } else { None },
    })
}

impl HarnessWorkspace {
    /// Both sides of binary `file`, read and decoded off the UI thread and
    /// cached until the next diff. `None` while they load.
    fn binary_sides(&self, file: &str, cx: &mut Context<Self>) -> Option<Arc<BinarySides>> {
        match self.binary_cache.borrow().get(file) {
            Some(BinaryBody::Ready(sides)) => return Some(sides.clone()),
            Some(BinaryBody::Loading) => return None,
            None => {}
        }
        let (worktree, base, record) = self.file_diff_source(file)?;
        self.binary_cache
            .borrow_mut()
            .insert(file.to_string(), BinaryBody::Loading);
        let generation = self.diff_gen;
        let key = file.to_string();
        cx.spawn(async move |view, cx| {
            let sides = cx
                .background_spawn(async move {
                    let as_image = is_image_path(&record.path);
                    let want_old = !record.untracked && record.change != Change::Added;
                    let want_new = record.change != Change::Deleted;
                    let new = want_new
                        .then(|| {
                            let abs = worktree.join(&record.path);
                            let len = std::fs::metadata(&abs).ok()?.len();
                            (len <= worktrees::MAX_FILE_BYTES)
                                .then(|| std::fs::read(&abs).ok())
                                .flatten()
                        })
                        .flatten();
                    let old = want_old
                        .then(|| {
                            let old_path = record.renamed_from.as_deref().unwrap_or(&record.path);
                            GitWorktrees::new(SystemRunner).file_bytes_at(&worktree, &base, old_path)
                        })
                        .flatten();
                    BinarySides {
                        old: side(old, as_image),
                        new: side(new, as_image),
                    }
                })
                .await;
            let _ = view.update(cx, |ws, cx| {
                if ws.diff_gen != generation {
                    return;
                }
                ws.binary_cache
                    .borrow_mut()
                    .insert(key, BinaryBody::Ready(Arc::new(sides)));
                cx.notify();
            });
        })
        .detach();
        None
    }

    /// The body of binary `file`: its image (After for an added file, Before
    /// for a deleted one, both for a change, side by side when the body is
    /// wide enough to split), or `Binary file not shown · N KB` for anything
    /// else, including an image that does not decode. No line comments or
    /// selection apply here.
    pub(crate) fn render_binary_body(
        &self,
        hx: &HarnessTheme,
        file: &str,
        bounded: bool,
        body_width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let wrapper = div()
            .id(gpui::ElementId::Name(format!("diff-binary:{file}").into()))
            .flex()
            .flex_col()
            .gap_2()
            .my_1()
            .p_2()
            .rounded_md()
            .bg(hx.bg0)
            .border_1()
            .border_color(hx.border)
            .text_xs()
            .font_family(hx.font_ui)
            .text_color(hx.tx2);
        let wrapper = if bounded {
            wrapper.w_full().flex_none()
        } else {
            wrapper.flex_1().min_h_0().overflow_y_scroll()
        };
        let Some(sides) = self.binary_sides(file, cx) else {
            return wrapper.child("loading…").into_any_element();
        };
        let shown: Vec<(&str, &BinarySide)> = [("Before", sides.old.as_ref()), ("After", sides.new.as_ref())]
            .into_iter()
            .filter_map(|(label, s)| s.map(|s| (label, s)))
            .collect();
        let all_images = !shown.is_empty() && shown.iter().all(|(_, s)| s.image.is_some());
        if !all_images {
            // The size of what is there now, or of what was there for a
            // deleted file.
            let size = sides.new.as_ref().or(sides.old.as_ref()).map(|s| s.size);
            let text = match size {
                Some(n) => format!("Binary file not shown · {}", human_size(n)),
                None => "Binary file not shown".to_string(),
            };
            return wrapper.child(text).into_any_element();
        }

        // Side by side only when each half still gets a usable width, the
        // same threshold split view uses.
        let side_by_side = shown.len() == 2 && body_width >= SPLIT_MIN_W;
        let column_w = if side_by_side {
            (body_width - 40.0) / 2.0
        } else {
            body_width - 24.0
        };
        let panels = shown.into_iter().map(|(label, s)| {
            let Some((image, w, h)) = s.image.clone() else {
                unreachable!("checked above")
            };
            // Fit the width and the height cap, never scaled up.
            let scale = (column_w / w as f32).min(IMAGE_MAX_H / h as f32).min(1.0);
            let (dw, dh) = (w as f32 * scale, h as f32 * scale);
            div()
                .flex()
                .flex_col()
                .gap_1()
                .min_w_0()
                .when(side_by_side, |d| d.flex_1().flex_basis(px(0.0)))
                .child(format!("{label} · {w} × {h} · {}", human_size(s.size)))
                .child(
                    gpui::img(gpui::ImageSource::Render(image))
                        .w(px(dw))
                        .h(px(dh))
                        .max_w_full()
                        .object_fit(gpui::ObjectFit::Contain),
                )
        });
        let row = div()
            .flex()
            .gap_4()
            .when(!side_by_side, |d| d.flex_col())
            .children(panels);
        wrapper.child(row).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{human_size, is_image_path};

    #[test]
    fn image_extensions_are_matched_case_insensitively_and_svg_is_not_one() {
        for path in [
            "a.png",
            "dir/shot.PNG",
            "x.jpg",
            "x.JPEG",
            "x.gif",
            "x.webp",
            "x.bmp",
            "favicon.ico",
        ] {
            assert!(is_image_path(path), "{path}");
        }
        for path in ["logo.svg", "notes.md", "png", ".png", "dir.png/file", "archive.zip"] {
            assert!(!is_image_path(path), "{path}");
        }
    }

    #[test]
    fn sizes_read_as_bytes_kb_or_mb() {
        assert_eq!(human_size(1), "1 byte");
        assert_eq!(human_size(900), "900 bytes");
        assert_eq!(human_size(214 * 1024), "214 KB");
        assert_eq!(human_size(3_565_158), "3.4 MB");
    }
}
