// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Diagnostics: the replacement of the `logging` calls of the Python SDK.
//!
//! Every message goes through [`warn`], [`error`] or [`log`], which forward to one process-wide
//! [`Handler`]. Without a handler, messages above debug level go to stderr; the Python bindings
//! install a handler that forwards to `logging.getLogger(<logger name>)`. [`capture`] diverts
//! the messages of the current thread, the equivalent of `unittest`'s `assertLogs`.

use std::cell::RefCell;
use std::sync::OnceLock;

/// Severity of a diagnostic, the subset of the Python `logging` levels the SDK uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// `logging.DEBUG`: dropped by the default handler.
    Debug,
    /// `logging.INFO`.
    Info,
    /// `logging.WARNING`.
    Warning,
    /// `logging.ERROR`.
    Error,
}

/// Receives every diagnostic as `(level, logger name, message)`. The logger name is the Python
/// logger the message belongs to (`opentelemetry.attributes`, `opentelemetry.sdk.trace`, ...).
pub type Handler = Box<dyn Fn(Level, &str, &str) + Send + Sync>;

static HANDLER: OnceLock<Handler> = OnceLock::new();

/// Installs the process-wide handler. Returns `false`, dropping `handler`, when one is already
/// installed: the first installation wins for the life of the process.
pub fn set_handler(handler: Handler) -> bool {
    HANDLER.set(handler).is_ok()
}

/// One diagnostic collected by [`capture`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// Severity of the message.
    pub level: Level,
    /// Python logger name the message was emitted on.
    pub logger: String,
    /// The formatted message, identical to the Python SDK's text.
    pub message: String,
}

thread_local! {
    /// One buffer per active (possibly nested) [`capture`] on this thread; the last one collects.
    static CAPTURES: RefCell<Vec<Vec<Record>>> = const { RefCell::new(Vec::new()) };
}

/// Pops the innermost capture buffer on drop, also when the captured closure panics.
struct CaptureScope;

impl CaptureScope {
    fn enter() -> Self {
        CAPTURES.with(|captures| captures.borrow_mut().push(Vec::new()));
        CaptureScope
    }

    #[allow(
        clippy::mem_forget,
        reason = "skips `Drop`, which would pop the scope a second time"
    )]
    fn finish(self) -> Vec<Record> {
        let records = CAPTURES.with(|captures| captures.borrow_mut().pop().unwrap_or_default());
        std::mem::forget(self);
        records
    }
}

impl Drop for CaptureScope {
    fn drop(&mut self) {
        CAPTURES.with(|captures| captures.borrow_mut().pop());
    }
}

/// Runs `f` and returns its result together with the diagnostics the current thread emitted
/// meanwhile. Captured diagnostics are not forwarded to the handler. Diagnostics emitted by other
/// threads (a batch worker, say) are unaffected.
pub fn capture<R>(f: impl FnOnce() -> R) -> (R, Vec<Record>) {
    let scope = CaptureScope::enter();
    let result = f();
    (result, scope.finish())
}

/// Emits one diagnostic: into the innermost active [`capture`] of this thread, else to the
/// installed handler, else to stderr (everything but [`Level::Debug`]).
#[allow(
    clippy::print_stderr,
    reason = "last-resort sink when no handler is installed"
)]
pub fn log(level: Level, logger_name: &str, message: &str) {
    let captured = CAPTURES.with(|captures| match captures.borrow_mut().last_mut() {
        Some(records) => {
            records.push(Record {
                level,
                logger: logger_name.to_owned(),
                message: message.to_owned(),
            });
            true
        }
        None => false,
    });
    if captured {
        return;
    }
    match HANDLER.get() {
        Some(handler) => handler(level, logger_name, message),
        None if level != Level::Debug => {
            eprintln!("[rustotel {level:?}] {logger_name}: {message}");
        }
        None => {}
    }
}

/// [`log`] at [`Level::Warning`] (`logger.warning`).
pub fn warn(logger_name: &str, message: &str) {
    log(Level::Warning, logger_name, message);
}

/// [`log`] at [`Level::Error`] (`logger.error`).
pub fn error(logger_name: &str, message: &str) {
    log(Level::Error, logger_name, message);
}
