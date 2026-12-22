use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::net::UdpSocket;

use crate::config::AppConfig;
use crate::db::Database;

const GDM_PORT: u16 = 32414;

/// 可选的 Plex GDM 局域网发现服务（默认关闭，仅在 `settings.gdm_enabled == true` 时绑定 UDP 32414）。
pub fn spawn_gdm_responder(config: Arc<AppConfig>, db: Database) {
    tokio::spawn(async move {
        let mut socket: Option<UdpSocket> = None;
        let mut buf = [0u8; 2048];

        loop {
            let enabled = db
                .get_settings()
                .map(|s| s.gdm_enabled)
                .unwrap_or(false);

            if !enabled {
                if socket.is_some() {
                    tracing::info!("GDM 局域网发现已关闭，释放 UDP {GDM_PORT}");
                    socket = None;
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }

            if socket.is_none() {
                match UdpSocket::bind(("0.0.0.0", GDM_PORT)).await {
                    Ok(sock) => {
                        let _ = sock.set_broadcast(true);
                        tracing::info!("GDM 局域网发现已启动，监听 UDP 0.0.0.0:{GDM_PORT}");
                        socket = Some(sock);
                    }
                    Err(e) => {
                        tracing::warn!(port = GDM_PORT, error = %e, "绑定 GDM UDP 端口失败，稍后重试");
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        continue;
                    }
                }
            }

            if let Some(sock) = socket.as_ref() {
                match tokio::time::timeout(Duration::from_secs(3), sock.recv_from(&mut buf)).await {
                    Ok(Ok((n, peer))) => {
                        let text = String::from_utf8_lossy(&buf[..n]);
                        if text.starts_with("M-SEARCH") {
                            let server_name = db
                                .get_settings()
                                .ok()
                                .map(|s| s.friendly_name)
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or_else(|| config.server_name.clone());
                            let resp = build_gdm_response_with_name(&config, &server_name);
                            let _ = sock.send_to(resp.as_bytes(), peer).await;
                        }
                    }
                    Ok(Err(e)) => {
                        tracing::debug!(error = %e, "GDM 接收异常");
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                    Err(_) => {
                        // 超时用于定期检查开关状态
                    }
                }
            }
        }
    });
}

pub fn build_gdm_response(config: &AppConfig) -> String {
    build_gdm_response_with_name(config, &config.server_name)
}

pub fn build_gdm_response_with_name(config: &AppConfig, server_name: &str) -> String {
    let updated_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!(
        "HTTP/1.0 200 OK\r\n\
Content-Type: plex/media-server\r\n\
Host: {}\r\n\
Name: {}\r\n\
Port: {}\r\n\
Resource-Identifier: {}\r\n\
Updated-At: {}\r\n\
Version: {}\r\n\
\r\n",
        config.server_id,
        server_name,
        config.port,
        config.server_id,
        updated_at,
        env!("CARGO_PKG_VERSION"),
    )
}
