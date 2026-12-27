use crate::wire::{KeyPress, Mods};

const NAMED: [(&str, u32); 14] = [
    ("Enter", 13),
    ("Tab", 9),
    ("Escape", 27),
    ("Space", 32),
    ("Backspace", 8),
    ("Delete", 46),
    ("ArrowLeft", 37),
    ("ArrowUp", 38),
    ("ArrowRight", 39),
    ("ArrowDown", 40),
    ("PageUp", 33),
    ("PageDown", 34),
    ("End", 35),
    ("Home", 36),
];
const BEFORE_F1: u32 = 111;

fn modifier<'a>(mods: &'a mut Mods, name: &str) -> Option<&'a mut bool> {
    match name.to_ascii_lowercase().as_str() {
        "shift" => Some(&mut mods.shift),
        "control" | "ctrl" => Some(&mut mods.ctrl),
        "alt" | "option" => Some(&mut mods.alt),
        "meta" | "command" | "cmd" => Some(&mut mods.meta),
        _ => None,
    }
}

fn function_key(name: &str) -> Option<u32> {
    let number: u32 = name.strip_prefix(['F', 'f'])?.parse().ok()?;
    (1..=12).contains(&number).then_some(number)
}

fn editing_command(typed: char, mods: Mods) -> Option<&'static str> {
    let is_shortcut = (mods.meta || mods.ctrl) && !mods.alt;
    match (typed.to_ascii_lowercase(), mods.shift) {
        _ if !is_shortcut => None,
        ('a', false) => Some("selectAll"),
        ('z', false) => Some("undo"),
        ('z', true) => Some("redo"),
        _ => None,
    }
}

pub fn parse(text: &str) -> Option<KeyPress> {
    let mut mods = Mods::default();
    let mut parts: Vec<&str> = text.split('+').collect();
    let name = parts.pop()?;
    for part in parts {
        *modifier(&mut mods, part)? = true;
    }
    let types_text = !mods.ctrl && !mods.alt && !mods.meta;
    let mut letters = name.chars();
    if let (Some(typed), None) = (letters.next(), letters.next()) {
        if !typed.is_ascii_alphanumeric() || typed.is_ascii_digit() && mods.shift {
            return None;
        }
        let upper = typed.to_ascii_uppercase();
        let key = if mods.shift { upper } else { typed }.to_string();
        let kind = if typed.is_ascii_digit() {
            "Digit"
        } else {
            "Key"
        };
        return Some(KeyPress {
            text: types_text.then(|| key.clone()),
            key,
            code: format!("{kind}{upper}"),
            key_code: upper.into(),
            command: editing_command(typed, mods).map(Into::into),
            mods,
        });
    }
    let named = NAMED
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(name));
    let (code, key_code) = match named {
        Some(&(code, key_code)) => (code.to_owned(), key_code),
        None => {
            let number = function_key(name)?;
            (format!("F{number}"), BEFORE_F1 + number)
        }
    };
    let is_space = code == "Space";
    Some(KeyPress {
        key: if is_space { " ".into() } else { code.clone() },
        code,
        key_code,
        text: (is_space && types_text).then(|| " ".into()),
        command: None,
        mods,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_read_by_its_name_with_its_modifiers() {
        let escape = parse("Escape").unwrap();
        assert_eq!((escape.key.as_str(), escape.key_code), ("Escape", 27));
        assert_eq!(escape.mods, Mods::default());
        let back = parse("shift+tab").unwrap();
        assert_eq!((back.code.as_str(), back.mods.shift), ("Tab", true));
        let space = parse("Space").unwrap();
        assert_eq!(
            (space.key.as_str(), space.text.as_deref()),
            (" ", Some(" "))
        );
        assert_eq!(parse("F12").unwrap().key_code, 123);
    }

    #[test]
    fn a_letter_types_itself_unless_it_is_a_shortcut() {
        let typed = parse("Shift+k").unwrap();
        assert_eq!(
            (typed.key.as_str(), typed.text.as_deref()),
            ("K", Some("K"))
        );
        assert_eq!((typed.code.as_str(), typed.key_code), ("KeyK", 75));
        let shortcut = parse("Control+k").unwrap();
        assert_eq!((shortcut.text, shortcut.command), (None, None));
        let all = parse("Meta+a").unwrap();
        assert_eq!(all.command.as_deref(), Some("selectAll"));
    }

    #[test]
    fn what_is_no_key_is_refused() {
        for bad in [
            "",
            "+",
            "Hyper+a",
            "Enter+Shift",
            "F13",
            "あ",
            "Shift+1",
            "word",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }
}
