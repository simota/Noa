//! Word boundaries for double-click selection (`selection-word-chars`).

use std::sync::Arc;

/// Noa's built-in boundary set: Ghostty's boundary punctuation.
/// Whitespace and empty cells end a word whatever the set holds.
const DEFAULT_BOUNDARIES: &[char] = &[
    '\'', '"', '`', '│', '|', ':', ',', '(', ')', '[', ']', '{', '}', '<', '>',
];

/// The characters that end a word when one is selected by a double click
/// (and looked up by Quick Look). Cheap to clone: terminals share one set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordBoundaries(Arc<[char]>);

impl Default for WordBoundaries {
    fn default() -> Self {
        Self(Arc::from(DEFAULT_BOUNDARIES))
    }
}

impl WordBoundaries {
    /// A set of exactly `chars` (duplicates dropped). Whitespace always
    /// ends a word as well, so it need not be listed.
    pub fn new(chars: impl IntoIterator<Item = char>) -> Self {
        let mut set: Vec<char> = Vec::new();
        for c in chars {
            if !set.contains(&c) {
                set.push(c);
            }
        }
        Self(Arc::from(set))
    }

    pub fn contains(&self, c: char) -> bool {
        self.0.contains(&c)
    }

    /// The characters in the set, in the order given.
    pub fn chars(&self) -> &[char] {
        &self.0
    }
}
