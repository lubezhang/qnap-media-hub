use std::time::Duration;

use serde_json::{json, Value};

use crate::core::events::{EventBus, ServerEvent};
use crate::db::{now_iso, Database, WebhookRecord};

fn build_client(http_proxy: &str) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(10));
    let proxy = http_proxy.trim();
    if !proxy.is_empty() {
        let p = reqwest::Proxy::all(proxy).map_err(|e| format!("Webhook 代理地址无效: {e}"))?;
        builder = builder.proxy(p);
    }
    builder
        .build()
        .map_err(|e| format!("创建 Webhook HTTP 客户端失败: {e}"))
}

pub fn spawn_webhook_dispatcher(db: Database, events: EventBus, server_name: String) {
    let mut rx = events.subscribe();
    tokio::spawn(async move {
        while let Ok(ev) = rx.recv().await {
            let Some((event_name, payload)) = map_event_to_webhook(&ev, &server_name) else {
                continue;
            };
            let settings = match db.get_settings() {
                Ok(s) => s,
                Err(_) => continue,
            };
            if !settings.webhooks_enabled {
                continue;
            }
            let hooks = match db.list_webhooks(None) {
                Ok(h) => h,
                Err(_) => continue,
            };
            let targets: Vec<WebhookRecord> = hooks
                .into_iter()
                .filter(|h| h.enabled && h.events.iter().any(|e| e == event_name))
                .collect();
            if targets.is_empty() {
                continue;
            }
            let client = match build_client(&settings.http_proxy) {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(error = %e, "Webhook 客户端初始化失败");
                    continue;
                }
            };
            for hook in targets {
                let db_c = db.clone();
                let events_c = events.clone();
                let client_c = client.clone();
                let body = payload.clone();
                let ev_name = event_name.to_string();
                tokio::spawn(async move {
                    match deliver(&client_c, &hook.url, &body).await {
                        Ok(code) => {
                            let _ = db_c.record_webhook_delivery(&hook.id, Some(code as i32), None);
                        }
                        Err(err) => {
                            let _ = db_c.record_webhook_delivery(&hook.id, None, Some(&err));
                            events_c.emit_alert(
                                &db_c,
                                "warn",
                                "webhook",
                                &format!("Webhook 投递失败：{}", hook.name),
                                Some(&format!("事件 {ev_name} -> {} ({err})", hook.url)),
                            );
                        }
                    }
                });
            }
        }
    });
}

pub async fn send_test_webhook(
    db: &Database,
    hook: &WebhookRecord,
    server_name: &str,
) -> Result<u16, String> {
    let settings = db.get_settings()?;
    let client = build_client(&settings.http_proxy)?;
    let payload = json!({
        "event": "webhook.test",
        "user": true,
        "owner": true,
        "Server": { "title": server_name },
        "timestamp": now_iso(),
        "message": "来自 QnapInfuse 的 Webhook 连通性测试消息"
    });
    match deliver(&client, &hook.url, &payload).await {
        Ok(code) => {
            let _ = db.record_webhook_delivery(&hook.id, Some(code as i32), None);
            Ok(code)
        }
        Err(err) => {
            let _ = db.record_webhook_delivery(&hook.id, None, Some(&err));
            Err(err)
        }
    }
}

async fn deliver(client: &reqwest::Client, url: &str, payload: &Value) -> Result<u16, String> {
    let resp = client
        .post(url)
        .json(payload)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    if status >= 400 {
        return Err(format!("远端返回 HTTP {status}"));
    }
    Ok(status)
}

fn map_event_to_webhook(ev: &ServerEvent, server_name: &str) -> Option<(&'static str, Value)> {
    match ev {
        ServerEvent::PlaybackState {
            session_key,
            user_id,
            username,
            item_id,
            item_title,
            state,
            position_ms,
            duration_ms,
            protocol,
            client_name,
        } => {
            let name = match state.as_str() {
                "playing" => "media.play",
                "paused" => "media.pause",
                "stopped" => "media.stop",
                "scrobble" => "media.scrobble",
                _ => return None,
            };
            Some((
                name,
                json!({
                    "event": name,
                    "Account": { "id": user_id, "title": username },
                    "Server": { "title": server_name },
                    "Player": { "title": client_name, "protocol": protocol, "sessionKey": session_key },
                    "Metadata": { "ratingKey": item_id, "title": item_title },
                    "positionMs": position_ms,
                    "durationMs": duration_ms,
                    "timestamp": now_iso(),
                }),
            ))
        }
        ServerEvent::LibraryUpdated { library_id } => Some((
            "library.new",
            json!({
                "event": "library.new",
                "Server": { "title": server_name },
                "Library": { "id": library_id },
                "timestamp": now_iso(),
            }),
        )),
        _ => None,
    }
}
