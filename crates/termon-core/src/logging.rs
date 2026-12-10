use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

const MAX_LOG_FILE_BYTES: u64 = 5 * 1024 * 1024;

/// Resolve the default per-user log directory (`~/.local/state/termon/logs` on Linux,
/// or `<data_local_dir>/termon/logs` on macOS/Windows).
pub fn default_log_dir() -> PathBuf {
    #[cfg(target_os = "linux")]
    if let Some(state_dir) = dirs::state_dir() {
        return state_dir.join("termon").join("logs");
    }
    let base = dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(std::env::temp_dir);
    base.join("termon").join("logs")
}

fn parse_log_level(raw: &str) -> Level {
    match raw.trim().to_ascii_lowercase().as_str() {
        "error" => Level::ERROR,
        "warn" | "warning" => Level::WARN,
        "info" => Level::INFO,
        "debug" => Level::DEBUG,
        "trace" => Level::TRACE,
        _ => Level::INFO,
    }
}

fn open_private_log_file(path: &Path) -> std::io::Result<File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(file)
}

struct LogWriterState {
    path: PathBuf,
    file: File,
    bytes_written: u64,
}

impl LogWriterState {
    fn open(path: PathBuf) -> std::io::Result<Self> {
        let file = open_private_log_file(&path)?;
        let bytes_written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            path,
            file,
            bytes_written,
        })
    }

    fn write_line(&mut self, line: &str, flush: bool) {
        if self.bytes_written >= MAX_LOG_FILE_BYTES {
            let rotated = self.path.with_extension("log.1");
            let _ = self.file.flush();
            let _ = fs::rename(&self.path, &rotated);
            if let Ok(fresh) = open_private_log_file(&self.path) {
                self.file = fresh;
                self.bytes_written = 0;
            }
        }
        if self.file.write_all(line.as_bytes()).is_ok() {
            self.bytes_written = self.bytes_written.saturating_add(line.len() as u64);
            if flush {
                let _ = self.file.flush();
            }
        }
    }
}

struct FieldFormatter {
    message: Option<String>,
    fields: Vec<String>,
}

impl FieldFormatter {
    fn new() -> Self {
        Self {
            message: None,
            fields: Vec::new(),
        }
    }
}

impl Visit for FieldFormatter {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = Some(format!("{value:?}"));
        } else {
            self.fields.push(format!("{}={value:?}", field.name()));
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_string());
        } else {
            self.fields.push(format!("{}={value}", field.name()));
        }
    }
}

struct RotatingFileSubscriber {
    max_level: Level,
    next_span_id: AtomicU64,
    writer: Mutex<LogWriterState>,
}

impl RotatingFileSubscriber {
    fn new(path: PathBuf, max_level: Level) -> std::io::Result<Self> {
        let writer = LogWriterState::open(path)?;
        Ok(Self {
            max_level,
            next_span_id: AtomicU64::new(1),
            writer: Mutex::new(writer),
        })
    }
}

impl Subscriber for RotatingFileSubscriber {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        if metadata.level() > &self.max_level {
            return false;
        }
        let target = metadata.target();
        if target.starts_with("termon") || *metadata.level() <= Level::WARN {
            return true;
        }
        self.max_level >= Level::DEBUG
    }

    fn new_span(&self, _span: &Attributes<'_>) -> Id {
        let id = self.next_span_id.fetch_add(1, Ordering::Relaxed).max(1);
        Id::from_u64(id)
    }

    fn record(&self, _span: &Id, _values: &Record<'_>) {}

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let meta = event.metadata();
        if !self.enabled(meta) {
            return;
        }

        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);

        let mut visitor = FieldFormatter::new();
        event.record(&mut visitor);

        let mut line = format!("{ts_ms} {:5} {}", meta.level().as_str(), meta.target());
        if let Some(msg) = visitor.message {
            line.push_str(": ");
            line.push_str(&msg);
        }
        if !visitor.fields.is_empty() {
            line.push(' ');
            line.push_str(&visitor.fields.join(" "));
        }
        line.push('\n');

        let should_flush = *meta.level() <= Level::WARN;
        if let Ok(mut guard) = self.writer.lock() {
            guard.write_line(&line, should_flush);
        }
    }

    fn enter(&self, _span: &Id) {}
    fn exit(&self, _span: &Id) {}
}

/// Initialize rotating private file logging for `component` (`"termon"` or `"termond"`).
///
/// Honors `TERMON_LOG` (`error`, `warn`, `info`, `debug`, `trace`; defaults to `info`).
/// Also installs a chained panic hook so unexpected panics are persisted to disk.
pub fn init_file_logging(component: &str) -> Option<PathBuf> {
    let level = std::env::var("TERMON_LOG")
        .map(|v| parse_log_level(&v))
        .unwrap_or(Level::INFO);
    let log_path = default_log_dir().join(format!("{component}.log"));
    let subscriber = RotatingFileSubscriber::new(log_path.clone(), level).ok()?;
    if tracing::subscriber::set_global_default(subscriber).is_err() {
        return None;
    }

    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!(panic = %info, "unhandled panic");
        prev_hook(info);
    }));

    tracing::info!(component, log_file = %log_path.display(), "file logging initialized");
    Some(log_path)
}
