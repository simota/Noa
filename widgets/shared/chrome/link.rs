use noa_gpui_core::widgets::Tone;

use super::status::Presence;

pub fn connected(sentence: impl Into<String>) -> Presence {
    Presence::new("Noa 接続中", Tone::Neutral, sentence)
}

pub fn connecting(sentence: impl Into<String>) -> Presence {
    Presence::new("Noa に接続中…", Tone::Neutral, sentence)
}

pub fn disconnected(reason: impl Into<String>) -> Presence {
    Presence::new("Noa 未接続", Tone::Critical, reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_screen_names_the_link_to_noa_alike() {
        let words = [connected(""), connecting(""), disconnected("理由")].map(|p| (p.word, p.tone));
        assert_eq!(
            words,
            [
                ("Noa 接続中", Tone::Neutral),
                ("Noa に接続中…", Tone::Neutral),
                ("Noa 未接続", Tone::Critical),
            ]
        );
        assert_eq!(
            disconnected("token がありません").sentence,
            "token がありません"
        );
    }
}
