//! The brief/reply contract (D7). Ember writes `runs/<id>/brief.json`,
//! pastes one line naming it, and the agent answers in
//! `runs/<id>/reply.json`. Results never come from the screen.

use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::backend::CompletionRequest;
use crate::model::MAX_CONTEXT_BYTES;

pub const BRIEF_FILE: &str = "brief.json";
pub const REPLY_FILE: &str = "reply.json";
pub const REPLY_SCHEMA: u32 = 1;
/// What is read of a reply file. The text itself is bounded by
/// [`MAX_CONTEXT_BYTES`]; JSON escapes may make the file larger than that.
pub const MAX_REPLY_FILE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    schema: u32,
    /// The turn's nonce from the brief: a reply left by an earlier turn, or
    /// written by another agent, never matches.
    nonce: String,
    text: String,
    /// Kept in the wire format for delegation (D5), which is not built:
    /// until it is, only `null` is accepted.
    #[serde(default)]
    delegate: Option<serde::de::IgnoredAny>,
}

/// A validated reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
}

/// A fresh per-turn nonce: 128 random bits as hex.
pub fn nonce() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes))
        .map_err(|e| format!("乱数を取得できません: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Parses and validates a reply file's bytes for the turn whose nonce is
/// `nonce`. A partial, oversized, unknown-field, stale or foreign reply is
/// an error, never a success.
pub fn parse(bytes: &[u8], nonce: &str) -> Result<Reply, String> {
    if bytes.len() > MAX_REPLY_FILE_BYTES {
        return Err("返答ファイルが容量上限を超えています".into());
    }
    let wire: Wire = serde_json::from_slice(bytes)
        .map_err(|_| "返答ファイルの形式が不正です（JSON の契約に合いません）".to_string())?;
    if wire.schema != REPLY_SCHEMA {
        return Err(format!(
            "返答ファイルの schema {} には対応していません",
            wire.schema
        ));
    }
    if wire.nonce != nonce {
        return Err("返答ファイルがこの依頼のものではありません（識別子が一致しません）".into());
    }
    if wire.text.trim().is_empty() {
        return Err("返答の本文が空です".into());
    }
    if wire.text.len() > MAX_CONTEXT_BYTES {
        return Err("返答の本文が容量上限（512 KiB）を超えています".into());
    }
    if wire.delegate.is_some() {
        return Err("変更の委任はまだ受け付けていません（delegate は null にしてください）".into());
    }
    Ok(Reply { text: wire.text })
}

/// The brief for one turn: the context Ember built (`context::build`), the
/// tier's instructions, the turn's nonce and where the reply goes.
pub fn brief(request: &CompletionRequest, reply: &Path, nonce: &str) -> Result<Vec<u8>, String> {
    let context: Value = serde_json::from_str(&request.input)
        .map_err(|_| "依頼の文脈を JSON として読めません".to_string())?;
    let project_root = match &request.scope {
        crate::model::Scope::Project { root } => Some(root.as_str()),
        crate::model::Scope::Global => None,
    };
    let format = json!({
        "schema": 1,
        "nonce": nonce,
        "text": "<your complete answer in Markdown>",
        "delegate": null,
    })
    .to_string();
    let value = json!({
        "schema": 1,
        "run_id": request.run_id,
        "project_root": project_root,
        "project_rules": "When project_root is set, read the project's files by their absolute paths under it (your working directory may be elsewhere). Never change anything there.",
        "kind": request.kind,
        "tier": request.plan.tier,
        "instructions": request.instructions,
        "reply": {
            "path": reply.to_string_lossy(),
            "nonce": nonce,
            "format": format,
            "rules": "Write exactly one JSON object with only these keys to the path, as UTF-8, once your answer is complete. nonce is copied exactly from this brief. delegate is always null: Ember does not start changes from a conversation. If the user asks for a change, say what should change instead. Write it in one step (write a temporary file and rename it, or write it at once). Do not print the answer only in the terminal: Ember reads the file, never the screen.",
        },
        "context": context,
    });
    let bytes = serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?;
    // A brief is a file, so the pasted line stays short; it is still bounded
    // like the context it carries.
    if bytes.len() > MAX_CONTEXT_BYTES + 64 * 1024 {
        return Err("依頼の文脈が容量上限を超えます。資料や履歴を整理してください".into());
    }
    Ok(bytes)
}

/// The one line pasted into the pane: read the brief, write the reply. It
/// holds no control character, so it never needs bracketed paste to stay
/// one line.
pub fn prompt_line(brief: &Path, reply: &Path) -> String {
    format!(
        "Ember からの依頼です。依頼ファイル {} を読み、その指示に従って返答を JSON で {} に書いてください。",
        brief.display(),
        reply.display()
    )
    .chars()
    .map(|c| if c.is_control() { ' ' } else { c })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const N: &str = "0123456789abcdef0123456789abcdef";

    fn reply(body: &str) -> Vec<u8> {
        body.replace("NONCE", N).into_bytes()
    }

    #[test]
    fn a_complete_reply_for_this_turn_is_accepted() {
        let got = parse(
            &reply(r##"{"schema":1,"nonce":"NONCE","text":"# Answer"}"##),
            N,
        )
        .unwrap();
        assert_eq!(got.text, "# Answer");
        assert!(
            parse(
                &reply(r#"{"schema":1,"nonce":"NONCE","text":"ok","delegate":null}"#),
                N
            )
            .is_ok()
        );
    }

    /// Review #1: a reply without this turn's nonce (stale, or another
    /// agent's) is rejected.
    #[test]
    fn a_reply_from_another_turn_is_rejected() {
        assert!(parse(br#"{"schema":1,"text":"no nonce"}"#, N).is_err());
        let other =
            reply(r#"{"schema":1,"nonce":"ffffffffffffffffffffffffffffffff","text":"other"}"#);
        assert!(parse(&other, N).unwrap_err().contains("識別子"));
        let a = nonce().unwrap();
        let b = nonce().unwrap();
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }

    #[test]
    fn partial_unknown_oversized_and_wrong_replies_fail() {
        assert!(parse(&reply(r#"{"schema":1,"nonce":"NONCE","text":"par"#), N).is_err());
        assert!(
            parse(
                &reply(r#"{"schema":1,"nonce":"NONCE","text":"a","extra":1}"#),
                N
            )
            .is_err()
        );
        assert!(parse(&reply(r#"{"schema":2,"nonce":"NONCE","text":"a"}"#), N).is_err());
        assert!(parse(&reply(r#"{"schema":1,"nonce":"NONCE","text":"  "}"#), N).is_err());
        let big = format!(
            "{{\"schema\":1,\"nonce\":\"{N}\",\"text\":\"{}\"}}",
            "x".repeat(MAX_CONTEXT_BYTES + 1)
        );
        assert!(parse(big.as_bytes(), N).is_err());
        assert!(parse(&vec![b' '; MAX_REPLY_FILE_BYTES + 1], N).is_err());
    }

    /// Review #17: delegation is not built, so a reply may not ask for it.
    #[test]
    fn a_delegation_is_refused_until_change_runs_exist() {
        let delegate = reply(
            r#"{"schema":1,"nonce":"NONCE","text":"a","delegate":{"objective":"Change it"}}"#,
        );
        assert!(parse(&delegate, N).unwrap_err().contains("delegate"));
    }

    #[test]
    fn the_brief_promises_no_change_and_carries_the_nonce() {
        let request = CompletionRequest {
            run_id: "run-1".into(),
            kind: crate::model::RunKind::Conversation,
            scope: crate::model::Scope::Global,
            generation: 0,
            plan: super::super::plan::Plan::resolve(
                crate::model::AgentKind::Claude,
                crate::model::RunKind::Conversation,
            ),
            instructions: "Be Ember.".into(),
            input: "{}".into(),
        };
        let brief: Value =
            serde_json::from_slice(&brief(&request, Path::new("/w/reply.json"), N).unwrap())
                .unwrap();
        assert_eq!(brief["reply"]["nonce"], N);
        let text = brief.to_string();
        assert!(!text.contains("will start the change"), "{text}");
        assert!(text.contains("delegate is always null"));
    }

    #[test]
    fn the_prompt_is_one_line_naming_both_files() {
        let line = prompt_line(
            Path::new("/a b/runs/run-1/brief.json"),
            Path::new("/a b/runs/run-1/reply.json\n"),
        );
        assert!(!line.chars().any(char::is_control));
        assert!(line.contains("/a b/runs/run-1/brief.json"));
        assert!(line.contains("/a b/runs/run-1/reply.json"));
    }
}
