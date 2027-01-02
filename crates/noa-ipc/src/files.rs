//! Files of the host (`docs/specs/remote-control.md` §6.2): `noa.statFile`,
//! `noa.readFile`, `noa.storeFile` and `noa.setClipboardImage`.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::widget::{base64_decode, base64_encode};
use crate::{IpcError, PaneRef, WireId};

pub const CAPABILITY_HOST_FILES_V1: &str = "hostFilesV1";
pub const CAPABILITY_CLIPBOARD_IMAGE_V1: &str = "clipboardImageV1";
pub const MAX_FILE_PART_BYTES: usize = 64 * 1024;
pub const MAX_STORED_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_FILE_NAME_BYTES: usize = 255;

pub trait HostFiles: Send {
    fn stat(&mut self, pane: PaneRef, path: &str) -> Result<Option<HostFile>, IpcError>;

    fn read(&mut self, path: &str, offset: u64, max_bytes: usize) -> Result<FilePart, IpcError>;

    fn store(&mut self, part: StoredPart) -> Result<Stored, IpcError>;

    fn set_clipboard_image(&mut self, stored: &str) -> Result<(), IpcError>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostFile {
    pub kind: HostFileKind,
    pub open_refused: bool,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub real_path: Option<String>,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HostFileKind {
    File,
    Directory,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilePart {
    pub bytes: Vec<u8>,
    pub modified: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredPart {
    pub file: PartOf,
    pub offset: u64,
    pub bytes: Vec<u8>,
    pub last: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PartOf {
    New(FileName),
    Unfinished(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stored {
    Unfinished(u64),
    Finished(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileName(String);

impl FileName {
    pub fn new(name: &str) -> Option<Self> {
        let names_a_file = !matches!(name, "" | "." | "..")
            && !name.contains(['/', '\0'])
            && name.len() <= MAX_FILE_NAME_BYTES;
        names_a_file.then(|| Self(name.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StatFileParams {
    pub(crate) pane_id: WireId,
    pub(crate) path: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StatFileResult {
    pub(crate) file: Option<HostFile>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReadFileParams {
    pub(crate) path: String,
    pub(crate) offset: u64,
    pub(crate) max_bytes: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReadFileResult {
    pub(crate) data: String,
    pub(crate) modified: String,
    pub(crate) size: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoreFileParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) file_id: Option<WireId>,
    pub(crate) offset: u64,
    pub(crate) data: String,
    pub(crate) last: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoreFileResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) file_id: Option<WireId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) path: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SetClipboardImageParams {
    pub(crate) path: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SetClipboardImageResult {}

impl StoreFileParams {
    fn into_part(self) -> Result<StoredPart, IpcError> {
        let file = match (self.name, self.file_id) {
            (Some(name), None) => PartOf::New(
                FileName::new(&name).ok_or_else(|| invalid("the name is not one of a file"))?,
            ),
            (None, Some(WireId(id))) => PartOf::Unfinished(id),
            _ => return Err(invalid("either name or fileId is required")),
        };
        if self.data.len() > MAX_FILE_PART_BYTES.div_ceil(3) * 4 {
            return Err(IpcError::PayloadTooLarge);
        }
        let bytes = base64_decode(&self.data).map_err(IpcError::InvalidParams)?;
        if bytes.len() > MAX_FILE_PART_BYTES {
            return Err(IpcError::PayloadTooLarge);
        }
        Ok(StoredPart {
            file,
            offset: self.offset,
            bytes,
            last: self.last,
        })
    }
}

pub(crate) fn answer(
    files: &mut dyn HostFiles,
    method: &str,
    params: Value,
) -> Result<Value, IpcError> {
    let result = match method {
        "noa.statFile" => {
            let StatFileParams { pane_id, path } = named(params)?;
            let file = files.stat(pane_id.0, &path)?;
            serde_json::to_value(StatFileResult { file })
        }
        "noa.readFile" => {
            let ReadFileParams {
                path,
                offset,
                max_bytes,
            } = named(params)?;
            let max_bytes = max_bytes.min(MAX_FILE_PART_BYTES as u64) as usize;
            let part = files.read(&path, offset, max_bytes)?;
            serde_json::to_value(ReadFileResult {
                data: base64_encode(&part.bytes),
                modified: part.modified,
                size: part.size,
            })
        }
        "noa.storeFile" => {
            let part = named::<StoreFileParams>(params)?.into_part()?;
            serde_json::to_value(match files.store(part)? {
                Stored::Unfinished(id) => StoreFileResult {
                    file_id: Some(WireId(id)),
                    path: None,
                },
                Stored::Finished(path) => StoreFileResult {
                    file_id: None,
                    path: Some(path),
                },
            })
        }
        "noa.setClipboardImage" => {
            let SetClipboardImageParams { path } = named(params)?;
            files.set_clipboard_image(&path)?;
            serde_json::to_value(SetClipboardImageResult {})
        }
        other => unreachable!("{other} is no method of {CAPABILITY_HOST_FILES_V1}"),
    };
    Ok(result.expect("a file result always serializes"))
}

fn named<T: DeserializeOwned>(params: Value) -> Result<T, IpcError> {
    if !params.is_object() {
        return Err(invalid("invalid params"));
    }
    serde_json::from_value(params).map_err(|_| invalid("invalid params"))
}

fn invalid(reason: &str) -> IpcError {
    IpcError::InvalidParams(reason.to_owned())
}
