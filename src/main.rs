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
    let initial_settings = db.get_settings().unwrap_or_default();
    let max_files = initial_settings.log_max_files;
    let log_buffer = LogBuffer::new(Some(paths.logs_dir.join("qnap-media-hub.log")), max_files);

    let default_log_level = cfg.log_level.clone();
    let build_filter = |debug: bool, verbose: bool, base: &str| -> EnvFilter {
        if verbose {
            EnvFilter::new("qnap_media_hub=trace,info")
        } else if debug {
            EnvFilter::new("qnap_media_hub=debug,info")
        } else {
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(base))
        }
    };
    let initial_filter = build_filter(
        initial_settings.log_debug,
        initial_settings.log_verbose,
        &default_log_level,
    );
    let (reload_filter, reload_handle) = tracing_subscriber::reload::Layer::new(initial_filter);
    let disable_stdout = std::env::var("QNAP_MEDIA_HUB_DISABLE_STDOUT_LOG")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if disable_stdout {
        tracing_subscriber::registry()
            .with(reload_filter)
            .with(log_buffer.layer())
            .init();
    } else {
        tracing_subscriber::registry()
            .with(reload_filter)
            .with(tracing_subscriber::fmt::layer())
            .with(log_buffer.layer())
            .init();
    }
    qnap_media_hub::core::log_capture::register_log_level_reloader(move |debug, verbose| {
        let next = if verbose {
            EnvFilter::new("qnap_media_hub=trace,info")
        } else if debug {
            EnvFilter::new("qnap_media_hub=debug,info")
        } else {
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(&default_log_level))
        };
        if let Err(e) = reload_handle.reload(next) {
            tracing::warn!(error = %e, "动态切换日志级别失败");
        }
    });

    // 注册全局 panic hook，崩溃栈写入日志以便 7×24 排障
    std::panic::set_hook(Box::new(|info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("non-string panic payload");
        tracing::error!(location = %loc, panic = %msg, "捕获未处理 panic");
        eprintln!("PANIC at {loc}: {msg}");
    }));

    let log_buffer_for_shutdown = log_buffer.clone();
    // 启动去重改走后台异步任务，避免万级库阻塞 HTTP 监听冷启动
    let db_dedup = db.clone();
    tokio::spawn(async move {
        let res = tokio::task::spawn_blocking(move || db_dedup.deduplicate_all_libraries()).await;
        match res {
            Ok(Ok(n)) if n > 0 => tracing::info!(merged = n, "启动后台已自动合并重复影视条目"),
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::warn!(error = %e, "启动后台合并重复影视条目失败"),
            Err(e) => tracing::warn!(error = %e, "启动后台去重任务异常"),
        }
    });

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
    let startup_pairing_code = state.pairing.take_startup_notice();
    let pairing_file_display = state.paths.pairing_code_path.display().to_string();

    // 统一优雅停机信号：按序停服 -> 停后台协程 -> 关只读池 -> WAL checkpoint -> flush 日志
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let _ = state.watcher.reload(&db);
    let watcher_handle = state.watcher.start_worker_with_shutdown(
        db.clone(),
        paths_arc.clone(),
        state.probe.clone(),
        state.events.clone(),
        shutdown_rx.clone(),
    );
    let scheduler_handle = state.scheduler.start_with_shutdown(
        db.clone(),
        paths_arc,
        state.probe.clone(),
        state.events.clone(),
        state.sessions.clone(),
        state.updater.clone(),
        shutdown_rx.clone(),
    );
    let webhook_handle = qnap_media_hub::core::webhook::spawn_webhook_dispatcher_with_shutdown(
        db.clone(),
        state.events.clone(),
        state.effective_server_name(),
        shutdown_rx.clone(),
    );
    let gdm_handle = qnap_media_hub::core::gdm::spawn_gdm_responder_with_shutdown(
        cfg_arc,
        db,
        shutdown_rx,
    );

    let app = build_app(state);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("绑定监听端口失败");

    tracing::info!(
        "QnapMediaHub v{} 启动成功: http://{} (纯 Direct Play: Jellyfin/Emby + Plex 兼容)",
        env!("CARGO_PKG_VERSION"),
        addr
    );

    if let Some(code) = startup_pairing_code {
        tracing::info!(
            pairing_file = %pairing_file_display,
            "检测到全新安装尚未配置管理员，已生成一次性初始化配对码文件（0600 权限）"
        );
        if std::path::Path::new("/sbin/log_tool").exists() {
            let qts_msg = format!(
                "[QnapMediaHub] 首次启动管理员初始化配对码: {code} ，请打开 Web 管理控制台输入配对码设置管理员密码（完成后自动销毁）。"
            );
            let _ = std::process::Command::new("/sbin/log_tool")
                .args(["-t", "0", "-a", &qts_msg])
                .status();
        }
        if !disable_stdout {
            eprintln!(
                "\n======================================================================\n\
                 [QnapMediaHub] 首次启动管理员初始化配对码: {code}\n\
                 配对码文件 (0600): {pairing_file_display}\n\
                 请打开 http://{addr}/web 输入配对码并设置初始管理员账号与密码。\n\
                 ======================================================================\n"
            );
        }
    }

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("HTTP 服务运行异常");

    tracing::info!("正在收敛后台任务并执行 SQLite WAL checkpoint...");
    let _ = shutdown_tx.send(true);
    let wait_bg = async {
        let _ = watcher_handle.await;
        let _ = scheduler_handle.await;
        let _ = webhook_handle.await;
        let _ = gdm_handle.await;
    };
    if tokio::time::timeout(std::time::Duration::from_secs(5), wait_bg)
        .await
        .is_err()
    {
        tracing::warn!("部分后台任务在 5s 内未退出，继续执行数据库收尾");
    }
    db_for_shutdown.close_read_pool();
    db_for_shutdown.checkpoint();
    tracing::info!("QnapMediaHub 已安全退出");
    log_buffer_for_shutdown.flush();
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
