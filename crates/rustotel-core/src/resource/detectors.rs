// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! The resource detectors of `sdk/resources/__init__.py` (opentelemetry-python 1.45.3) that
//! need only `std`: `otel`, `process`, `os`, `host` and `service_instance`, plus
//! `get_aggregated_resources`, `_build_resource_detectors` and
//! `OTEL_EXPERIMENTAL_RESOURCE_DETECTORS`.
//!
//! Deviations: detectors of third-party packages (Python entry points) cannot exist, so an
//! unknown detector name is logged and skipped; `process.*` values that Python reads from the
//! interpreter (`sys.executable`, `sys.orig_argv`, ...) come from [`ProcessInfo`], which an
//! embedder may replace with [`set_process_info`]; `os` and `host` read `/proc` and `/etc` on
//! Linux and ask `/usr/bin/uname` elsewhere on Unix, where Python calls `platform` and `socket`
//! (std has no `uname` or `gethostname`, and the crate has no dependencies and forbids `unsafe`);
//! `host.id` is not read on Windows (no registry access in `std`).

use super::host_id::{host_id, Host, System};
use super::{Resource, SERVICE_INSTANCE_ID, SERVICE_NAME};
use crate::diag;
use crate::entropy::random_bytes;
use crate::env::{process_env, py_strip};
use crate::guard::{catch, lock, read, write};
use crate::value::Value;
use std::fmt;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

pub(super) const LOGGER: &str = "opentelemetry.sdk.resources";

/// Comma-separated `key=value` resource attributes, URL-encoded values.
pub const OTEL_RESOURCE_ATTRIBUTES: &str = "OTEL_RESOURCE_ATTRIBUTES";
/// Value of `service.name`; wins over the one in [`OTEL_RESOURCE_ATTRIBUTES`].
pub const OTEL_SERVICE_NAME: &str = "OTEL_SERVICE_NAME";
/// Comma-separated detector names, see [`build_resource_detectors`].
pub const OTEL_EXPERIMENTAL_RESOURCE_DETECTORS: &str = "OTEL_EXPERIMENTAL_RESOURCE_DETECTORS";

pub(super) const PROCESS_PID: &str = "process.pid";
pub(super) const PROCESS_PARENT_PID: &str = "process.parent_pid";
pub(super) const PROCESS_EXECUTABLE_NAME: &str = "process.executable.name";
pub(super) const PROCESS_EXECUTABLE_PATH: &str = "process.executable.path";
pub(super) const PROCESS_COMMAND: &str = "process.command";
pub(super) const PROCESS_COMMAND_LINE: &str = "process.command_line";
pub(super) const PROCESS_COMMAND_ARGS: &str = "process.command_args";
pub(super) const PROCESS_OWNER: &str = "process.owner";
pub(super) const PROCESS_RUNTIME_NAME: &str = "process.runtime.name";
pub(super) const PROCESS_RUNTIME_VERSION: &str = "process.runtime.version";
pub(super) const PROCESS_RUNTIME_DESCRIPTION: &str = "process.runtime.description";
pub(super) const OS_TYPE: &str = "os.type";
#[cfg_attr(
    not(target_os = "linux"),
    allow(
        dead_code,
        reason = "only the Linux detector reports os.version; the tests use it everywhere"
    )
)]
pub(super) const OS_VERSION: &str = "os.version";
pub(super) const HOST_NAME: &str = "host.name";
pub(super) const HOST_ARCH: &str = "host.arch";
pub(super) const HOST_ID: &str = "host.id";

/// `get_aggregated_resources(..., timeout=5)`: how long each detector may take.
pub const DETECTOR_TIMEOUT: Duration = Duration::from_secs(5);

/// The failure of a [`ResourceDetector`]: the Rust form of the exception a Python detector
/// raises.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectionError {
    message: String,
}

impl DetectionError {
    /// An error with the text that the SDK's warning prints.
    pub fn new(message: impl Into<String>) -> Self {
        DetectionError {
            message: message.into(),
        }
    }
}

impl From<&str> for DetectionError {
    fn from(message: &str) -> Self {
        DetectionError::new(message)
    }
}

impl From<String> for DetectionError {
    fn from(message: String) -> Self {
        DetectionError::new(message)
    }
}

impl fmt::Display for DetectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DetectionError {}

/// `ResourceDetector`: reports attributes about the environment the process runs in.
///
/// `detect` MUST NOT call [`Resource::create`] (it runs the detectors: infinite recursion);
/// build the result with [`Resource::new`].
pub trait ResourceDetector: Send + Sync {
    /// Detects the resource. A panic is treated like an `Err`.
    fn detect(&self) -> Result<Resource, DetectionError>;

    /// `raise_on_error`: when `true`, a failure aborts [`get_aggregated_resources`] with that
    /// error instead of being logged and skipped.
    fn raise_on_error(&self) -> bool {
        false
    }

    /// `is_process_dependent()`: the result changes in a forked child, so it is detected again
    /// by [`Resource::process_dependent`].
    fn is_process_dependent(&self) -> bool {
        false
    }

    /// What `%s` of the detector prints in the SDK's warnings: the type name by default.
    fn name(&self) -> &str {
        let type_name = std::any::type_name::<Self>();
        type_name.rsplit("::").next().unwrap_or(type_name)
    }
}

fn string_attribute(key: &str, value: impl Into<String>) -> (String, Value) {
    (key.to_owned(), Value::String(value.into()))
}

/// `urllib.parse.unquote(s)` (UTF-8, `errors="replace"`): runs of ASCII characters are
/// percent-decoded to bytes and decoded together; non-ASCII characters pass through.
pub fn unquote(s: &str) -> String {
    if !s.contains('%') {
        return s.to_owned();
    }
    fn hex_digit(b: u8) -> Option<u8> {
        char::from(b)
            .to_digit(16)
            .and_then(|digit| u8::try_from(digit).ok())
    }
    let mut out = String::with_capacity(s.len());
    let mut run: Vec<u8> = Vec::new();
    let bytes = s.as_bytes();
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        if !c.is_ascii() {
            out.push_str(&String::from_utf8_lossy(&run));
            run.clear();
            out.push(c);
            continue;
        }
        if c == '%' {
            let escaped = bytes
                .get(i + 1)
                .zip(bytes.get(i + 2))
                .and_then(|(&high, &low)| Some(hex_digit(high)? * 16 + hex_digit(low)?));
            if let Some(byte) = escaped {
                run.push(byte);
                chars.next();
                chars.next();
                continue;
            }
        }
        // ASCII (the other branch continued): the cast is exact
        run.push(c as u8);
    }
    out.push_str(&String::from_utf8_lossy(&run));
    out
}

/// `OTELResourceDetector`: `OTEL_RESOURCE_ATTRIBUTES` and `OTEL_SERVICE_NAME`.
pub struct OtelResourceDetector;

impl ResourceDetector for OtelResourceDetector {
    fn detect(&self) -> Result<Resource, DetectionError> {
        let mut attributes: Vec<(String, Value)> = Vec::new();
        let mut put =
            |key: String, value: String| match attributes.iter_mut().find(|(k, _)| *k == key) {
                Some(slot) => slot.1 = Value::String(value),
                None => attributes.push((key, Value::String(value))),
            };
        let items = process_env(OTEL_RESOURCE_ATTRIBUTES).filter(|items| !items.is_empty());
        for item in items.iter().flat_map(|items| items.split(',')) {
            match item.split_once('=') {
                Some((key, value)) => put(py_strip(key).to_owned(), unquote(py_strip(value))),
                None => diag::warn(
                    LOGGER,
                    &format!("Invalid key value resource attribute pair {item}: not enough values to unpack (expected 2, got 1)"),
                ),
            }
        }
        if let Some(name) = process_env(OTEL_SERVICE_NAME).filter(|name| !name.is_empty()) {
            put(SERVICE_NAME.to_owned(), name);
        }
        Ok(Resource::new(attributes, None))
    }
}

/// What [`ProcessResourceDetector`] reports about the runtime of the host language. The
/// default is derived from `std`; a language binding replaces it with the values of its own
/// interpreter (`sys.executable`, `sys.version`, `sys.orig_argv`, ...) through
/// [`set_process_info`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessInfo {
    /// `process.runtime.description`.
    pub runtime_description: String,
    /// `process.runtime.name`.
    pub runtime_name: String,
    /// `process.runtime.version`.
    pub runtime_version: String,
    /// `sys.executable`, `""` when unknown: `process.executable.path` as it is,
    /// `process.executable.name` as its basename, and the `:<basename>` suffix of the default
    /// `service.name`.
    pub executable: String,
    /// `process.command`: `sys.orig_argv[0]`, `""` when empty.
    pub command: String,
    /// `sys.orig_argv`.
    pub command_args: Vec<String>,
}

impl ProcessInfo {
    /// The values `std` can provide: `current_exe` and `args`. The runtime is this crate;
    /// without a build script the compiler version is unknown, so the declared MSRV stands in
    /// for `process.runtime.version`.
    pub fn from_std() -> Self {
        let command_args: Vec<String> = std::env::args_os()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        ProcessInfo {
            runtime_description: format!("rustotel-core {}", env!("CARGO_PKG_VERSION")),
            runtime_name: "rust".into(),
            runtime_version: option_env!("CARGO_PKG_RUST_VERSION")
                .unwrap_or("unknown")
                .into(),
            executable: std::env::current_exe()
                .map(|exe| exe.to_string_lossy().into_owned())
                .unwrap_or_default(),
            command: command_args.first().cloned().unwrap_or_default(),
            command_args,
        }
    }
}

pub(super) static PROCESS_INFO: RwLock<Option<ProcessInfo>> = RwLock::new(None);

/// Overrides what the `process` detector reports, for every later detection.
pub fn set_process_info(info: ProcessInfo) {
    *write(&PROCESS_INFO) = Some(info);
}

/// `os.path.basename`: what follows the last path separator.
pub(super) fn basename(path: &str) -> &str {
    path.rsplit(['/', std::path::MAIN_SEPARATOR])
        .next()
        .unwrap_or(path)
}

pub(super) fn process_info() -> ProcessInfo {
    read(&PROCESS_INFO)
        .clone()
        .unwrap_or_else(ProcessInfo::from_std)
}

/// `ProcessResourceDetector`: pid, parent pid, owner, executable, command and the runtime.
#[derive(Default)]
pub struct ProcessResourceDetector {
    /// `ProcessResourceDetector(include_command_args=...)`: also report `process.command_line`
    /// and `process.command_args` (they may carry secrets).
    pub include_command_args: bool,
}

impl ResourceDetector for ProcessResourceDetector {
    fn is_process_dependent(&self) -> bool {
        true
    }

    fn detect(&self) -> Result<Resource, DetectionError> {
        let info = process_info();
        let mut attributes = vec![
            string_attribute(PROCESS_RUNTIME_DESCRIPTION, info.runtime_description),
            string_attribute(PROCESS_RUNTIME_NAME, info.runtime_name),
            string_attribute(PROCESS_RUNTIME_VERSION, info.runtime_version),
            (
                PROCESS_PID.to_owned(),
                Value::Int(i64::from(std::process::id())),
            ),
            string_attribute(PROCESS_EXECUTABLE_NAME, basename(&info.executable)),
            string_attribute(PROCESS_EXECUTABLE_PATH, info.executable),
            string_attribute(PROCESS_COMMAND, info.command),
        ];
        if self.include_command_args {
            attributes.push(string_attribute(
                PROCESS_COMMAND_LINE,
                info.command_args.join(" "),
            ));
            attributes.push((
                PROCESS_COMMAND_ARGS.to_owned(),
                Value::Array(info.command_args.into_iter().map(Value::String).collect()),
            ));
        }
        #[cfg(unix)]
        attributes.push((
            PROCESS_PARENT_PID.to_owned(),
            Value::Int(i64::from(std::os::unix::process::parent_id())),
        ));
        if let Some(owner) = current_username() {
            attributes.push(string_attribute(PROCESS_OWNER, owner));
        }
        Ok(Resource::new(attributes, None))
    }
}

/// `psutil.Process().username()` (`getpwuid(uid).pw_name`) from `/proc/self/status` and
/// `/etc/passwd`; `None` where that is not available.
#[cfg(target_os = "linux")]
pub(super) fn current_username() -> Option<String> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let uid = status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))?
        .split_whitespace()
        .next()?;
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        let _password = fields.next()?;
        (fields.next()? == uid).then(|| name.to_owned())
    })
}

#[cfg(not(target_os = "linux"))]
fn current_username() -> Option<String> {
    None
}

/// `OsResourceDetector.detect` on the values of `platform.system()`, `platform.release()` and
/// `platform.version()`: Windows and Solaris (`SunOS`, reported as `solaris`) use the version,
/// everything else the release.
#[cfg_attr(
    not(target_os = "linux"),
    allow(
        dead_code,
        reason = "only the Linux detector calls it; the tests use it everywhere"
    )
)]
pub(super) fn os_attributes(system: &str, release: &str, version: &str) -> Vec<(String, Value)> {
    let mut os_type = system.to_lowercase();
    let mut os_version = release;
    if os_type == "windows" {
        os_version = version;
    } else if os_type == "sunos" {
        os_type = "solaris".to_owned();
        os_version = version;
    }
    vec![
        string_attribute(OS_TYPE, os_type),
        string_attribute(OS_VERSION, os_version),
    ]
}

/// `OsResourceDetector`: `os.type` and `os.version`. Linux reads `uname` through `/proc`; on
/// other platforms only `os.type` is reported (std has no `uname`).
pub struct OsResourceDetector;

impl ResourceDetector for OsResourceDetector {
    fn detect(&self) -> Result<Resource, DetectionError> {
        Ok(Resource::new(platform_os_attributes(), None))
    }
}

#[cfg(target_os = "linux")]
fn platform_os_attributes() -> Vec<(String, Value)> {
    let read_proc = |path: &str| {
        std::fs::read_to_string(path)
            .ok()
            .map(|text| text.trim_end_matches('\n').to_owned())
    };
    let system = read_proc("/proc/sys/kernel/ostype").unwrap_or_else(|| "Linux".into());
    match read_proc("/proc/sys/kernel/osrelease") {
        Some(release) => os_attributes(
            &system,
            &release,
            &read_proc("/proc/sys/kernel/version").unwrap_or_default(),
        ),
        None => vec![string_attribute(OS_TYPE, system.to_lowercase())],
    }
}

/// One field of `/usr/bin/uname` (`-s` system, `-r` release, `-v` version, `-n` node name): the
/// values of `platform.system()`, `platform.release()`, `platform.version()` and
/// `socket.gethostname()` on macOS and the BSDs. An absolute path, so no `PATH` lookup.
/// `None` when the tool is missing, fails or prints nothing.
#[cfg_attr(
    target_os = "linux",
    allow(
        dead_code,
        reason = "Linux reads /proc; the tests exercise this everywhere"
    )
)]
pub(super) fn uname(flag: &str) -> Option<String> {
    let output = std::process::Command::new("/usr/bin/uname")
        .arg(flag)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    Some(text.trim_end_matches('\n').to_owned()).filter(|text| !text.is_empty())
}

#[cfg(not(target_os = "linux"))]
fn platform_os_attributes() -> Vec<(String, Value)> {
    if let (Some(system), Some(release)) = (uname("-s"), uname("-r")) {
        return os_attributes(&system, &release, &uname("-v").unwrap_or_default());
    }
    let os_type = match std::env::consts::OS {
        "macos" => "darwin",
        "solaris" | "illumos" => "solaris",
        other => other,
    };
    vec![string_attribute(OS_TYPE, os_type)]
}

/// `_HostResourceDetector.detect` on `socket.gethostname()` and `platform.machine()`.
pub(super) fn host_attributes(hostname: &str, machine: &str) -> Vec<(String, Value)> {
    vec![
        string_attribute(HOST_NAME, hostname),
        string_attribute(HOST_ARCH, machine),
    ]
}

/// `socket.gethostname()`: the kernel's or the system's hostname file on Linux, `uname -n`
/// elsewhere, then the conventional environment variables.
fn hostname() -> Option<String> {
    let from_system = || {
        #[cfg(target_os = "linux")]
        {
            let non_empty =
                |text: String| Some(text.trim().to_owned()).filter(|text| !text.is_empty());
            ["/proc/sys/kernel/hostname", "/etc/hostname"]
                .iter()
                .find_map(|path| std::fs::read_to_string(path).ok().and_then(non_empty))
        }
        #[cfg(not(target_os = "linux"))]
        {
            uname("-n")
        }
    };
    from_system()
        .or_else(|| process_env("HOSTNAME").filter(|name| !name.is_empty()))
        .or_else(|| process_env("COMPUTERNAME").filter(|name| !name.is_empty()))
}

/// `platform.machine()` spelled like CPython does on the common platforms.
fn machine() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "arm64",
        ("windows", "x86_64") => "AMD64",
        ("windows", "aarch64") => "ARM64",
        (_, "x86") => "i686",
        (_, "arm") => "armv7l",
        (_, arch) => arch,
    }
}

/// `_HostResourceDetector`: `host.name` (`socket.gethostname()`), `host.arch`
/// (`platform.machine()`) and `host.id` (the machine id). Fails when the host
/// name cannot be determined; a failing `host.id` lookup is logged and costs only that attribute.
#[derive(Default)]
pub struct HostResourceDetector {
    /// `_HostResourceDetector(raise_on_error=...)`: a failing `host.id` lookup also fails the
    /// detector.
    pub raise_on_error: bool,
}

impl HostResourceDetector {
    pub(super) fn detect_on(&self, host: &dyn Host) -> Result<Resource, DetectionError> {
        let hostname = hostname().ok_or("unable to determine the host name")?;
        let mut attributes = host_attributes(&hostname, machine());
        match host_id(host) {
            Ok(Some(id)) => attributes.push(string_attribute(HOST_ID, id)),
            Ok(None) => {}
            Err(error) => {
                diag::warn(LOGGER, &format!("Failed to detect {HOST_ID}: {error}"));
                if self.raise_on_error {
                    return Err(error);
                }
            }
        }
        Ok(Resource::new(attributes, None))
    }
}

impl ResourceDetector for HostResourceDetector {
    fn detect(&self) -> Result<Resource, DetectionError> {
        self.detect_on(&System)
    }

    fn raise_on_error(&self) -> bool {
        self.raise_on_error
    }
}

/// The instance id and the pid it was generated for.
pub(super) static SERVICE_INSTANCE_ID_CACHE: Mutex<Option<(String, u32)>> = Mutex::new(None);

/// `str(uuid.uuid4())`.
fn uuid4() -> String {
    let mut bytes = random_bytes::<16>();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let n = u128::from_be_bytes(bytes);
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        n >> 96,
        (n >> 80) & 0xffff,
        (n >> 64) & 0xffff,
        (n >> 48) & 0xffff,
        n & 0xffff_ffff_ffff
    )
}

/// `ServiceInstanceIdResourceDetector`: one uuid4 per process, regenerated after a pid change
/// (fork), shared by every detector instance.
pub struct ServiceInstanceIdResourceDetector;

impl ResourceDetector for ServiceInstanceIdResourceDetector {
    fn is_process_dependent(&self) -> bool {
        true
    }

    fn detect(&self) -> Result<Resource, DetectionError> {
        let pid = std::process::id();
        let mut cache = lock(&SERVICE_INSTANCE_ID_CACHE);
        let id = match cache.as_ref() {
            Some((id, cached_pid)) if *cached_pid == pid => id.clone(),
            _ => {
                let id = uuid4();
                *cache = Some((id.clone(), pid));
                id
            }
        };
        drop(cache);
        Ok(Resource::new(
            vec![string_attribute(SERVICE_INSTANCE_ID, id)],
            None,
        ))
    }
}

/// The detectors the SDK registers as `opentelemetry_resource_detector` entry points, sorted:
/// `*` expands in this order.
const REGISTERED: [&str; 5] = ["host", "os", "otel", "process", "service_instance"];

pub(super) fn detector_by_name(name: &str) -> Option<Arc<dyn ResourceDetector>> {
    match name {
        "otel" => Some(Arc::new(OtelResourceDetector)),
        "process" => Some(Arc::new(ProcessResourceDetector::default())),
        "os" => Some(Arc::new(OsResourceDetector)),
        "host" => Some(Arc::new(HostResourceDetector::default())),
        "service_instance" => Some(Arc::new(ServiceInstanceIdResourceDetector)),
        _ => None,
    }
}

/// The detector names `Resource.create` runs, in order: `service_instance` first unless it is
/// configured, then the configured ones, then `otel` unless it is configured. `*` expands to the
/// registered detectors that are not listed otherwise, except `otel`.
pub(super) fn detector_names(configured: &str) -> Vec<String> {
    let configured: Vec<&str> = configured
        .split(',')
        .map(py_strip)
        .filter(|name| !name.is_empty())
        .collect();
    let service_instance =
        (!configured.contains(&"service_instance")).then_some("service_instance");
    let mut names: Vec<String> = Vec::new();
    for name in service_instance
        .into_iter()
        .chain(configured)
        .chain(["otel"])
    {
        if !names.iter().any(|existing| existing == name) {
            names.push(name.to_owned());
        }
    }
    if let Some(star) = names.iter().position(|name| name == "*") {
        let expansion: Vec<String> = REGISTERED
            .iter()
            .filter(|name| **name != "otel" && !names.iter().any(|listed| listed == **name))
            .map(|name| (*name).to_owned())
            .collect();
        names.splice(star..=star, expansion);
    }
    names
}

/// `_build_resource_detectors()`: the ordered detector list for `Resource.create`, from
/// `OTEL_EXPERIMENTAL_RESOURCE_DETECTORS`. Unknown names log an error and are skipped.
pub fn build_resource_detectors() -> Vec<Arc<dyn ResourceDetector>> {
    let configured = process_env(OTEL_EXPERIMENTAL_RESOURCE_DETECTORS).unwrap_or_default();
    detector_names(&configured)
        .iter()
        .filter_map(|name| {
            let detector = detector_by_name(name);
            if detector.is_none() {
                diag::error(
                    LOGGER,
                    &format!("Failed to load resource detector '{name}', skipping"),
                );
            }
            detector
        })
        .collect()
}

/// What one detector thread reports: its result, or the message of its panic.
type Detected = Result<Result<Resource, DetectionError>, String>;

/// Joins the detector threads when it is dropped, however the aggregation ends
/// (`executor.shutdown(wait=True)`).
#[derive(Default)]
struct Workers(Vec<std::thread::JoinHandle<()>>);

impl Drop for Workers {
    fn drop(&mut self) {
        for worker in self.0.drain(..) {
            let _ = worker.join();
        }
    }
}

/// Starts `detector` on its own thread (inline when no thread can be spawned).
fn start_detection(
    detector: &Arc<dyn ResourceDetector>,
    workers: &mut Workers,
) -> mpsc::Receiver<Detected> {
    let (sender, receiver) = mpsc::channel();
    let thread_detector = detector.clone();
    let thread_sender = sender.clone();
    let spawned = std::thread::Builder::new()
        .name("OtelResourceDetector".into())
        .spawn(move || {
            let _ = thread_sender.send(catch(|| thread_detector.detect()));
        });
    match spawned {
        Ok(worker) => workers.0.push(worker),
        Err(_) => {
            let _ = sender.send(catch(|| detector.detect()));
        }
    }
    receiver
}

/// Applies the failure policy of `get_aggregated_resources` to one detector outcome.
fn resolve(
    detector: &dyn ResourceDetector,
    outcome: Result<Detected, mpsc::RecvTimeoutError>,
    timeout: Duration,
) -> Result<Resource, DetectionError> {
    let failure = match outcome {
        Ok(Ok(Ok(resource))) => return Ok(resource),
        Ok(Ok(Err(error))) => error,
        Ok(Err(panic_message)) => DetectionError::new(panic_message),
        Err(_) => {
            let took_longer = format!(
                "Detector {} took longer than {} seconds",
                detector.name(),
                timeout.as_secs()
            );
            if detector.raise_on_error() {
                return Err(DetectionError::new(took_longer));
            }
            diag::warn(LOGGER, &format!("{took_longer}, skipping"));
            return Ok(Resource::empty());
        }
    };
    if detector.raise_on_error() {
        return Err(failure);
    }
    diag::warn(
        LOGGER,
        &format!(
            "Exception {failure} in detector {}, ignoring",
            detector.name()
        ),
    );
    Ok(Resource::empty())
}

/// `get_aggregated_resources(detectors, initial_resource, timeout)`: every detector runs on its
/// own thread, results are merged in list order onto `initial_resource` (`None` means
/// `Resource.create()`). A detector that fails, panics or exceeds `timeout` is skipped with a
/// warning, unless it has `raise_on_error`: then that error is returned. The call returns only
/// after every detector thread has finished, so a detector that never returns blocks it.
pub fn get_aggregated_resources(
    detectors: &[Arc<dyn ResourceDetector>],
    initial_resource: Option<Resource>,
    timeout: Duration,
) -> Result<Resource, DetectionError> {
    let mut merged = initial_resource.unwrap_or_else(|| Resource::create(Vec::new(), None));
    let mut workers = Workers::default();
    let pending: Vec<_> = detectors
        .iter()
        .map(|detector| start_detection(detector, &mut workers))
        .collect();
    for (detector, receiver) in detectors.iter().zip(pending) {
        let detected = resolve(&**detector, receiver.recv_timeout(timeout), timeout)?;
        merged = merged.merge(&detected);
    }
    Ok(merged)
}

/// `_get_process_dependent_resource()` over an explicit detector list: the merge of the process
/// dependent detectors onto the empty resource.
pub(super) fn process_dependent_resource(detectors: &[Arc<dyn ResourceDetector>]) -> Resource {
    let process_dependent: Vec<_> = detectors
        .iter()
        .filter(|detector| detector.is_process_dependent())
        .cloned()
        .collect();
    get_aggregated_resources(
        &process_dependent,
        Some(Resource::empty()),
        DETECTOR_TIMEOUT,
    )
    .unwrap_or_else(|_| Resource::empty())
}
