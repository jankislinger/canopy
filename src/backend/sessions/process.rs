use super::{SessionBackend, SessionError};
use std::{
    io::Read,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

impl SessionBackend {
    pub(super) fn command<'a, I>(&self, args: I) -> Result<String, SessionError>
    where
        I: IntoIterator<Item = &'a str>,
    {
        self.command_owned(args.into_iter().map(str::to_owned).collect())
    }

    pub(super) fn command_owned(&self, args: Vec<String>) -> Result<String, SessionError> {
        let mut command = Command::new(&self.executable);
        command.args(&args).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child =
            command.spawn().map_err(|error| SessionError::Unavailable(error.to_string()))?;
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let mut stdout = String::new();
                    let mut stderr = String::new();
                    if let Some(mut pipe) = child.stdout.take() {
                        let _ = pipe.read_to_string(&mut stdout);
                    }
                    if let Some(mut pipe) = child.stderr.take() {
                        let _ = pipe.read_to_string(&mut stderr);
                    }
                    if !status.success() {
                        let message = stderr.trim();
                        return Err(SessionError::Command(if message.is_empty() {
                            "command failed".into()
                        } else {
                            message.to_owned()
                        }));
                    }
                    return Ok(stdout);
                }
                Ok(None) if started.elapsed() >= self.command_timeout => {
                    kill_child(&child);
                    let _ = child.wait();
                    return Err(SessionError::Command("timed out".into()));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(error) => return Err(SessionError::Unavailable(error.to_string())),
            }
        }
    }
}

fn kill_child(child: &std::process::Child) {
    #[cfg(unix)]
    {
        let _ = unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
    }
}
