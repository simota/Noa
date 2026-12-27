//! Resolve a complete view before changing the tree. A missing pointer or
//! incompatible update leaves the last good view visible instead of partly
//! rebuilding a screen with a mixture of old and new data.

use std::collections::BTreeSet;

use noa_gpui_core::style::{AlignItems, FlexWrap, Size as LayoutSize, auto, length};
use noa_gpui_core::styling::{Length, StylePatch};
use noa_gpui_core::widgets::{Container, Label, TextArea, TextField, Tone};
use noa_gpui_core::{Appearance, Paint, PaintCx, Role, Style, Theme, UiTree, Widget, WidgetId};
use noa_gpui_scene::{Border, Color, Rect};
use serde_json::{Value, json};

use crate::appearance::{font, space};
use crate::chrome::emphasis::{self, Emphasis};
use crate::chrome::tag::Tag;
use crate::chrome::text;
use crate::images::{self, Picture};
use crate::style;

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub id: String,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    /// Keep controls in the tree so hiding an input does not discard its
    /// draft, selection or composition. The subtree takes no layout space.
    Hidden(Box<Node>),
    Column {
        gap: f32,
        children: Vec<Node>,
    },
    Row {
        gap: f32,
        min_item_width: Option<f32>,
        align: String,
        children: Vec<Node>,
    },
    Section {
        title: String,
        gap: f32,
        children: Vec<Node>,
    },
    Card {
        title: Option<String>,
        subtitle: Option<String>,
        gap: f32,
        padding: f32,
        tone: String,
        children: Vec<Node>,
    },
    Divider,
    Text {
        text: String,
        tone: String,
        variant: String,
    },
    Metric {
        label: String,
        value: String,
        description: Option<String>,
        tone: String,
    },
    Badge {
        text: String,
        tone: String,
    },
    Progress {
        label: Option<String>,
        fraction: f64,
        tone: String,
    },
    Table {
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
        empty_text: String,
    },
    List {
        items: Vec<String>,
        empty_text: String,
    },
    Button {
        id: String,
        label: String,
        action: Action,
        variant: String,
        disabled: bool,
    },
    /// A button whose payload also carries the text of `inputs`
    /// (payload property, text-input node id).
    FormButton {
        id: String,
        label: String,
        action: Action,
        inputs: Vec<(String, String)>,
        clear: bool,
        variant: String,
        disabled: bool,
    },
    TextInput {
        id: String,
        label: Option<String>,
        placeholder: String,
        multiline: bool,
        max_length: Option<usize>,
        submit: Option<String>,
    },
    Image {
        asset: String,
        alt: String,
        width: f32,
        height: f32,
        shape: Shape,
        /// Filled in by `Images::attach`; `None` draws the alt text.
        picture: Option<Picture>,
    },
}

/// The text inputs of a rendered view and the buttons that send them, keyed
/// by view node id so that typed text survives a rebuild of the tree.
#[derive(Debug, Default)]
pub struct Inputs {
    pub fields: Vec<InputField>,
    pub buttons: Vec<FormButton>,
    /// Stable manifest node identities for all keyboard-focusable controls.
    pub focus_nodes: Vec<(String, WidgetId)>,
    pub tones: Vec<(WidgetId, String)>,
    pub card_tones: Vec<(WidgetId, String)>,
    /// Producer-disabled buttons remain disabled when connection state or
    /// event receipts are refreshed by the host.
    pub disabled_buttons: Vec<WidgetId>,
}

#[derive(Debug, Clone)]
pub struct InputField {
    pub id: String,
    pub widget: WidgetId,
    pub multiline: bool,
    pub max_length: Option<usize>,
    pub submit: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FormButton {
    pub id: String,
    pub widget: WidgetId,
    pub inputs: Vec<(String, String)>,
    pub clear: bool,
}

pub enum ComposingInput {
    Field(TextField),
    Area(TextArea),
}

impl InputField {
    pub fn text(&self, tree: &UiTree) -> String {
        if self.multiline {
            tree.get::<TextArea>(self.widget)
                .map(|area| area.text().to_owned())
        } else {
            tree.get::<TextField>(self.widget)
                .map(|field| field.text().to_owned())
        }
        .unwrap_or_default()
    }

    /// Whether an input method composition (for example a Japanese
    /// conversion) is in progress; keys then belong to the IME.
    pub fn composing(&self, tree: &UiTree) -> bool {
        if self.multiline {
            tree.get::<TextArea>(self.widget)
                .is_some_and(|area| !area.composition().is_empty())
        } else {
            tree.get::<TextField>(self.widget)
                .is_some_and(|field| !field.composition().is_empty())
        }
    }

    pub fn take_composing(&self, tree: &mut UiTree) -> Option<ComposingInput> {
        if !self.composing(tree) {
            return None;
        }
        if self.multiline {
            tree.update::<TextArea, _>(self.widget, |area, _| {
                ComposingInput::Area(std::mem::replace(area, TextArea::new("")))
            })
        } else {
            tree.update::<TextField, _>(self.widget, |field, _| {
                ComposingInput::Field(std::mem::replace(field, TextField::new("", 0.0)))
            })
        }
    }

    pub fn put_composing(&self, tree: &mut UiTree, input: ComposingInput) {
        match input {
            ComposingInput::Area(kept) => {
                tree.update::<TextArea, _>(self.widget, |area, cx| {
                    *area = kept;
                    cx.request_layout();
                });
            }
            ComposingInput::Field(kept) => {
                tree.update::<TextField, _>(self.widget, |field, cx| {
                    *field = kept;
                    cx.request_layout();
                });
            }
        }
    }

    pub fn set_text(&self, tree: &mut UiTree, text: String) {
        if self.multiline {
            tree.update::<TextArea, _>(self.widget, |area, cx| area.set_text(cx, text));
        } else {
            tree.update::<TextField, _>(self.widget, |field, cx| field.set_text(cx, text));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Shape {
    Square,
    Circle,
}

fn image(view: &Value, data: &Value) -> Result<Node, String> {
    let (width, height) = image_box(view)?;
    Ok(Node::Image {
        asset: bound(view, "src", data)?
            .as_str()
            .ok_or("image src must resolve to an asset id")?
            .to_owned(),
        alt: display(&bound(view, "alt", data)?)?,
        width,
        height,
        shape: match view.get("shape").and_then(Value::as_str) {
            Some("circle") => Shape::Circle,
            _ => Shape::Square,
        },
        picture: None,
    })
}

/// The logical box of an image node: `width`/`height`, else `size` (md).
fn image_box(view: &Value) -> Result<(f32, f32), String> {
    if let (Some(width), Some(height)) = (view.get("width"), view.get("height")) {
        let side = |value: &Value| {
            value
                .as_u64()
                .filter(|n| (1..=noa_widget::manifest::MAX_IMAGE_BOX).contains(n))
                .map(|n| n as f32)
                .ok_or("image width and height must be integers 1..=1024")
        };
        return Ok((side(width)?, side(height)?));
    }
    let size = view.get("size").and_then(Value::as_str).unwrap_or("md");
    noa_widget::manifest::IMAGE_SIZES
        .iter()
        .find(|(name, _)| *name == size)
        .map(|(_, side)| (*side as f32, *side as f32))
        .ok_or_else(|| format!("unsupported image size {size:?}"))
}

fn field<'a>(view: &'a Value, key: &str) -> Result<&'a Value, String> {
    view.get(key)
        .ok_or_else(|| format!("view field {key:?} is missing"))
}

fn string(view: &Value, key: &str) -> Result<String, String> {
    field(view, key)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("view field {key:?} must be a string"))
}

fn bound(view: &Value, key: &str, data: &Value) -> Result<Value, String> {
    noa_widget::resolve(field(view, key)?, data).map_err(|error| error.to_string())
}

fn display(value: &Value) -> Result<String, String> {
    match value {
        Value::String(value) => Ok(value.clone()),
        Value::Bool(_) | Value::Number(_) => Ok(value.to_string()),
        Value::Null => Ok("—".into()),
        _ => Err("display bindings must resolve to a string, number, boolean, or null".into()),
    }
}

fn children(view: &Value, data: &Value) -> Result<Vec<Node>, String> {
    field(view, "children")?
        .as_array()
        .ok_or("children must be an array")?
        .iter()
        .map(|child| resolve(child, data))
        .collect()
}

fn gap(view: &Value) -> f32 {
    spacing(view, "gap")
}

fn spacing(view: &Value, key: &str) -> f32 {
    match view.get(key).and_then(Value::as_str).unwrap_or("md") {
        "none" => 0.0,
        "xs" => 4.0,
        "sm" => 8.0,
        "lg" => 24.0,
        _ => 16.0,
    }
}

fn optional_text(view: &Value, key: &str, data: &Value) -> Result<Option<String>, String> {
    view.get(key)
        .map(|_| {
            bound(view, key, data)?
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{key} must resolve to a string"))
        })
        .transpose()
}

fn boolean(view: &Value, key: &str, data: &Value, default: bool) -> Result<bool, String> {
    match view.get(key) {
        Some(_) => bound(view, key, data)?
            .as_bool()
            .ok_or_else(|| format!("{key} must resolve to a boolean")),
        None => Ok(default),
    }
}

fn resolved_tone(view: &Value, data: &Value) -> Result<String, String> {
    let tone = optional_text(view, "tone", data)?.unwrap_or_else(|| "default".into());
    if !matches!(
        tone.as_str(),
        "default" | "muted" | "success" | "warning" | "error"
    ) {
        return Err(format!("unsupported tone {tone:?}"));
    }
    Ok(tone)
}

fn variant(view: &Value, default: &str) -> String {
    view.get("variant")
        .and_then(Value::as_str)
        .unwrap_or(default)
        .into()
}

fn rows(view: &Value, key: &str, data: &Value) -> Result<Vec<Value>, String> {
    bound(view, key, data)?
        .as_array()
        .cloned()
        .ok_or_else(|| format!("{key} must resolve to an array"))
}

fn row_value<'a>(row: &'a Value, pointer: &str) -> Result<&'a Value, String> {
    row.pointer(pointer)
        .ok_or_else(|| format!("row pointer {pointer:?} does not exist"))
}

fn unique_keys(rows: &[Value], pointer: &str) -> Result<(), String> {
    let mut keys = BTreeSet::new();
    for row in rows {
        let value = row_value(row, pointer)?;
        if !value.is_string() && !value.is_number() {
            return Err("row keys must be strings or numbers".into());
        }
        if !keys.insert(value.to_string()) {
            return Err(format!("duplicate row key at {pointer:?}"));
        }
    }
    Ok(())
}

pub fn resolve(view: &Value, data: &Value) -> Result<Node, String> {
    let visible = boolean(view, "visible", data, true)?;
    let node = resolve_component(view, data)?;
    Ok(if visible {
        node
    } else {
        Node::Hidden(Box::new(node))
    })
}

fn resolve_component(view: &Value, data: &Value) -> Result<Node, String> {
    match field(view, "type")?
        .as_str()
        .ok_or("view type must be a string")?
    {
        "column" => Ok(Node::Column {
            gap: gap(view),
            children: children(view, data)?,
        }),
        "row" => Ok(Node::Row {
            gap: gap(view),
            min_item_width: view
                .get("minItemWidth")
                .and_then(Value::as_u64)
                .map(|n| n as f32),
            align: view
                .get("align")
                .and_then(Value::as_str)
                .unwrap_or("center")
                .into(),
            children: children(view, data)?,
        }),
        "section" => Ok(Node::Section {
            title: display(&bound(view, "title", data)?)?,
            gap: gap(view),
            children: children(view, data)?,
        }),
        "card" => Ok(Node::Card {
            title: optional_text(view, "title", data)?,
            subtitle: optional_text(view, "subtitle", data)?,
            gap: gap(view),
            padding: spacing(view, "padding"),
            tone: resolved_tone(view, data)?,
            children: children(view, data)?,
        }),
        "divider" => Ok(Node::Divider),
        "text" => Ok(Node::Text {
            text: display(&bound(view, "text", data)?)?,
            tone: resolved_tone(view, data)?,
            variant: variant(view, "body"),
        }),
        "metric" => Ok(Node::Metric {
            label: display(&bound(view, "label", data)?)?,
            value: display(&bound(view, "value", data)?)?,
            description: optional_text(view, "description", data)?,
            tone: resolved_tone(view, data)?,
        }),
        "badge" => Ok(Node::Badge {
            text: display(&bound(view, "text", data)?)?,
            tone: resolved_tone(view, data)?,
        }),
        "progress" => {
            let value = bound(view, "value", data)?
                .as_f64()
                .ok_or("progress value must be numeric")?;
            let maximum = match view.get("max") {
                Some(maximum) => noa_widget::resolve(maximum, data)
                    .map_err(|error| error.to_string())?
                    .as_f64()
                    .ok_or("progress max must be numeric")?,
                None => 1.0,
            };
            if maximum <= 0.0 || !maximum.is_finite() || !value.is_finite() {
                return Err("progress needs a finite value and a positive finite maximum".into());
            }
            let label = view
                .get("label")
                .map(|_| bound(view, "label", data).and_then(|value| display(&value)))
                .transpose()?;
            Ok(Node::Progress {
                label,
                fraction: (value / maximum).clamp(0.0, 1.0),
                tone: resolved_tone(view, data)?,
            })
        }
        "table" => {
            let rows = rows(view, "rows", data)?;
            unique_keys(&rows, &string(view, "rowKey")?)?;
            let columns = field(view, "columns")?
                .as_array()
                .ok_or("columns must be an array")?;
            let titles = columns
                .iter()
                .map(|column| string(column, "title"))
                .collect::<Result<Vec<_>, _>>()?;
            let pointers = columns
                .iter()
                .map(|column| string(column, "pointer"))
                .collect::<Result<Vec<_>, _>>()?;
            let rows = rows
                .iter()
                .map(|row| {
                    pointers
                        .iter()
                        .map(|pointer| display(row_value(row, pointer)?))
                        .collect()
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Node::Table {
                columns: titles,
                rows,
                empty_text: optional_text(view, "emptyText", data)?
                    .unwrap_or_else(|| "項目はありません".into()),
            })
        }
        "list" => {
            let rows = rows(view, "items", data)?;
            unique_keys(&rows, &string(view, "itemKey")?)?;
            let pointer = string(view, "textPointer")?;
            Ok(Node::List {
                items: rows
                    .iter()
                    .map(|row| display(row_value(row, &pointer)?))
                    .collect::<Result<_, _>>()?,
                empty_text: optional_text(view, "emptyText", data)?
                    .unwrap_or_else(|| "項目はありません".into()),
            })
        }
        "button" if view.get("inputs").is_some() => form_button(view, data),
        "text-input" => text_input(view, data),
        "button" => Ok(Node::Button {
            id: string(view, "id")?,
            label: display(&bound(view, "label", data)?)?,
            variant: variant(view, "secondary"),
            disabled: boolean(view, "disabled", data, false)?,
            action: Action {
                id: string(view, "action")?,
                payload: match view.get("payload") {
                    Some(payload) => {
                        noa_widget::resolve(payload, data).map_err(|error| error.to_string())?
                    }
                    None => json!({}),
                },
            },
        }),
        "image" => image(view, data),
        other => Err(format!("unsupported component {other:?}")),
    }
}

fn form_button(view: &Value, data: &Value) -> Result<Node, String> {
    let inputs = field(view, "inputs")?
        .as_object()
        .ok_or("button inputs must be an object")?
        .iter()
        .map(|(property, input)| {
            input
                .as_str()
                .map(|input| (property.clone(), input.to_owned()))
                .ok_or_else(|| format!("button input {property:?} must name a node"))
        })
        .collect::<Result<_, _>>()?;
    Ok(Node::FormButton {
        id: string(view, "id")?,
        label: display(&bound(view, "label", data)?)?,
        action: Action {
            id: string(view, "action")?,
            payload: match view.get("payload") {
                Some(payload) => {
                    noa_widget::resolve(payload, data).map_err(|error| error.to_string())?
                }
                None => json!({}),
            },
        },
        inputs,
        clear: view
            .get("clearInputs")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        variant: variant(view, "secondary"),
        disabled: boolean(view, "disabled", data, false)?,
    })
}

fn text_input(view: &Value, data: &Value) -> Result<Node, String> {
    Ok(Node::TextInput {
        id: string(view, "id")?,
        label: view
            .get("label")
            .map(|_| bound(view, "label", data).and_then(|value| display(&value)))
            .transpose()?,
        placeholder: view
            .get("placeholder")
            .map(|_| string(view, "placeholder"))
            .transpose()?
            .unwrap_or_default(),
        multiline: view
            .get("multiline")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        max_length: view
            .get("maxLength")
            .and_then(Value::as_u64)
            .map(|n| n as usize),
        submit: view
            .get("submit")
            .map(|_| string(view, "submit"))
            .transpose()?,
    })
}

fn tone(name: &str) -> Tone {
    match name {
        "success" => Tone::Success,
        "warning" => Tone::Warning,
        "error" => Tone::Critical,
        _ => Tone::Neutral,
    }
}

fn text_color(tone: &str, appearance: Appearance) -> Paint {
    match (tone, appearance) {
        ("success", Appearance::Light) => Color::hex(0x146c2e).into(),
        ("warning", Appearance::Light) => Color::hex(0x9c4a00).into(),
        ("error", Appearance::Light) => Color::hex(0xb42318).into(),
        ("muted", _) => Role::Muted.into(),
        ("success", _) => Color::hex(0x30d158).into(),
        ("warning", _) => Color::hex(0xffb840).into(),
        ("error", _) => Color::hex(0xff453a).into(),
        _ => Role::Text.into(),
    }
}

pub fn refresh_tones(tree: &mut UiTree, inputs: &Inputs) {
    for (id, tone) in &inputs.tones {
        let color = text_color(tone, tree.theme().appearance);
        tree.update::<Label, _>(*id, |label, cx| label.set_color(cx, color));
    }
    for (id, tone) in &inputs.card_tones {
        let (fill, border) = card_colors(tone, tree.theme());
        tree.update::<Container, _>(*id, |card, cx| {
            card.set_background(cx, Some(fill));
            card.set_border(cx, Some((1.0, border)));
        });
    }
}

fn card_colors(tone: &str, theme: &Theme) -> (Paint, Paint) {
    match tone {
        "default" => (Role::Surface.into(), Role::Separator.into()),
        "muted" => (Role::SurfaceAlt.into(), Role::Separator.into()),
        _ => {
            let ink = theme.resolve(text_color(tone, theme.appearance));
            (
                noa_gpui_core::theme::mix(theme.surface, ink, 0.07).into(),
                noa_gpui_core::theme::mix(theme.separator, ink, 0.45).into(),
            )
        }
    }
}

fn insert_button(
    tree: &mut UiTree,
    parent: WidgetId,
    label: &str,
    variant: &str,
    disabled: bool,
    inputs: &mut Inputs,
) -> WidgetId {
    // A visual priority must not register a global Return shortcut:
    // text-input.submit remains the sole implicit form activation.
    let button = tree.insert(
        Some(parent),
        emphasis::button(
            label,
            match variant {
                "primary" => Emphasis::Primary,
                "quiet" => Emphasis::Quiet,
                _ => Emphasis::Normal,
            },
        ),
    );
    if disabled {
        inputs.disabled_buttons.push(button);
        tree.set_enabled(button, false);
    }
    button
}

pub fn insert(
    tree: &mut UiTree,
    parent: WidgetId,
    node: &Node,
    actions: &mut Vec<(WidgetId, Action)>,
    inputs: &mut Inputs,
) {
    match node {
        Node::Hidden(child) => {
            let container = tree.insert(
                Some(parent),
                Container::new(style::wide(style::column(0.0))),
            );
            insert(tree, container, child, actions, inputs);
            tree.set_hidden(container, true);
        }
        Node::Column { gap, children } | Node::Row { gap, children, .. } => {
            let row = matches!(node, Node::Row { .. });
            let (min_item_width, align) = match node {
                Node::Row {
                    min_item_width,
                    align,
                    ..
                } => (*min_item_width, align.as_str()),
                _ => (None, "center"),
            };
            let container = tree.insert(
                Some(parent),
                Container::new(style::wide(if row {
                    Style {
                        flex_wrap: FlexWrap::Wrap,
                        align_items: match align {
                            "start" => AlignItems::START,
                            "end" => AlignItems::END,
                            "stretch" => AlignItems::STRETCH,
                            _ => AlignItems::CENTER,
                        },
                        ..style::row(*gap)
                    }
                } else {
                    style::column(*gap)
                })),
            );
            for child in children {
                if row && !matches!(child, Node::Hidden(_)) {
                    // A readable minimum basis makes a narrow row wrap into
                    // full-width slots. Inputs then size to the slot, never
                    // to a hard-coded 360 px field width.
                    let basis = min_item_width.unwrap_or(match child {
                        Node::TextInput { .. } | Node::Section { .. } | Node::Card { .. } => 260.0,
                        Node::Button { .. } | Node::FormButton { .. } => 160.0,
                        _ => 180.0,
                    });
                    let slot = tree.insert(
                        Some(container),
                        Container::new(Style {
                            flex_basis: length(basis),
                            ..style::grow()
                        }),
                    );
                    insert(tree, slot, child, actions, inputs);
                } else {
                    insert(tree, container, child, actions, inputs);
                }
            }
        }
        Node::Card {
            title,
            subtitle,
            gap,
            padding,
            tone,
            children,
        } => {
            let (fill, border) = card_colors(tone, tree.theme());
            let container = tree.insert(
                Some(parent),
                Container::new(Style {
                    align_items: AlignItems::START,
                    ..style::wide(style::column(*gap))
                })
                .background(fill)
                .border(1.0, border)
                .radius(12.0)
                .padding(space(*padding)),
            );
            inputs.card_tones.push((container, tone.clone()));
            if title.is_some() || subtitle.is_some() {
                let header = tree.insert(
                    Some(container),
                    Container::new(style::wide(style::column(4.0))),
                );
                if let Some(title) = title {
                    tree.insert(
                        Some(header),
                        Label::new(title)
                            .font_size(font(16.0))
                            .weight(text::STRONG)
                            .max_lines(8),
                    );
                }
                if let Some(subtitle) = subtitle {
                    tree.insert(
                        Some(header),
                        Label::new(subtitle)
                            .font_size(font(12.0))
                            .color(Role::Muted)
                            .max_lines(12),
                    );
                }
            }
            for child in children {
                insert(tree, container, child, actions, inputs);
            }
        }
        Node::Divider => {
            tree.insert(
                Some(parent),
                Container::new(Style {
                    size: LayoutSize {
                        width: noa_gpui_core::style::percent(1.0),
                        height: length(1.0),
                    },
                    flex_shrink: 0.0,
                    ..Default::default()
                })
                .background(Role::Separator),
            );
        }
        Node::Section {
            title,
            gap,
            children,
        } => {
            let container = tree.insert(
                Some(parent),
                Container::new(style::wide(style::column(*gap)))
                    .background(Role::Surface)
                    .border(1.0, Role::Separator)
                    .radius(8.0)
                    .padding(space(16.0)),
            );
            tree.insert(
                Some(container),
                Label::new(title).font_size(font(15.0)).weight(text::STRONG),
            );
            for child in children {
                insert(tree, container, child, actions, inputs);
            }
        }
        Node::Text {
            text,
            tone,
            variant,
        } => {
            let color = text_color(tone, tree.theme().appearance);
            let (size, weight) = match variant.as_str() {
                "caption" => (12.0, 400),
                "title" => (24.0, 700),
                "heading" => (18.0, 600),
                _ => (14.0, 400),
            };
            let id = tree.insert(
                Some(parent),
                Label::new(text)
                    .font_size(font(size))
                    .weight(weight)
                    .max_lines(24)
                    .color(color),
            );
            inputs.tones.push((id, tone.clone()));
        }
        Node::Metric {
            label,
            value,
            description,
            tone,
        } => {
            let container = tree.insert(
                Some(parent),
                Container::new(style::wide(style::column(6.0)))
                    .background(Role::Surface)
                    .border(1.0, Role::Separator)
                    .radius(8.0)
                    .padding(space(16.0)),
            );
            tree.insert(
                Some(container),
                Label::new(label).font_size(font(12.0)).color(Role::Muted),
            );
            let color = text_color(tone, tree.theme().appearance);
            let value = tree.insert(
                Some(container),
                Label::new(value)
                    .font_size(font(30.0))
                    .weight(text::STRONG)
                    .color(color),
            );
            inputs.tones.push((value, tone.clone()));
            if let Some(description) = description {
                tree.insert(
                    Some(container),
                    Label::new(description)
                        .font_size(font(12.0))
                        .color(Role::Muted)
                        .max_lines(8),
                );
            }
        }
        Node::Badge { text, tone: name } => {
            tree.insert(Some(parent), Tag::new(text).tone(tone(name)));
        }
        Node::Progress {
            label,
            fraction,
            tone,
        } => {
            let container = tree.insert(
                Some(parent),
                Container::new(style::wide(style::column(6.0))),
            );
            if let Some(label) = label {
                tree.insert(Some(container), Label::new(label).font_size(font(12.0)));
            }
            tree.insert(
                Some(container),
                Progress {
                    fraction: *fraction,
                    tone: tone.clone(),
                },
            );
            tree.insert(
                Some(container),
                Label::new(format!("{:.0}%", fraction * 100.0))
                    .font_size(font(11.0))
                    .color(Role::Muted),
            );
        }
        Node::Table {
            columns,
            rows,
            empty_text,
        } => {
            let table = tree.insert(
                Some(parent),
                Container::new(style::wide(style::column(0.0)))
                    .border(1.0, Role::Separator)
                    .radius(6.0),
            );
            table_row(tree, table, columns, true);
            if rows.is_empty() {
                let empty = tree.insert(
                    Some(table),
                    Container::new(style::wide(style::column(0.0))).padding(space(12.0)),
                );
                tree.insert(
                    Some(empty),
                    Label::new(empty_text)
                        .font_size(font(13.0))
                        .max_lines(8)
                        .color(Role::Muted),
                );
            }
            for cells in rows {
                table_row(tree, table, cells, false);
            }
        }
        Node::List { items, empty_text } => {
            let list = tree.insert(
                Some(parent),
                Container::new(style::wide(style::column(8.0))),
            );
            if items.is_empty() {
                tree.insert(
                    Some(list),
                    Label::new(empty_text).color(Role::Muted).max_lines(8),
                );
            }
            for item in items {
                tree.insert(
                    Some(list),
                    Label::new(format!("• {item}"))
                        .font_size(font(14.0))
                        .max_lines(8),
                );
            }
        }
        Node::Button {
            id,
            label,
            action,
            variant,
            disabled,
        } => {
            let button = insert_button(tree, parent, label, variant, *disabled, inputs);
            actions.push((button, action.clone()));
            inputs.focus_nodes.push((id.clone(), button));
        }
        Node::FormButton {
            id,
            label,
            action,
            inputs: fields,
            clear,
            variant,
            disabled,
        } => {
            let button = insert_button(tree, parent, label, variant, *disabled, inputs);
            actions.push((button, action.clone()));
            inputs.focus_nodes.push((id.clone(), button));
            inputs.buttons.push(FormButton {
                id: id.clone(),
                widget: button,
                inputs: fields.clone(),
                clear: *clear,
            });
        }
        Node::TextInput {
            id,
            label,
            placeholder,
            multiline,
            max_length,
            submit,
        } => {
            let container = tree.insert(
                Some(parent),
                Container::new(style::wide(style::column(6.0))),
            );
            if let Some(label) = label {
                tree.insert(
                    Some(container),
                    Label::new(label).font_size(font(12.0)).color(Role::Muted),
                );
            }
            let widget = if *multiline {
                tree.insert(Some(container), TextArea::new(placeholder).min_lines(4))
            } else {
                tree.insert(Some(container), TextField::new(placeholder, 0.0))
            };
            let mut sizing = StylePatch::default();
            sizing.width = Some(Length::Percent(1.0));
            sizing.min_width = Some(Length::Px(0.0));
            sizing.max_width = Some(Length::Percent(1.0));
            tree.set_inline_style(widget, sizing);
            tree.set_accessible_label(widget, label.as_deref().unwrap_or(placeholder));
            inputs.focus_nodes.push((id.clone(), widget));
            inputs.fields.push(InputField {
                id: id.clone(),
                widget,
                multiline: *multiline,
                max_length: *max_length,
                submit: submit.clone(),
            });
        }
        Node::Image {
            alt,
            width,
            height,
            shape,
            picture,
            ..
        } => {
            images::insert(
                tree,
                parent,
                alt,
                (*width, *height),
                *shape,
                picture.as_ref(),
            );
        }
    }
}

fn table_row(tree: &mut UiTree, parent: WidgetId, cells: &[String], header: bool) {
    let row = tree.insert(
        Some(parent),
        Container::new(style::wide(style::row(12.0)))
            .padding(space(10.0))
            .background(if header {
                Role::SurfaceAlt
            } else {
                Role::Surface
            }),
    );
    for value in cells {
        let cell = tree.insert(Some(row), Container::new(style::grow()));
        tree.insert(
            Some(cell),
            Label::new(value)
                .font_size(font(13.0))
                .weight(if header { 700 } else { 400 })
                .max_lines(8),
        );
    }
}

struct Progress {
    fraction: f64,
    tone: String,
}

impl Widget for Progress {
    fn style(&self) -> Style {
        Style {
            size: LayoutSize {
                width: auto(),
                height: length(10.0),
            },
            ..style::wide(Style::default())
        }
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let rect = cx.bounds();
        let track = cx.color(Role::SurfaceAlt);
        cx.rounded_rect(rect, 5.0, track, Border::default());
        let width = rect.width * self.fraction as f32;
        if width > 0.0 {
            let color = if self.tone == "default" {
                cx.color(Role::Accent)
            } else {
                cx.color(text_color(&self.tone, cx.theme().appearance))
            };
            cx.rounded_rect(
                Rect::new(rect.x, rect.y, width, rect.height),
                5.0_f32.min(width / 2.0),
                color,
                Border::default(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_bindings_are_values_and_never_evaluated() {
        let view = json!({"type":"text","id":"text","text":{"source":"data","pointer":"/text"}});
        let literal = "$(touch /tmp/unwanted) <script>bad()</script>";
        assert_eq!(
            resolve(&view, &json!({"text":literal})).unwrap(),
            Node::Text {
                text: literal.into(),
                tone: "default".into(),
                variant: "body".into(),
            }
        );
        assert!(resolve(&view, &json!({})).is_err());
    }

    #[test]
    fn table_pointers_and_keys_are_checked_before_rendering() {
        let view = json!({"type":"table","id":"table","rows":{"source":"data","pointer":"/rows"},"rowKey":"/id","columns":[{"title":"Name","pointer":"/name"}]});
        let data = json!({"rows":[{"id":"a","name":"first"},{"id":"b","name":"second"}]});
        assert_eq!(
            resolve(&view, &data).unwrap(),
            Node::Table {
                columns: vec!["Name".into()],
                rows: vec![vec!["first".into()], vec!["second".into()]],
                empty_text: "項目はありません".into(),
            }
        );
        assert!(
            resolve(
                &view,
                &json!({"rows":[{"id":"a","name":"first"},{"id":"a","name":"again"}]})
            )
            .is_err()
        );
        assert!(resolve(&view, &json!({"rows":[{"id":"a"}]})).is_err());
    }

    #[test]
    fn action_payload_is_resolved_without_mutating_data() {
        let data = json!({"request":{"test":"one"}});
        let view = json!({"type":"button","id":"button","label":"Retry","action":"retry","payload":{"source":"data","pointer":"/request"}});
        assert_eq!(
            resolve(&view, &data).unwrap(),
            Node::Button {
                id: "button".into(),
                label: "Retry".into(),
                action: Action {
                    id: "retry".into(),
                    payload: json!({"test":"one"})
                },
                variant: "secondary".into(),
                disabled: false,
            }
        );
        assert_eq!(data, json!({"request":{"test":"one"}}));
    }
}
