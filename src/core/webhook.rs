use std::sync::{Arc, OnceLock};

use serde_json::{json, Value};
use tokio::sync::Semaphore;

use crate::core::events::{EventBus, ServerEvent};
use crate::core::net_guard;
use crate::db::{now_iso, Database, WebhookRecord};

fn webhook_semaphore() -> &'static Arc<Semaphore> {
    static SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEM.get_or_init(|| Arc::new(Semaphore::new(4)))
}

fn build_client(http_proxy: &str) -> Result<reqwest::Client, String> {
    net_guard::build_http_client(10, http_proxy, reqwest::redirect::Policy::none(), None)
}

pub fn spawn_webhook_dispatcher(db: Database, events: EventBus, server_name: String) {
    let (_tx, rx) = tokio::sync::watch::channel(false);
    drop(spawn_webhook_dispatcher_with_shutdown(db, events, server_name, rx));
}

pub fn spawn_webhook_dispatcher_with_shutdown(
    db: Database,
    events: EventBus,
    server_name: String,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    let mut rx = events.subscribe();
    let mut cached_proxy = String::new();
    let mut cached_client: Option<reqwest::Client> = None;
    tokio::spawn(async move {
        loop {
            let ev = tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                    continue;
                }
                res = rx.recv() => match res {
                    Ok(ev) => ev,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "Webhook 事件接收滞后，已跳过部分历史事件");
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            };
            let settings = match db.get_settings() {
                Ok(s) => s,
                Err(_) => continue,
            };
            if !settings.webhooks_enabled {
                continue;
            }
            let effective_server_name = if !settings.friendly_name.trim().is_empty() {
                settings.friendly_name.trim()
            } else {
                server_name.as_str()
            };
            let Some((event_name, payload)) = map_event_to_webhook(&ev, effective_server_name) else {
                continue;
            };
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
            let proxy_trimmed = settings.http_proxy.trim();
            if cached_client.is_none() || cached_proxy != proxy_trimmed {
                match build_client(proxy_trimmed) {
                    Ok(c) => {
                        cached_proxy = proxy_trimmed.to_string();
                        cached_client = Some(c);
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "Webhook 客户端初始化失败");
                        continue;
                    }
                }
            }
            let Some(client) = cached_client.clone() else {
                continue;
            };
            for hook in targets {
                let db_c = db.clone();
                let events_c = events.clone();
                let client_c = client.clone();
                let body = payload.clone();
                let ev_name = event_name.to_string();
                tokio::spawn(async move {
                    let Ok(_permit) = webhook_semaphore().acquire().await else {
                        return;
                    };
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
    })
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
        "message": "来自 QnapMediaHub 的 Webhook 连通性测试消息"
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
    net_guard::validate_outbound_url_async(url, false).await?;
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
            transition,
            position_ms,
            duration_ms,
            protocol,
            client_name,
            ..
        } => {
            // 仅在播放状态发生真实跃迁（开始/暂停/恢复/停止/已看）时派发 Webhook，避免进度心跳轰炸
            let trans = transition.as_deref()?;
            let name = crate::core::dict::webhook_event_for_playback_state(trans)?;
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
            crate::core::dict::WEBHOOK_EVENT_LIBRARY_NEW,
            json!({
                "event": crate::core::dict::WEBHOOK_EVENT_LIBRARY_NEW,
                "Server": { "title": server_name },
                "Library": { "id": library_id },
                "timestamp": now_iso(),
            }),
        )),
        _ => None,
    }
}
