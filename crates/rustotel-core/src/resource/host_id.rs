// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `_get_host_id` of `sdk/resources/__init__.py` (opentelemetry-python 1.45.3): the machine id
//! behind `host.id`, per platform and in the stock order. Everything the lookup touches (the
//! platform name, files, commands) goes through [`Host`], so it can be exercised without the
//! platform it describes.
//!
//! Deviation: Windows (`MachineGuid` of `HKLM\SOFTWARE\Microsoft\Cryptography`) needs the registry
//! API, which `std` does not have and `#![forbid(unsafe_code)]` rules out; [`System`] takes the
//! stock branch for an interpreter without `winreg` (a debug message, no `host.id`).

use super::detectors::{DetectionError, HOST_ID, LOGGER};
use crate::diag::{self, Level};
use crate::env::py_strip;
use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const LINUX_MACHINE_ID_PATHS: [&str; 2] = ["/etc/machine-id", "/var/lib/dbus/machine-id"];
const BSD_HOSTID_PATH: &str = "/etc/hostid";
const BSD_KENV_COMMAND: [&str; 3] = ["/bin/kenv", "-q", "smbios.system.uuid"];
const MACOS_IOREG_COMMAND: [&str; 4] = ["/usr/sbin/ioreg", "-rd1", "-c", "IOPlatformExpertDevice"];
const COMMAND_TIMEOUT: Duration = Duration::from_secs(2);

/// Why a command produced no output.
pub(super) enum CommandFailure {
    /// `subprocess.CalledProcessError` / `FileNotFoundError`: the lookup finds no id, quietly.
    Unavailable(String),
    /// Anything else (a timeout, another spawn error, undecodable output): the lookup fails.
    Failed(DetectionError),
}

/// The platform the machine id is read from.
pub(super) trait Host {
    /// `platform.system()`.
    fn system(&self) -> &str;
    /// `open(path, encoding="utf8").read()`.
    fn read_file(&self, path: &str) -> io::Result<String>;
    /// `subprocess.run(command, capture_output=True, text=True, timeout=2, check=True).stdout`.
    fn run(&self, command: &[&str]) -> Result<String, CommandFailure>;
    /// `MachineGuid` of `HKLM\SOFTWARE\Microsoft\Cryptography`; `Ok(None)` when the registry is
    /// not available or the value is empty.
    fn windows_machine_guid(&self) -> Result<Option<String>, DetectionError>;
}

/// The machine `std` can see.
pub(super) struct System;

impl Host for System {
    fn system(&self) -> &str {
        match std::env::consts::OS {
            "linux" => "Linux",
            "macos" => "Darwin",
            "windows" => "Windows",
            "freebsd" => "FreeBSD",
            "netbsd" => "NetBSD",
            "openbsd" => "OpenBSD",
            "dragonfly" => "DragonFly",
            other => other,
        }
    }

    fn read_file(&self, path: &str) -> io::Result<String> {
        std::fs::read_to_string(path)
    }

    fn run(&self, command: &[&str]) -> Result<String, CommandFailure> {
        run_command(command, COMMAND_TIMEOUT)
    }

    fn windows_machine_guid(&self) -> Result<Option<String>, DetectionError> {
        debug(&format!("winreg is unavailable, cannot detect {HOST_ID}"));
        Ok(None)
    }
}

fn debug(message: &str) {
    diag::log(Level::Debug, LOGGER, message);
}

fn failed(message: impl std::fmt::Display) -> CommandFailure {
    CommandFailure::Failed(DetectionError::new(message.to_string()))
}

/// `subprocess.run` with `check=True`, a timeout and captured output, on `std::process`.
pub(super) fn run_command(command: &[&str], timeout: Duration) -> Result<String, CommandFailure> {
    let program = command[0];
    let mut child = Command::new(program)
        .args(&command[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => CommandFailure::Unavailable(error.to_string()),
            _ => failed(error),
        })?;
    let deadline = Instant::now() + timeout;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| failed("no stdout pipe"))?;
    let (sender, receiver) = mpsc::channel();
    let reader = std::thread::Builder::new()
        .name("OtelHostIdReader".into())
        .spawn(move || {
            let mut output = Vec::new();
            let _ = sender.send(stdout.read_to_end(&mut output).map(|_| output));
        });
    if let Err(error) = reader {
        let _ = child.kill();
        let _ = child.wait();
        return Err(failed(error));
    }
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(failed(format!(
                    "Command '{program}' timed out after {} seconds",
                    timeout.as_secs()
                )));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(error) => return Err(failed(error)),
        }
    };
    if !status.success() {
        return Err(CommandFailure::Unavailable(format!(
            "Command '{program}' returned non-zero exit status: {status}"
        )));
    }
    let output = receiver
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| {
            failed(format!(
                "Command '{program}' timed out after {} seconds",
                timeout.as_secs()
            ))
        })?
        .map_err(failed)?;
    String::from_utf8(output).map_err(failed)
}

/// `_read_machine_id_file`: the stripped content, `None` when the file is unreadable or empty.
fn read_machine_id_file(host: &dyn Host, path: &str) -> Result<Option<String>, DetectionError> {
    match host.read_file(path) {
        Ok(text) => Ok(Some(py_strip(&text).to_owned()).filter(|id| !id.is_empty())),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            Err(DetectionError::new(error.to_string()))
        }
        Err(error) => {
            debug(&format!("Failed to read {path}: {error}"));
            Ok(None)
        }
    }
}

/// `_run_command`: the output, `""` when the command is missing or exits non-zero.
fn run_command_or_empty(host: &dyn Host, command: &[&str]) -> Result<String, DetectionError> {
    match host.run(command) {
        Ok(output) => Ok(output),
        Err(CommandFailure::Unavailable(reason)) => {
            debug(&format!("Failed to run {}: {reason}", command[0]));
            Ok(String::new())
        }
        Err(CommandFailure::Failed(error)) => Err(error),
    }
}

fn linux_machine_id(host: &dyn Host) -> Result<Option<String>, DetectionError> {
    for path in LINUX_MACHINE_ID_PATHS {
        if let Some(id) = read_machine_id_file(host, path)? {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn bsd_machine_id(host: &dyn Host) -> Result<Option<String>, DetectionError> {
    if let Some(id) = read_machine_id_file(host, BSD_HOSTID_PATH)? {
        return Ok(Some(id));
    }
    let output = run_command_or_empty(host, &BSD_KENV_COMMAND)?;
    Ok(Some(py_strip(&output).to_owned()).filter(|id| !id.is_empty()))
}

fn macos_machine_id(host: &dyn Host) -> Result<Option<String>, DetectionError> {
    let output = run_command_or_empty(host, &MACOS_IOREG_COMMAND)?;
    Ok(output.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        if py_strip(key).trim_matches('"') != "IOPlatformUUID" {
            return None;
        }
        Some(py_strip(value).trim_matches('"').to_owned()).filter(|id| !id.is_empty())
    }))
}

/// `_get_host_id()`: `Ok(None)` when the platform has no readable machine id or is not
/// supported, `Err` for the failures that the SDK does not swallow (a command timeout, undecodable
/// output, a registry error).
pub(super) fn host_id(host: &dyn Host) -> Result<Option<String>, DetectionError> {
    match host.system() {
        "Linux" => linux_machine_id(host),
        "Darwin" => macos_machine_id(host),
        "Windows" => host.windows_machine_guid(),
        system if system == "DragonFly" || system.ends_with("BSD") => bsd_machine_id(host),
        system => {
            debug(&format!(
                "Unsupported OS type for {HOST_ID} detection: {system}"
            ));
            Ok(None)
        }
    }
}
