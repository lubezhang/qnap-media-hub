mod library;
mod manage;
mod nodes;
mod playback;
pub mod routes;
pub mod xml;

use std::collections::HashMap;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use crate::api::{json_error, AppState};
use crate::auth;
use crate::db::UserRecord;

pub fn require_plex_user(
    state: &AppState,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
) -> Result<UserRecord, Response> {
    let info = auth::extract_client_auth(headers, query);
    let Some(token) = info.token else {
        return Err(json_error(StatusCode::UNAUTHORIZED, "缺少 X-Plex-Token"));
    };
    match state.db.get_user_by_token(&token) {
        Ok(Some(user)) => Ok(user),
        Ok(None) => Err(json_error(StatusCode::UNAUTHORIZED, "X-Plex-Token 无效")),
        Err(e) => Err(json_error(StatusCode::INTERNAL_SERVER_ERROR, &e)),
    }
}

#[derive(Deserialize)]
pub struct PlexLoginReq {
    pub username: String,
    pub password: String,
}

/// 本地零云端 Plex Token 登录接口。
pub async fn plex_login(State(state): State<AppState>, Json(req): Json<PlexLoginReq>) -> Response {
    if state.pairing.needs_setup(&state.db) {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "系统尚未初始化管理员账号，请先在 Web 管理控制台输入配对码设置管理员密码",
        );
    }
    let uname = req.username.trim();
    if state.login_limiter.is_blocked(uname) {
        return json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "登录失败次数过多，请 10 分钟后再试",
        );
    }
    let user = match state.db.get_user_by_username(uname) {
        Ok(Some(u)) => u,
        _ => {
            state.login_limiter.record_failure(uname);
            return json_error(StatusCode::UNAUTHORIZED, "用户名或密码错误");
        }
    };
    if !auth::verify_password(&req.password, &user.password_hash) {
        state.login_limiter.record_failure(uname);
        return json_error(StatusCode::UNAUTHORIZED, "用户名或密码错误");
    }
    state.login_limiter.reset(uname);
    let token = match state.db.create_token_with_protocol(
        &user.id,
        Some("plex-client"),
        Some("Plex Client"),
        Some("Plex"),
        "plex",
    ) {
        Ok(t) => t,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    Json(json!({
        "token": token,
        "machineIdentifier": state.config.server_id,
        "serverName": state.config.server_name,
        "user": {
            "id": user.id,
            "username": user.username,
            "is_admin": user.is_admin
        }
    }))
    .into_response()
}
