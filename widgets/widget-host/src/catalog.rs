//! The palette entry is an offline catalogue. Managed instances are opened
//! by `Noa +ctl widget open`; this screen never acquires a control token.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use noa_gpui_core::widgets::{Button, ButtonClicked, Container, Label, ScrollView, Tone};
use noa_gpui_core::{Appearance, Event, Key, Message, Role, Style, Theme, UiTree, WidgetId};
use noa_gpui_platform::Screen;
use noa_gpui_scene::Size;
use noa_gpui_text::TextStore;

use crate::appearance::{font, space};
use crate::chrome::alert::{self, Alert};
use crate::chrome::header::{self, Header};
use crate::chrome::look::{self, Look};
use crate::chrome::status::{self, Presence, StatusBar};
use crate::chrome::text::{self, Text};
use crate::style;

pub struct Catalog {
    tree: UiTree,
    repo: PathBuf,
    list: WidgetId,
    entries: Vec<(WidgetId, String)>,
    reload: WidgetId,
    header: Header,
    bar: StatusBar,
    alert: Alert,
}

/// The catalogue only reads definitions and fixtures.
fn viewing() -> Presence {
    crate::chrome::readonly::read_only("定義とフィクスチャを読むだけです。")
}

impl Catalog {
    pub fn open(repo: &Path) -> Result<Self, String> {
        let context =
            noa_widget::discovery::repo_context(repo).map_err(|error| error.to_string())?;
        let mut tree = UiTree::new();
        crate::appearance::install(&mut tree, Theme::for_appearance(Appearance::Dark));
        let root = tree.insert(
            None,
            Container::new(Style {
                size: style::full(),
                ..style::column(0.0)
            })
            .background(Role::Background),
        );
        let header = header::header(&mut tree, root, "Repository Widgets");
        header::set_context(
            &mut tree,
            &header,
            &context.worktree_root.display().to_string(),
        );
        let about = style::sub_band(&mut tree, root);
        let line = style::start_row(&mut tree, about);
        tree.insert(
            Some(line),
            Text::Body
                .label("共有定義とフィクスチャをプレビューできます。ライブ表示は担当エージェントから開きます。")
                .max_lines(3),
        );
        let reload = tree.insert(Some(line), Button::new("再読み込み · ⌘R / Ctrl+R"));
        let (alert, _) = alert::alert(&mut tree, root);
        let scroll = tree.insert(Some(root), ScrollView::new(style::fill()));
        let list = tree.insert(
            Some(scroll),
            Container::new(style::wide(style::column(12.0))).padding(space(20.0)),
        );
        let (bar, _) = status::status_bar(&mut tree, root, (160.0, 420.0));
        status::show_status(&mut tree, &bar, Some(&viewing()), "");
        let mut catalog = Self {
            tree,
            repo: context.worktree_root,
            list,
            entries: Vec::new(),
            reload,
            header,
            bar,
            alert,
        };
        catalog.populate();
        Ok(catalog)
    }

    fn notice(&mut self, message: impl Into<String>) {
        alert::show_alert(&mut self.tree, &self.alert, None);
        status::show_status(&mut self.tree, &self.bar, Some(&viewing()), &message.into());
    }

    /// A failure the person has to act on, in full in the alert band.
    fn problem(&mut self, word: &'static str, message: impl Into<String>) {
        let message = message.into();
        let look = Look::new(Tone::Critical, word);
        alert::show_alert(&mut self.tree, &self.alert, Some((look, &message)));
    }

    fn populate(&mut self) {
        let found = match noa_widget::discovery::discover_with_diagnostics(&self.repo) {
            Ok(found) => found,
            Err(error) => {
                self.tree.insert(
                    Some(self.list),
                    Text::Heading.label("ウィジェット一覧を読み込めません"),
                );
                self.tree.insert(
                    Some(self.list),
                    Label::new(error.to_string())
                        .font_size(font(13.0))
                        .max_lines(8),
                );
                self.problem(
                    "読み込めません",
                    "定義を確認して再読み込みしてください。安全に読めないフォルダーは開きません。",
                );
                return;
            }
        };
        for diagnostic in &found.diagnostics {
            let card = self.tree.insert(
                Some(self.list),
                Container::new(style::wide(style::column(8.0)))
                    .padding(space(16.0))
                    .background(Role::Surface)
                    .border(1.0, Role::Separator)
                    .radius(8.0),
            );
            let title = style::start_row(&mut self.tree, card);
            look::state_mark(&mut self.tree, title, Look::new(Tone::Critical, "要修正"));
            self.tree.insert(
                Some(title),
                Label::new("定義を読み込めません")
                    .font_size(font(15.0))
                    .weight(text::STRONG),
            );
            self.tree.insert(
                Some(card),
                Label::new(diagnostic.path.display().to_string())
                    .font_size(font(12.0))
                    .max_lines(4),
            );
            self.tree.insert(
                Some(card),
                Label::new(&diagnostic.message)
                    .font_size(font(12.0))
                    .max_lines(8),
            );
        }
        for definition in found.definitions {
            let manifest = definition.manifest;
            let card = self.tree.insert(
                Some(self.list),
                Container::new(style::wide(style::column(8.0)))
                    .padding(space(16.0))
                    .background(Role::Surface)
                    .border(1.0, Role::Separator)
                    .radius(8.0),
            );
            let title = style::start_row(&mut self.tree, card);
            self.tree.insert(
                Some(title),
                Label::new(&manifest.title)
                    .font_size(font(17.0))
                    .weight(text::STRONG)
                    .max_lines(3),
            );
            self.tree.insert(
                Some(title),
                Label::new(format!("{} · v{}", manifest.id, manifest.version))
                    .font_size(font(12.0))
                    .color(Role::Muted),
            );
            self.tree.insert(
                Some(card),
                Label::new(&manifest.description)
                    .font_size(font(13.0))
                    .max_lines(5),
            );
            let actions = style::start_row(&mut self.tree, card);
            let button = self
                .tree
                .insert(Some(actions), Button::new("プレビューとフィクスチャ"));
            self.entries.push((button, manifest.id));
        }
        if self.entries.is_empty() && found.diagnostics.is_empty() {
            self.tree.insert(
                Some(self.list),
                Text::Heading.label("ウィジェットがありません"),
            );
            self.tree.insert(
                Some(self.list),
                Label::new(".noa-widgets/<id>/widget.json に定義を追加してください。")
                    .font_size(font(14.0))
                    .max_lines(3),
            );
        }
        self.notice(format!(
            "{} 件の有効な定義 · {} 件の要修正",
            self.entries.len(),
            found.diagnostics.len()
        ));
    }

    fn refresh(&mut self, text: &mut TextStore) {
        for child in self.tree.children(self.list).to_vec() {
            self.tree.remove(child, text);
        }
        self.entries.clear();
        self.populate();
        self.tree.set_focus(Some(self.reload));
    }

    fn preview(&mut self, id: &str) {
        // Validate immediately so the catalogue can explain edits since its
        // last scan. The child repeats this descriptor-relative load.
        if let Err(error) = noa_widget::discovery::load(&self.repo, id) {
            self.problem(
                "表示できません",
                format!("{error}。定義を確認して再読み込みしてください。"),
            );
            return;
        }
        let result = std::env::current_exe().and_then(|program| {
            // Only this running Noa helper is launched, with argument arrays.
            // A fresh renderer Setup uploads all verified assets, including
            // images added after a catalogue reload; no repository code runs.
            Command::new(program)
                .arg(format!("--repo={}", self.repo.display()))
                .arg(format!("--preview-id={id}"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
        });
        match result {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                self.notice(
                    "プレビューを起動しています。フィクスチャはプレビュー内で切り替えられます。",
                );
            }
            Err(error) => self.problem("開けません", format!("プレビューを開けません: {error}")),
        }
    }
}

impl Screen for Catalog {
    fn prepare(&mut self, viewport: Size, text: &mut TextStore) -> bool {
        let drawn = self.tree.prepare(viewport, text).is_some();
        if header::fit(&mut self.tree, &self.header) {
            self.tree.prepare(viewport, text);
            return true;
        }
        drawn
    }

    fn set_system_appearance(&mut self, appearance: Appearance) {
        crate::appearance::system(&mut self.tree, appearance);
    }

    fn tree(&self) -> &UiTree {
        &self.tree
    }
    fn tree_mut(&mut self) -> &mut UiTree {
        &mut self.tree
    }

    fn handle(&mut self, message: Message, text: &mut TextStore) {
        if message.downcast_ref::<ButtonClicked>().is_none() {
            return;
        }
        if message.source == self.reload {
            self.refresh(text);
        } else if let Some((_, id)) = self
            .entries
            .iter()
            .find(|(button, _)| *button == message.source)
        {
            self.preview(&id.clone());
        }
    }

    fn dispatch(&mut self, event: Event, text: &mut TextStore) {
        if matches!(&event, Event::KeyDown { key: Key::Char('r'), modifiers }
            if modifiers.command || modifiers.ctrl)
        {
            self.refresh(text);
            return;
        }
        self.tree.dispatch(event, text);
        for message in self.tree.take_messages() {
            self.handle(message, text);
        }
        self.after_input();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_gpui_core::widgets::Tag;

    #[test]
    fn reload_recovers_a_repaired_definition_and_keeps_valid_entries_visible() {
        let repo = tempfile::tempdir().unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(repo.path())
                .status()
                .unwrap()
                .success()
        );
        let package = repo.path().join(".noa-widgets/test-summary");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("widget.json"),
            include_bytes!("../../../.noa-widgets/test-summary/widget.json"),
        )
        .unwrap();
        let broken = repo.path().join(".noa-widgets/agent-request");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join("widget.json"), b"bad json").unwrap();
        let mut catalog = Catalog::open(repo.path()).unwrap();
        assert_eq!(catalog.entries.len(), 1);
        assert!(
            catalog
                .tree
                .get::<Label>(catalog.bar.notice)
                .unwrap()
                .text()
                .contains("1 件の要修正")
        );
        std::fs::write(
            broken.join("widget.json"),
            include_bytes!("../../../.noa-widgets/agent-request/widget.json"),
        )
        .unwrap();
        let mut text = TextStore::new(Default::default());
        catalog.refresh(&mut text);
        assert_eq!(catalog.entries.len(), 2);
        assert_eq!(catalog.tree.focused(), Some(catalog.reload));
        assert!(
            catalog
                .tree
                .get::<Label>(catalog.bar.notice)
                .unwrap()
                .text()
                .contains("0 件の要修正")
        );
    }

    #[test]
    fn a_definition_that_needs_fixing_comes_first_with_a_tag() {
        let repo = tempfile::tempdir().unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(repo.path())
                .status()
                .unwrap()
                .success()
        );
        let package = repo.path().join(".noa-widgets/test-summary");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("widget.json"),
            include_bytes!("../../../.noa-widgets/test-summary/widget.json"),
        )
        .unwrap();
        let broken = repo.path().join(".noa-widgets/agent-request");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join("widget.json"), b"bad json").unwrap();
        let catalog = Catalog::open(repo.path()).unwrap();
        fn tags(tree: &UiTree, id: WidgetId, out: &mut Vec<String>) {
            if let Some(tag) = tree.get::<Tag>(id) {
                out.push(tag.text().to_owned());
            }
            for child in tree.children(id) {
                tags(tree, *child, out);
            }
        }
        let cards = catalog.tree.children(catalog.list).to_vec();
        let mut first = Vec::new();
        tags(&catalog.tree, cards[0], &mut first);
        assert_eq!(first, ["要修正"]);
        let mut second = Vec::new();
        tags(&catalog.tree, cards[1], &mut second);
        assert!(second.is_empty(), "{second:?}");
    }

    #[test]
    fn prepare_settles_when_nothing_changes() {
        let broken = tempfile::tempdir().unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(broken.path())
                .status()
                .unwrap()
                .success()
        );
        let package = broken.path().join(".noa-widgets/test-summary");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("widget.json"),
            include_bytes!("../../../.noa-widgets/test-summary/widget.json"),
        )
        .unwrap();
        let bad = broken.path().join(".noa-widgets/agent-request");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("widget.json"), b"bad json").unwrap();
        let shared = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let sizes = [
            Size::new(1280.0, 860.0),
            Size::new(960.0, 720.0),
            Size::new(720.0, 640.0),
        ];
        for (case, repo) in [
            ("shared", shared.as_path()),
            ("needs fixing", broken.path()),
        ] {
            for size in sizes {
                let mut catalog = Catalog::open(repo).unwrap();
                let mut text = TextStore::new(Default::default());
                let mut changed = 0;
                while catalog.prepare(size, &mut text) {
                    changed += 1;
                    assert!(changed < 5, "{case} {size:?} never settles");
                }
                assert!(!catalog.tree.wants_animation_frame(), "{case} {size:?}");
                assert!(!catalog.prepare(size, &mut text), "{case} {size:?}");
            }
        }
    }
}
