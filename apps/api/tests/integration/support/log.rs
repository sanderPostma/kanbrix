use std::{
    cell::RefCell,
    io,
    sync::{Arc, Mutex, Once},
};

use tracing::Level;
use tracing_subscriber::{filter::dynamic_filter_fn, fmt, prelude::*};

thread_local! {
    static CAPTURED: RefCell<Option<(Level, Log)>> = const { RefCell::new(None) };
}

/// What a test logs on its thread while the guard of `capture` lives.
///
/// One subscriber serves all tests of the process and asks for each event whether its thread is
/// captured. With a subscriber for each thread, a test on another thread can decide for all of
/// them that nobody wants an event.
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<Vec<u8>>>);

pub struct Capture(());

impl Log {
    /// Captures the events of this level and of the more severe ones.
    pub fn capture(&self, level: Level) -> Capture {
        static SUBSCRIBER: Once = Once::new();
        SUBSCRIBER.call_once(|| {
            let wanted = dynamic_filter_fn(|event, _| {
                CAPTURED.with_borrow(|captured| {
                    captured
                        .as_ref()
                        .is_some_and(|(level, _)| event.level() <= level)
                })
            });
            let lines = fmt::layer()
                .with_ansi(false)
                .with_writer(|| {
                    CAPTURED
                        .with_borrow(|captured| captured.as_ref().map(|(_, log)| log.clone()))
                        .unwrap_or_default()
                })
                .with_filter(wanted);
            tracing::subscriber::set_global_default(tracing_subscriber::registry().with(lines))
                .expect("no other subscriber is set");
        });
        CAPTURED.set(Some((level, self.clone())));
        Capture(())
    }

    pub fn lines_with(&self, text: &str) -> Vec<String> {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .lines()
            .filter(|line| line.contains(text))
            .map(String::from)
            .collect()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        CAPTURED.set(None);
    }
}

impl io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
