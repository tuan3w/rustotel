// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Decodes compressed bodies with python's `gzip` and `zlib`, the receivers a collector would be.
//!
//! The interpreter is `$RUSTOTEL_TEST_PYTHON`, else `python3` on `PATH`; the standard library is
//! all it needs. Without a working interpreter the check is skipped with a message on stderr, or
//! fails when `RUSTOTEL_REQUIRE_PYTHON` is set (CI sets it).

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

const VERIFY_SCRIPT: &str = r#"
import sys, gzip, struct, zlib
data = sys.stdin.buffer.read()
pos = 0
n = 0
while pos < len(data):
    cl, el = struct.unpack_from('<II', data, pos)
    pos += 8
    comp = data[pos:pos + cl]
    pos += cl
    exp = data[pos:pos + el]
    pos += el
    out = gzip.decompress(comp)
    d = zlib.decompressobj(31)
    out2 = d.decompress(comp) + d.flush()
    assert d.eof and not d.unused_data, ("trailing data", n)
    assert out == exp, ("gzip.decompress mismatch", n, len(out), len(exp))
    assert out2 == exp, ("zlib mismatch", n)
    n += 1
print(n)
"#;

const VERIFY_ZLIB_SCRIPT: &str = r#"
import sys, zlib, struct
data = sys.stdin.buffer.read()
pos = 0
n = 0
while pos < len(data):
    cl, el = struct.unpack_from('<II', data, pos)
    pos += 8
    comp = data[pos:pos + cl]
    pos += cl
    exp = data[pos:pos + el]
    pos += el
    assert zlib.decompress(comp) == exp, ("zlib.decompress mismatch", n)
    d = zlib.decompressobj()
    assert d.decompress(comp) + d.flush() == exp and d.eof and not d.unused_data, ("decompressobj", n)
    n += 1
print(n)
"#;

fn interpreter() -> Option<&'static str> {
    static INTERPRETER: OnceLock<Option<String>> = OnceLock::new();
    INTERPRETER
        .get_or_init(|| {
            let candidate =
                std::env::var("RUSTOTEL_TEST_PYTHON").unwrap_or_else(|_| "python3".to_owned());
            let usable = Command::new(&candidate)
                .args(["-c", "import gzip, zlib"])
                .stdin(Stdio::null())
                .output()
                .is_ok_and(|out| out.status.success());
            usable.then_some(candidate)
        })
        .as_deref()
}

/// The interpreter, or `None` after reporting the skip (a panic when python is required).
fn interpreter_or_skip() -> Option<&'static str> {
    let python = interpreter();
    if python.is_none() {
        let message =
            "no usable python interpreter: set RUSTOTEL_TEST_PYTHON or put python3 on PATH";
        assert!(
            std::env::var_os("RUSTOTEL_REQUIRE_PYTHON").is_none(),
            "{message}"
        );
        eprintln!("SKIPPED python verification: {message}");
    }
    python
}

/// Decode every `(compressed, expected)` pair with python's `gzip` and `zlib` and compare.
pub fn verify_gzip_with_python(cases: &[(Vec<u8>, Vec<u8>)]) {
    run_verifier(VERIFY_SCRIPT, cases);
}

/// Decode every `(compressed, expected)` pair with python's `zlib.decompress` and compare.
pub fn verify_zlib_with_python(cases: &[(Vec<u8>, Vec<u8>)]) {
    run_verifier(VERIFY_ZLIB_SCRIPT, cases);
}

fn run_verifier(script: &str, cases: &[(Vec<u8>, Vec<u8>)]) {
    let Some(python) = interpreter_or_skip() else {
        return;
    };
    let mut child = Command::new(python)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .args(["-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn python");
    let mut stdin = child.stdin.take().unwrap();
    let mut payload = Vec::new();
    for (comp, exp) in cases {
        payload.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        payload.extend_from_slice(&(exp.len() as u32).to_le_bytes());
        payload.extend_from_slice(comp);
        payload.extend_from_slice(exp);
    }
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&payload);
    });
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(
        out.status.success(),
        "python rejected a compressed stream:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        cases.len().to_string()
    );
}
