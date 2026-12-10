//! Compatibility with installers that still invoke the cache cleanup command.
use std::path::Path;

pub async fn run_once(cache_root: &Path, logs: &Path) -> anyhow::Result<()> {
    // One helper per user, even if several builds are launched.
    let _instance = match tokio::net::TcpListener::bind("127.0.0.1:35985").await {
        Ok(listener) => listener,
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    // The running GUI owns cache maintenance and its active torrent files.
    let Ok(_gui_guard) = std::net::TcpListener::bind(crate::single_instance::INSTANCE_ADDRESS) else {
        return Ok(());
    };
    std::fs::create_dir_all(logs)?;
    let log_path = logs.join("cache-cleaner.log");
    if std::fs::metadata(&log_path).is_ok_and(|m| m.len() > 20 * 1024 * 1024) {
        let previous = logs.join("cache-cleaner.previous.log");
        let _ = std::fs::remove_file(&previous);
        std::fs::rename(&log_path, previous)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)?;
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .with_writer(std::sync::Mutex::new(file))
        .init();
    tracing::info!("cache_cleanup_legacy_command_started");
    stream_server::cache_cleaner::offline_cleanup(cache_root, true).await;
    Ok(())
}
