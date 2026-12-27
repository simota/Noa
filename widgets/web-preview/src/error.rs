use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidRequest,
    NavigationRefused,
    Conflict,
    Covered,
    ConditionUnmet,
    NotFound,
    Unavailable,
    Storage,
    NoBrowser,
    BrowserCrashed,
    LoadFailed,
    EvaluationFailed,
    Timeout,
    OutcomeUnknown,
    TooLarge,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, Error>;

const REFUSED: u8 = 1;
const INVALID_ARGUMENTS: u8 = 2;
const OUTCOME_UNKNOWN: u8 = 3;
const NO_BROWSER: u8 = 4;
const PAGE_FAILED: u8 = 5;
const CONDITION_UNMET: u8 = 6;

impl Error {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn exit_code(&self) -> u8 {
        match self.code {
            ErrorCode::NavigationRefused
            | ErrorCode::Conflict
            | ErrorCode::Covered
            | ErrorCode::NotFound
            | ErrorCode::Unavailable
            | ErrorCode::Storage
            | ErrorCode::Timeout
            | ErrorCode::TooLarge => REFUSED,
            ErrorCode::InvalidRequest => INVALID_ARGUMENTS,
            ErrorCode::OutcomeUnknown => OUTCOME_UNKNOWN,
            ErrorCode::NoBrowser => NO_BROWSER,
            ErrorCode::ConditionUnmet => CONDITION_UNMET,
            ErrorCode::BrowserCrashed | ErrorCode::LoadFailed | ErrorCode::EvaluationFailed => {
                PAGE_FAILED
            }
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_tell_a_refusal_an_unknown_outcome_and_a_failed_page_apart() {
        for (code, exit) in [
            (ErrorCode::NavigationRefused, 1),
            (ErrorCode::Conflict, 1),
            (ErrorCode::Unavailable, 1),
            (ErrorCode::Timeout, 1),
            (ErrorCode::Covered, 1),
            (ErrorCode::InvalidRequest, 2),
            (ErrorCode::OutcomeUnknown, 3),
            (ErrorCode::NoBrowser, 4),
            (ErrorCode::BrowserCrashed, 5),
            (ErrorCode::LoadFailed, 5),
            (ErrorCode::EvaluationFailed, 5),
            (ErrorCode::ConditionUnmet, 6),
        ] {
            assert_eq!(Error::new(code, "").exit_code(), exit, "{code:?}");
        }
    }

    #[test]
    fn a_code_is_written_in_snake_case() {
        let error = Error::new(ErrorCode::NavigationRefused, "理由");
        assert_eq!(
            serde_json::to_value(&error).unwrap(),
            serde_json::json!({"code": "navigation_refused", "message": "理由"})
        );
        assert_eq!(error.to_string(), "理由");
    }
}
