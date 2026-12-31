use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::process::Stdio;

use serde::Serialize;

use super::Session;
use super::connection::Connection;
use super::directory::TemporaryDir;
use crate::hub::{self, DialId};
use crate::ssh::{ForceCommandEndingWithStdin, InnerSshd, Process, SshError, SshdSession};
use crate::trust::ApprovedDevice;

const SESSION_FILE: &str = "session.json";
const SESSION_VERSION: u32 = 1;

#[derive(Serialize)]
struct SessionFile<'a> {
    port: u16,
    token: &'a str,
    version: u32,
}

pub(super) struct Viewer {
    pub(super) device: ApprovedDevice,
    sshd: SshdSession,
    accept: Process,
    _guard: Guard,
    _directory: TemporaryDir,
}

impl Viewer {
    pub(super) fn accept(
        connection: &Connection,
        program: &Path,
        id: DialId,
        device: ApprovedDevice,
        session: Session,
    ) -> Result<Self, SshError> {
        let Session { port, token, guard } = session;
        let guard = Guard(Some(guard));
        let directory = TemporaryDir::create(connection.directory.private(), "v")?;
        let file = directory.path().join(SESSION_FILE);
        let contents = SessionFile {
            port,
            token: &token,
            version: SESSION_VERSION,
        };
        let contents = serde_json::to_string(&contents).expect("the contents are plain data");
        directory
            .private()
            .write_new(&[(SESSION_FILE, &contents)])?;
        let unusable = || SshError::UnusablePath {
            path: file.clone(),
            reason: "it is not UTF-8",
        };
        let arguments = ["+remote", "session", file.to_str().ok_or_else(unusable)?];
        let sshd = InnerSshd::install(
            directory.private(),
            &connection.key,
            std::slice::from_ref(&device.key),
            port,
            &ForceCommandEndingWithStdin::new(program, &arguments)?,
        )?;
        let (accept, stream) = connection
            .link
            .open(&hub::Command::Accept(id), Stdio::null())?;
        Ok(Self {
            device,
            sshd: sshd.serve(stream)?,
            accept,
            _guard: guard,
            _directory: directory,
        })
    }

    pub(super) fn has_ended(&mut self) -> bool {
        self.sshd.has_ended().unwrap_or(true) || self.accept.has_ended().unwrap_or(true)
    }
}

struct Guard(Option<Box<dyn Any>>);

impl Drop for Guard {
    fn drop(&mut self) {
        let guard = self.0.take();
        let _ = catch_unwind(AssertUnwindSafe(|| drop(guard)));
    }
}
