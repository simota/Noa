use std::time::Duration;

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_CONSOLE: usize = 500;
pub const MAX_NETWORK: usize = 500;
pub const MAX_ANNOTATIONS: usize = 20;
pub const MAX_COMMENT_CHARS: usize = 2_000;
pub const MAX_NOTES: usize = 10;
pub const MAX_NOTE_CHARS: usize = 200;
pub const MAX_TEXT_CHARS: usize = 4_096;
pub const MAX_URL_CHARS: usize = 2_048;
pub const MAX_HTML_CHARS: usize = 4_000;
pub const MAX_PROMPT_BYTES: usize = 120 * 1024;
pub const MAX_EVALUATION_BYTES: usize = 64 * 1024;
pub const MAX_CLIENT_JSON: usize = 1024 * 1024;
pub const MAX_HOST_JSON: usize = 4 * 1024 * 1024;
pub const MAX_BLOB: usize = 32 * 1024 * 1024;
pub const MAX_FRAME_SIDE: u32 = 2_560;
pub const MAX_IMAGE_SIDE: u32 = 8_192;
pub const MAX_SHOTS: usize = 100;
pub const MAX_RECORDING: Duration = Duration::from_secs(10 * 60);
pub const MAX_RECORDING_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_RECORDINGS: usize = 10;
pub const MAX_STILLS: u32 = 20;
pub const CLI_LEASE: Duration = Duration::from_secs(15 * 60);
pub const STOP_GRACE: Duration = Duration::from_secs(3);

const _: () = assert!(MAX_PROMPT_BYTES < noa_ipc::MAX_SEND_TEXT_BYTES);
const _: () = assert!(MAX_CLIENT_JSON < MAX_HOST_JSON);
