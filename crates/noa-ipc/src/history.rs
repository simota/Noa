//! Styled rows that left the screen of a pane (`docs/specs/remote-control.md`
//! §6.2): `noa.getHistory` and the positions that its callers count from.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::client::{Client, ClientError};
use crate::widget::{base64_decode, base64_encode};
use crate::{IpcBackend, IpcError, PaneRef, WireId};

pub const CAPABILITY_STYLED_HISTORY_V1: &str = "styledHistoryV1";
pub const MAX_HISTORY_PAGE_BYTES: usize = 64 * 1024;

const PAGE_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryPosition {
    pub space: WireId,
    pub end: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryAnswer {
    Page(StyledRows),
    NothingOlder,
    AnotherSpace,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyledRows {
    pub first: u64,
    pub encoded: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetHistoryParams {
    pane_id: WireId,
    #[serde(flatten)]
    before: HistoryPosition,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum GetHistoryResult {
    Page { first: u64, rows: String },
    NothingOlder,
    AnotherSpace,
}

pub(crate) fn answer(backend: &dyn IpcBackend, params: Value) -> Result<Value, IpcError> {
    let GetHistoryParams { pane_id, before } = Some(params)
        .filter(Value::is_object)
        .and_then(|params| serde_json::from_value(params).ok())
        .ok_or_else(|| IpcError::InvalidParams("invalid params".to_owned()))?;
    let result = match backend.get_history(pane_id.0, before)? {
        HistoryAnswer::Page(StyledRows { encoded, .. })
            if encoded.len() > MAX_HISTORY_PAGE_BYTES =>
        {
            return Err(IpcError::PayloadTooLarge);
        }
        HistoryAnswer::Page(StyledRows { first, encoded }) => GetHistoryResult::Page {
            first,
            rows: base64_encode(&encoded),
        },
        HistoryAnswer::NothingOlder => GetHistoryResult::NothingOlder,
        HistoryAnswer::AnotherSpace => GetHistoryResult::AnotherSpace,
    };
    Ok(serde_json::to_value(result).expect("a history result always serializes"))
}

impl Client {
    pub fn get_history(
        &mut self,
        pane: PaneRef,
        before: HistoryPosition,
    ) -> Result<HistoryAnswer, ClientError> {
        let params = GetHistoryParams {
            pane_id: WireId(pane),
            before,
        };
        let result = self.request_with_timeout("noa.getHistory", params, PAGE_REQUEST_TIMEOUT)?;
        let (first, rows) = match result {
            GetHistoryResult::Page { first, rows } => (first, rows),
            GetHistoryResult::NothingOlder => return Ok(HistoryAnswer::NothingOlder),
            GetHistoryResult::AnotherSpace => return Ok(HistoryAnswer::AnotherSpace),
        };
        let encoded = base64_decode(&rows).map_err(ClientError::Protocol)?;
        if encoded.len() > MAX_HISTORY_PAGE_BYTES {
            let message = format!("a history page has {} bytes", encoded.len());
            return Err(ClientError::Protocol(message));
        }
        Ok(HistoryAnswer::Page(StyledRows { first, encoded }))
    }
}
