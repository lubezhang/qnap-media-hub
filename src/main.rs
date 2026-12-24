use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

use qnap_media_hub::api::AppState;
use qnap_media_hub::build_app;
use qnap_media_hub::config::AppPaths;
use qnap_media_hub::core::log_capture::LogBuffer;
use qnap_media_hub::core::probe::ProbeManager;
use qnap_media_hub::core::webhook::spawn_webhook_dispatcher;
use qnap_media_hub::db::Database;

#[derive(Parser, Debug)]
#[command(name = "qnap-media-hub", version, about = "Lightweight ARM64 media server for Infuse Direct Mode")]
struct Cli {
    #[arg(long, env = "QNAP_MEDIA_HUB_DATA_DIR", default_value = "./data")]
    data_dir: PathBuf,
    #[arg(long, env = "QNAP_MEDIA_HUB_HOST")]
    host: Option<String>,
    #[arg(long, env = "QNAP_MEDIA_HUB_PORT")]
    port: Option<u16>,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    let paths = AppPaths::from_data_dir(&cli.data_dir);
    let mut cfg = paths
        .load_or_create_config()
        .expect("加载配置失败");

    if let Some(h) = cli.host {
        cfg.host = h;
    }
    if let Some(p) = cli.port {
        cfg.port = p;
    }

    let db = Database::open(&paths.db_path).expect("初始化 SQLite 数据库失败");
    let db_for_shutdown = db.clone();
    let max_files = db
        .get_settings()
        .map(|s| s.log_max_files)
        .unwrap_or(5);
    let log_buffer = LogBuffer::new(Some(paths.logs_dir.join("qnap-media-hub.log")), max_files);

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(&cfg.log_level));
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .with(log_buffer.layer())
        .init();

    match db.deduplicate_all_libraries() {
        Ok(n) if n > 0 => tracing::info!(merged = n, "启动时已自动合并重复影视条目"),
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "启动时合并重复影视条目失败"),
    }

    let addr: SocketAddr = format!("{}:{}", cfg.host, cfg.port)
        .parse()
        .expect("监听地址格式非法");

    let paths_arc = Arc::new(paths);
    let cfg_arc = Arc::new(cfg.clone());
    let state = AppState::with_components(
        cfg_arc.clone(),
        paths_arc.clone(),
        db.clone(),
        ProbeManager::discover(),
        log_buffer,
    );

    // 启动可选实时目录监听、定时任务、Webhook 分发器与 GDM 局域网发现
    let _ = state.watcher.reload(&db);
    state
        .watcher
        .start_worker(db.clone(), paths_arc.clone(), state.probe.clone(), state.events.clone());
    state.scheduler.start(
        db.clone(),
        paths_arc,
        state.probe.clone(),
        state.events.clone(),
        state.sessions.clone(),
        state.updater.clone(),
    );
    spawn_webhook_dispatcher(
        db.clone(),
        state.events.clone(),
        state.effective_server_name(),
    );
    qnap_media_hub::core::gdm::spawn_gdm_responder(cfg_arc, db);

    let app = build_app(state);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("绑定监听端口失败");

    tracing::info!(
        "QnapMediaHub v{} 启动成功: http://{} (纯 Direct Play: Jellyfin/Emby + Plex 兼容)",
        env!("CARGO_PKG_VERSION"),
        addr
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("HTTP 服务运行异常");

    tracing::info!("正在执行 SQLite WAL checkpoint 并退出...");
    db_for_shutdown.checkpoint();
    tracing::info!("QnapMediaHub 已安全退出");
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
