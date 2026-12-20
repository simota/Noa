//! Instructions recorded by `Noa +ctl`, kept separate from the one-line
//! task shown in the list. A journal may only have a prefix, or predate
//! the distinction between a task and raw keys: neither is safe to reuse
//! as a complete instruction.

/// The `+ctl` journal's maximum whole task (`ctl/journal.rs::FULL_TEXT_BYTES`).
pub const MAX_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completeness {
    Complete,
    Truncated,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instruction {
    /// The recorded body, with its line breaks intact, without the exact
    /// internal timeline header. This is not a claim about later sends
    /// made directly from a terminal or from the dashboard.
    pub text: String,
    pub recorded_at: Option<u64>,
    pub completeness: Completeness,
}

/// Fields from one journal `send`. Keeping decoding outside this module
/// makes completeness independent of the JSON reader and UI.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SentRecord<'a> {
    pub text: Option<&'a str>,
    pub full: Option<&'a str>,
    pub bytes: Option<u64>,
    pub raw: Option<bool>,
    pub answer: Option<bool>,
    pub recorded_at: Option<u64>,
}

impl Instruction {
    /// None means this event does not replace the preceding instruction:
    /// an answer, raw keys, a bare Enter or no textual record. A newer
    /// incomplete task does replace it, so reuse never resends an older
    /// task merely because the new one was too large for the journal.
    pub(crate) fn from_record(record: SentRecord<'_>) -> Option<Self> {
        if record.raw == Some(true) || record.answer == Some(true) {
            return None;
        }
        let source = record.full.or(record.text)?;
        if source.is_empty()
            && record.text.is_none_or(str::is_empty)
            && record.bytes.is_none_or(|bytes| bytes == 0)
        {
            return None;
        }
        let mut completeness = if source.len() > MAX_BYTES
            || record
                .bytes
                .is_some_and(|bytes| bytes > source.len() as u64)
        {
            Completeness::Truncated
        } else if record.raw == Some(false)
            && record.answer == Some(false)
            && record.bytes == Some(source.len() as u64)
            && record
                .full
                .is_none_or(|full| record.text.is_some_and(|prefix| full.starts_with(prefix)))
        {
            Completeness::Complete
        } else {
            Completeness::Unknown
        };
        let bounded = prefix(source, MAX_BYTES);
        let body = strip_timeline_header(bounded);
        // A damaged record with a nonempty prefix and an empty `full`
        // must not silently become an empty, reusable task.
        if body.is_empty() && record.text.is_some_and(|text| !text.is_empty()) {
            completeness = Completeness::Unknown;
        }
        Some(Self {
            text: body.to_owned(),
            recorded_at: record.recorded_at,
            completeness,
        })
    }

    /// Only a known whole textual instruction can populate a send draft.
    /// Control sequences are kept for read/copy fidelity, but never put
    /// into an agent's input as an instruction. Ordinary line endings and
    /// indentation are retained.
    pub fn can_reuse(&self) -> bool {
        self.completeness == Completeness::Complete
            && self.text.len() <= MAX_BYTES
            && !self.text.trim().is_empty()
            && self
                .text
                .chars()
                .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
    }

    /// The list remains a short task summary; the drawer keeps the body.
    pub fn summary(&self) -> String {
        self.text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect()
    }
}

fn prefix(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The exact generated `ctl/run_attr.rs::header_line` contract. Checking
/// both ids and the entire line leaves user-authored lookalikes intact;
/// removing a real header prevents reuse from publishing to the old run.
fn strip_timeline_header(text: &str) -> &str {
    let Some((line, body)) = text.split_once("\n\n") else {
        return text;
    };
    let Some(fields) = line.strip_prefix("[noa-timeline board=") else {
        return text;
    };
    let Some((board, tail)) = fields.split_once(" run=") else {
        return text;
    };
    let Some((run, _)) = tail.split_once(']') else {
        return text;
    };
    // `noa_ipc::timeline::valid_id`: <prefix> followed by 16 lowercase hex
    // digits. No path, uppercase hex or additional field is accepted.
    let valid = |prefix: &str, id: &str| {
        id.strip_prefix(prefix).is_some_and(|hex| {
            hex.len() == 16
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
    };
    if !valid("bd-", board) || !valid("rn-", run) {
        return text;
    }
    let start = format!(
        "[noa-timeline board={board} run={run}] When done, publish a summary: \
         \"$NOA_BIN\" +ctl timeline post"
    );
    let current = format!(
        "{start} --board {board} --run {run} --from-result <report file> --title <title> \
         --summary <summary> --outcome <succeeded|partial|failed>"
    );
    let until_0_9_41 = format!("{start} --run {run} --file <summary.json>");
    if line == current || line == until_0_9_41 {
        body
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(text: &str) -> SentRecord<'_> {
        SentRecord {
            text: Some(text),
            bytes: Some(text.len() as u64),
            raw: Some(false),
            answer: Some(false),
            recorded_at: Some(42),
            ..SentRecord::default()
        }
    }

    fn header() -> String {
        "[noa-timeline board=bd-0123456789abcdef run=rn-0123456789abcdef] When done, \
         publish a summary: \"$NOA_BIN\" +ctl timeline post --board bd-0123456789abcdef \
         --run rn-0123456789abcdef --from-result <report file> --title <title> \
         --summary <summary> --outcome <succeeded|partial|failed>"
            .to_owned()
    }

    #[test]
    fn the_header_of_noa_0_9_41_is_stripped_too() {
        let header = "[noa-timeline board=bd-0123456789abcdef run=rn-0123456789abcdef] When \
            done, publish a summary: \"$NOA_BIN\" +ctl timeline post --run \
            rn-0123456789abcdef --file <summary.json>";
        assert_eq!(
            strip_timeline_header(&format!("{header}\n\ndo it")),
            "do it"
        );
    }

    #[test]
    fn a_whole_instruction_keeps_line_breaks_indentation_and_timestamp() {
        let text = "\n仕様を確認する\n\n```rust\n\tfn main() {}\n```\r\n";
        let instruction = Instruction::from_record(record(text)).unwrap();
        assert_eq!(instruction.text, text);
        assert_eq!(instruction.recorded_at, Some(42));
        assert_eq!(instruction.completeness, Completeness::Complete);
        assert!(instruction.can_reuse());
        assert_eq!(instruction.summary(), "仕様を確認する");
    }

    #[test]
    fn a_long_whole_instruction_uses_full_and_counts_utf8_bytes() {
        let full = "あ".repeat(300);
        let prefix = "あ".repeat(200);
        let mut sent = record(&prefix);
        sent.full = Some(&full);
        sent.bytes = Some(full.len() as u64);
        let instruction = Instruction::from_record(sent).unwrap();
        assert_eq!(instruction.text, full);
        assert!(instruction.can_reuse());
        sent.bytes = Some(300);
        assert_eq!(
            Instruction::from_record(sent).unwrap().completeness,
            Completeness::Unknown
        );
    }

    #[test]
    fn a_prefix_is_not_a_whole_instruction() {
        let mut sent = record("first line");
        sent.bytes = Some(300);
        let instruction = Instruction::from_record(sent).unwrap();
        assert_eq!(instruction.completeness, Completeness::Truncated);
        assert!(!instruction.can_reuse());
    }

    #[test]
    fn old_records_without_raw_or_answer_are_read_only_even_when_short() {
        let mut sent = record("fix tests");
        sent.raw = None;
        let instruction = Instruction::from_record(sent).unwrap();
        assert_eq!(instruction.text, "fix tests");
        assert_eq!(instruction.completeness, Completeness::Unknown);
        assert!(!instruction.can_reuse());
        sent.raw = Some(false);
        sent.answer = None;
        assert!(!Instruction::from_record(sent).unwrap().can_reuse());
    }

    #[test]
    fn missing_byte_counts_and_conflicting_full_text_are_not_reused() {
        let mut sent = record("fix");
        sent.bytes = None;
        assert!(!Instruction::from_record(sent).unwrap().can_reuse());
        sent.full = Some("other");
        sent.bytes = Some(5);
        assert_eq!(
            Instruction::from_record(sent).unwrap().completeness,
            Completeness::Unknown
        );
    }

    #[test]
    fn answers_raw_keys_and_bare_enter_do_not_replace_an_instruction() {
        let mut sent = record("yes");
        sent.answer = Some(true);
        assert!(Instruction::from_record(sent).is_none());
        sent.answer = Some(false);
        sent.raw = Some(true);
        assert!(Instruction::from_record(sent).is_none());
        assert!(Instruction::from_record(record("")).is_none());
        assert!(Instruction::from_record(SentRecord::default()).is_none());
    }

    #[test]
    fn a_newer_oversize_task_replaces_a_previous_reusable_one() {
        let mut latest = Instruction::from_record(record("previous"));
        let mut next = record("new task prefix");
        next.bytes = Some(MAX_BYTES as u64 + 1);
        if let Some(instruction) = Instruction::from_record(next) {
            latest = Some(instruction);
        }
        let latest = latest.unwrap();
        assert_eq!(latest.text, "new task prefix");
        assert!(!latest.can_reuse());
    }

    #[test]
    fn exact_limit_is_whole_and_one_byte_more_is_bounded() {
        let full = "x".repeat(MAX_BYTES);
        assert!(Instruction::from_record(record(&full)).unwrap().can_reuse());
        let over = full + "x";
        let instruction = Instruction::from_record(record(&over)).unwrap();
        assert_eq!(instruction.text.len(), MAX_BYTES);
        assert_eq!(instruction.completeness, Completeness::Truncated);
        assert!(!instruction.can_reuse());
    }

    #[test]
    fn a_bound_never_splits_a_utf8_character() {
        let source = "あ".repeat(MAX_BYTES / 3 + 1);
        let instruction = Instruction::from_record(record(&source)).unwrap();
        assert_eq!(instruction.text.len(), MAX_BYTES / 3 * 3);
        assert!(instruction.text.chars().all(|c| c == 'あ'));
        assert!(!instruction.can_reuse());
    }

    #[test]
    fn only_the_exact_valid_internal_timeline_header_is_removed() {
        let source = format!("{}\n\nTask\n- keep this", header());
        let instruction = Instruction::from_record(record(&source)).unwrap();
        assert_eq!(instruction.text, "Task\n- keep this");
        assert_eq!(instruction.summary(), "Task");
        assert!(instruction.can_reuse());
        for header in [
            header().replace("bd-0123456789abcdef", "bd-0123456789abcdeF"),
            header().replace("rn-0123456789abcdef", "rn-../../../../../../../../"),
            header().replace("When done", "When ready"),
            header() + " more text",
        ] {
            let source = format!("{header}\n\nTask");
            assert_eq!(strip_timeline_header(&source), source);
        }
    }

    #[test]
    fn a_cut_task_discards_its_complete_timeline_header_too() {
        let source = format!("{}\n\nTask prefix", header());
        let mut sent = record(&source);
        sent.bytes = Some(MAX_BYTES as u64 + 1);
        let instruction = Instruction::from_record(sent).unwrap();
        assert_eq!(instruction.text, "Task prefix");
        assert_eq!(instruction.completeness, Completeness::Truncated);
    }

    #[test]
    fn control_sequences_are_kept_but_cannot_be_reused() {
        let text = "task\x1b[201~injected";
        let instruction = Instruction::from_record(record(text)).unwrap();
        assert_eq!(instruction.text, text);
        assert!(!instruction.can_reuse());
        assert!(
            !Instruction::from_record(record("  \n\t"))
                .unwrap()
                .can_reuse()
        );
    }

    #[test]
    fn missing_timestamps_are_not_invented() {
        let mut sent = record("task");
        sent.recorded_at = None;
        assert_eq!(Instruction::from_record(sent).unwrap().recorded_at, None);
    }

    #[test]
    fn list_summaries_stay_bounded_without_cutting_the_original_body() {
        let body = "あ".repeat(1000);
        let instruction = Instruction::from_record(record(&body)).unwrap();
        assert_eq!(instruction.summary().chars().count(), 200);
        assert_eq!(instruction.text, body);
        assert!(instruction.can_reuse());
    }

    #[test]
    fn a_conflicting_empty_full_record_is_not_mistaken_for_bare_enter() {
        let mut sent = record("new instruction");
        sent.full = Some("");
        sent.bytes = Some(0);
        let instruction = Instruction::from_record(sent).unwrap();
        assert_eq!(instruction.completeness, Completeness::Unknown);
        assert!(!instruction.can_reuse());
    }
}
