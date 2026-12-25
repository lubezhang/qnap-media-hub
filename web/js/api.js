(() => {
  const TOKEN_KEY = 'qnap_media_hub_admin_token';
  const WEB_PREFS_KEY = 'qnap_media_hub_web_prefs';

  const state = {
    token: localStorage.getItem(TOKEN_KEY) || '',
    user: null,
    libraries: [],
    serverName: 'QnapMediaHub',
    version: '1.0.0',
    showAdvanced: localStorage.getItem('qnap_media_hub_adv') === '1',
    ws: null,
    logListeners: [],
    alertListeners: [],
    jobListeners: [],
    sessionListeners: [],
    activeJobs: 0,
    activeSessions: 0,
  };

  const $ = (sel, root = document) => root.querySelector(sel);
  const $$ = (sel, root = document) => Array.from(root.querySelectorAll(sel));

  function escapeHtml(s) {
    return String(s ?? '').replace(/[&<>"']/g, (c) => ({
      '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'
    }[c]));
  }

  function toast(msg, ok = true) {
    const el = $('#toast');
    if (!el) return;
    el.textContent = msg;
    el.className = `toast ${ok ? 'ok' : 'err'}`;
    clearTimeout(toast._t);
    toast._t = setTimeout(() => el.classList.add('hidden'), 3200);
  }

  function formatBytes(bytes) {
    const n = Number(bytes || 0);
    if (n < 1024) return `${n} B`;
    if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
    if (n < 1024 * 1024 * 1024) return `${(n / 1024 / 1024).toFixed(1)} MB`;
    return `${(n / 1024 / 1024 / 1024).toFixed(2)} GB`;
  }

  function formatDuration(sec) {
    const s = Math.max(0, Math.round(Number(sec || 0)));
    const d = Math.floor(s / 86400);
    const h = Math.floor((s % 86400) / 3600);
    const m = Math.floor((s % 3600) / 60);
    if (d > 0) return `${d} 天 ${h} 小时`;
    if (h > 0) return `${h} 小时 ${m} 分钟`;
    return `${m} 分钟`;
  }

  function formatTime(iso) {
    if (!iso) return '-';
    try {
      const d = new Date(iso);
      return isNaN(d.getTime()) ? String(iso) : d.toLocaleString('zh-CN', { hour12: false });
    } catch { return String(iso); }
  }

  function getWebPrefs() {
    try { return JSON.parse(localStorage.getItem(WEB_PREFS_KEY) || '{}') || {}; }
    catch { return {}; }
  }

  function setWebPrefs(patch) {
    const merged = Object.assign({}, getWebPrefs(), patch);
    localStorage.setItem(WEB_PREFS_KEY, JSON.stringify(merged));
    if (window.QnapPlayer?.applySubtitleStyle) window.QnapPlayer.applySubtitleStyle();
    return merged;
  }

  async function api(path, opts = {}) {
    const headers = Object.assign({ 'Content-Type': 'application/json' }, opts.headers || {});
    if (state.token) headers['X-Emby-Token'] = state.token;
    const res = await fetch(path, Object.assign({}, opts, { headers }));
    if (res.status === 401 && !path.includes('/api/admin/login')) {
      window.QnapApp?.logout?.();
      throw new Error('登录已过期，请重新登录');
    }
    const text = await res.text();
    let data = null;
    try { data = text ? JSON.parse(text) : null; } catch { data = text; }
    if (!res.ok) {
      throw new Error((data && data.error) || `请求失败 (${res.status})`);
    }
    return data;
  }

  async function downloadFile(path, filename) {
    const headers = {};
    if (state.token) headers['X-Emby-Token'] = state.token;
    const res = await fetch(path, { headers });
    if (res.status === 401) {
      window.QnapApp?.logout?.();
      throw new Error('登录已过期，请重新登录');
    }
    if (!res.ok) {
      const errText = await res.text();
      throw new Error(errText || `下载失败 (${res.status})`);
    }
    const blob = await res.blob();
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  function openModal(title, bodyHtml, { size = '' } = {}) {
    const card = $('#generic-modal-card');
    card.className = `modal-card ${size}`;
    $('#generic-modal-title').textContent = title;
    $('#generic-modal-body').innerHTML = bodyHtml;
    $('#generic-modal').classList.remove('hidden');
    return $('#generic-modal-body');
  }

  function closeModal() {
    $('#generic-modal').classList.add('hidden');
  }

  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && !document.querySelector('.ctx-menu')) {
      const gm = $('#generic-modal');
      if (gm && !gm.classList.contains('hidden')) closeModal();
    }
  });

  function updateActivityIndicator() {
    const dot = $('#activity-dot');
    const cnt = $('#activity-count');
    const total = state.activeJobs + state.activeSessions;
    if (!dot || !cnt) return;
    if (total > 0) {
      dot.classList.remove('hidden');
      cnt.classList.remove('hidden');
      cnt.textContent = String(total);
    } else {
      dot.classList.add('hidden');
      cnt.classList.add('hidden');
    }
  }

  let wsManualClose = false;
  let wsReconnectTimer = null;
  let wsFailures = 0;

  function connectWs() {
    if (!state.token || !state.user?.is_admin) return;
    wsManualClose = false;
    if (wsReconnectTimer) { clearTimeout(wsReconnectTimer); wsReconnectTimer = null; }
    if (state.ws) { try { state.ws.close(); } catch {} }
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const url = `${proto}//${window.location.host}/api/admin/ws?X-Emby-Token=${encodeURIComponent(state.token)}`;
    try {
      const ws = new WebSocket(url);
      ws.onopen = () => { wsFailures = 0; };
      ws.onmessage = (msg) => {
        try {
          const pkt = JSON.parse(msg.data);
          if (pkt.channel === 'log') {
            state.logListeners.forEach((fn) => fn(pkt.data));
          } else if (pkt.channel === 'event' && pkt.data) {
            const ev = pkt.data;
            if (ev.kind === 'alert') {
              state.alertListeners.forEach((fn) => fn(ev));
            } else if (ev.kind === 'job_update' || ev.kind === 'scan_progress') {
              state.jobListeners.forEach((fn) => fn(ev));
              if (!state.jobListeners.length) {
                if (ev.status === 'running' || ev.status === 'paused') state.activeJobs = Math.max(1, state.activeJobs);
                else if (ev.status === 'completed' || ev.status === 'failed' || ev.status === 'stopped') state.activeJobs = Math.max(0, state.activeJobs - 1);
                updateActivityIndicator();
              }
            } else if (ev.kind === 'library_updated' || ev.kind === 'media_changed') {
              state.jobListeners.forEach((fn) => fn(ev));
            } else if (ev.kind === 'playback_state' || ev.kind === 'session_terminated') {
              state.sessionListeners.forEach((fn) => fn(ev));
            }
          }
        } catch { /* ignore */ }
      };
      ws.onclose = async () => {
        if (state.ws === ws) {
          state.ws = null;
          if (!wsManualClose && state.token && state.user?.is_admin) {
            wsFailures += 1;
            if (wsFailures >= 3) {
              try {
                const probe = await fetch('/api/admin/account', {
                  headers: { 'X-Emby-Token': state.token },
                });
                if (probe.status === 401 || probe.status === 403) {
                  window.QnapApp?.logout?.();
                  return;
                }
              } catch { /* ignore transient network failure */ }
            }
            const delay = Math.min(30000, 3000 * Math.pow(2, Math.min(wsFailures - 1, 4)));
            wsReconnectTimer = setTimeout(connectWs, delay);
          }
        }
      };
      state.ws = ws;
    } catch {
      state.ws = null;
    }
  }

  function disconnectWs() {
    wsManualClose = true;
    wsFailures = 0;
    if (wsReconnectTimer) { clearTimeout(wsReconnectTimer); wsReconnectTimer = null; }
    if (state.ws) {
      try { state.ws.close(); } catch {}
      state.ws = null;
    }
  }

  function libTypeLabel(t) {
    return window.QnapDict ? window.QnapDict.shortLabel('library_types', t, '电影') : (t === 'tvshows' ? '剧集' : t === 'other' ? '其他视频' : '电影');
  }

  const icon = (name, cls = '') => window.QnapIcons ? window.QnapIcons.icon(name, cls) : '';
  const brandLogo = (size = 28) => window.QnapIcons ? window.QnapIcons.brandLogo(size) : '';

  function libTypeIcon(t, cls = '') {
    const iconName = window.QnapDict?.item('library_types', t)?.icon || (t === 'tvshows' ? 'tv' : t === 'other' ? 'video' : 'movie');
    return icon(iconName, cls);
  }

  window.QI = {
    TOKEN_KEY,
    state,
    $,
    $$,
    escapeHtml,
    toast,
    formatBytes,
    formatDuration,
    formatTime,
    getWebPrefs,
    setWebPrefs,
    api,
    downloadFile,
    openModal,
    closeModal,
    connectWs,
    disconnectWs,
    updateActivityIndicator,
    libTypeLabel,
    libTypeIcon,
    icon,
    brandLogo,
  };
})();
