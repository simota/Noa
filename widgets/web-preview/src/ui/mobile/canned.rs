use std::sync::Arc;

use web_preview::frame::Rgba;
use web_preview::mobile::prompt::{Note, Place};
use web_preview::mobile::{Device, Element, Found, Handle, Platform, Power};
use web_preview::model::CssRect;

use super::super::Demo;
use super::Still;

pub(super) const SIZE: (f64, f64) = (402.0, 874.0);

type Row = (&'static str, &'static str, &'static str, [f64; 4], [u8; 3]);

const ROWS: [Row; 5] = [
    (
        "Application",
        "Shop",
        "",
        [0.0, 0.0, 402.0, 874.0],
        [242, 242, 247],
    ),
    (
        "Image",
        "商品の写真",
        "photo",
        [16.0, 120.0, 370.0, 260.0],
        [148, 180, 214],
    ),
    (
        "StaticText",
        "¥1,980",
        "price",
        [16.0, 400.0, 160.0, 34.0],
        [60, 60, 67],
    ),
    (
        "Button",
        "カートに入れる",
        "add-to-cart",
        [16.0, 470.0, 370.0, 52.0],
        [0, 122, 255],
    ),
    (
        "Button",
        "あとで見る",
        "save-for-later",
        [16.0, 540.0, 370.0, 52.0],
        [209, 209, 214],
    ),
];

pub(super) const BOOT_FAILURE: &str = "simctl が失敗しました（exit status: 149）: Unable to boot device because there is not enough space";

pub(super) fn still() -> Still {
    Still {
        image: Arc::new(picture()),
        size: SIZE,
        elements: elements(),
        trouble: None,
    }
}

pub(super) fn found(demo: Demo) -> Found {
    if demo == Demo::Missing {
        return Found {
            missing: vec![
                "Xcode が見つかりません".into(),
                "Android SDK の platform-tools と emulator が見つかりません（ANDROID_HOME で場所を指定できます）".into(),
            ],
            ..Found::default()
        };
    }
    Found {
        devices: vec![Device {
            id: "00000000-0000-0000-0000-000000000000".into(),
            name: "iPhone 17 Pro".into(),
            os: "iOS 26.5".into(),
            platform: Platform::Ios,
            power: match demo {
                Demo::Failed => Power::Off,
                _ => Power::On,
            },
            handle: Handle::Simulator {
                data: "/nowhere".into(),
            },
        }],
        ..Found::default()
    }
}

pub(super) fn elements() -> Vec<Element> {
    let element = |(role, label, id, [x, y, width, height], _): Row| Element {
        role: role.into(),
        label: Some(label.into()),
        value: None,
        id: Some(id.to_owned()).filter(|id| !id.is_empty()),
        rect: CssRect {
            x,
            y,
            width,
            height,
        },
        enabled: true,
        depth: usize::from(role != "Application"),
    };
    ROWS.map(element).into()
}

pub(super) fn picture() -> Rgba {
    let (width, height) = (SIZE.0 as u32, SIZE.1 as u32);
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let holds = |[left, top, wide, high]: [f64; 4]| {
                (left..left + wide).contains(&f64::from(x))
                    && (top..top + high).contains(&f64::from(y))
            };
            let on_top = ROWS.iter().rev().find(|(_, _, _, rect, _)| holds(*rect));
            let [red, green, blue] = on_top.map_or([255; 3], |(.., color)| *color);
            pixels.extend([red, green, blue, 255]);
        }
    }
    Rgba {
        width,
        height,
        pixels,
    }
}

pub(super) fn note() -> Note {
    Note {
        id: 0,
        place: Place::Element(elements().swap_remove(3)),
        comment: "ボタンの角を丸くして、文字を太くしてください".into(),
    }
}
