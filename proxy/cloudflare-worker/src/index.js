/**
 * QnapInfuse Cloudflare Worker 元数据代签代理（与 Plex /services/tmdb 协议同构）
 *
 * 环境变量（Secrets / Vars）：
 *   - TMDB_API_KEY   (必填 Secret): TMDB v3 API Key
 *   - PROXY_TOKEN    (可选 Secret): 访问口令；设置后客户端须提供 X-Proxy-Token / Bearer / ?token=
 *   - TMDB_API_BASE  (可选 Var): 默认 https://api.themoviedb.org/3
 *   - TMDB_IMAGE_BASE(可选 Var): 默认 https://image.tmdb.org/t/p
 */

const ALLOWED_IMAGE_SIZES = new Set([
  'w92', 'w154', 'w185', 'w300', 'w342', 'w500', 'w780', 'w1280', 'original',
]);

const CORS_HEADERS = {
  'Access-Control-Allow-Origin': '*',
  'Access-Control-Allow-Methods': 'GET, OPTIONS',
  'Access-Control-Allow-Headers': 'Content-Type, Authorization, X-Proxy-Token',
};

function jsonResponse(data, status = 200, extraHeaders = {}) {
  return new Response(JSON.stringify(data), {
    status,
    headers: {
      'Content-Type': 'application/json; charset=utf-8',
      ...CORS_HEADERS,
      ...extraHeaders,
    },
  });
}

function isAllDigits(s) {
  return /^[0-9]+$/.test(s);
}

function isSafeExtId(s) {
  return /^[A-Za-z0-9_-]{1,64}$/.test(s);
}

function isAllowedTmdbPath(path) {
  const trimmed = path.replace(/^\/+/, '');
  const segs = trimmed.split('/');
  if (segs.length === 1 && segs[0] === 'configuration') return true;
  if (segs.length === 2 && segs[0] === 'search' && (segs[1] === 'movie' || segs[1] === 'tv')) return true;
  if (segs.length === 2 && (segs[0] === 'movie' || segs[0] === 'tv') && isAllDigits(segs[1])) return true;
  if (
    segs.length === 3 &&
    (segs[0] === 'movie' || segs[0] === 'tv') &&
    isAllDigits(segs[1]) &&
    (segs[2] === 'images' || segs[2] === 'external_ids')
  ) {
    return true;
  }
  if (segs.length === 4 && segs[0] === 'tv' && isAllDigits(segs[1]) && segs[2] === 'season' && isAllDigits(segs[3])) {
    return true;
  }
  if (
    segs.length === 6 &&
    segs[0] === 'tv' &&
    isAllDigits(segs[1]) &&
    segs[2] === 'season' &&
    isAllDigits(segs[3]) &&
    segs[4] === 'episode' &&
    isAllDigits(segs[5])
  ) {
    return true;
  }
  if (segs.length === 2 && segs[0] === 'find' && isSafeExtId(segs[1])) return true;
  return false;
}

function validateTmdbUri(rawUri) {
  const trimmed = (rawUri || '').trim();
  if (!trimmed) return { error: 'uri 参数不能为空' };
  if (!trimmed.startsWith('/') || trimmed.startsWith('//')) {
    return { error: 'uri 必须是以单斜杠开头的相对路径' };
  }
  if (trimmed.includes('\\') || trimmed.includes('@') || /[\x00-\x1f\x7f]/.test(trimmed)) {
    return { error: 'uri 包含非法字符' };
  }
  const qIdx = trimmed.indexOf('?');
  const path = qIdx >= 0 ? trimmed.slice(0, qIdx) : trimmed;
  const rawQuery = qIdx >= 0 ? trimmed.slice(qIdx + 1) : '';
  if (path.includes('..') || path.includes('//') || !isAllowedTmdbPath(path)) {
    return { error: '不支持的 TMDB 接口路径' };
  }
  const params = new URLSearchParams();
  if (rawQuery) {
    for (const pair of rawQuery.split('&')) {
      if (!pair) continue;
      const eq = pair.indexOf('=');
      const kRaw = eq >= 0 ? pair.slice(0, eq) : pair;
      const vRaw = eq >= 0 ? pair.slice(eq + 1) : '';
      let k;
      let v;
      try {
        k = decodeURIComponent(kRaw.replace(/\+/g, ' '));
        v = decodeURIComponent(vRaw.replace(/\+/g, ' '));
      } catch {
        return { error: '查询参数编码非法' };
      }
      if (k.toLowerCase() === 'api_key') continue;
      params.append(k, v);
    }
  }
  return { path, params };
}

function validateImageRequest(size, file) {
  if (!ALLOWED_IMAGE_SIZES.has(size)) return '不支持的图片尺寸';
  const clean = (file || '').replace(/^\/+/, '');
  if (!clean || clean.length > 128) return '图片文件名长度非法';
  if (clean.includes('/') || clean.includes('\\') || clean.includes('..')) {
    return '图片文件名包含非法路径';
  }
  if (!/^[A-Za-z0-9._-]+$/.test(clean)) return '图片文件名包含非法字符';
  return null;
}

function checkToken(expected, request, url) {
  const exp = (expected || '').trim();
  if (!exp) return true;
  const xToken = (request.headers.get('X-Proxy-Token') || '').trim();
  if (xToken === exp) return true;
  const auth = request.headers.get('Authorization') || '';
  if (/^bearer\s+/i.test(auth) && auth.replace(/^bearer\s+/i, '').trim() === exp) {
    return true;
  }
  const qToken = (url.searchParams.get('token') || '').trim();
  if (qToken === exp) return true;
  return false;
}

export default {
  async fetch(request, env, ctx) {
    if (request.method === 'OPTIONS') {
      return new Response(null, { status: 204, headers: CORS_HEADERS });
    }
    if (request.method !== 'GET') {
      return jsonResponse({ error: '仅支持 GET 请求' }, 405);
    }

    const url = new URL(request.url);
    if (url.pathname === '/health') {
      return jsonResponse({
        ok: true,
        service: 'qnap-infuse-metadata-proxy',
        protocol: 'plex-services-tmdb',
      });
    }

    const apiKey = (env.TMDB_API_KEY || '').trim();
    if (!apiKey) {
      return jsonResponse({ error: '服务端未配置 TMDB_API_KEY' }, 500);
    }
    if (!checkToken(env.PROXY_TOKEN, request, url)) {
      return jsonResponse({ error: '无效的代理访问口令' }, 401);
    }

    const apiBase = (env.TMDB_API_BASE || 'https://api.themoviedb.org/3').trim().replace(/\/+$/, '');
    const imageBase = (env.TMDB_IMAGE_BASE || 'https://image.tmdb.org/t/p').trim().replace(/\/+$/, '');
    const cache = typeof caches !== 'undefined' ? caches.default : null;

    if (url.pathname === '/services/tmdb') {
      const parsed = validateTmdbUri(url.searchParams.get('uri'));
      if (parsed.error) return jsonResponse({ error: parsed.error }, 400);

      const upstreamUrl = new URL(`${apiBase}${parsed.path}`);
      for (const [k, v] of parsed.params.entries()) {
        upstreamUrl.searchParams.append(k, v);
      }
      // 使用不包含 token/api_key 的标准化键进行边缘缓存
      const cacheKeyUrl = new URL(`${url.origin}/__cache/tmdb${parsed.path}`);
      const sorted = [...parsed.params.entries()].sort((a, b) => a[0].localeCompare(b[0]) || a[1].localeCompare(b[1]));
      for (const [k, v] of sorted) cacheKeyUrl.searchParams.append(k, v);
      const cacheKey = new Request(cacheKeyUrl.toString(), { method: 'GET' });

      if (cache) {
        const hit = await cache.match(cacheKey);
        if (hit) {
          const cloned = new Response(hit.body, hit);
          Object.entries(CORS_HEADERS).forEach(([k, v]) => cloned.headers.set(k, v));
          return cloned;
        }
      }

      upstreamUrl.searchParams.set('api_key', apiKey);
      let upstreamResp;
      try {
        upstreamResp = await fetch(upstreamUrl.toString(), {
          headers: { Accept: 'application/json' },
        });
      } catch {
        return jsonResponse({ error: '上游 TMDB 请求失败' }, 502);
      }

      const body = await upstreamResp.arrayBuffer();
      const headers = new Headers({
        'Content-Type': upstreamResp.headers.get('Content-Type') || 'application/json; charset=utf-8',
        ...CORS_HEADERS,
      });
      if (upstreamResp.ok) {
        headers.set('Cache-Control', 'public, max-age=86400');
      }
      const out = new Response(body, { status: upstreamResp.status, headers });
      if (cache && upstreamResp.ok) {
        ctx.waitUntil(cache.put(cacheKey, out.clone()));
      }
      return out;
    }

    const imgMatch = url.pathname.match(/^\/services\/tmdb\/image\/([^/]+)\/(.+)$/);
    if (imgMatch) {
      const size = imgMatch[1];
      const file = imgMatch[2];
      const err = validateImageRequest(size, file);
      if (err) return jsonResponse({ error: err }, 400);

      const cacheKey = new Request(`${url.origin}/__cache/img/${size}/${file}`, { method: 'GET' });
      if (cache) {
        const hit = await cache.match(cacheKey);
        if (hit) {
          const cloned = new Response(hit.body, hit);
          Object.entries(CORS_HEADERS).forEach(([k, v]) => cloned.headers.set(k, v));
          return cloned;
        }
      }

      let upstreamResp;
      try {
        upstreamResp = await fetch(`${imageBase}/${size}/${file}`);
      } catch {
        return jsonResponse({ error: '上游 TMDB 图片请求失败' }, 502);
      }

      const body = await upstreamResp.arrayBuffer();
      const headers = new Headers({
        'Content-Type': upstreamResp.headers.get('Content-Type') || 'image/jpeg',
        ...CORS_HEADERS,
      });
      if (upstreamResp.ok) {
        headers.set('Cache-Control', 'public, max-age=2592000');
      }
      const out = new Response(body, { status: upstreamResp.status, headers });
      if (cache && upstreamResp.ok) {
        ctx.waitUntil(cache.put(cacheKey, out.clone()));
      }
      return out;
    }

    return jsonResponse({ error: '未找到接口' }, 404);
  },
};
