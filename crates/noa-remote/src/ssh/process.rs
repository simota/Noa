use std::io;
use std::process::{Child, Command, ExitStatus};

use super::{Doing, SshError};

pub struct Process(Child);

impl Process {
    pub fn spawn(command: &mut Command) -> Result<Self, SshError> {
        let program = command.get_program().to_string_lossy().into_owned();
        let child = command.spawn().doing(format!("cannot start {program}"))?;
        Ok(Self(child))
    }

    pub fn id(&self) -> u32 {
        self.0.id()
    }

    pub fn has_ended(&mut self) -> Result<bool, SshError> {
        Ok(self.status()?.is_some())
    }

    pub(super) fn status(&mut self) -> Result<Option<ExitStatus>, SshError> {
        self.0.try_wait().doing("cannot wait for a process")
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if let Ok(None) = self.0.try_wait() {
            kill_tree(self.0.id() as libc::pid_t);
            let _ = self.0.wait();
        }
    }
}

fn kill_tree(root: libc::pid_t) {
    let mut stopped = Vec::new();
    let mut found = vec![root];
    while !found.is_empty() {
        for &pid in &found {
            signal(pid, libc::SIGSTOP);
        }
        stopped.append(&mut found);
        found = children(&stopped).unwrap_or_default();
        found.retain(|pid| !stopped.contains(pid));
    }
    for &pid in stopped.iter().rev() {
        signal(pid, libc::SIGKILL);
    }
}

fn signal(pid: libc::pid_t, signal: libc::c_int) {
    // SAFETY: kill takes two integers. `pid` is this process's child, not waited
    // for, or was found as the child of a process that is stopped.
    unsafe { libc::kill(pid, signal) };
}

#[cfg(target_os = "macos")]
fn children(parents: &[libc::pid_t]) -> io::Result<Vec<libc::pid_t>> {
    /// `PROC_PPID_ONLY` of `sys/proc_info.h`.
    const PROC_PPID_ONLY: u32 = 6;
    const PID_SIZE: usize = size_of::<libc::pid_t>();
    let mut children = Vec::new();
    for &parent in parents {
        let mut pids: Vec<libc::pid_t> = vec![0; 64];
        loop {
            let size = (pids.len() * PID_SIZE) as libc::c_int;
            let buffer = pids.as_mut_ptr().cast();
            // SAFETY: `buffer` points to `size` writable bytes.
            let filled =
                unsafe { libc::proc_listpids(PROC_PPID_ONLY, parent as u32, buffer, size) };
            if filled < 0 {
                return Err(io::Error::last_os_error());
            }
            if filled < size {
                pids.truncate(filled as usize / PID_SIZE);
                break;
            }
            pids.resize(pids.len() * 2, 0);
        }
        children.extend(pids.into_iter().filter(|&pid| pid > 0));
    }
    Ok(children)
}

#[cfg(target_os = "linux")]
fn children(parents: &[libc::pid_t]) -> io::Result<Vec<libc::pid_t>> {
    let mut children = Vec::new();
    for entry in std::fs::read_dir("/proc")? {
        let name = entry?.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|name| name.parse::<libc::pid_t>().ok())
        else {
            continue;
        };
        let stat = std::fs::read(format!("/proc/{pid}/stat")).unwrap_or_default();
        if parent_in_stat(&String::from_utf8_lossy(&stat))
            .is_some_and(|parent| parents.contains(&parent))
        {
            children.push(pid);
        }
    }
    Ok(children)
}

/// proc_pid_stat(5): the name, in parentheses, may hold any character, and the
/// parent is the second field after it.
#[cfg(any(target_os = "linux", test))]
fn parent_in_stat(stat: &str) -> Option<libc::pid_t> {
    let (_, fields) = stat.rsplit_once(')')?;
    fields.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::thread;
    use std::time::Instant;

    use super::super::testing::DEADLINE;
    use super::*;

    fn is_alive(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[test]
    fn dropping_ends_children_in_sessions_of_their_own() {
        let script = r#"
            /usr/bin/perl -e 'use POSIX; if (!fork) { setsid; exec "/bin/sleep", "600" } sleep 600' &
            echo $!
            wait
        "#;
        let mut command = Command::new("/bin/sh");
        let (stdout, theirs) = UnixStream::pair().unwrap();
        stdout.set_read_timeout(Some(DEADLINE)).unwrap();
        command.args(["-c", script]).stdout(OwnedFd::from(theirs));
        let mut process = Process::spawn(&mut command).unwrap();
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let child: libc::pid_t = line.trim().parse().unwrap();
        let deadline = Instant::now() + DEADLINE;
        let grandchild = loop {
            if let [grandchild] = children(&[child]).unwrap()[..] {
                break grandchild;
            }
            assert!(Instant::now() < deadline, "no grandchild");
            thread::yield_now();
        };
        assert!(!process.has_ended().unwrap());

        let root = process.id() as libc::pid_t;
        drop(process);
        for pid in [root, child, grandchild] {
            while is_alive(pid) {
                assert!(Instant::now() < deadline, "{pid} is alive");
                thread::yield_now();
            }
        }
    }

    #[test]
    fn a_process_that_ended_by_itself_says_so() {
        let mut process = Process::spawn(&mut Command::new("/usr/bin/true")).unwrap();
        let deadline = Instant::now() + DEADLINE;
        while !process.has_ended().unwrap() {
            assert!(Instant::now() < deadline, "true did not end");
            thread::yield_now();
        }
    }

    #[test]
    fn a_process_name_cannot_forge_the_parent() {
        assert_eq!(parent_in_stat("7 (a) S 9 (b) R 5 7 7 0"), Some(5));
        assert_eq!(parent_in_stat(""), None);
    }
}
