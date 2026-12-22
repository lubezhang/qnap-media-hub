use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

use qnap_infuse::api::AppState;
use qnap_infuse::build_app;
use qnap_infuse::config::AppPaths;
use qnap_infuse::core::log_capture::LogBuffer;
use qnap_infuse::core::metadata_proxy::{build_proxy_router, MetadataProxyConfig};
use qnap_infuse::core::probe::ProbeManager;
use qnap_infuse::core::webhook::spawn_webhook_dispatcher;
use qnap_infuse::db::Database;

#[derive(Parser, Debug)]
#[command(name = "qnap-infuse", version, about = "Lightweight ARM64 media server for Infuse Direct Mode")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    #[arg(long, env = "QNAP_INFUSE_DATA_DIR", default_value = "./data")]
    data_dir: PathBuf,
    #[arg(long, env = "QNAP_INFUSE_HOST")]
    host: Option<String>,
    #[arg(long, env = "QNAP_INFUSE_PORT")]
    port: Option<u16>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// 启动与 Plex /services/tmdb 同构的自建元数据代签代理服务
    Proxy {
        #[arg(long, env = "PROXY_HOST", default_value = "0.0.0.0")]
        host: String,
        #[arg(long, env = "PROXY_PORT", default_value_t = 8787)]
        port: u16,
        #[arg(long, env = "TMDB_API_KEY")]
        tmdb_api_key: String,
        #[arg(long, env = "TMDB_API_BASE", default_value = "https://api.themoviedb.org/3")]
        tmdb_api_base: String,
        #[arg(long, env = "TMDB_IMAGE_BASE", default_value = "https://image.tmdb.org/t/p")]
        tmdb_image_base: String,
        #[arg(long, env = "PROXY_TOKEN")]
        proxy_token: Option<String>,
        #[arg(long, env = "HTTP_PROXY")]
        http_proxy: Option<String>,
    },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    if let Some(Commands::Proxy {
        host,
        port,
        tmdb_api_key,
        tmdb_api_base,
        tmdb_image_base,
        proxy_token,
        http_proxy,
    }) = cli.command
    {
        let filter =
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
        tracing_subscriber::fmt().with_env_filter(filter).init();

        let proxy_cfg = MetadataProxyConfig {
            tmdb_api_key,
            tmdb_api_base,
            tmdb_image_base,
            proxy_token,
            http_proxy,
        };
        let has_token = proxy_cfg
            .proxy_token
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let app = build_proxy_router(proxy_cfg).expect("初始化元数据代理失败");
        let addr: SocketAddr = format!("{host}:{port}")
            .parse()
            .expect("代理监听地址格式非法");
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .expect("绑定代理监听端口失败");

        tracing::info!(
            "QnapInfuse 元数据代理 v{} 启动成功: http://{} (protocol=plex-services-tmdb, auth_token={})",
            env!("CARGO_PKG_VERSION"),
            addr,
            if has_token { "enabled" } else { "disabled" }
        );
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown_signal())
            .await
            .expect("元数据代理服务运行异常");
        return;
    }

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
    let log_buffer = LogBuffer::new(Some(paths.logs_dir.join("qnap-infuse.log")), max_files);

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(&cfg.log_level));
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .with(log_buffer.layer())
        .init();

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
    );
    spawn_webhook_dispatcher(
        db.clone(),
        state.events.clone(),
        state.effective_server_name(),
    );
    qnap_infuse::core::gdm::spawn_gdm_responder(cfg_arc, db);

    let app = build_app(state);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("绑定监听端口失败");

    tracing::info!(
        "QnapInfuse v{} 启动成功: http://{} (纯 Direct Play: Jellyfin/Emby + Plex 兼容)",
        env!("CARGO_PKG_VERSION"),
        addr
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("HTTP 服务运行异常");

    tracing::info!("正在执行 SQLite WAL checkpoint 并退出...");
    db_for_shutdown.checkpoint();
    tracing::info!("QnapInfuse 已安全退出");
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
