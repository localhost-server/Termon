use std::path::PathBuf;
use termon_core::config::default_config_path;
use termond::server::{default_ipc_endpoint, DaemonServer};

fn default_db_path() -> PathBuf {
    let base = dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(std::env::temp_dir);
    base.join("termon").join("termon.db")
}

/// One-time migration from the pre-rename `termong` config/data directories if the new `termon`
/// files do not exist yet, preserving existing user theme settings and session history on upgrade.
fn migrate_legacy_storage_if_needed(db_path: &PathBuf, config_path: &PathBuf) {
    if db_path == &default_db_path() && !db_path.exists() {
        let legacy_dir = dirs::data_local_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(std::env::temp_dir)
            .join("termong");
        let legacy_db = legacy_dir.join("termong.db");
        if legacy_db.is_file() {
            if let Some(parent) = db_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if std::fs::copy(&legacy_db, db_path).is_ok() {
                for suffix in ["-wal", "-shm"] {
                    let src = legacy_dir.join(format!("termong.db{suffix}"));
                    if src.is_file() {
                        if let Some(parent) = db_path.parent() {
                            let _ = std::fs::copy(&src, parent.join(format!("termon.db{suffix}")));
                        }
                    }
                }
            }
        }
    }

    if config_path == &default_config_path() && !config_path.exists() {
        let legacy_cfg = dirs::config_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(std::env::temp_dir)
            .join("termong")
            .join("config.toml");
        if legacy_cfg.is_file() {
            if let Some(parent) = config_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(raw) = std::fs::read_to_string(&legacy_cfg) {
                let migrated = raw.replace("preset = \"termong\"", "preset = \"termon\"");
                let _ = std::fs::write(config_path, migrated);
            }
        }
    }
}

struct CliPaths {
    endpoint: String,
    db_path: PathBuf,
    config_path: PathBuf,
}

fn parse_cli_paths() -> Result<CliPaths, String> {
    let mut endpoint = std::env::var("TERMON_IPC_ENDPOINT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(default_ipc_endpoint);
    let mut db_path = std::env::var_os("TERMON_DB_PATH")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_db_path);
    let mut config_path = std::env::var_os("TERMON_CONFIG_PATH")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_config_path);

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--endpoint" => {
                endpoint = args
                    .next()
                    .ok_or_else(|| "missing value for --endpoint".to_string())?;
            }
            "--db" => {
                let raw = args
                    .next()
                    .ok_or_else(|| "missing value for --db".to_string())?;
                db_path = PathBuf::from(raw);
            }
            "--config" => {
                let raw = args
                    .next()
                    .ok_or_else(|| "missing value for --config".to_string())?;
                config_path = PathBuf::from(raw);
            }
            "-h" | "--help" => {
                println!(
                    "Usage: termond [--endpoint <path|pipe>] [--db <termon.db>] [--config <config.toml>]"
                );
                std::process::exit(0);
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
    }

    Ok(CliPaths {
        endpoint,
        db_path,
        config_path,
    })
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        let mut sigint = signal(SignalKind::interrupt()).ok();

        match (sigterm.as_mut(), sigint.as_mut()) {
            (Some(term), Some(int)) => {
                tokio::select! {
                    _ = term.recv() => {}
                    _ = int.recv() => {}
                }
            }
            (Some(term), None) => {
                let _ = term.recv().await;
            }
            (None, Some(int)) => {
                let _ = int.recv().await;
            }
            (None, None) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }

    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[tokio::main]
async fn main() {
    termon_core::logging::init_file_logging("termond");

    let paths = match parse_cli_paths() {
        Ok(p) => p,
        Err(err) => {
            eprintln!("termond: {err}");
            std::process::exit(2);
        }
    };

    migrate_legacy_storage_if_needed(&paths.db_path, &paths.config_path);

    let server = match DaemonServer::bind(&paths.endpoint, &paths.db_path, &paths.config_path).await
    {
        Ok(s) => s,
        Err(err) => {
            eprintln!("termond: failed to bind IPC server: {err}");
            std::process::exit(1);
        }
    };

    let shutdown_handle = server.shutdown_handle();
    let signal_task = tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        shutdown_handle.shutdown();
    });

    let run_res = server.run().await;
    signal_task.abort();

    if let Err(err) = run_res {
        eprintln!("termond: server error: {err}");
        std::process::exit(1);
    }
}
