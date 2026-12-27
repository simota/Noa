//! User-owned display preferences shared by the standalone native widgets.
//! Included as source so widgets keep their independent Cargo workspaces.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use noa_gpui_core::style::{AlignItems, Size as LayoutSize, percent};
use noa_gpui_core::widgets::{
    Button, ButtonClicked, Container, ControlSize, Label, PopUpButton, ScrollView,
    SelectionChanged, Tone,
};
use noa_gpui_core::{Appearance, Message, Style, Theme, UiTree, WidgetId};
use noa_gpui_platform::{App, AppOptions, Screen};
use noa_gpui_text::TextStore;

use crate::chrome::tag::Tag;
use crate::chrome::text::Text;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Debug, PartialEq)]
struct Settings {
    mode: Mode,
    font_scale: f32,
    compact: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: Mode::System,
            font_scale: 1.0,
            compact: false,
        }
    }
}

impl Settings {
    fn decode(bytes: &[u8]) -> Result<Self, String> {
        let value: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|e| format!("表示設定を読めません: {e}"))?;
        if value["schema_version"].as_u64() != Some(1) {
            return Err("未対応の表示設定です".into());
        }
        let mode = match value["appearance"].as_str() {
            Some("system") => Mode::System,
            Some("light") => Mode::Light,
            Some("dark") => Mode::Dark,
            _ => return Err("外観はsystem / light / darkで指定してください".into()),
        };
        let font_scale = value["font_scale"].as_f64().ok_or("文字倍率がありません")? as f32;
        if ![1.0, 1.15, 1.3, 1.5]
            .iter()
            .any(|scale| (font_scale - scale).abs() < 0.001)
        {
            return Err("文字倍率は1.0 / 1.15 / 1.3 / 1.5で指定してください".into());
        }
        let compact = match value["density"].as_str() {
            Some("standard") => false,
            Some("compact") => true,
            _ => return Err("表示密度はstandard / compactで指定してください".into()),
        };
        Ok(Self {
            mode,
            font_scale,
            compact,
        })
    }

    fn encode(&self) -> Vec<u8> {
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema_version":1,
            "appearance":match self.mode { Mode::System=>"system", Mode::Light=>"light", Mode::Dark=>"dark" },
            "font_scale":self.font_scale,
            "density":if self.compact { "compact" } else { "standard" },
        })).expect("display settings contain finite numbers")
    }

    fn appearance(&self, system: Appearance) -> Appearance {
        match self.mode {
            Mode::System => system,
            Mode::Light => Appearance::Light,
            Mode::Dark => Appearance::Dark,
        }
    }
}

fn path() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("NOA_WIDGET_APPEARANCE_FILE") {
        let path = PathBuf::from(path);
        if !path.is_absolute() {
            return Err("表示設定の指定先には絶対パスが必要です".into());
        }
        return Ok(path);
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("表示設定の保存先がありません")?;
    #[cfg(target_os = "macos")]
    let root = home.join("Library/Application Support");
    #[cfg(not(target_os = "macos"))]
    let root = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"));
    Ok(root.join("noa/widget-appearance.json"))
}

fn read(path: &Path) -> Result<Settings, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Settings::default());
        }
        Err(error) => return Err(error.to_string()),
    };
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 4096 {
        return Err("表示設定は4KiB以内の通常ファイルが必要です".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(|e| e.to_string())?
        .take(4097)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 4096 {
        return Err("表示設定が大きすぎます".into());
    }
    Settings::decode(&bytes)
}

fn save(path: &Path, settings: &Settings) -> Result<(), String> {
    let parent = path.parent().ok_or("表示設定の保存先が不正です")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    if let Ok(meta) = fs::symlink_metadata(path)
        && (!meta.is_file() || meta.file_type().is_symlink())
    {
        return Err("通常ファイルでない表示設定は置き換えません".into());
    }
    let temp = parent.join(format!(".widget-appearance-{}.tmp", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp).map_err(|e| e.to_string())?;
    let result = (|| {
        file.write_all(&settings.encode())
            .map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        fs::rename(&temp, path).map_err(|e| e.to_string())?;
        fs::File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn settings() -> &'static Settings {
    static SETTINGS: OnceLock<Settings> = OnceLock::new();
    SETTINGS.get_or_init(|| {
        // Keep offline fixtures and tests independent of the user's preferences.
        // An explicit file selects a reproducible appearance for screenshots.
        if std::env::var_os("NOA_WIDGET_APPEARANCE_FILE").is_none()
            && (cfg!(test)
                || std::env::args()
                    .any(|arg| arg.starts_with("--demo") || arg.starts_with("--snapshot")))
        {
            Settings::default()
        } else {
            path().and_then(|path| read(&path)).unwrap_or_default()
        }
    })
}

pub fn font(points: f32) -> f32 {
    points * settings().font_scale
}

const CONTROL_SIZES: [ControlSize; 4] = [
    ControlSize::Mini,
    ControlSize::Small,
    ControlSize::Regular,
    ControlSize::Large,
];

/// The toolkit control size nearest `base` grown by `scale`, never smaller than `base`.
pub fn control_size_at(base: ControlSize, scale: f32) -> ControlSize {
    let wanted = base.scale() * scale;
    CONTROL_SIZES
        .into_iter()
        .filter(|size| size.scale() >= base.scale())
        .min_by(|a, b| {
            let gap = |s: &ControlSize| (s.scale() - wanted).abs();
            gap(a)
                .total_cmp(&gap(b))
                .then(b.scale().total_cmp(&a.scale()))
        })
        .unwrap_or(base)
}

/// Density changes whitespace, without shrinking text or minimum click targets.
pub fn space(points: f32) -> f32 {
    points * if settings().compact { 0.75 } else { 1.0 }
}

pub fn install(tree: &mut UiTree, base: Theme) {
    install_settings(tree, base, settings());
}

fn install_settings(tree: &mut UiTree, base: Theme, settings: &Settings) {
    let appearance = settings.appearance(base.appearance);
    tree.set_theme(if appearance == base.appearance {
        base
    } else {
        base.with_appearance(appearance)
    });
    apply_control_fonts(tree, settings.font_scale);
}

fn apply_control_fonts(tree: &mut UiTree, scale: f32) {
    if scale != 1.0 {
        let mut css = String::new();
        // These editable controls and buttons measure their styled text and grow
        // vertically. GPUI 0.2.1 menus, segments and tags ignore font-size, so do
        // not advertise or emit an ineffective override for those controls.
        for control in ["Button", "TextField", "TextArea", "ComboBox", "TextView"] {
            css.push_str(&format!("{control} {{ font-size: {}px; }}\n", 14.0 * scale));
        }
        tree.set_stylesheet(
            noa_gpui_core::styling::StyleSheet::parse(&css)
                .expect("generated display styles are valid"),
        );
    } else {
        tree.set_stylesheet(Default::default());
    }
}

pub fn system(tree: &mut UiTree, system: Appearance) {
    let appearance = settings().appearance(system);
    if tree.theme().appearance != appearance {
        tree.set_theme(tree.theme().clone().with_appearance(appearance));
    }
}

/// Handle this before any widget-specific parsing or backend initialization.
pub fn run_if_requested() -> Result<bool, String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if !args.iter().any(|arg| arg == "--widget-settings") {
        return Ok(false);
    }
    if args.len() != 1 {
        return Err("--widget-settingsは単独で指定してください".into());
    }
    let options = AppOptions {
        title: "Noa · ウィジェットの表示設定".into(),
        size: (560.0, 520.0),
        min_size: Some((520.0, 480.0)),
        ..AppOptions::new("Noa Widget Settings")
    };
    App::new(options, |_| Box::new(SettingsScreen::new()))
        .run()
        .map_err(|e| e.to_string())?;
    Ok(true)
}

const MODES: [&str; 3] = ["システムに合わせる", "ライト", "ダーク"];
const SCALES: [&str; 4] = ["100%", "115%", "130%", "150%"];
const DENSITIES: [&str; 2] = ["標準", "コンパクト"];
const SAMPLE: &str = "表示例: 変更を確認して、次の作業へ。";

struct SettingsScreen {
    tree: UiTree,
    chosen: Settings,
    saved: Settings,
    system: Appearance,
    mode: WidgetId,
    font: WidgetId,
    density: WidgetId,
    save: WidgetId,
    reset: WidgetId,
    problem: WidgetId,
    notice: WidgetId,
    /// Every text, with its role, sized at the chosen scale as a preview.
    texts: Vec<(WidgetId, Text)>,
}

impl SettingsScreen {
    fn new() -> Self {
        let loaded = path().and_then(|path| read(&path));
        let chosen = loaded.clone().unwrap_or_default();
        Self::from_settings(chosen, loaded.err())
    }

    fn from_settings(chosen: Settings, error: Option<String>) -> Self {
        let mut tree = UiTree::new();
        tree.set_theme(Theme::for_appearance(chosen.appearance(Appearance::Dark)));
        let scroll = tree.insert(
            None,
            ScrollView::new(Style {
                size: LayoutSize {
                    width: percent(1.0),
                    height: percent(1.0),
                },
                ..Default::default()
            })
            .vertical(true),
        );
        let root = tree.insert(Some(scroll), Container::column().padding(24.0).gap(12.0));
        let mut texts = Vec::new();
        let mut text = |tree: &mut UiTree, parent: WidgetId, role: Text, words: &str| {
            let label = role
                .label(words)
                .font_size(role.points() * chosen.font_scale)
                .wrap(true);
            let id = tree.insert(Some(parent), label);
            texts.push((id, role));
            id
        };
        text(&mut tree, root, Text::Screen, "ウィジェットの表示設定");
        text(
            &mut tree,
            root,
            Text::Body,
            "すべてのNoaウィジェットに適用します。",
        );
        let scale = chosen.font_scale;
        let mut choice = |tree: &mut UiTree, name: &str, options: &[&str], at: usize| {
            text(tree, root, Text::Heading, name);
            let id = tree.insert(Some(root), popup(options, at, scale));
            tree.set_accessible_label(id, name);
            id
        };
        let mode = choice(
            &mut tree,
            "外観",
            &MODES,
            match chosen.mode {
                Mode::System => 0,
                Mode::Light => 1,
                Mode::Dark => 2,
            },
        );
        let font = choice(&mut tree, "文字サイズ", &SCALES, scale_index(scale));
        let density = choice(
            &mut tree,
            "表示密度",
            &DENSITIES,
            usize::from(chosen.compact),
        );
        text(&mut tree, root, Text::Body, SAMPLE);
        text(
            &mut tree,
            root,
            Text::Note,
            "本文・ボタン・入力欄・状態のタグは選んだ倍率で表示します。メニューと切替タブは115%までです。",
        );
        text(
            &mut tree,
            root,
            Text::Note,
            "保存後、開いているウィジェットを開き直すと反映されます。",
        );
        let row = tree.insert(Some(root), Container::row().gap(12.0));
        let save = tree.insert(
            Some(row),
            Button::new("保存")
                .default_button(true)
                .cancel_button(true)
                .cancel_button(false),
        );
        tree.set_accessible_label(save, "表示設定を保存");
        let reset = tree.insert(Some(row), Button::new("標準に戻す"));
        tree.set_accessible_label(reset, "表示設定を標準に戻す");
        let result = tree.insert(
            Some(root),
            Container::row().gap(8.0).align_items(AlignItems::CENTER),
        );
        let problem = tree.insert(Some(result), Tag::new("").tone(Tone::Critical));
        let notice = text(&mut tree, result, Text::Body, "");
        let mut screen = Self {
            tree,
            saved: chosen.clone(),
            chosen,
            system: Appearance::Dark,
            mode,
            font,
            density,
            save,
            reset,
            problem,
            notice,
            texts,
        };
        match error {
            Some(error) => screen.problem("読み込めません", error),
            None => screen.notice(String::new()),
        }
        screen.preview();
        screen
    }

    fn preview(&mut self) {
        self.tree
            .set_theme(Theme::for_appearance(self.chosen.appearance(self.system)));
        let scale = self.chosen.font_scale;
        apply_control_fonts(&mut self.tree, scale);
        for &(id, role) in &self.texts {
            self.tree.update::<Label, _>(id, |label, cx| {
                label.set_font(cx, None, role.points() * scale, role.weight(), false);
            });
        }
        self.tree
            .update::<Tag, _>(self.problem, |tag, cx| tag.set_scale(cx, scale));
        let choices: [(WidgetId, &[&str]); 3] = [
            (self.mode, &MODES),
            (self.font, &SCALES),
            (self.density, &DENSITIES),
        ];
        for (id, options) in choices {
            self.tree.update::<PopUpButton, _>(id, |control, cx| {
                *control = popup(options, control.selected(), scale);
                cx.request_layout();
            });
        }
    }

    fn choose(&mut self, source: WidgetId, selected: usize) {
        if source == self.mode {
            self.chosen.mode = match selected {
                1 => Mode::Light,
                2 => Mode::Dark,
                _ => Mode::System,
            };
        }
        if source == self.font {
            self.chosen.font_scale = SCALE_STEPS[selected.min(3)];
        }
        if source == self.density {
            self.chosen.compact = selected == 1;
        }
        self.preview();
        let notice = self.unsaved_notice();
        self.notice(notice);
    }

    fn unsaved_notice(&self) -> String {
        if self.chosen == self.saved {
            String::new()
        } else {
            "未保存の変更があります。「保存」ですべてのウィジェットに適用します。".into()
        }
    }

    /// A result or a hint beside the buttons that produced it.
    fn notice(&mut self, message: String) {
        self.tree.set_hidden(self.problem, true);
        self.tree
            .update::<Label, _>(self.notice, |label, cx| label.set_text(cx, message));
    }

    /// A failure the person must act on: its word as a critical tag, then why.
    fn problem(&mut self, word: &str, why: String) {
        self.notice(why);
        let word = word.to_owned();
        self.tree
            .update::<Tag, _>(self.problem, |tag, cx| tag.set_text(cx, word));
        self.tree.set_hidden(self.problem, false);
    }
}

const SCALE_STEPS: [f32; 4] = [1.0, 1.15, 1.3, 1.5];

fn scale_index(scale: f32) -> usize {
    SCALE_STEPS
        .iter()
        .position(|s| (scale - s).abs() < 0.001)
        .unwrap_or(0)
}

fn popup(options: &[impl AsRef<str>], selected: usize, scale: f32) -> PopUpButton {
    PopUpButton::new(options.iter().map(|o| o.as_ref().to_owned()))
        .selected_index(selected)
        .control_size(control_size_at(ControlSize::Regular, scale))
}

impl Screen for SettingsScreen {
    fn tree(&self) -> &UiTree {
        &self.tree
    }
    fn tree_mut(&mut self) -> &mut UiTree {
        &mut self.tree
    }
    fn set_system_appearance(&mut self, appearance: Appearance) {
        self.system = appearance;
        self.preview();
    }
    fn handle(&mut self, message: Message, _text: &mut TextStore) {
        if message.downcast_ref::<SelectionChanged>().is_some() {
            let selected = self
                .tree
                .get::<PopUpButton>(message.source)
                .map_or(0, PopUpButton::selected);
            self.choose(message.source, selected);
        } else if message.downcast_ref::<ButtonClicked>().is_some() {
            if message.source == self.save {
                match path().and_then(|path| save(&path, &self.chosen)) {
                    Ok(()) => {
                        self.saved = self.chosen.clone();
                        self.notice("保存しました。ウィジェットを開き直してください。".into());
                    }
                    Err(error) => self.problem("保存できません", error),
                }
            } else if message.source == self.reset {
                self.chosen = Settings::default();
                for id in [self.mode, self.font, self.density] {
                    self.tree
                        .update::<PopUpButton, _>(id, |control, cx| control.set_selected(cx, 0));
                }
                self.preview();
                self.notice("標準に戻しました。保存すると適用されます。".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_gpui_core::widgets::{ComboBox, TextArea, TextField};
    use noa_gpui_scene::Size;
    #[test]
    fn display_settings_roundtrip_and_reject_unbounded_values() {
        let settings = Settings {
            mode: Mode::Light,
            font_scale: 1.3,
            compact: true,
        };
        assert_eq!(Settings::decode(&settings.encode()).unwrap(), settings);
        for scale in [-1.0, 0.0, 1e20] {
            let mut json: serde_json::Value = serde_json::from_slice(&settings.encode()).unwrap();
            json["font_scale"] = serde_json::json!(scale);
            assert!(Settings::decode(&serde_json::to_vec(&json).unwrap()).is_err());
        }
        assert_eq!(settings.appearance(Appearance::Dark), Appearance::Light);
        assert_eq!(
            Settings::default().appearance(Appearance::Dark),
            Appearance::Dark
        );
    }

    #[test]
    fn large_text_controls_grow_without_clipping_or_overlapping() {
        for scale in [1.15, 1.3, 1.5] {
            let mut tree = UiTree::new();
            install_settings(
                &mut tree,
                Theme::for_appearance(Appearance::Light),
                &Settings {
                    font_scale: scale,
                    ..Settings::default()
                },
            );
            let root = tree.insert(None, Container::column().padding(12.0).gap(8.0));
            let button = tree.insert(Some(root), Button::new("変更を保存"));
            let field = tree.insert(Some(root), TextField::new("日本語のタイトル", 360.0));
            let combo = tree.insert(Some(root), ComboBox::new(["候補を選ぶ"], 360.0));
            let area = tree.insert(Some(root), TextArea::new("実現したいこと").min_lines(3));
            let mut text = TextStore::new(Default::default());
            tree.prepare(Size::new(420.0, 700.0), &mut text);
            let line = noa_gpui_text::TextStyle::new(14.0 * scale).line_height;
            let mut bottom = 0.0;
            for id in [button, field, combo, area] {
                let rect = tree.layout(id).unwrap().rect;
                assert!(rect.height >= line, "scale {scale}: {rect:?}");
                assert!(rect.y >= bottom, "controls overlap at scale {scale}");
                assert!(rect.x >= 0.0 && rect.x + rect.width <= 420.0);
                bottom = rect.y + rect.height;
            }
            assert!(tree.layout(field).unwrap().rect.height >= line + 14.0);
            assert!(tree.layout(area).unwrap().rect.height >= line * 3.0);
            assert!(bottom <= 700.0);
        }
    }

    #[test]
    fn settings_remain_scrollable_at_the_minimum_window_size() {
        let mut screen = SettingsScreen::from_settings(
            Settings {
                font_scale: 1.5,
                ..Settings::default()
            },
            None,
        );
        let mut text = TextStore::new(Default::default());
        screen.prepare(Size::new(520.0, 480.0), &mut text);
        let root = screen.tree.root().unwrap();
        assert!(screen.tree.get::<ScrollView>(root).is_some());
        let layout = screen.tree.layout(root).unwrap();
        assert!(layout.rect.height <= 480.0);
        assert!(layout.content_size.height >= layout.rect.height);
        let save = screen.tree.layout(screen.save).unwrap().rect;
        assert!(save.height >= noa_gpui_text::TextStyle::new(21.0).line_height);
    }

    #[test]
    fn a_changed_choice_says_it_is_unsaved_until_it_matches_the_file() {
        let mut screen = SettingsScreen::from_settings(Settings::default(), None);
        let notice = |screen: &SettingsScreen| {
            screen
                .tree
                .get::<Label>(screen.notice)
                .unwrap()
                .text()
                .to_owned()
        };
        assert_eq!(notice(&screen), "");
        screen.choose(screen.font, 3);
        assert!(notice(&screen).contains("未保存"), "{}", notice(&screen));
        screen.choose(screen.font, 0);
        assert_eq!(notice(&screen), "");
    }

    #[test]
    fn a_failure_is_named_by_a_tag_beside_its_reason() {
        let screen =
            SettingsScreen::from_settings(Settings::default(), Some("壊れています".to_owned()));
        assert!(!screen.tree.is_hidden(screen.problem));
        let tag = screen.tree.get::<Tag>(screen.problem).unwrap();
        assert_eq!(tag.text(), "読み込めません");
        let why = screen.tree.get::<Label>(screen.notice).unwrap();
        assert_eq!(why.text(), "壊れています");
        let fine = SettingsScreen::from_settings(Settings::default(), None);
        assert!(fine.tree.is_hidden(fine.problem));
    }

    #[test]
    fn the_chosen_scale_is_previewed_inside_the_smallest_window() {
        let mut screen = SettingsScreen::from_settings(Settings::default(), None);
        screen.choose(screen.font, 3);
        let mut text = TextStore::new(Default::default());
        let width = 520.0;
        screen.prepare(Size::new(width, 480.0), &mut text);
        let title = screen.texts[0].0;
        let line = noa_gpui_text::TextStyle::new(Text::Screen.points() * 1.5).line_height;
        assert!(screen.tree.layout(title).unwrap().rect.height >= line);
        let controls = [screen.mode, screen.font, screen.density, screen.save];
        let texts = screen.texts.iter().map(|(id, _)| *id);
        for id in texts.chain(controls) {
            let rect = screen.tree.window_rect(id).unwrap();
            assert!(rect.x + rect.width <= width + 0.5, "{rect:?}");
        }
        assert_eq!(
            screen.tree.accessible_label(screen.save),
            Some("表示設定を保存")
        );
    }

    #[test]
    fn the_failure_tag_follows_the_previewed_scale() {
        let mut screen =
            SettingsScreen::from_settings(Settings::default(), Some("壊れています".to_owned()));
        let mut text = TextStore::new(Default::default());
        let size = Size::new(520.0, 480.0);
        let mut height = |screen: &mut SettingsScreen| {
            screen.prepare(size, &mut text);
            screen.tree.layout(screen.problem).unwrap().rect.height
        };
        let standard = height(&mut screen);
        // 150% chosen, not saved yet, then saving fails: the tag names the
        // failure at the scale the rest of the window previews.
        screen.choose(screen.font, 3);
        screen.problem("保存できません", "書き込めません".to_owned());
        let large = height(&mut screen);
        assert!(large >= standard * 1.5 - 0.5, "{standard} -> {large}");
        screen.choose(screen.font, 0);
        screen.problem("保存できません", "書き込めません".to_owned());
        assert_eq!(height(&mut screen), standard, "measured again at 100%");
    }

    #[test]
    fn return_does_not_save_the_draft() {
        use noa_gpui_core::Widget;
        let screen = SettingsScreen::from_settings(Settings::default(), None);
        let save = screen.tree.get::<Button>(screen.save).unwrap();
        assert_eq!(save.key_equivalent(), None);
    }

    #[test]
    fn prepare_settles_when_nothing_changes() {
        let large = Settings {
            font_scale: 1.5,
            ..Settings::default()
        };
        let cases = [
            ("default", Settings::default(), None, None),
            ("large", large, None, None),
            ("unsaved", Settings::default(), None, Some(3)),
            (
                "unreadable",
                Settings::default(),
                Some("読み込めません".to_owned()),
                None,
            ),
        ];
        for (case, settings, error, font) in cases {
            for size in [Size::new(520.0, 480.0), Size::new(720.0, 640.0)] {
                let mut screen = SettingsScreen::from_settings(settings.clone(), error.clone());
                if let Some(choice) = font {
                    screen.choose(screen.font, choice);
                }
                let mut text = TextStore::new(Default::default());
                let mut changed = 0;
                while screen.prepare(size, &mut text) {
                    changed += 1;
                    assert!(changed < 5, "{case} {size:?} never settles");
                }
                assert!(!screen.tree.wants_animation_frame(), "{case} {size:?}");
                assert!(!screen.prepare(size, &mut text), "{case} {size:?}");
            }
        }
    }
}
