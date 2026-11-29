//! The agent CLIs Ember can run, and the model and effort one runs on.
//!
//! Adapted from `widgets/discussion/src/model/types.rs` (D12: each widget
//! keeps its own copy; there is no shared crate). Ember picks the setup per
//! task tier (`super::plan`), so the user only ever chooses the kind.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    #[default]
    Claude,
    Codex,
    Agy,
}

impl AgentKind {
    pub const ALL: [AgentKind; 3] = [AgentKind::Claude, AgentKind::Codex, AgentKind::Agy];

    /// The command that starts the agent interactively, and its display name.
    pub fn command(self) -> &'static str {
        match self {
            AgentKind::Claude => "claude",
            AgentKind::Codex => "codex",
            AgentKind::Agy => "agy",
        }
    }

    /// Position in [`Self::ALL`] (the Settings picker's order).
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|k| *k == self).unwrap_or(0)
    }

    pub fn from_index(index: usize) -> Self {
        Self::ALL.get(index).copied().unwrap_or_default()
    }

    /// Models this kind takes. Claude Code takes family aliases (latest of
    /// each); the Codex and Antigravity names are from `codex debug models`
    /// (0.171) and `agy models` (1.5.14), as Discussion lists them.
    pub fn models(self) -> &'static [&'static str] {
        match self {
            AgentKind::Claude => &["opus", "sonnet", "haiku", "fable"],
            AgentKind::Codex => &[
                "gpt-6.2-sol",
                "gpt-6.2-astra",
                "gpt-6.1-terra",
                "gpt-6-luna",
            ],
            AgentKind::Agy => &[
                "gemini-4-neon-high",
                "gemini-4-carbon-high",
                "gemini-4-argon-medium",
                "gemini-4-hydrogen-low",
            ],
        }
    }

    /// The effort levels the CLI takes, lowest first.
    pub fn efforts(self) -> &'static [&'static str] {
        match self {
            AgentKind::Codex => &["low", "medium", "high", "xhigh", "max", "ultra"],
            AgentKind::Claude | AgentKind::Agy => &["low", "medium", "high", "xhigh", "max"],
        }
    }

    /// `--model M --effort E`, or Codex's `-m M -c model_reasoning_effort=E`.
    /// Each is a plain word once `setup` passes [`AgentSetup::check`].
    pub fn flags(self, setup: &AgentSetup) -> Vec<String> {
        let mut flags = Vec::new();
        if let Some(model) = &setup.model {
            let flag = if self == AgentKind::Codex {
                "-m"
            } else {
                "--model"
            };
            flags.extend([flag.to_owned(), model.clone()]);
        }
        if let Some(effort) = &setup.effort {
            match self {
                AgentKind::Codex => {
                    flags.extend(["-c".to_owned(), format!("model_reasoning_effort={effort}")]);
                }
                AgentKind::Claude | AgentKind::Agy => {
                    flags.extend(["--effort".to_owned(), effort.clone()]);
                }
            }
        }
        flags
    }
}

/// The model and effort an agent runs on; `None` leaves the CLI's default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSetup {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl AgentSetup {
    pub fn new(model: &str, effort: &str) -> Self {
        Self {
            model: Some(model.to_owned()),
            effort: Some(effort.to_owned()),
        }
    }

    /// Why `kind` cannot start on this setup: a model name that is not one
    /// plain word, or an effort level the CLI does not take.
    pub fn check(&self, kind: AgentKind) -> Result<(), String> {
        if let Some(model) = &self.model {
            let plain = !model.starts_with(['-', '='])
                && !model.is_empty()
                && model.len() <= 120
                && model
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._:/@+=-".contains(c));
            if !plain {
                return Err(format!(
                    "{} のモデル名 {model:?} には英数字と . _ : / @ + = - だけが使えます（先頭の - と = は不可）",
                    kind.command()
                ));
            }
        }
        if let Some(effort) = &self.effort
            && !kind.efforts().contains(&effort.as_str())
        {
            return Err(format!(
                "{} はエフォート {effort:?} を受け付けません",
                kind.command()
            ));
        }
        Ok(())
    }

    /// `model · effort` for display, or `None` when both are the defaults.
    pub fn label(&self) -> Option<String> {
        let parts: Vec<&str> = [self.model.as_deref(), self.effort.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_follow_each_cli_and_setups_are_checked() {
        let setup = AgentSetup::new("haiku", "low");
        assert_eq!(
            AgentKind::Claude.flags(&setup),
            ["--model", "haiku", "--effort", "low"]
        );
        assert_eq!(
            AgentKind::Codex.flags(&AgentSetup::new("gpt-6-luna", "low")),
            ["-m", "gpt-6-luna", "-c", "model_reasoning_effort=low"]
        );
        assert!(
            AgentSetup::new("-x", "low")
                .check(AgentKind::Claude)
                .is_err()
        );
        assert!(
            AgentSetup::new("a b", "low")
                .check(AgentKind::Claude)
                .is_err()
        );
        assert!(
            AgentSetup::new("opus", "ultra")
                .check(AgentKind::Claude)
                .is_err()
        );
        assert!(
            AgentSetup::new("gpt-6-luna", "ultra")
                .check(AgentKind::Codex)
                .is_ok()
        );
        assert_eq!(serde_json::to_string(&AgentKind::Agy).unwrap(), "\"agy\"");
        for kind in AgentKind::ALL {
            assert_eq!(AgentKind::from_index(kind.index()), kind);
        }
    }
}
