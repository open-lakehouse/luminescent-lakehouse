//! The `-neon` addons' tracing subscriber, writing to the function's `console`.
//!
//! Neon Functions log only what the handler writes through `console.debug`,
//! `log`, `info`, `warn` and `error`. Output written straight to stdout or
//! stderr, which is where `tracing_subscriber::fmt` writes from native code, is
//! discarded. So each addon exports a `logTo(sink)` that its
//! `function/index.ts` calls at load with a callback onto `console`, and this
//! crate's subscriber hands every event to it as `(level, line)`:
//!
//! ```ts
//! const CONSOLE = [console.error, console.warn, console.info, console.debug, console.debug];
//! addon.logTo((level, line) => CONSOLE[level](line));
//! ```
//!
//! The level is [`ERROR`]..[`TRACE`] as `0..=4`, and Neon records the console
//! method's severity. The line is one JSON object per event by default
//! (`{"level","target","message",<fields>…,"span":{…}}`), so the fields stay
//! structured and `neon logs query --body-contains <target>` finds a target.
//! Neon stamps each record, so the line carries no timestamp.
//!
//! The environment drives both, the same for every addon:
//!
//! - `RUST_LOG`: the filter (`EnvFilter`), else the addon's default;
//! - `LOG_FORMAT`: `json` (the default) or `text` (`fmt`'s plain lines).
//!
//! Until an addon installs its sink, and when Node is shutting down, events go
//! to stderr, as `fmt` would write them (local runs, and the tests).
//!
//! [`ERROR`]: tracing::Level::ERROR
//! [`TRACE`]: tracing::Level::TRACE

use std::io::{self, Write};
use std::sync::{OnceLock, RwLock};

use napi::Status;
use napi::bindgen_prelude::{FnArgs, Unknown};
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use tracing::{Level, Metadata};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// The JS callback `(level: number, line: string) => void`. Weak, so it never
/// keeps Node's event loop alive, and called without an error argument.
pub type Sink = ThreadsafeFunction<
    FnArgs<(u32, String)>,
    Unknown<'static>,
    FnArgs<(u32, String)>,
    Status,
    false,
    true,
>;

static SINK: RwLock<Option<Sink>> = RwLock::new(None);
static SUBSCRIBER: OnceLock<()> = OnceLock::new();

/// Install the subscriber, once per process, filtered by `RUST_LOG` or else
/// `default_filter` (an `EnvFilter` directive, e.g. `"authz_neon=info"`), and,
/// given a `sink`, write every event from then on to it. A later call only
/// replaces the sink; the first call's filter stays.
pub fn init(sink: Option<Sink>, default_filter: &str) {
    if let Some(sink) = sink
        && let Ok(mut slot) = SINK.write()
    {
        *slot = Some(sink);
    }
    SUBSCRIBER.get_or_init(|| {
        let filter =
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_filter));
        let fmt = tracing_subscriber::fmt::layer()
            .with_writer(Console)
            .with_ansi(false);
        let registry = tracing_subscriber::registry().with(filter);
        let _ = if text_format() {
            registry.with(fmt).try_init()
        } else {
            registry
                .with(
                    fmt.json()
                        .flatten_event(true)
                        .with_current_span(true)
                        .with_span_list(false)
                        .without_time(),
                )
                .try_init()
        };
    });
}

/// Whether `LOG_FORMAT` asks for `fmt`'s plain text lines.
fn text_format() -> bool {
    std::env::var("LOG_FORMAT").is_ok_and(|format| format.eq_ignore_ascii_case("text"))
}

/// The console method's index for a level: 0 `error` … 4 `debug` (`trace`).
fn level_index(level: &Level) -> u32 {
    match *level {
        Level::ERROR => 0,
        Level::WARN => 1,
        Level::INFO => 2,
        Level::DEBUG => 3,
        Level::TRACE => 4,
    }
}

/// The `fmt` layer's writer: one [`Line`] per event.
struct Console;

impl<'a> MakeWriter<'a> for Console {
    type Writer = Line;

    fn make_writer(&'a self) -> Line {
        Line::new(Level::INFO)
    }

    fn make_writer_for(&'a self, meta: &Metadata<'_>) -> Line {
        Line::new(*meta.level())
    }
}

/// One formatted event, sent to the sink when `fmt` drops it.
struct Line {
    level: Level,
    buf: Vec<u8>,
}

impl Line {
    fn new(level: Level) -> Self {
        Self {
            level,
            buf: Vec::with_capacity(256),
        }
    }
}

impl Write for Line {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        let sent = SINK.read().ok().is_some_and(|sink| {
            sink.as_ref().is_some_and(|sink| {
                let line = String::from_utf8_lossy(self.buf.trim_ascii_end()).into_owned();
                let args = (level_index(&self.level), line).into();
                sink.call(args, ThreadsafeFunctionCallMode::NonBlocking) == Status::Ok
            })
        });
        if !sent {
            let _ = io::stderr().write_all(&self.buf);
        }
    }
}
