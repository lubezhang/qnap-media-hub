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
    const timeoutMs = opts.timeout === undefined ? 20000 : opts.timeout;
    const fetchOpts = Object.assign({}, opts, { headers });
    delete fetchOpts.timeout;
    let timer = null;
    let controller = null;
    let externalAbort = null;
    if (timeoutMs > 0 || opts.signal) {
      controller = new AbortController();
      if (opts.signal) {
        if (opts.signal.aborted) {
          controller.abort();
        } else {
          externalAbort = () => controller.abort();
          opts.signal.addEventListener('abort', externalAbort, { once: true });
        }
      }
      if (timeoutMs > 0) {
        timer = setTimeout(() => controller.abort(new Error('请求超时，请检查网络连接')), timeoutMs);
      }
      fetchOpts.signal = controller.signal;
    }
    try {
      const res = await fetch(path, fetchOpts);
      if (res.status === 401 && !path.includes('/api/admin/login') && !path.includes('/api/admin/bootstrap/')) {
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
    } catch (e) {
      if (e && e.name === 'AbortError' && controller?.signal?.reason instanceof Error) {
        throw controller.signal.reason;
      }
      throw e;
    } finally {
      if (timer) clearTimeout(timer);
      if (externalAbort && opts.signal) {
        opts.signal.removeEventListener('abort', externalAbort);
      }
    }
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

  async function streamDownload(path, ticketPayload, filename) {
    const res = await api('/api/admin/download-ticket', {
      method: 'POST',
      body: JSON.stringify(ticketPayload),
    });
    const sep = path.includes('?') ? '&' : '?';
    const dlUrl = `${path}${sep}ticket=${encodeURIComponent(res.ticket)}`;
    const a = document.createElement('a');
    a.href = dlUrl;
    if (filename) a.download = filename;
    a.rel = 'noopener';
    document.body.appendChild(a);
    a.click();
    a.remove();
  }

  let modalCloseCallbacks = [];
  let modalSeq = 0;

  function getModalSeq() {
    return modalSeq;
  }

  function onModalClose(fn) {
    if (typeof fn === 'function') modalCloseCallbacks.push(fn);
  }

  function runModalCloseCallbacks() {
    const list = modalCloseCallbacks;
    modalCloseCallbacks = [];
    for (const fn of list) {
      try { fn(); } catch { /* ignore */ }
    }
  }

  function openModal(title, bodyHtml, { size = '' } = {}) {
    modalSeq += 1;
    runModalCloseCallbacks();
    const card = $('#generic-modal-card');
    card.className = `modal-card ${size}`;
    $('#generic-modal-title').textContent = title;
    $('#generic-modal-body').innerHTML = bodyHtml;
    $('#generic-modal').classList.remove('hidden');
    return $('#generic-modal-body');
  }

  function closeModal() {
    modalSeq += 1;
    $('#generic-modal').classList.add('hidden');
    runModalCloseCallbacks();
  }

  let confirmResolver = null;

  function resolveConfirm(result) {
    const modal = $('#confirm-modal');
    if (modal) modal.classList.add('hidden');
    const resolver = confirmResolver;
    confirmResolver = null;
    if (resolver) resolver(Boolean(result));
  }

  function confirmDialog({
    title = '确认操作',
    message = '',
    details = [],
    hint = '',
    hintTone = 'info',
    confirmText = '确定',
    cancelText = '取消',
    tone = 'primary',
    iconName = '',
  } = {}) {
    if (confirmResolver) resolveConfirm(false);
    const modal = $('#confirm-modal');
    if (!modal) {
      return Promise.resolve(false);
    }
    const safeTone = tone === 'danger' || tone === 'info' ? tone : 'primary';
    const safeHintTone = hintTone === 'warn' || hintTone === 'danger' ? hintTone : 'info';
    const defaultIcon = safeTone === 'danger' ? 'trash' : (safeTone === 'info' ? 'info' : 'info');
    const iconEl = $('#confirm-modal-icon');
    const titleEl = $('#confirm-modal-title');
    const bodyEl = $('#confirm-modal-body');
    const cancelBtn = $('#confirm-modal-cancel');
    const okBtn = $('#confirm-modal-ok');
    const closeBtn = $('#close-confirm-modal');

    titleEl.textContent = title;
    iconEl.className = `confirm-modal-icon ${safeTone}`;
    iconEl.innerHTML = icon(iconName || defaultIcon);

    const parts = [];
    if (message) {
      parts.push(`<p class="confirm-modal-message">${escapeHtml(message)}</p>`);
    }
    const validDetails = Array.isArray(details)
      ? details.filter((d) => d && d.label != null && d.value != null && String(d.value).trim() !== '')
      : [];
    if (validDetails.length) {
      parts.push(`<div class="confirm-detail-list">${validDetails.map((d) => {
        const valHtml = d.code
          ? `<code>${escapeHtml(String(d.value))}</code>`
          : escapeHtml(String(d.value));
        return `<div class="confirm-detail-row"><span class="confirm-detail-label">${escapeHtml(String(d.label))}</span><span class="confirm-detail-value">${valHtml}</span></div>`;
      }).join('')}</div>`);
    }
    if (hint) {
      parts.push(`<div class="confirm-modal-hint ${safeHintTone}">${escapeHtml(hint)}</div>`);
    }
    bodyEl.innerHTML = parts.join('');

    cancelBtn.textContent = cancelText;
    okBtn.textContent = confirmText;
    okBtn.className = safeTone === 'danger' ? 'btn danger' : 'btn primary';

    okBtn.onclick = () => resolveConfirm(true);
    cancelBtn.onclick = () => resolveConfirm(false);
    closeBtn.onclick = () => resolveConfirm(false);
    modal.onclick = (e) => {
      if (e.target === modal) resolveConfirm(false);
    };

    modal.classList.remove('hidden');
    setTimeout(() => {
      try {
        (safeTone === 'danger' ? cancelBtn : okBtn).focus();
      } catch { /* ignore */ }
    }, 0);

    return new Promise((resolve) => {
      confirmResolver = resolve;
    });
  }

  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && !document.querySelector('.ctx-menu')) {
      const cm = $('#confirm-modal');
      if (cm && !cm.classList.contains('hidden')) {
        e.preventDefault();
        resolveConfirm(false);
        return;
      }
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
  let wsWatchdogTimer = null;
  let wsFailures = 0;

  function resetWsWatchdog(ws) {
    if (wsWatchdogTimer) clearTimeout(wsWatchdogTimer);
    wsWatchdogTimer = setTimeout(() => {
      if (state.ws === ws && ws.readyState === WebSocket.OPEN) {
        try { ws.close(); } catch { /* ignore */ }
      }
    }, 120000);
  }

  function connectWs() {
    if (!state.token || !state.user?.is_admin) return;
    wsManualClose = false;
    if (wsReconnectTimer) { clearTimeout(wsReconnectTimer); wsReconnectTimer = null; }
    if (wsWatchdogTimer) { clearTimeout(wsWatchdogTimer); wsWatchdogTimer = null; }
    if (state.ws) { try { state.ws.close(); } catch {} }
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const url = `${proto}//${window.location.host}/api/admin/ws?X-Emby-Token=${encodeURIComponent(state.token)}`;
    try {
      const ws = new WebSocket(url);
      ws.onopen = () => {
        wsFailures = 0;
        resetWsWatchdog(ws);
      };
      ws.onmessage = (msg) => {
        resetWsWatchdog(ws);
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
            const baseDelay = Math.min(30000, 3000 * Math.pow(2, Math.min(wsFailures - 1, 4)));
            const jitter = baseDelay * (0.8 + Math.random() * 0.4);
            wsReconnectTimer = setTimeout(connectWs, Math.round(jitter));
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
    if (wsWatchdogTimer) { clearTimeout(wsWatchdogTimer); wsWatchdogTimer = null; }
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

  function proxyImageUrl(rawUrl) {
    const u = String(rawUrl || '').trim();
    if (!u) return '';
    if (u.startsWith('/') || u.startsWith('data:') || u.startsWith('blob:')) return u;
    if (!/^https?:\/\//i.test(u)) return u;
    const params = new URLSearchParams({ url: u });
    if (state.token) params.set('api_key', state.token);
    return `/api/admin/metadata/image-proxy?${params.toString()}`;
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
    streamDownload,
    proxyImageUrl,
    openModal,
    closeModal,
    getModalSeq,
    onModalClose,
    confirmDialog,
    connectWs,
    disconnectWs,
    updateActivityIndicator,
    libTypeLabel,
    libTypeIcon,
    icon,
    brandLogo,
  };
})();
