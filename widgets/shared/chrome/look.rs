use std::borrow::Cow;

use noa_gpui_core::theme::{TEXT_CONTRAST, mix, over, readable};
use noa_gpui_core::widgets::{Label, Tag, Tone};
use noa_gpui_core::{Paint, Role, Theme, UiTree, WidgetId};
use noa_gpui_scene::Color;

use super::text::{STRONG, Text};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    pub tone: Tone,
    pub label: Cow<'static, str>,
}

impl Look {
    pub fn new(tone: Tone, label: impl Into<Cow<'static, str>>) -> Self {
        Self {
            tone,
            label: label.into(),
        }
    }

    pub fn needs_attention(&self) -> bool {
        matches!(self.tone, Tone::Warning | Tone::Critical)
    }

    pub fn ink(&self, theme: &Theme) -> Paint {
        if self.needs_attention() {
            tone_ink(theme, self.tone).into()
        } else {
            Role::Muted.into()
        }
    }

    pub fn text(&self, theme: &Theme, role: Text) -> Label {
        let label = role.label(self.label.clone()).color(self.ink(theme));
        if self.needs_attention() {
            label.weight(STRONG)
        } else {
            label
        }
    }
}

pub fn state_mark(tree: &mut UiTree, parent: WidgetId, look: Look) -> WidgetId {
    if look.needs_attention() {
        tree.insert(Some(parent), Tag::new(look.label).tone(look.tone))
    } else {
        let word = look.text(tree.theme(), Text::Note);
        tree.insert(Some(parent), word)
    }
}

pub fn tone_ink(theme: &Theme, tone: Tone) -> Color {
    let (base, toward_text) = match tone {
        Tone::Neutral => return theme.text,
        Tone::Accent => (theme.accent, 0.15),
        Tone::Warning => (theme.warning, 0.6),
        Tone::Success => (theme.success, 0.3),
        Tone::Critical => (theme.critical, 0.3),
    };
    let surface = over(theme.surface, theme.background);
    let grounds = [theme.background, surface, over(theme.surface_alt, surface)];
    readable(
        mix(base, theme.text, toward_text),
        theme.text,
        &grounds,
        TEXT_CONTRAST,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_gpui_core::Appearance;
    use noa_gpui_core::theme::{Design, contrast};
    use noa_gpui_core::widgets::Container;

    #[test]
    fn state_ink_reads_on_every_ground_in_both_appearances() {
        for design in Design::ALL {
            for appearance in [Appearance::Light, Appearance::Dark] {
                let theme = Theme::new(design, appearance);
                let surface = over(theme.surface, theme.background);
                let grounds = [theme.background, surface, over(theme.surface_alt, surface)];
                for tone in [Tone::Accent, Tone::Success, Tone::Warning, Tone::Critical] {
                    let ink = tone_ink(&theme, tone);
                    for ground in grounds {
                        let ratio = contrast(ink, ground);
                        assert!(
                            ratio >= TEXT_CONTRAST,
                            "{design:?} {appearance:?} {tone:?}: {ratio:.2}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn only_states_that_need_a_person_stand_out() {
        let theme = Theme::for_appearance(Appearance::Light);
        let done = Look::new(Tone::Success, "完了");
        let running = Look::new(Tone::Neutral, "実行中");
        let waiting = Look::new(Tone::Warning, "承認待ち");
        let failed = Look::new(Tone::Critical, "失敗");
        assert_eq!(done.ink(&theme), Paint::Role(Role::Muted));
        assert_eq!(running.ink(&theme), Paint::Role(Role::Muted));
        assert_eq!(
            waiting.ink(&theme),
            Paint::Fixed(tone_ink(&theme, Tone::Warning))
        );
        assert_ne!(tone_ink(&theme, Tone::Warning), theme.warning);

        let mut tree = UiTree::new();
        let root = tree.insert(None, Container::column());
        for look in [done, running] {
            let id = state_mark(&mut tree, root, look.clone());
            assert_eq!(tree.get::<Label>(id).unwrap().text(), look.label);
        }
        for look in [waiting, failed] {
            let id = state_mark(&mut tree, root, look.clone());
            assert_eq!(tree.get::<Tag>(id).unwrap().text(), look.label);
        }
    }

    #[test]
    fn a_state_can_carry_a_word_made_at_run_time() {
        let attempt = 1;
        let waiting = Look::new(Tone::Warning, format!("判断待ち · 試行 {attempt}"));
        let mut tree = UiTree::new();
        let root = tree.insert(None, Container::column());
        let id = state_mark(&mut tree, root, waiting);
        assert_eq!(tree.get::<Tag>(id).unwrap().text(), "判断待ち · 試行 1");
        let verdict = Look::new(Tone::Critical, String::from("総合判定: 要修正"));
        assert!(verdict.needs_attention());
    }
}
