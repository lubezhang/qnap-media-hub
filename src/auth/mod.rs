pub mod acl;
pub mod pairing;

use std::collections::HashMap;

use http::HeaderMap;
use pbkdf2::password_hash::{
    rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString,
};
use pbkdf2::Pbkdf2;
use rand::RngCore;
use regex::Regex;

/// 使用 PBKDF2-HMAC-SHA256 生成加盐密码哈希
pub fn hash_password(password: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut OsRng);
    Pbkdf2
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| format!("密码哈希失败: {e}"))
}

/// 校验明文密码与已存储的 PHC 哈希
pub fn verify_password(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Pbkdf2.verify_password(password.as_bytes(), &parsed).is_ok()
}

/// 生成 32 字节随机 hex Token
pub fn generate_token() -> String {
    let mut buf = [0u8; 32];
    OsRng.fill_bytes(&mut buf);
    hex::encode(buf)
}

#[derive(Debug, Clone, Default)]
pub struct ClientAuthInfo {
    pub token: Option<String>,
    pub client: Option<String>,
    pub device: Option<String>,
    pub device_id: Option<String>,
    pub version: Option<String>,
}

/// 解析 `X-Emby-Authorization` / `Authorization` / `X-Emby-Token` / Query `api_key`
pub fn extract_client_auth(
    headers: &HeaderMap,
    query: &HashMap<String, String>,
) -> ClientAuthInfo {
    let mut info = ClientAuthInfo::default();

    for name in ["x-emby-authorization", "authorization"] {
        if let Some(val) = headers.get(name).and_then(|v| v.to_str().ok()) {
            parse_mediabrowser_header(val, &mut info);
        }
    }

    if info.token.is_none() {
        for name in ["x-emby-token", "x-mediabrowser-token", "x-plex-token"] {
            if let Some(val) = headers.get(name).and_then(|v| v.to_str().ok()) {
                let t = val.trim();
                if !t.is_empty() {
                    info.token = Some(t.to_string());
                    break;
                }
            }
        }
    }

    if info.token.is_none() {
        for key in ["api_key", "ApiKey", "apiKey", "token", "X-Emby-Token", "X-Plex-Token"] {
            if let Some(val) = query.get(key) {
                let t = val.trim();
                if !t.is_empty() {
                    info.token = Some(t.to_string());
                    break;
                }
            }
        }
    }

    if info.client.is_none() {
        info.client = header_or_query(headers, query, "x-plex-product", "X-Plex-Product");
    }
    if info.device.is_none() {
        info.device = header_or_query(headers, query, "x-plex-device", "X-Plex-Device");
    }
    if info.device_id.is_none() {
        info.device_id = header_or_query(
            headers,
            query,
            "x-plex-client-identifier",
            "X-Plex-Client-Identifier",
        );
    }

    info
}

fn header_or_query(
    headers: &HeaderMap,
    query: &HashMap<String, String>,
    header_name: &str,
    query_key: &str,
) -> Option<String> {
    headers
        .get(header_name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            query
                .get(query_key)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}

fn parse_mediabrowser_header(header_value: &str, out: &mut ClientAuthInfo) {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"([A-Za-z_]+)\s*=\s*"([^"]*)""#).unwrap());
    for cap in re.captures_iter(header_value) {
        let key = cap[1].to_ascii_lowercase();
        let val = cap[2].trim().to_string();
        if val.is_empty() {
            continue;
        }
        match key.as_str() {
            "token" if out.token.is_none() => out.token = Some(val),
            "client" if out.client.is_none() => out.client = Some(val),
            "device" if out.device.is_none() => out.device = Some(val),
            "deviceid" if out.device_id.is_none() => out.device_id = Some(val),
            "version" if out.version.is_none() => out.version = Some(val),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    #[test]
    fn password_hash_roundtrip() {
        let h = hash_password("secret123").unwrap();
        assert!(verify_password("secret123", &h));
        assert!(!verify_password("wrong", &h));
    }

    #[test]
    fn parses_infuse_authorization_header() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-emby-authorization",
            HeaderValue::from_static(
                r#"MediaBrowser Token="abc123", Client="Infuse-Direct", Version="8.0", Device="AppleTV", DeviceId="dev-1""#,
            ),
        );
        let q = HashMap::new();
        let info = extract_client_auth(&headers, &q);
        assert_eq!(info.token.as_deref(), Some("abc123"));
        assert_eq!(info.client.as_deref(), Some("Infuse-Direct"));
        assert_eq!(info.device.as_deref(), Some("AppleTV"));
        assert_eq!(info.device_id.as_deref(), Some("dev-1"));
        assert_eq!(info.version.as_deref(), Some("8.0"));
    }

    #[test]
    fn falls_back_to_query_api_key() {
        let headers = HeaderMap::new();
        let mut q = HashMap::new();
        q.insert("api_key".to_string(), "tok-xyz".to_string());
        let info = extract_client_auth(&headers, &q);
        assert_eq!(info.token.as_deref(), Some("tok-xyz"));
    }
}
