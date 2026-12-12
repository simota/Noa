use noa_gpui_core::accesskit;
use noa_gpui_core::theme::{TEXT_CONTRAST, mix, over, readable};
use noa_gpui_core::widgets::{TagStyle, Tone};
use noa_gpui_core::{
    Appearance, Corner, MeasureCx, MeasureInput, PaintCx, Style, Theme, UpdateCx, Widget,
};
use noa_gpui_scene::{Border, Color, Rect, Size, TextLayoutId};
use noa_gpui_text::{TextStore, TextStyle};

const HEIGHT: f32 = 20.0;
const PAD: f32 = 8.0;
const TEXT: f32 = 12.0;
const WEIGHT: u16 = 500;

/// A small pill naming a state, category or count: the toolkit `Tag`'s look per
/// tone and style, with its text, height and padding following the text scale.
#[derive(Debug)]
pub struct Tag {
    text: String,
    tone: Tone,
    look: TagStyle,
    /// The text scale it is drawn at; `None` follows the saved preference.
    scale: Option<f32>,
    shaped: Option<(TextLayoutId, f32, String)>,
}

impl Tag {
    /// A neutral pill reading `text`.
    pub fn new(text: impl Into<String>) -> Self {
        Self::styled(text, TagStyle::Pill)
    }

    /// A neutral tag reading `text` in `style`: a pill or one of the toolkit's
    /// outlined looks.
    pub fn styled(text: impl Into<String>, style: TagStyle) -> Self {
        Self {
            text: text.into(),
            tone: Tone::Neutral,
            look: style,
            scale: None,
            shaped: None,
        }
    }

    /// Draws it at text scale `scale` (1.0 is 100 %) instead of the saved
    /// preference, as a preview of a scale not saved yet; measured again
    /// when it changes.
    pub fn set_scale(&mut self, cx: &mut UpdateCx, scale: f32) {
        if self.scale != Some(scale) {
            self.scale = Some(scale);
            cx.request_layout();
            cx.request_paint();
        }
    }

    /// `points` at the scale it is drawn at.
    fn font(&self, points: f32) -> f32 {
        match self.scale {
            Some(scale) => points * scale,
            None => font(points),
        }
    }

    /// The tone its wash, edge and text take.
    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    /// The text shown.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Replaces the text shown.
    pub fn set_text(&mut self, cx: &mut UpdateCx, text: impl Into<String>) {
        let text = text.into();
        if text != self.text {
            self.text = text;
            cx.request_layout();
            cx.request_paint();
        }
    }

    /// Replaces the tone.
    pub fn set_tone(&mut self, cx: &mut UpdateCx, tone: Tone) {
        if tone != self.tone {
            self.tone = tone;
            cx.request_paint();
        }
    }

    fn shape(&mut self, store: &mut TextStore) -> Size {
        let size = self.font(TEXT);
        if let Some((id, shaped, text)) = &self.shaped
            && *shaped == size
            && *text == self.text
        {
            return store.size(*id);
        }
        if let Some((id, _, _)) = self.shaped.take() {
            store.remove(id);
        }
        let id = store.create(&self.text, TextStyle::new(size).weight(WEIGHT), None);
        self.shaped = Some((id, size, self.text.clone()));
        store.size(id)
    }
}

impl Widget for Tag {
    fn style(&self) -> Style {
        Style {
            flex_shrink: 0.0,
            ..Default::default()
        }
    }

    fn measures(&self) -> bool {
        true
    }

    fn measure(&mut self, cx: &mut MeasureCx, _input: MeasureInput) -> Size {
        let text = self.shape(cx.text);
        Size::new(
            text.width + 2.0 * self.font(PAD),
            self.font(HEIGHT).max(text.height + 4.0),
        )
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let bounds = cx.bounds();
        let theme = cx.theme().clone();
        let base = tone_base(&theme, self.tone);
        let wash = |strength: f32| {
            let strength = match theme.appearance {
                Appearance::Dark => strength * 0.6,
                Appearance::Light => strength,
            };
            base.with_alpha(base.a * strength)
        };
        let ink = tone_ink(&theme, self.tone);
        let (radius, fill, edge, ink) = match self.look {
            TagStyle::Pill => (
                cx.pill(bounds.height),
                wash(0.16),
                base.with_alpha(base.a * 0.35),
                ink,
            ),
            TagStyle::Outlined => (
                cx.corner(Corner::Inner, 4.0, bounds.height),
                wash(0.14),
                base.with_alpha(base.a * 0.6),
                ink,
            ),
            TagStyle::StrongOutlined => (
                cx.corner(Corner::Inner, 4.0, bounds.height),
                wash(0.14),
                base,
                base,
            ),
        };
        let border = Border {
            width: 1.0,
            color: cx.color(edge),
        };
        let fill = cx.color(fill);
        cx.rounded_rect(bounds, radius, fill, border);
        if let Some((layout, _, _)) = self.shaped {
            let size = cx.text_store().size(layout);
            let rect = Rect::new(
                self.font(PAD),
                (bounds.height - size.height) / 2.0,
                size.width,
                size.height,
            );
            let ink = cx.color(ink);
            cx.text(rect, layout, ink);
        }
    }

    fn accessibility_role(&self) -> Option<accesskit::Role> {
        Some(accesskit::Role::Label)
    }

    fn accessibility(&self, node: &mut accesskit::Node) {
        node.set_label(self.text().to_owned());
    }

    fn removed(&mut self, text: &mut TextStore) {
        if let Some((id, _, _)) = self.shaped.take() {
            text.remove(id);
        }
    }
}

/// Text in `tone` that reads at 4.5:1 on the window background, surface and
/// alternate surface (success, caution/warning and critical included).
pub fn tone_ink(theme: &Theme, tone: Tone) -> Color {
    let (base, toward_text) = match tone {
        Tone::Neutral => return theme.text,
        Tone::Accent => (theme.accent, 0.15),
        Tone::Warning => (theme.warning, 0.6),
        Tone::Success => (theme.success, 0.3),
        Tone::Critical => (theme.critical, 0.3),
    };
    readable(
        mix(base, theme.text, toward_text),
        theme.text,
        &grounds(theme),
        TEXT_CONTRAST,
    )
}

/// The opaque grounds text and marks sit on: background, surface, alternate surface.
pub fn grounds(theme: &Theme) -> [Color; 3] {
    let surface = over(theme.surface, theme.background);
    [theme.background, surface, over(theme.surface_alt, surface)]
}

fn tone_base(theme: &Theme, tone: Tone) -> Color {
    match tone {
        Tone::Neutral => theme.muted,
        Tone::Accent => theme.accent,
        Tone::Success => theme.success,
        Tone::Warning => theme.warning,
        Tone::Critical => theme.critical,
    }
}

fn font(points: f32) -> f32 {
    crate::appearance::font(points)
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_gpui_core::UiTree;
    use noa_gpui_core::widgets::{Container, Tag as ToolkitTag};
    use noa_gpui_scene::DrawCommand;

    fn drawn(tag: impl Widget) -> (Size, Vec<f32>) {
        let mut tree = UiTree::new();
        let root = tree.insert(None, Container::row());
        let id = tree.insert(Some(root), tag);
        let mut text = TextStore::new(Default::default());
        tree.prepare(Size::new(400.0, 100.0), &mut text);
        let sizes = tree
            .display_list()
            .commands()
            .iter()
            .filter_map(|command| match command {
                DrawCommand::Text { layout, .. } => Some(*layout),
                _ => None,
            })
            .flat_map(|layout| {
                text.layouts()
                    .buffer(layout)
                    .layout_runs()
                    .flat_map(|run| run.glyphs.iter().map(|g| g.font_size))
                    .collect::<Vec<_>>()
            })
            .collect();
        let size = tree.layout(id).unwrap().rect;
        (Size::new(size.width, size.height), sizes)
    }

    #[test]
    fn at_the_standard_scale_it_matches_the_toolkit_tag() {
        let (ours, our_text) = drawn(Tag::new("承認待ち").tone(Tone::Warning));
        let (theirs, their_text) = drawn(ToolkitTag::new("承認待ち").tone(Tone::Warning));
        assert_eq!(ours.height, theirs.height);
        assert!(
            (ours.width - theirs.width).abs() < 1.0,
            "{ours:?} {theirs:?}"
        );
        assert_eq!(our_text, their_text);
        assert!(our_text.iter().all(|&size| size == font(TEXT)));
    }

    #[test]
    fn a_new_text_is_measured_again() {
        let mut tree = UiTree::new();
        let root = tree.insert(None, Container::row());
        let id = tree.insert(Some(root), Tag::new("2"));
        let mut text = TextStore::new(Default::default());
        tree.prepare(Size::new(400.0, 100.0), &mut text);
        let narrow = tree.layout(id).unwrap().rect.width;
        tree.update::<Tag, _>(id, |tag, cx| tag.set_text(cx, "確認待ち 12"));
        tree.prepare(Size::new(400.0, 100.0), &mut text);
        assert!(tree.layout(id).unwrap().rect.width > narrow);
        assert_eq!(tree.get::<Tag>(id).unwrap().text(), "確認待ち 12");
    }
}
