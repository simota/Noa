//! The brief/reply contract (D7). Ember writes `runs/<id>/brief.json`,
//! pastes one line naming it, and the agent answers in its reply file
//! (`work/<tier>/…/reply-<id>.json`). Results never come from the screen.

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
    /// A conversation's request that Ember start a change (D5). Only a T0
    /// reply may carry one; the service decides whether it starts.
    #[serde(default)]
    delegate: Option<Delegate>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Delegate {
    objective: String,
}

/// A validated reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    /// The change a conversation asked Ember to start (D5), unvalidated:
    /// the service checks the scope, the size and the pending changes.
    pub delegate: Option<String>,
}

/// What a brief tells the agent beyond the request itself.
#[derive(Clone, Copy, Debug, Default)]
pub struct BriefFor<'a> {
    /// A T0 turn in a project with a Git repository: the reply may ask
    /// Ember to start a change (D5).
    pub delegable: bool,
    /// A T2 turn's worktree and the directory in it the agent works in
    /// (D9, review 2 #9).
    pub target: Option<&'a crate::backend::ChangeTarget>,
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
/// an error, never a success. `delegate` is accepted only when
/// `may_delegate` (a T0 turn).
pub fn parse(bytes: &[u8], nonce: &str, may_delegate: bool) -> Result<Reply, String> {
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
    if wire.delegate.is_some() && !may_delegate {
        return Err("この依頼では変更を委任できません（delegate は null にしてください）".into());
    }
    Ok(Reply {
        text: wire.text,
        delegate: wire.delegate.map(|d| d.objective),
    })
}

/// The brief for one turn: the context Ember built (`context::build`), the
/// tier's instructions, the turn's nonce and where the reply goes.
pub fn brief(
    request: &CompletionRequest,
    reply: &Path,
    nonce: &str,
    extra: BriefFor<'_>,
) -> Result<Vec<u8>, String> {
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
        "delegate": if extra.delegable { json!("null | {\"objective\": \"<the change to make>\"}") } else { Value::Null },
    })
    .to_string();
    let delegate_rule = if extra.delegable {
        "delegate is null unless the user explicitly asked to change project files. Only then set it to {\"objective\": \"...\"}: a complete, self-contained description of the change (Ember starts it, without asking, as a separate change run in a new git worktree of this project; it never touches the user's checkout). Never delegate on your own initiative, for a question, or for a plan. When you delegate, say in text that Ember will start the change; Ember records separately whether it started."
    } else {
        "delegate is always null: Ember does not start changes from this request. If the user asks for a change, say what should change instead."
    };
    let project_rules = match extra.target {
        Some(target) => format!(
            "Your working directory is {}, inside {}, a git worktree Ember made for this change: a detached checkout of the project's HEAD. project_root is the user's own checkout of the same directory; your working directory is its counterpart in the worktree. Make the change only inside your working directory. Never change the user's own checkout at project_root, the rest of the worktree, or anything else, except writing the reply file. Do not commit, push, create or switch branches, or change git configuration: leave every change uncommitted in the worktree for the user to review.",
            target.cwd.display(),
            target.worktree.display()
        ),
        None => "When project_root is set, read the project's files by their absolute paths under it (your working directory may be elsewhere). Never change anything there.".into(),
    };
    let value = json!({
        "schema": 1,
        "run_id": request.run_id,
        "project_root": project_root,
        "worktree": extra.target.map(|t| t.worktree.to_string_lossy().into_owned()),
        "working_directory": extra.target.map(|t| t.cwd.to_string_lossy().into_owned()),
        "project_rules": project_rules,
        "kind": request.kind,
        "tier": request.plan.tier,
        "instructions": request.instructions,
        "reply": {
            "path": reply.to_string_lossy(),
            "nonce": nonce,
            "format": format,
            "rules": format!("Write exactly one JSON object with only these keys to the path, as UTF-8, once your work is complete. nonce is copied exactly from this brief. {delegate_rule} Write it in one step (write a temporary file and rename it, or write it at once). Do not print the answer only in the terminal: Ember reads the file, never the screen."),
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
            false,
        )
        .unwrap();
        assert_eq!(got.text, "# Answer");
        assert_eq!(got.delegate, None);
        assert!(
            parse(
                &reply(r#"{"schema":1,"nonce":"NONCE","text":"ok","delegate":null}"#),
                N,
                false
            )
            .is_ok()
        );
    }

    /// Review #1: a reply without this turn's nonce (stale, or another
    /// agent's) is rejected.
    #[test]
    fn a_reply_from_another_turn_is_rejected() {
        assert!(parse(br#"{"schema":1,"text":"no nonce"}"#, N, true).is_err());
        let other =
            reply(r#"{"schema":1,"nonce":"ffffffffffffffffffffffffffffffff","text":"other"}"#);
        assert!(parse(&other, N, true).unwrap_err().contains("識別子"));
        let a = nonce().unwrap();
        let b = nonce().unwrap();
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }

    #[test]
    fn partial_unknown_oversized_and_wrong_replies_fail() {
        assert!(
            parse(
                &reply(r#"{"schema":1,"nonce":"NONCE","text":"par"#),
                N,
                false
            )
            .is_err()
        );
        assert!(
            parse(
                &reply(r#"{"schema":1,"nonce":"NONCE","text":"a","extra":1}"#),
                N,
                false
            )
            .is_err()
        );
        assert!(
            parse(
                &reply(r#"{"schema":2,"nonce":"NONCE","text":"a"}"#),
                N,
                false
            )
            .is_err()
        );
        assert!(
            parse(
                &reply(r#"{"schema":1,"nonce":"NONCE","text":"  "}"#),
                N,
                false
            )
            .is_err()
        );
        let big = format!(
            "{{\"schema\":1,\"nonce\":\"{N}\",\"text\":\"{}\"}}",
            "x".repeat(MAX_CONTEXT_BYTES + 1)
        );
        assert!(parse(big.as_bytes(), N, false).is_err());
        assert!(parse(&vec![b' '; MAX_REPLY_FILE_BYTES + 1], N, false).is_err());
    }

    /// D5: only a conversation (T0) reply may delegate a change, and only
    /// in the documented shape.
    #[test]
    fn a_delegation_is_taken_only_from_a_conversation_turn() {
        let delegate = reply(
            r#"{"schema":1,"nonce":"NONCE","text":"a","delegate":{"objective":"Change it"}}"#,
        );
        assert!(parse(&delegate, N, false).unwrap_err().contains("delegate"));
        assert_eq!(
            parse(&delegate, N, true).unwrap().delegate.as_deref(),
            Some("Change it")
        );
        let odd = reply(
            r#"{"schema":1,"nonce":"NONCE","text":"a","delegate":{"objective":"x","branch":"main"}}"#,
        );
        assert!(parse(&odd, N, true).is_err());
    }

    #[test]
    fn the_brief_states_when_a_change_may_be_delegated() {
        let mut request = CompletionRequest {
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
            worktree: None,
        };
        let delegable = BriefFor {
            delegable: true,
            target: None,
        };
        let text =
            String::from_utf8(brief(&request, Path::new("/w/r.json"), N, delegable).unwrap())
                .unwrap();
        assert!(
            text.contains("explicitly asked to change project files"),
            "{text}"
        );
        let target = crate::backend::ChangeTarget {
            worktree: "/data/worktrees/0123456789abcdef/run-1".into(),
            cwd: "/data/worktrees/0123456789abcdef/run-1/packages/a".into(),
        };
        request.kind = crate::model::RunKind::Change;
        let text = String::from_utf8(
            brief(
                &request,
                Path::new("/w/r.json"),
                N,
                BriefFor {
                    delegable: false,
                    target: Some(&target),
                },
            )
            .unwrap(),
        )
        .unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["worktree"], "/data/worktrees/0123456789abcdef/run-1");
        // Review 2 #9: the brief names the scope's directory in the
        // worktree, and limits the change to it.
        assert_eq!(
            value["working_directory"],
            "/data/worktrees/0123456789abcdef/run-1/packages/a"
        );
        let rules = value["project_rules"].as_str().unwrap();
        assert!(
            rules.contains("only inside your working directory"),
            "{rules}"
        );
        assert!(rules.contains("Do not commit, push, create or switch branches"));
        assert!(text.contains("delegate is always null"));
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
            worktree: None,
        };
        let brief: Value = serde_json::from_slice(
            &brief(&request, Path::new("/w/reply.json"), N, BriefFor::default()).unwrap(),
        )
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
