use std::collections::HashSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{HeaderMap, HeaderName, AUTHORIZATION, COOKIE, LOCATION};
use reqwest::redirect::Policy;
use reqwest::{Client, Response, StatusCode, Url};

/// 判断 IP 是否属于回环、内网私网、链路本地、保留或未指定地址（SSRF 防护）。
pub fn is_forbidden_outbound_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_forbidden_ipv4(mapped);
            }
            let seg = v6.segments();
            if !v6.is_loopback() && seg[..6] == [0, 0, 0, 0, 0, 0] {
                let compat = Ipv4Addr::new(
                    (seg[6] >> 8) as u8,
                    (seg[6] & 0xff) as u8,
                    (seg[7] >> 8) as u8,
                    (seg[7] & 0xff) as u8,
                );
                return is_forbidden_ipv4(compat);
            }
            let seg0 = seg[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                // Unique local fc00::/7
                || (seg0 & 0xfe00) == 0xfc00
                // Link-local fe80::/10
                || (seg0 & 0xffc0) == 0xfe80
        }
    }
}

fn is_forbidden_ipv4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_documentation()
        || v4.is_unspecified()
        || v4.is_multicast()
        // 0.0.0.0/8 ("this network")
        || o[0] == 0
        // CGNAT 100.64.0.0/10
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
        // Benchmarking 198.18.0.0/15
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
}

/// 同步校验出站 URL 的协议与字面主机/IP（不执行 DNS 解析）。
/// 适用于配置保存阶段（离线环境或仅需语法+字面 IP 拦截时）。
pub fn validate_outbound_url(raw: &str, allow_private: bool) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL 不能为空".to_string());
    }
    let parsed = Url::parse(trimmed).map_err(|e| format!("无效的 URL: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("仅支持 http:// 或 https:// 协议".to_string());
    }
    let host_str = parsed
        .host_str()
        .ok_or_else(|| "URL 缺少主机名".to_string())?;
    if !allow_private {
        let bare = host_str.trim_start_matches('[').trim_end_matches(']');
        let lower = bare.to_ascii_lowercase();
        if lower == "localhost"
            || lower.ends_with(".localhost")
            || lower.ends_with(".local")
            || lower.ends_with(".internal")
        {
            return Err("出于安全考虑，禁止访问本机或内网域名".to_string());
        }
        if let Ok(ip) = bare.parse::<IpAddr>() {
            if is_forbidden_outbound_ip(ip) {
                return Err(format!("出于安全考虑，禁止访问私网/回环地址: {ip}"));
            }
        }
    }
    Ok(parsed)
}

/// 综合校验出站 URL：在纯代理环境下避免本地 DNS 解析误杀合法公网域名，同时始终拦截字面私网/回环地址。
pub async fn validate_outbound_url_checked(
    raw: &str,
    allow_private: bool,
    proxy_configured: bool,
) -> Result<Url, String> {
    if proxy_configured || allow_private {
        validate_outbound_url(raw, allow_private)
    } else {
        validate_outbound_url_async(raw, false).await
    }
}

/// 异步校验出站 URL，并在 `allow_private == false` 时解析 DNS 拒绝内网/回环目标。
pub async fn validate_outbound_url_async(
    raw: &str,
    allow_private: bool,
) -> Result<Url, String> {
    let parsed = validate_outbound_url(raw, allow_private)?;
    if allow_private {
        return Ok(parsed);
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "URL 缺少主机名".to_string())?;
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.parse::<IpAddr>().is_ok() {
        // 已在 validate_outbound_url 校验完毕
        return Ok(parsed);
    }
    let port = parsed.port_or_known_default().unwrap_or(80);
    let addrs = tokio::net::lookup_host((bare, port))
        .await
        .map_err(|e| format!("无法解析目标主机 {bare}: {e}"))?;
    let mut found = false;
    for sa in addrs {
        found = true;
        if is_forbidden_outbound_ip(sa.ip()) {
            return Err(format!(
                "出于安全考虑，目标主机 {bare} 解析至受限地址: {}",
                sa.ip()
            ));
        }
    }
    if !found {
        return Err(format!("目标主机 {bare} 未解析出任何 IP 地址"));
    }
    Ok(parsed)
}

/// 统一判断两个 URL 是否同主机（忽略大小写，用于允许用户显式配置的自定义本地镜像地址）。
pub fn url_matches_allowed_host(target: &str, allowed_base: &str) -> bool {
    let Ok(t) = Url::parse(target.trim()) else {
        return false;
    };
    let Ok(b) = Url::parse(allowed_base.trim()) else {
        return false;
    };
    t.host_str()
        .zip(b.host_str())
        .map(|(th, bh)| th.eq_ignore_ascii_case(bh))
        .unwrap_or(false)
        && t.port_or_known_default() == b.port_or_known_default()
}

/// 防 DNS Rebinding 的自定义 DNS 解析器：在 reqwest 建立 TCP 连接前即时拦截解析到内网/回环的 IP，
/// 同时放行用户显式配置的自定义镜像站与代理服务器主机名。
struct SafeDnsResolver {
    allowed_private_hosts: HashSet<String>,
}

impl SafeDnsResolver {
    fn from_urls(allowed_bases: &[&str], proxy: &str) -> Self {
        let mut set = HashSet::new();
        for raw in allowed_bases.iter().copied().chain(std::iter::once(proxy)) {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(u) = Url::parse(trimmed) {
                if let Some(h) = u.host_str() {
                    let bare = h.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
                    if !bare.is_empty() {
                        set.insert(bare);
                    }
                }
            }
        }
        Self {
            allowed_private_hosts: set,
        }
    }
}

impl Resolve for SafeDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let bare = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        let allow_private = self.allowed_private_hosts.contains(&bare);
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .collect();
            if addrs.is_empty() {
                return Err(Box::new(io::Error::new(
                    io::ErrorKind::AddrNotAvailable,
                    format!("目标主机 {host} 未解析出任何 IP 地址"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            if !allow_private {
                for sa in &addrs {
                    if is_forbidden_outbound_ip(sa.ip()) {
                        return Err(Box::new(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            format!(
                                "出于安全考虑，目标主机 {host} 解析至受限地址: {}",
                                sa.ip()
                            ),
                        )) as Box<dyn std::error::Error + Send + Sync>);
                    }
                }
            }
            let iter: Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

/// 统一构建禁用自动重定向且内置防 DNS Rebinding 解析器的安全 `reqwest::Client`。
pub fn build_safe_http_client(
    timeout_secs: u64,
    proxy: &str,
    user_agent: Option<&str>,
    allowed_private_bases: &[&str],
) -> Result<Client, String> {
    let resolver = Arc::new(SafeDnsResolver::from_urls(allowed_private_bases, proxy));
    let mut builder = Client::builder()
        .timeout(Duration::from_secs(timeout_secs.max(1)))
        .connect_timeout(Duration::from_secs(timeout_secs.clamp(1, 10)))
        .redirect(Policy::none())
        .dns_resolver(resolver);
    if let Some(ua) = user_agent {
        builder = builder.user_agent(ua);
    }
    let trimmed = proxy.trim();
    if !trimmed.is_empty() {
        let p = reqwest::Proxy::all(trimmed).map_err(|e| {
            tracing::warn!(proxy = trimmed, error = %e, "HTTP 代理配置无效");
            format!("HTTP 代理配置无效: {e}")
        })?;
        builder = builder.proxy(p);
    }
    builder.build().map_err(|e| format!("构建安全 HTTP 客户端失败: {e}"))
}

fn is_same_origin(a: &Url, b: &Url) -> bool {
    a.scheme().eq_ignore_ascii_case(b.scheme())
        && a.host_str()
            .zip(b.host_str())
            .map(|(ah, bh)| ah.eq_ignore_ascii_case(bh))
            .unwrap_or(false)
        && a.port_or_known_default() == b.port_or_known_default()
}

/// 手工逐跳跟随重定向的安全 GET 请求：
/// - 每一跳（含首跳）均通过 `validate_outbound_url_checked` 校验，阻断 302 跳转内网 SSRF；
/// - 跨源重定向时自动剥离 `Authorization`、`Cookie` 与 `X-Plex-*` 敏感请求头。
pub async fn send_get_with_safe_redirects(
    http: &Client,
    initial_url: &str,
    mut headers: HeaderMap,
    max_redirects: usize,
    allowed_bases: &[&str],
    proxy_configured: bool,
) -> Result<Response, String> {
    let mut current_url = initial_url.trim().to_string();
    for hop in 0..=max_redirects {
        let allow_private = allowed_bases
            .iter()
            .any(|base| !base.trim().is_empty() && url_matches_allowed_host(&current_url, base));
        let parsed =
            validate_outbound_url_checked(&current_url, allow_private, proxy_configured).await?;
        let resp = http
            .get(parsed.clone())
            .headers(headers.clone())
            .send()
            .await
            .map_err(|e| format!("HTTP 请求失败: {e}"))?;
        let status = resp.status();
        let is_redirect = matches!(
            status,
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        );
        if !is_redirect || hop == max_redirects {
            return Ok(resp);
        }
        let Some(loc_raw) = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()) else {
            return Ok(resp);
        };
        let next_parsed = parsed
            .join(loc_raw.trim())
            .map_err(|e| format!("无效的重定向目标: {e}"))?;
        if !matches!(next_parsed.scheme(), "http" | "https") {
            return Err("已拦截非 HTTP/HTTPS 重定向协议".to_string());
        }
        if !is_same_origin(&parsed, &next_parsed) {
            let to_remove: Vec<HeaderName> = headers
                .keys()
                .filter(|k| {
                    let lower = k.as_str().to_ascii_lowercase();
                    *k == AUTHORIZATION || *k == COOKIE || lower.starts_with("x-plex-")
                })
                .cloned()
                .collect();
            for name in to_remove {
                headers.remove(name);
            }
        }
        current_url = next_parsed.to_string();
    }
    Err("超过最大重定向次数".to_string())
}

/// 统一构建带超时、可选代理与重定向策略的 `reqwest::Client`。
/// 代理字符串无效时会记录 warning 并返回显式错误（不再静默吞掉）。
pub fn build_http_client(
    timeout_secs: u64,
    proxy: &str,
    redirect_policy: Policy,
    user_agent: Option<&str>,
) -> Result<Client, String> {
    let mut builder = Client::builder()
        .timeout(Duration::from_secs(timeout_secs.max(1)))
        .connect_timeout(Duration::from_secs(timeout_secs.clamp(1, 10)))
        .redirect(redirect_policy);
    if let Some(ua) = user_agent {
        builder = builder.user_agent(ua);
    }
    let trimmed = proxy.trim();
    if !trimmed.is_empty() {
        let p = reqwest::Proxy::all(trimmed).map_err(|e| {
            tracing::warn!(proxy = trimmed, error = %e, "HTTP 代理配置无效");
            format!("HTTP 代理配置无效: {e}")
        })?;
        builder = builder.proxy(p);
    }
    builder.build().map_err(|e| format!("构建 HTTP 客户端失败: {e}"))
}

/// 分块流式读取响应体并严格限制最大字节数，防止先整包读入内存导致 NAS OOM。
pub async fn read_response_bytes_limited(
    mut resp: Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if let Some(cl) = resp.content_length() {
        if cl > max_bytes as u64 {
            return Err(format!("响应体积 {cl} 字节超过上限 {max_bytes} 字节"));
        }
    }
    let init_cap = resp
        .content_length()
        .map(|n| (n as usize).min(max_bytes).min(256 * 1024))
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(init_cap);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("读取响应流失败: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("响应体积超过上限 {max_bytes} 字节，已中止读取"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_private_and_loopback_urls() {
        assert!(validate_outbound_url("http://127.0.0.1:8080/x", false).is_err());
        assert!(validate_outbound_url("http://[::1]:8080/x", false).is_err());
        assert!(validate_outbound_url("http://localhost/admin", false).is_err());
        assert!(validate_outbound_url("http://192.168.1.1/", false).is_err());
        assert!(validate_outbound_url("http://10.0.0.5/", false).is_err());
        assert!(validate_outbound_url("http://172.16.0.1/", false).is_err());
        assert!(validate_outbound_url("http://169.254.169.254/latest", false).is_err());
        assert!(validate_outbound_url("http://100.64.0.1/", false).is_err());
        assert!(validate_outbound_url("http://[::ffff:127.0.0.1]/", false).is_err());
        assert!(validate_outbound_url("file:///etc/passwd", false).is_err());
        assert!(validate_outbound_url("https://example.com/hook", false).is_ok());
        assert!(validate_outbound_url("http://127.0.0.1:8080/x", true).is_ok());
    }
}
