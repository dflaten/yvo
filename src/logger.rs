use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use chrono::Utc;

use crate::config::{LoggingConfig, YvoPaths};

static LOGGER: OnceLock<Logger> = OnceLock::new();

struct Logger {
    level: LogLevel,
    file: Mutex<std::fs::File>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
}

impl LogLevel {
    fn from_str(value: &str) -> Self {
        match value {
            "debug" => Self::Debug,
            "error" => Self::Error,
            "warn" => Self::Warn,
            _ => Self::Info,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
        }
    }
}

pub fn init(config: &LoggingConfig, paths: &YvoPaths) {
    let path = resolve_log_path(config, paths);
    if let Some(logger) = open_logger(config, &path) {
        let _ = LOGGER.set(logger);
        info(&format!("logger initialized at {}", path.display()));
    }
}

fn open_logger(config: &LoggingConfig, path: &std::path::Path) -> Option<Logger> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()?;
    Some(Logger {
        level: LogLevel::from_str(&config.level),
        file: Mutex::new(file),
    })
}

#[allow(dead_code)] // Public API for future callers
pub fn warn(message: &str) {
    log(LogLevel::Warn, message);
}

pub fn info(message: &str) {
    log(LogLevel::Info, message);
}

pub fn debug(message: &str) {
    log(LogLevel::Debug, message);
}

pub fn error(message: &str) {
    log(LogLevel::Error, message);
}

fn log(level: LogLevel, message: &str) {
    if let Some(logger) = LOGGER.get() {
        log_to(logger, level, message);
    }
}

fn log_to(logger: &Logger, level: LogLevel, message: &str) {
    if level > logger.level {
        return;
    }
    let line = format!(
        "{} {:<5} {}\n",
        Utc::now().to_rfc3339(),
        level.as_str(),
        message
    );
    if let Ok(mut file) = logger.file.lock() {
        let _ = file.write_all(line.as_bytes());
        let _ = file.flush();
    }
}

pub fn resolve_log_path(config: &LoggingConfig, paths: &YvoPaths) -> PathBuf {
    let configured = PathBuf::from(&config.path);
    if configured.as_os_str().is_empty() {
        return paths.root.join("yvo.log");
    }
    if configured.is_absolute() {
        configured
    } else {
        paths.root.join(configured)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths_for(root: &std::path::Path) -> YvoPaths {
        YvoPaths {
            config_path: root.join("config.toml"),
            sessions_db_path: root.join("sessions.sqlite3"),
            worktrees_root: root.join("worktrees"),
            control_socket_path: root.join("yvo.sock"),
            lock_path: root.join("yvo.lock"),
            root: root.to_path_buf(),
        }
    }

    #[test]
    fn resolve_log_path_handles_absolute_relative_and_empty_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = paths_for(dir.path());
        let absolute = dir.path().join("logs/abs.log");
        assert_eq!(
            resolve_log_path(
                &LoggingConfig {
                    level: "info".to_string(),
                    path: absolute.to_string_lossy().to_string(),
                },
                &paths
            ),
            absolute
        );
        assert_eq!(
            resolve_log_path(
                &LoggingConfig {
                    level: "info".to_string(),
                    path: "logs/rel.log".to_string(),
                },
                &paths
            ),
            dir.path().join("logs/rel.log")
        );
        assert_eq!(
            resolve_log_path(
                &LoggingConfig {
                    level: "info".to_string(),
                    path: String::new(),
                },
                &paths
            ),
            dir.path().join("yvo.log")
        );
    }

    #[test]
    fn log_level_parsing_and_formatting() {
        assert_eq!(LogLevel::from_str("debug"), LogLevel::Debug);
        assert_eq!(LogLevel::from_str("warn"), LogLevel::Warn);
        assert_eq!(LogLevel::from_str("error"), LogLevel::Error);
        assert_eq!(LogLevel::from_str("info"), LogLevel::Info);
        assert_eq!(LogLevel::from_str("anything-else"), LogLevel::Info);
        assert_eq!(LogLevel::Error.as_str(), "ERROR");
        assert_eq!(LogLevel::Warn.as_str(), "WARN");
        assert_eq!(LogLevel::Info.as_str(), "INFO");
        assert_eq!(LogLevel::Debug.as_str(), "DEBUG");
        assert!(LogLevel::Error < LogLevel::Warn);
        assert!(LogLevel::Warn < LogLevel::Info);
        assert!(LogLevel::Info < LogLevel::Debug);
    }

    #[test]
    fn open_logger_filters_below_configured_level_and_writes_allowed_lines() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("nested/yvo.log");
        let config = LoggingConfig {
            level: "warn".to_string(),
            path: log_path.to_string_lossy().to_string(),
        };
        let logger = open_logger(&config, &log_path).expect("logger opens");

        log_to(&logger, LogLevel::Debug, "debug hidden");
        log_to(&logger, LogLevel::Info, "info hidden");
        log_to(&logger, LogLevel::Warn, "warn visible");
        log_to(&logger, LogLevel::Error, "error visible");

        let contents = fs::read_to_string(&log_path).expect("read log");
        assert!(!contents.contains("debug hidden"));
        assert!(!contents.contains("info hidden"));
        assert!(contents.contains("WARN  warn visible"));
        assert!(contents.contains("ERROR error visible"));
    }

    #[test]
    fn open_logger_returns_none_when_path_cannot_be_opened() {
        let dir = tempfile::tempdir().expect("tempdir");
        let blocker = dir.path().join("blocker");
        fs::write(&blocker, "not a directory").expect("write blocker");
        let log_path = blocker.join("yvo.log");
        let config = LoggingConfig {
            level: "info".to_string(),
            path: log_path.to_string_lossy().to_string(),
        };
        assert!(open_logger(&config, &log_path).is_none());
    }
}
