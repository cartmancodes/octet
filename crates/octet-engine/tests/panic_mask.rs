//! The process-wide panic hook masks every active session key before the
//! panic's message is printed. Its own test binary, since the hook is global.
use octet_engine::auth::check_key;
use octet_engine::live::panic_mask;
use std::io::Write;
use std::sync::{Arc, Mutex};

const KEY: &str = "sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz";

/// A writer into a shared buffer, standing in for stderr.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("capture").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_panic_through_the_real_hook_is_masked() {
    let captured = Captured::default();
    let sink = captured.clone();
    panic_mask::install_with(move || Box::new(sink.clone()));
    let key = check_key(KEY).expect("capture");
    let active = panic_mask::register(&key);
    let message = format!("bad value {KEY} and cut {}", &KEY[..20]);
    let thread = std::thread::Builder::new()
        .name("masked-panic".into())
        .spawn(move || panic!("{message}"))
        .expect("panic test");
    assert!(thread.join().is_err());
    let text = String::from_utf8(captured.0.lock().expect("capture").clone()).expect("panic test");
    assert!(
        text.contains("thread 'masked-panic' panicked at crates/octet-engine/tests/panic_mask.rs:"),
        "{text}"
    );
    assert!(
        text.contains(":\nbad value sk-ant-usr…wxyz and cut sk-ant-usr…wxyz"),
        "{text}"
    );
    assert!(!text.contains(&KEY[10..]), "{text}");
    assert!(!text.contains(&KEY[..12]), "{text}");

    // Once the session ends, its key is no longer looked for.
    drop(active);
    *captured.0.lock().expect("capture") = Vec::new();
    let thread = std::thread::Builder::new()
        .name("after".into())
        .spawn(|| panic!("plain {}", &KEY[..12]))
        .expect("panic test");
    assert!(thread.join().is_err());
    let text = String::from_utf8(captured.0.lock().expect("capture").clone()).expect("panic test");
    assert!(text.contains(&format!("plain {}", &KEY[..12])), "{text}");
}
