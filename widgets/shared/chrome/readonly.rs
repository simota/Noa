use noa_gpui_core::widgets::Tone;

use super::status::Presence;

pub fn read_only(sentence: impl Into<String>) -> Presence {
    Presence::new("閲覧専用", Tone::Neutral, sentence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_screen_names_a_view_only_window_alike() {
        let stored = read_only("保存された記録を表示しています");
        assert_eq!((stored.word, stored.tone), ("閲覧専用", Tone::Neutral));
        assert_eq!(stored.sentence, "保存された記録を表示しています");
    }
}
