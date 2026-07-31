use crate::error::SparkshellError;
#[cfg(windows)]
use std::ffi::OsStr;
use std::io::{self, Read};
#[cfg(windows)]
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::Duration;

const COMMAND_OUTPUT_LIMIT_BYTES_ENV: &str = "OMX_SPARKSHELL_OUTPUT_LIMIT_BYTES";
const DEFAULT_COMMAND_OUTPUT_LIMIT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl CommandOutput {
    pub fn exit_code(&self) -> i32 {
        self.status.code().unwrap_or(1)
    }

    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

pub fn resolve_shell_argv(script: &str) -> Vec<String> {
    resolve_shell_argv_for_platform(script, current_platform(), command_exists_on_path)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellPlatform {
    Windows,
    Posix,
}

fn current_platform() -> ShellPlatform {
    if cfg!(windows) {
        ShellPlatform::Windows
    } else {
        ShellPlatform::Posix
    }
}

fn resolve_shell_argv_for_platform(
    script: &str,
    platform: ShellPlatform,
    exists: impl Fn(&str) -> bool,
) -> Vec<String> {
    match platform {
        ShellPlatform::Posix => vec!["bash".to_string(), "-lc".to_string(), script.to_string()],
        ShellPlatform::Windows => {
            if exists("pwsh") {
                return vec![
                    "pwsh".to_string(),
                    "-NoLogo".to_string(),
                    "-NoProfile".to_string(),
                    "-Command".to_string(),
                    script.to_string(),
                ];
            }
            if exists("powershell.exe") {
                return vec![
                    "powershell.exe".to_string(),
                    "-NoLogo".to_string(),
                    "-NoProfile".to_string(),
                    "-Command".to_string(),
                    script.to_string(),
                ];
            }
            vec![
                std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_string()),
                "/d".to_string(),
                "/s".to_string(),
                "/c".to_string(),
                script.to_string(),
            ]
        }
    }
}

fn command_exists_on_path(command: &str) -> bool {
    if command.contains(std::path::MAIN_SEPARATOR)
        || command.contains('/')
        || command.contains('\\')
    {
        return std::path::Path::new(command).is_file();
    }
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        let candidate = dir.join(command);
        candidate.is_file()
            || if cfg!(windows) && std::path::Path::new(command).extension().is_none() {
                ["exe", "cmd", "bat", "com"]
                    .iter()
                    .any(|ext| dir.join(format!("{command}.{ext}")).is_file())
            } else {
                false
            }
    })
}

pub fn execute_command(argv: &[String]) -> Result<CommandOutput, SparkshellError> {
    if argv.is_empty() {
        return Err(SparkshellError::InvalidArgs(
            "usage: omx-sparkshell <command> [args...]".to_string(),
        ));
    }

    let output_limit = command_output_limit_bytes();
    let mut command = build_command(&argv[0], &argv[1..]);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let stdout = child.stdout.take().ok_or_else(|| {
        io::Error::new(io::ErrorKind::Other, "failed to capture subprocess stdout")
    })?;
    let stderr = child.stderr.take().ok_or_else(|| {
        io::Error::new(io::ErrorKind::Other, "failed to capture subprocess stderr")
    })?;
    let stdout_reader = spawn_pipe_reader(stdout, "stdout", output_limit);
    let stderr_reader = spawn_pipe_reader(stderr, "stderr", output_limit);
    let mut stdout_bytes = None;
    let mut stderr_bytes = None;

    loop {
        if let Err(error) = poll_pipe_reader(&stdout_reader, &mut stdout_bytes)
            .and_then(|()| poll_pipe_reader(&stderr_reader, &mut stderr_bytes))
        {
            terminate_child(&mut child);
            return Err(error.into());
        }

        let status = match child.try_wait() {
            Ok(status) => status,
            Err(error) => {
                terminate_child(&mut child);
                return Err(error.into());
            }
        };
        if let Some(status) = status {
            let stdout = match stdout_bytes {
                Some(bytes) => bytes,
                None => receive_pipe_reader(&stdout_reader)?,
            };
            let stderr = match stderr_bytes {
                Some(bytes) => bytes,
                None => receive_pipe_reader(&stderr_reader)?,
            };
            return Ok(CommandOutput {
                status,
                stdout,
                stderr,
            });
        }

        thread::sleep(Duration::from_millis(10));
    }
}

fn command_output_limit_bytes() -> usize {
    std::env::var(COMMAND_OUTPUT_LIMIT_BYTES_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_COMMAND_OUTPUT_LIMIT_BYTES)
}

fn spawn_pipe_reader<R: Read + Send + 'static>(
    pipe: R,
    stream: &'static str,
    output_limit: usize,
) -> Receiver<io::Result<Vec<u8>>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(read_pipe_bounded(pipe, stream, output_limit));
    });
    receiver
}

fn read_pipe_bounded<R: Read>(
    mut pipe: R,
    stream: &'static str,
    output_limit: usize,
) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(output_limit.min(8 * 1024));
    let mut chunk = [0_u8; 8 * 1024];
    loop {
        let count = pipe.read(&mut chunk)?;
        if count == 0 {
            return Ok(bytes);
        }
        if bytes.len().saturating_add(count) > output_limit {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!(
                    "subprocess {stream} exceeded output limit of {output_limit} bytes"
                ),
            ));
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
}

fn poll_pipe_reader(
    receiver: &Receiver<io::Result<Vec<u8>>>,
    bytes: &mut Option<Vec<u8>>,
) -> io::Result<()> {
    if bytes.is_some() {
        return Ok(());
    }
    match receiver.try_recv() {
        Ok(result) => {
            *bytes = Some(result?);
            Ok(())
        }
        Err(TryRecvError::Empty) => Ok(()),
        Err(TryRecvError::Disconnected) => Err(io::Error::new(
            io::ErrorKind::Other,
            "subprocess output reader disconnected",
        )),
    }
}

fn receive_pipe_reader(receiver: &Receiver<io::Result<Vec<u8>>>) -> io::Result<Vec<u8>> {
    receiver.recv().map_err(|_| {
        io::Error::new(
            io::ErrorKind::Other,
            "subprocess output reader disconnected",
        )
    })?
}

fn terminate_child(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn build_command(command_name: &str, args: &[String]) -> Command {
    #[cfg(windows)]
    {
        return build_windows_command(command_name, args);
    }

    #[cfg(not(windows))]
    {
        let mut command = Command::new(command_name);
        command.args(args);
        command
    }
}

#[cfg(windows)]
fn build_windows_command(command_name: &str, args: &[String]) -> Command {
    let extension = Path::new(command_name)
        .extension()
        .and_then(OsStr::to_str)
        .map(|value| value.to_ascii_lowercase());

    match extension.as_deref() {
        Some("cmd") | Some("bat") => {
            let mut command =
                Command::new(std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into()));
            command
                .arg("/d")
                .arg("/s")
                .arg("/c")
                .arg(command_name)
                .args(args);
            command
        }
        Some("ps1") => {
            let mut command = Command::new("powershell.exe");
            command
                .arg("-NoLogo")
                .arg("-NoProfile")
                .arg("-ExecutionPolicy")
                .arg("Bypass")
                .arg("-File")
                .arg(command_name)
                .args(args);
            command
        }
        _ => {
            let mut command = Command::new(command_name);
            command.args(args);
            command
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        execute_command, read_pipe_bounded, resolve_shell_argv_for_platform, ShellPlatform,
    };

    #[test]
    fn bounded_pipe_reader_preserves_raw_bytes_at_limit() {
        let bytes = vec![0xff, 0x00, b'a', b'b'];
        let output = read_pipe_bounded(std::io::Cursor::new(bytes.clone()), "stdout", 4).unwrap();
        assert_eq!(output, bytes);
    }

    #[test]
    fn bounded_pipe_reader_rejects_limit_plus_one() {
        let error = read_pipe_bounded(std::io::Cursor::new(b"12345"), "stderr", 4)
            .expect_err("oversized pipe should fail");
        assert!(error.to_string().contains("stderr exceeded output limit"));
    }

    #[test]
    fn rejects_missing_command() {
        let error = execute_command(&[]).unwrap_err();
        assert_eq!(
            error.to_string(),
            "usage: omx-sparkshell <command> [args...]"
        );
    }

    #[test]
    fn posix_shell_mode_uses_bash_lc() {
        assert_eq!(
            resolve_shell_argv_for_platform("printf ok", ShellPlatform::Posix, |_| false),
            ["bash", "-lc", "printf ok"]
        );
    }

    #[test]
    fn windows_shell_mode_prefers_pwsh() {
        assert_eq!(
            resolve_shell_argv_for_platform("Write-Output ok", ShellPlatform::Windows, |name| {
                name == "pwsh"
            }),
            [
                "pwsh",
                "-NoLogo",
                "-NoProfile",
                "-Command",
                "Write-Output ok"
            ]
        );
    }

    #[test]
    fn windows_shell_mode_falls_back_to_windows_powershell() {
        assert_eq!(
            resolve_shell_argv_for_platform("Write-Output ok", ShellPlatform::Windows, |name| {
                name == "powershell.exe"
            }),
            [
                "powershell.exe",
                "-NoLogo",
                "-NoProfile",
                "-Command",
                "Write-Output ok"
            ]
        );
    }

    #[test]
    fn windows_shell_mode_uses_minimal_cmd_fallback() {
        assert_eq!(
            resolve_shell_argv_for_platform("echo ok", ShellPlatform::Windows, |_| false),
            ["cmd.exe", "/d", "/s", "/c", "echo ok"]
        );
    }
}
