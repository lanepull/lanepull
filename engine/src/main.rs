use clap::Parser;
use dmanager_engine::config::EngineConfig;
use dmanager_engine::db::Database;
use dmanager_engine::manager::DownloadManager;
use dmanager_engine::server::{build_router, AppState};
use std::net::SocketAddr;
use std::path::PathBuf;
use tokio::net::TcpListener;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(name = "lanepull-engine", version, about = "Lanepull Core Rust Download Engine")]
struct Cli {
    /// Local host interface to bind to (always keep localhost for security)
    #[arg(long, env = "LANEPULL_HOST", default_value = "127.0.0.1")]
    host: String,

    /// Port to listen on (0 for OS-assigned ephemeral port)
    #[arg(long, env = "LANEPULL_PORT", default_value_t = 17654)]
    port: u16,

    /// Data directory for SQLite database and runtime state
    #[arg(long, env = "LANEPULL_DATA_DIR")]
    data_dir: Option<PathBuf>,

    /// Shared secret token for RPC authentication (auto-generated if omitted)
    #[arg(long, env = "LANEPULL_TOKEN")]
    token: Option<String>,

    /// Disable auth token check (for local automated testing only)
    #[arg(long, default_value_t = false)]
    disable_auth: bool,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Enable strict Windows kernel exploit mitigations (DEP, High-Entropy ASLR, NoRemoteImages)
    dmanager_engine::security::apply_process_mitigations();

    // Slim 2-thread async runtime (saturates multi-Gbps I/O with minimal memory footprint)
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(4)
        .enable_all()
        .build()?;

    rt.block_on(async_main())
}

async fn async_main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();
    let data_dir = cli.data_dir.unwrap_or_else(EngineConfig::default_data_dir);
    let db_path = EngineConfig::migrate_legacy_db_if_needed(&data_dir);
    let db = Database::open(&db_path)?;
    let auth_token = db.get_or_create_token(cli.token)?;

    let manager = DownloadManager::new(db)?;
    let bind_addr: SocketAddr = format!("{}:{}", cli.host, cli.port).parse()?;
    let listener = TcpListener::bind(bind_addr).await?;
    let actual_addr = listener.local_addr()?;

    let app_state =
        AppState::new(manager.clone(), auth_token.clone(), cli.disable_auth).with_port(actual_addr.port());
    let router = build_router(app_state);

    println!(
        "LANEPULL_READY {}",
        serde_json::json!({
            "host": actual_addr.ip().to_string(),
            "port": actual_addr.port(),
            "token": auth_token,
            "data_dir": data_dir.to_string_lossy(),
        })
    );
    info!(
        "Lanepull Engine listening on http://{} (data: {})",
        actual_addr,
        data_dir.display()
    );

    let mgr_shutdown = manager.clone();
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            mgr_shutdown.graceful_shutdown().await;
        })
        .await?;

    Ok(())
}
