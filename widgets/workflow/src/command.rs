//! Versioned commands for clients of the single workflow controller. A receipt
//! records acceptance independently of a socket response; replay never dispatches
//! an operation whose outcome may already have reached Noa or another store.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::model::{digest_bytes, valid_id};
use crate::runner::Intent;

pub const COMMAND_SCHEMA_VERSION: u32 = 1;
pub const MAX_COMMAND_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_COMMAND_RECEIPTS: usize = 4096;
const MAX_MESSAGE_BYTES: usize = 4096;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandRequest {
    pub schema_version: u32,
    pub request_id: String,
    pub expected_version: u64,
    /// None means the client observed no current run, not an unspecified run.
    #[serde(deserialize_with = "deserialize_expected_id")]
    pub expected_run_id: Option<String>,
    /// Planning has a separate store, so the workflow revision alone is not
    /// sufficient to identify a planning request shown by a client.
    #[serde(deserialize_with = "deserialize_expected_id")]
    pub expected_planning_id: Option<String>,
    pub intent: Intent,
}

// A missing expectation must not be interpreted as an observation of no run or
// planning request. deserialize_with makes the field required while preserving
// explicit JSON null as None.
fn deserialize_expected_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::deserialize(deserializer)
}

impl CommandRequest {
    pub fn digest(&self) -> Result<String, CommandError> {
        if self.schema_version != COMMAND_SCHEMA_VERSION
            || !valid_id(&self.request_id)
            || self.expected_version == 0
            || self
                .expected_run_id
                .as_deref()
                .is_some_and(|id| !valid_id(id))
            || self
                .expected_planning_id
                .as_deref()
                .is_some_and(|id| !valid_id(id))
        {
            return Err(CommandError::new(
                CommandErrorCode::InvalidRequest,
                "操作の形式・要求ID・表示版を確認してください",
            ));
        }
        let bytes = serde_json::to_vec(self).map_err(|error| {
            CommandError::new(CommandErrorCode::InvalidRequest, error.to_string())
        })?;
        if bytes.len() > MAX_COMMAND_BYTES {
            return Err(CommandError::new(
                CommandErrorCode::InvalidRequest,
                "操作の内容が8MiBを超えています",
            ));
        }
        Ok(digest_bytes(&bytes))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandStatus {
    Dispatching,
    Completed,
    Rejected,
    Uncertain,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandReceipt {
    pub schema_version: u32,
    pub request_id: String,
    pub request_digest: String,
    pub status: CommandStatus,
    pub run_id: Option<String>,
    pub planning_id: Option<String>,
    /// The store revision that committed this receipt, not a live-state cursor.
    pub version: u64,
    pub received_at: u64,
    pub updated_at: u64,
    pub message: Option<String>,
}

impl CommandReceipt {
    pub(crate) fn new(request: &CommandRequest, digest: String, now: u64) -> Self {
        Self {
            schema_version: COMMAND_SCHEMA_VERSION,
            request_id: request.request_id.clone(),
            request_digest: digest,
            status: CommandStatus::Dispatching,
            run_id: request.expected_run_id.clone(),
            planning_id: request.expected_planning_id.clone(),
            version: 0,
            received_at: now,
            updated_at: now,
            message: None,
        }
    }

    pub(crate) fn set_message(&mut self, message: impl Into<String>) {
        let mut message = message.into();
        if message.len() > MAX_MESSAGE_BYTES {
            let mut end = MAX_MESSAGE_BYTES;
            while !message.is_char_boundary(end) {
                end -= 1;
            }
            message.truncate(end);
        }
        self.message = Some(message);
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.schema_version != COMMAND_SCHEMA_VERSION
            || !valid_id(&self.request_id)
            || self.request_digest.len() != 64
            || !self.request_digest.bytes().all(|b| b.is_ascii_hexdigit())
            || self.version == 0
            || self.updated_at < self.received_at
            || self.run_id.as_deref().is_some_and(|id| !valid_id(id))
            || self.planning_id.as_deref().is_some_and(|id| !valid_id(id))
            || self
                .message
                .as_ref()
                .is_some_and(|text| text.len() > MAX_MESSAGE_BYTES)
        {
            return Err("操作receiptの形式・識別子・保存版が不正です".into());
        }
        Ok(())
    }

    pub(crate) fn replay(&self) -> Result<Self, CommandError> {
        match self.status {
            CommandStatus::Completed => Ok(self.clone()),
            CommandStatus::Rejected => Err(CommandError {
                code: CommandErrorCode::InvalidRequest,
                message: self.message.clone().unwrap_or_else(|| "操作は拒否されました".into()),
                receipt: Some(Box::new(self.clone())),
            }),
            CommandStatus::Dispatching | CommandStatus::Uncertain => Err(CommandError {
                code: CommandErrorCode::OutcomeUnknown,
                message: self.message.clone().unwrap_or_else(|| {
                    "操作は受理済みですが結果が未確認です。再実行せず保存済みの実行を確認してください".into()
                }),
                receipt: Some(Box::new(self.clone())),
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandErrorCode {
    InvalidRequest,
    Conflict,
    NotController,
    Unavailable,
    Storage,
    OutcomeUnknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandError {
    pub code: CommandErrorCode,
    pub message: String,
    pub receipt: Option<Box<CommandReceipt>>,
}

impl CommandError {
    pub fn new(code: CommandErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            receipt: None,
        }
    }
}

impl fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CommandError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> CommandRequest {
        CommandRequest {
            schema_version: COMMAND_SCHEMA_VERSION,
            request_id: "client-request-1".into(),
            expected_version: 7,
            expected_run_id: Some("run-1".into()),
            expected_planning_id: None,
            intent: Intent::Pause,
        }
    }

    #[test]
    fn request_digest_binds_the_operation_and_observed_identity() {
        let original = request();
        let restored: CommandRequest =
            serde_json::from_value(serde_json::to_value(&original).unwrap()).unwrap();
        assert_eq!(original.digest().unwrap(), restored.digest().unwrap());
        let mut changed = request();
        changed.intent = Intent::Cancel;
        assert_ne!(original.digest().unwrap(), changed.digest().unwrap());
        changed = request();
        changed.expected_run_id = Some("run-2".into());
        assert_ne!(original.digest().unwrap(), changed.digest().unwrap());
        changed = request();
        changed.expected_planning_id = Some("planning-2".into());
        assert_ne!(original.digest().unwrap(), changed.digest().unwrap());
        changed = request();
        changed.expected_version += 1;
        assert_ne!(original.digest().unwrap(), changed.digest().unwrap());
    }

    #[test]
    fn start_request_without_definition_keeps_its_digest() {
        let fixtures: [(&str, &str); 2] = [
            (
                r#"{"schema_version":1,"request_id":"start-fixture","expected_version":3,"expected_run_id":null,"expected_planning_id":null,"intent":{"kind":"start","objective":"Keep this digest","origin_task":null}}"#,
                "5d3ec5ed3ee1dfb0c8347340be5d452ade6c928de04279710eecbad0f76aaca9",
            ),
            (
                r#"{"schema_version":1,"request_id":"start-task-fixture","expected_version":4,"expected_run_id":"run-1","expected_planning_id":null,"intent":{"kind":"start","objective":"From a task","origin_task":{"repo":"/repo","task":"t-1","task_key":"{\"local\":\"t-1\"}","title":"Task one","objective_digest":"00"}}}"#,
                "3bfb98f0425dfe1ae725adfd5420a1b88d16ee3557b07b6bff5d13d97eaac3b5",
            ),
        ];
        for (bytes, digest) in fixtures {
            let request: CommandRequest = serde_json::from_str(bytes).unwrap();
            assert_eq!(serde_json::to_string(&request).unwrap(), bytes);
            assert_eq!(request.digest().unwrap(), digest);
        }
    }

    #[test]
    fn requests_reject_missing_observed_id_fields() {
        for fields in [
            vec!["expected_run_id"],
            vec!["expected_planning_id"],
            vec!["expected_run_id", "expected_planning_id"],
        ] {
            let mut value = serde_json::to_value(request()).unwrap();
            for field in &fields {
                value.as_object_mut().unwrap().remove(*field);
            }
            let error = serde_json::from_value::<CommandRequest>(value).unwrap_err();
            assert!(error.to_string().contains("missing field"), "{error}");
        }
    }

    #[test]
    fn requests_accept_explicit_null_and_observed_ids_without_changing_wire_format() {
        for run_id in [None, Some("run-1")] {
            for planning_id in [None, Some("planning-1")] {
                let mut value = serde_json::to_value(request()).unwrap();
                value["expected_run_id"] = serde_json::json!(run_id);
                value["expected_planning_id"] = serde_json::json!(planning_id);
                let restored: CommandRequest = serde_json::from_value(value.clone()).unwrap();
                assert_eq!(restored.expected_run_id.as_deref(), run_id);
                assert_eq!(restored.expected_planning_id.as_deref(), planning_id);
                assert!(restored.digest().is_ok());
                assert_eq!(serde_json::to_value(restored).unwrap(), value);
            }
        }
    }

    #[test]
    fn interrupted_receipts_are_not_success_or_replay_instructions() {
        let request = request();
        let mut receipt = CommandReceipt::new(&request, request.digest().unwrap(), 10);
        receipt.version = 8;
        for status in [CommandStatus::Dispatching, CommandStatus::Uncertain] {
            receipt.status = status;
            assert_eq!(
                receipt.replay().unwrap_err().code,
                CommandErrorCode::OutcomeUnknown
            );
        }
        receipt.status = CommandStatus::Completed;
        assert_eq!(receipt.replay().unwrap(), receipt);
    }

    #[test]
    fn unsupported_and_oversized_requests_are_refused_before_dispatch() {
        let mut request = request();
        request.schema_version = 2;
        assert_eq!(
            request.digest().unwrap_err().code,
            CommandErrorCode::InvalidRequest
        );
        request.schema_version = 1;
        request.intent = Intent::Answer {
            run_id: "run-1".into(),
            node_id: "implement".into(),
            attempt: 1,
            request_id: "run-1-implement-1".into(),
            input_sequence: 1,
            answer: "x".repeat(MAX_COMMAND_BYTES),
        };
        assert!(request.digest().is_err());
    }
}
