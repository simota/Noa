use std::io::{self, Read};
use std::time::Duration;

use crate::WireId;
use crate::client::{Client, ClientError};
use crate::files::{
    HostFile, MAX_FILE_PART_BYTES, MAX_STORED_FILE_BYTES, ReadFileParams, ReadFileResult,
    SetClipboardImageParams, SetClipboardImageResult, StatFileParams, StatFileResult,
    StoreFileParams, StoreFileResult,
};
use crate::widget::{base64_decode, base64_encode};

const FILE_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const READ_ATTEMPTS: usize = 2;

#[derive(Debug, thiserror::Error)]
pub enum FileTransferError {
    #[error(transparent)]
    Request(#[from] ClientError),
    #[error("the file is larger than {limit} bytes")]
    TooLarge { limit: u64 },
    #[error("the file changes while it is read")]
    Changing,
    #[error("cannot read the file to send: {0}")]
    Source(#[from] io::Error),
}

impl Client {
    pub fn stat_file(&mut self, pane: u64, path: &str) -> Result<Option<HostFile>, ClientError> {
        let params = StatFileParams {
            pane_id: WireId(pane),
            path: path.to_owned(),
        };
        let result: StatFileResult =
            self.request_with_timeout("noa.statFile", params, FILE_REQUEST_TIMEOUT)?;
        Ok(result.file)
    }

    pub fn read_whole_file(
        &mut self,
        path: &str,
        limit: u64,
    ) -> Result<Vec<u8>, FileTransferError> {
        for _ in 0..READ_ATTEMPTS {
            if let Some(bytes) = self.read_unless_it_changes(path, limit)? {
                return Ok(bytes);
            }
        }
        Err(FileTransferError::Changing)
    }

    fn read_unless_it_changes(
        &mut self,
        path: &str,
        limit: u64,
    ) -> Result<Option<Vec<u8>>, FileTransferError> {
        let mut bytes = Vec::new();
        let mut first_version = None;
        loop {
            let offset = bytes.len() as u64;
            let params = ReadFileParams {
                path: path.to_owned(),
                offset,
                max_bytes: MAX_FILE_PART_BYTES as u64,
            };
            let part: ReadFileResult =
                self.request_with_timeout("noa.readFile", params, FILE_REQUEST_TIMEOUT)?;
            if part.size > limit {
                return Err(FileTransferError::TooLarge { limit });
            }
            let version = (part.size, part.modified);
            if *first_version.get_or_insert_with(|| version.clone()) != version {
                return Ok(None);
            }
            let data = base64_decode(&part.data).map_err(ClientError::Protocol)?;
            if data.is_empty() {
                return Ok((offset == part.size).then_some(bytes));
            }
            if offset + data.len() as u64 > part.size {
                return Ok(None);
            }
            bytes.extend_from_slice(&data);
        }
    }

    pub fn store_file(
        &mut self,
        name: &str,
        reader: impl Read,
    ) -> Result<String, FileTransferError> {
        self.store_file_while(name, reader, || true)
    }

    pub fn store_file_while(
        &mut self,
        name: &str,
        reader: impl Read,
        is_wanted: impl Fn() -> bool,
    ) -> Result<String, FileTransferError> {
        let limit = MAX_STORED_FILE_BYTES;
        let mut content = Vec::new();
        reader.take(limit + 1).read_to_end(&mut content)?;
        if content.len() as u64 > limit {
            return Err(FileTransferError::TooLarge { limit });
        }
        let name = name.rsplit('/').next().unwrap_or(name);
        let mut file_id = None;
        let mut offset = 0;
        loop {
            if !is_wanted() {
                return Err(io::Error::from(io::ErrorKind::Interrupted).into());
            }
            let end = content.len().min(offset + MAX_FILE_PART_BYTES);
            let last = end == content.len();
            let params = StoreFileParams {
                name: file_id.is_none().then(|| name.to_owned()),
                file_id,
                offset: offset as u64,
                data: base64_encode(&content[offset..end]),
                last,
            };
            let result: StoreFileResult =
                self.request_with_timeout("noa.storeFile", params, FILE_REQUEST_TIMEOUT)?;
            match result {
                StoreFileResult {
                    path: Some(path), ..
                } if last => return Ok(path),
                StoreFileResult {
                    file_id: Some(id), ..
                } if !last => file_id = Some(id),
                _ => {
                    let message = "noa.storeFile answered neither a path nor a file id";
                    return Err(ClientError::Protocol(message.to_owned()).into());
                }
            }
            offset = end;
        }
    }

    pub fn set_clipboard_image(&mut self, stored: &str) -> Result<(), ClientError> {
        let params = SetClipboardImageParams {
            path: stored.to_owned(),
        };
        let _: SetClipboardImageResult =
            self.request_with_timeout("noa.setClipboardImage", params, FILE_REQUEST_TIMEOUT)?;
        Ok(())
    }
}
