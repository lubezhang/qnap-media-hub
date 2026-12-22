(() => {
  const TOKEN_KEY = 'qnap_infuse_admin_token';
  let token = localStorage.getItem(TOKEN_KEY) || '';
  let currentUser = null;
  let allLibraries = [];
  let fsCurrent = '/';
  let fsParent = null;
  let wsConn = null;

  const $ = (sel) => document.querySelector(sel);
  const $$ = (sel) => document.querySelectorAll(sel);

  const toast = (msg, ok = true) => {
    const el = $('#toast');
    el.textContent = msg;
    el.className = `toast ${ok ? 'ok' : 'err'}`;
    clearTimeout(toast._t);
    toast._t = setTimeout(() => el.classList.add('hidden'), 3000);
  };

  function escapeHtml(s) {
    return String(s ?? '').replace(/[&<>"']/g, (c) => ({
      '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'
    }[c]));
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
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    return h > 0 ? `${h} 小时 ${m} 分钟` : `${m} 分钟`;
  }

  async function api(path, opts = {}) {
    const headers = Object.assign({ 'Content-Type': 'application/json' }, opts.headers || {});
    if (token) headers['X-Emby-Token'] = token;
    const res = await fetch(path, Object.assign({}, opts, { headers }));
    if (res.status === 401) {
      logout();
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

  function switchTab(name) {
    $$('.nav-item').forEach((b) => b.classList.toggle('active', b.dataset.tab === name));
    $$('.tab-panel').forEach((p) => p.classList.toggle('active', p.id === `tab-${name}`));
    if (name === 'home') loadHome();
    if (name === 'browse') loadBrowse();
    if (name === 'collections') loadCollections();
    if (name === 'playlists') loadPlaylists();
    if (name === 'dashboard' && currentUser?.is_admin) loadDashboard();
    if (name === 'libraries' && currentUser?.is_admin) loadLibraries();
    if (name === 'users' && currentUser?.is_admin) loadUsers();
    if (name === 'settings' && currentUser?.is_admin) loadSettings();
  }

  function showLogin() {
    $('#login-view').classList.remove('hidden');
    $('#app-view').classList.add('hidden');
    if (wsConn) { try { wsConn.close(); } catch {} wsConn = null; }
  }

  function showApp() {
    $('#login-view').classList.add('hidden');
    $('#app-view').classList.remove('hidden');
    const isAdmin = Boolean(currentUser?.is_admin);
    $$('.admin-only').forEach((el) => el.classList.toggle('hidden', !isAdmin));
    $('#current-user').textContent = currentUser?.username || '';
    $('#current-role').textContent = isAdmin ? '管理员' : '普通用户';
  }

  function logout() {
    token = '';
    currentUser = null;
    localStorage.removeItem(TOKEN_KEY);
    showLogin();
  }

  function connectWs() {
    if (!token || !currentUser?.is_admin) return;
    if (wsConn) { try { wsConn.close(); } catch {} }
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const url = `${proto}//${window.location.host}/:/websockets/notifications?X-Plex-Token=${encodeURIComponent(token)}`;
    try {
      wsConn = new WebSocket(url);
      wsConn.onmessage = () => {
        if ($('#tab-dashboard').classList.contains('active')) {
          loadStats();
        }
      };
      wsConn.onclose = () => { wsConn = null; };
    } catch {
      wsConn = null;
    }
  }

  function posterBadgeText(item) {
    const b = item.badges || {};
    if (b.height >= 2160) return '4K';
    if (b.height >= 1080) return '1080P';
    if (b.video_range === 'DOVI') return 'DV';
    if (b.video_range === 'HDR10' || b.video_range === 'HDR10+') return 'HDR';
    return '';
  }

  function renderPosterCard(item) {
    const imgUrl = `/Items/${encodeURIComponent(item.id)}/Images/Primary`;
    const badge = posterBadgeText(item);
    const pct = item.user_data?.played_percentage || 0;
    const sub = item.item_type === 'Episode'
      ? `S${item.season_number || 1}E${item.episode_number || 1}`
      : (item.year || (item.item_type === 'Series' ? '剧集' : '电影'));
    return `
      <div class="poster-card" data-item-id="${escapeHtml(item.id)}">
        <div class="poster-art">
          ${badge ? `<span class="poster-badge">${escapeHtml(badge)}</span>` : ''}
          <img src="${imgUrl}" alt="${escapeHtml(item.title)}" loading="lazy" onerror="this.remove();this.parentElement.insertAdjacentText('beforeend','${escapeHtml(item.title).replace(/'/g, '')}')">
          ${pct > 0 && !item.user_data?.played ? `<div class="poster-progress"><span style="width:${Math.min(100, pct)}%"></span></div>` : ''}
        </div>
        <div class="poster-meta">
          <div class="poster-title" title="${escapeHtml(item.title)}">${escapeHtml(item.title)}</div>
          <div class="poster-sub">${escapeHtml(sub)}${item.user_data?.played ? ' · 已看' : ''}</div>
        </div>
      </div>`;
  }

  function bindPosterClicks(container) {
    container.querySelectorAll('[data-item-id]').forEach((card) => {
      card.onclick = () => openDetail(card.dataset.itemId);
    });
  }

  async function loadHome() {
    const data = await api('/api/admin/home');
    allLibraries = data.libraries || [];
    updateBrowseLibFilter();

    const cwBlock = $('#home-continue-block');
    if (data.continue_watching?.length) {
      cwBlock.classList.remove('hidden');
      $('#home-continue').innerHTML = data.continue_watching.map(renderPosterCard).join('');
      bindPosterClicks($('#home-continue'));
    } else {
      cwBlock.classList.add('hidden');
    }

    const nuBlock = $('#home-nextup-block');
    if (data.next_up?.length) {
      nuBlock.classList.remove('hidden');
      $('#home-nextup').innerHTML = data.next_up.map(renderPosterCard).join('');
      bindPosterClicks($('#home-nextup'));
    } else {
      nuBlock.classList.add('hidden');
    }

    $('#home-libs').innerHTML = allLibraries.length
      ? allLibraries.map((l) => `
          <div class="lib-chip" data-open-lib="${escapeHtml(l.id)}">
            <strong>${escapeHtml(l.name)}</strong>
            <span class="muted small">${l.collection_type === 'tvshows' ? '剧集' : '电影'}</span>
          </div>`).join('')
      : '<span class="muted">暂无可用媒体库</span>';
    $('#home-libs').querySelectorAll('[data-open-lib]').forEach((el) => {
      el.onclick = () => {
        $('#browse-lib-filter').value = el.dataset.openLib;
        switchTab('browse');
      };
    });

    const latestEl = $('#home-latest');
    latestEl.innerHTML = data.latest?.length
      ? data.latest.map(renderPosterCard).join('')
      : '<div class="muted">还没有扫描到媒体内容</div>';
    bindPosterClicks(latestEl);

    const colBlock = $('#home-collections-block');
    if (data.collections?.length) {
      colBlock.classList.remove('hidden');
      $('#home-collections').innerHTML = data.collections.map((c) => `
        <div class="lib-chip" data-open-col="${escapeHtml(c.id)}">
          <strong>${escapeHtml(c.name)}</strong>
          <span class="muted small">${c.item_count} 部影片</span>
        </div>`).join('');
      $('#home-collections').querySelectorAll('[data-open-col]').forEach((el) => {
        el.onclick = () => { switchTab('collections'); };
      });
    } else {
      colBlock.classList.add('hidden');
    }
  }

  function updateBrowseLibFilter() {
    const sel = $('#browse-lib-filter');
    const prev = sel.value;
    sel.innerHTML = '<option value="">全部媒体库</option>' +
      allLibraries.map((l) => `<option value="${escapeHtml(l.id)}">${escapeHtml(l.name)}</option>`).join('');
    sel.value = prev;
  }

  async function loadBrowse() {
    const params = new URLSearchParams({
      types: $('#browse-type-filter').value,
      limit: '200',
    });
    const libId = $('#browse-lib-filter').value;
    const q = $('#browse-search').value.trim();
    if (libId) params.set('library_id', libId);
    if (q) params.set('q', q);
    const data = await api(`/api/admin/media?${params}`);
    const grid = $('#browse-grid');
    if (!data.items?.length) {
      grid.innerHTML = '<div class="muted">未找到匹配媒体</div>';
      return;
    }
    grid.innerHTML = data.items.map(renderPosterCard).join('');
    bindPosterClicks(grid);
  }

  function buildTechBadges(file) {
    if (!file) return '';
    const badges = [];
    const streams = file.streams || [];
    const vs = streams.find((s) => s.stream_type === 'Video');
    const aus = streams.find((s) => s.stream_type === 'Audio');
    const h = vs?.height || file.height;
    if (h >= 2160) badges.push('<span class="badge accent">4K</span>');
    else if (h >= 1080) badges.push('<span class="badge">1080p</span>');
    else if (h >= 720) badges.push('<span class="badge">720p</span>');

    if (vs?.video_range && vs.video_range !== 'SDR') {
      badges.push(`<span class="badge accent">${escapeHtml(vs.video_range)}</span>`);
    }
    if (vs?.codec || file.video_codec) {
      badges.push(`<span class="badge">${escapeHtml((vs?.codec || file.video_codec).toUpperCase())}</span>`);
    }
    if (aus?.codec || file.audio_codec) {
      const ch = aus?.channels === 8 ? ' 7.1' : aus?.channels === 6 ? ' 5.1' : aus?.channels === 2 ? ' 2.0' : '';
      badges.push(`<span class="badge">${escapeHtml((aus?.codec || file.audio_codec).toUpperCase() + ch)}</span>`);
    }
    if (file.container) badges.push(`<span class="badge">${escapeHtml(file.container.toUpperCase())}</span>`);
    badges.push(`<span class="badge ${file.probe_status === 'probed' ? 'ok' : ''}">${file.probe_status === 'probed' ? 'ffprobe 精确探测' : '轻量解析'}</span>`);
    return badges.join('');
  }

  async function openDetail(itemId) {
    const detail = await api(`/api/admin/media/${encodeURIComponent(itemId)}`);
    const item = detail.item;
    const files = detail.files || [];
    const ud = detail.user_data || {};
    const posterUrl = `/Items/${encodeURIComponent(item.id)}/Images/Primary`;
    const backdropUrl = `/Items/${encodeURIComponent(item.id)}/Images/Backdrop`;
    const isAdmin = Boolean(currentUser?.is_admin);
    const hasFiles = files.length > 0;
    const firstFile = files[0];
    const startTicks = ud.position_ticks || 0;

    const versionsHtml = files.length > 1
      ? `<select id="detail-version-select" style="width:auto">${files.map((f, i) => `<option value="${i}">${escapeHtml(f.version_label || f.container.toUpperCase())} (${formatBytes(f.size)})</option>`).join('')}</select>`
      : '';

    const seasonsHtml = (detail.seasons || []).map((sg) => `
      <div class="section-block">
        <h3>${escapeHtml(sg.season.title)}</h3>
        ${sg.episodes.map((ep) => `
          <div class="episode-row">
            <div>
              <strong>E${String(ep.episode_number || 0).padStart(2, '0')} · ${escapeHtml(ep.title)}</strong>
              <div class="muted small">${ep.user_data?.played ? '已看' : ep.user_data?.position_ticks > 0 ? '播放中' : '未看'}</div>
            </div>
            <button class="btn primary small" data-play-ep="${escapeHtml(ep.id)}">播放</button>
          </div>`).join('')}
      </div>`).join('');

    const html = `
      <div class="detail-hero" style="background-image:url('${backdropUrl}')">
        <button class="btn ghost small detail-close" id="detail-close-btn">✕</button>
        <img class="detail-poster" src="${posterUrl}" alt="" onerror="this.style.visibility='hidden'">
        <div class="detail-info">
          <h2>${escapeHtml(item.title)}</h2>
          <div class="muted">${[item.original_title, item.year, item.rating ? `★ ${item.rating.toFixed(1)}` : null, item.runtime_ticks ? formatDuration(item.runtime_ticks / 10_000_000) : null].filter(Boolean).map(escapeHtml).join(' · ')}</div>
          <div class="tech-badges">${buildTechBadges(firstFile)}</div>
          <div class="actions">
            ${hasFiles ? `<button class="btn primary" id="detail-play-btn">${startTicks > 0 && !ud.played ? '继续播放' : '直连播放'}</button>` : ''}
            ${versionsHtml}
            ${hasFiles ? `<button class="btn" id="detail-copy-direct-btn">复制直连 URL</button>` : ''}
            <button class="btn" id="detail-toggle-played-btn">${ud.played ? '标为未看' : '标为已看'}</button>
            <button class="btn" id="detail-toggle-fav-btn">${ud.is_favorite ? '取消收藏' : '收藏'}</button>
            <button class="btn" id="detail-add-pl-btn">加入播放列表</button>
            ${isAdmin ? `<button class="btn" id="detail-rematch-btn">匹配修正</button>` : ''}
            ${isAdmin && hasFiles ? `<button class="btn" id="detail-probe-btn">重新探测</button>` : ''}
          </div>
        </div>
      </div>
      <div class="detail-body">
        ${item.overview ? `<p>${escapeHtml(item.overview)}</p>` : '<p class="muted">暂无简介</p>'}
        ${item.genres?.length ? `<div class="muted small">类型：${item.genres.map(escapeHtml).join(' / ')}</div>` : ''}
        ${detail.collections?.length ? `<div class="muted small" style="margin-top:6px">所属合集：${detail.collections.map((c) => escapeHtml(c.name)).join(' · ')}</div>` : ''}
        ${seasonsHtml}
      </div>`;

    $('#detail-content').innerHTML = html;
    $('#detail-modal').classList.remove('hidden');

    $('#detail-close-btn').onclick = () => $('#detail-modal').classList.add('hidden');
    const getSelectedFile = () => {
      const sel = $('#detail-version-select');
      return files[sel ? Number(sel.value) : 0];
    };

    if ($('#detail-play-btn')) {
      $('#detail-play-btn').onclick = () => {
        const f = getSelectedFile();
        window.QnapPlayer.open({
          item,
          file: f,
          startTicks: ud.played ? 0 : startTicks,
          token,
          onClose: () => { if ($('#tab-home').classList.contains('active')) loadHome(); },
        });
      };
    }

    if ($('#detail-copy-direct-btn')) {
      $('#detail-copy-direct-btn').onclick = async () => {
        const f = getSelectedFile();
        const url = window.location.origin + window.QnapPlayer.directUrl(item.id, f.id, token);
        try { await navigator.clipboard.writeText(url); toast('已复制直连 URL（可直接给 Infuse/IINA/VLC）'); }
        catch { prompt('请复制直连 URL：', url); }
      };
    }

    $('#detail-toggle-played-btn').onclick = async () => {
      const method = ud.played ? 'DELETE' : 'POST';
      await api(`/Users/${encodeURIComponent(currentUser.id)}/PlayedItems/${encodeURIComponent(item.id)}`, { method });
      toast(ud.played ? '已标记为未看' : '已标记为已看');
      openDetail(item.id);
    };

    $('#detail-toggle-fav-btn').onclick = async () => {
      const method = ud.is_favorite ? 'DELETE' : 'POST';
      await api(`/Users/${encodeURIComponent(currentUser.id)}/FavoriteItems/${encodeURIComponent(item.id)}`, { method });
      toast(ud.is_favorite ? '已取消收藏' : '已加入收藏');
      openDetail(item.id);
    };

    $('#detail-add-pl-btn').onclick = async () => {
      const pls = await api('/api/admin/playlists');
      if (!pls.length) return toast('请先创建一个播放列表', false);
      const names = pls.map((p, i) => `${i + 1}. ${p.name}`).join('\n');
      const idxStr = prompt(`输入要加入的播放列表序号：\n${names}`, '1');
      if (!idxStr) return;
      const picked = pls[Number(idxStr) - 1];
      if (!picked) return toast('序号无效', false);
      await api(`/api/admin/playlists/${encodeURIComponent(picked.id)}/items`, {
        method: 'POST',
        body: JSON.stringify({ item_id: item.id }),
      });
      toast(`已加入「${picked.name}」`);
    };

    if ($('#detail-rematch-btn')) {
      $('#detail-rematch-btn').onclick = () => {
        $('#rematch-item-id').value = item.id;
        $('#rematch-title').textContent = `当前条目：${item.title}${item.year ? ` (${item.year})` : ''}`;
        $('#rematch-tmdb-id').value = item.tmdb_id || '';
        $('#rematch-search-query').value = item.title || '';
        $('#rematch-search-year').value = item.year || '';
        $('#rematch-search-type').value = item.item_type === 'Series' ? 'tv' : 'movie';
        $('#rematch-results').innerHTML = '<div class="muted small">点击「搜索候选」直接在线搜索匹配项（免 Key 开箱即用；如已配置 TMDB 则自动优先 TMDB）。</div>';
        $('#rematch-modal').classList.remove('hidden');
      };
    }

    if ($('#detail-probe-btn')) {
      $('#detail-probe-btn').onclick = async () => {
        try {
          await api(`/api/admin/media/${encodeURIComponent(item.id)}/probe`, { method: 'POST' });
          toast('ffprobe 探测完成');
          openDetail(item.id);
        } catch (e) { toast(e.message, false); }
      };
    }

    $('#detail-content').querySelectorAll('[data-play-ep]').forEach((btn) => {
      btn.onclick = () => openDetail(btn.dataset.playEp);
    });
  }

  async function loadCollections() {
    const cols = await api('/api/admin/collections');
    const el = $('#collections-list');
    if (!cols.length) {
      el.innerHTML = '<div class="card muted">暂无合集（扫描含 NFO &lt;set&gt; 或 TMDB 系列的电影后会自动生成）</div>';
      return;
    }
    el.innerHTML = cols.map((c) => `
      <div class="lib-card">
        <div class="lib-meta">
          <div><strong>${escapeHtml(c.name)}</strong><span class="badge">${c.is_manual ? '手动' : '自动聚合'}</span><span class="badge">${c.item_count} 部</span></div>
          <div class="muted small">${escapeHtml(c.overview || '')}</div>
        </div>
        <div class="actions">
          <button class="btn small" data-view-col="${escapeHtml(c.id)}">查看影片</button>
          ${currentUser?.is_admin ? `<button class="btn danger small" data-del-col="${escapeHtml(c.id)}">删除</button>` : ''}
        </div>
      </div>`).join('');
    el.querySelectorAll('[data-view-col]').forEach((btn) => {
      btn.onclick = async () => {
        const d = await api(`/api/admin/collections/${encodeURIComponent(btn.dataset.viewCol)}`);
        const titles = (d.items || []).map((i) => i.title).join('、') || '暂无影片';
        alert(`合集「${d.collection.name}」包含：\n${titles}`);
      };
    });
    el.querySelectorAll('[data-del-col]').forEach((btn) => {
      btn.onclick = async () => {
        if (!confirm('删除此合集？')) return;
        await api(`/api/admin/collections/${encodeURIComponent(btn.dataset.delCol)}`, { method: 'DELETE' });
        toast('已删除合集');
        loadCollections();
      };
    });
  }

  async function loadPlaylists() {
    const pls = await api('/api/admin/playlists');
    const el = $('#playlists-list');
    if (!pls.length) {
      el.innerHTML = '<div class="card muted">暂无播放列表</div>';
      return;
    }
    el.innerHTML = pls.map((p) => `
      <div class="lib-card">
        <div class="lib-meta">
          <div><strong>${escapeHtml(p.name)}</strong><span class="badge">${p.is_public ? '公开' : '私有'}</span><span class="badge">${p.item_count} 条</span></div>
          <div class="muted small">${escapeHtml(p.summary || '')}</div>
        </div>
        <div class="actions">
          <button class="btn small" data-view-pl="${escapeHtml(p.id)}">查看内容</button>
          <button class="btn danger small" data-del-pl="${escapeHtml(p.id)}">删除</button>
        </div>
      </div>`).join('');
    el.querySelectorAll('[data-view-pl]').forEach((btn) => {
      btn.onclick = async () => {
        const d = await api(`/api/admin/playlists/${encodeURIComponent(btn.dataset.viewPl)}`);
        const titles = (d.items || []).map((e) => e.item.title).join('、') || '空列表';
        alert(`播放列表「${d.playlist.name}」：\n${titles}`);
      };
    });
    el.querySelectorAll('[data-del-pl]').forEach((btn) => {
      btn.onclick = async () => {
        if (!confirm('删除此播放列表？')) return;
        await api(`/api/admin/playlists/${encodeURIComponent(btn.dataset.delPl)}`, { method: 'DELETE' });
        toast('已删除播放列表');
        loadPlaylists();
      };
    });
  }

  async function loadDashboard() {
    const data = await api('/api/admin/status');
    $('#server-ver').textContent = `v${data.version}`;
    $('#stat-movies').textContent = data.stats.movies;
    $('#stat-series').textContent = data.stats.series;
    $('#stat-episodes').textContent = data.stats.episodes;
    $('#stat-collections').textContent = data.collections_count || 0;
    $('#stat-sessions').textContent = data.active_sessions || 0;
    $('#info-url').textContent = window.location.origin;
    $('#info-plex-url').textContent = `${window.location.origin}/library/sections`;
    $('#info-server-id').textContent = data.server_id;
    $('#info-ffprobe').textContent = data.ffprobe_available ? '可用（精确轨道探测）' : '未安装（轻量解析模式）';

    const jobsEl = $('#jobs-list');
    jobsEl.innerHTML = data.recent_jobs?.length
      ? data.recent_jobs.map((j) => `
          <div class="job-row">
            <div><strong>${escapeHtml(j.status)}</strong> · 库 #${escapeHtml(j.library_id || '全部')} · 已处理 ${j.processed_files}/${j.total_files}</div>
            <div class="muted">${escapeHtml(j.started_at || '')}</div>
          </div>`).join('')
      : '<span class="muted">暂无扫描记录</span>';

    await Promise.all([loadStats(), loadTasks()]);
  }

  async function loadStats() {
    const st = await api('/api/admin/stats');
    $('#stat-sessions').textContent = (st.active_sessions || []).length;
    $('#stat-plays-7d').textContent = st.summary_7d?.total_plays || 0;
    $('#stat-bytes-7d').textContent = formatBytes(st.summary_7d?.total_bytes_sent || 0);
    $('#stat-dur-30d').textContent = formatDuration(st.summary_30d?.total_duration_sec || 0);

    const sesEl = $('#active-sessions-list');
    sesEl.innerHTML = st.active_sessions?.length
      ? st.active_sessions.map((s) => `
          <div class="job-row">
            <div><strong>${escapeHtml(s.username)}</strong> 正在观看 <strong>${escapeHtml(s.item_title)}</strong> <span class="badge">${escapeHtml(s.protocol)}</span> <span class="badge ok">${escapeHtml(s.state)}</span></div>
            <div class="muted small">${formatBytes(s.bytes_sent)}</div>
          </div>`).join('')
      : '<span class="muted">当前无活跃播放</span>';

    const histEl = $('#history-list');
    histEl.innerHTML = st.history?.length
      ? st.history.slice(0, 15).map((h) => `
          <div class="job-row">
            <div><strong>${escapeHtml(h.username || h.user_id)}</strong> · ${escapeHtml(h.item_title || h.item_id)} <span class="badge">${escapeHtml(h.protocol)}</span></div>
            <div class="muted small">${formatBytes(h.bytes_sent)} · ${formatDuration(h.duration_watched_sec)} · ${escapeHtml(h.started_at)}</div>
          </div>`).join('')
      : '<span class="muted">暂无播放历史</span>';
  }

  async function loadTasks() {
    const tasks = await api('/api/admin/tasks');
    const el = $('#tasks-list');
    el.innerHTML = tasks.map((t) => `
      <div class="job-row">
        <div>
          <strong>${escapeHtml(t.name)}</strong>
          <div class="muted small">${escapeHtml(t.description)} ${t.last_result ? `· 上次：${escapeHtml(t.last_result)}` : ''}</div>
        </div>
        <button class="btn small" data-run-task="${escapeHtml(t.name)}">立即执行</button>
      </div>`).join('');
    el.querySelectorAll('[data-run-task]').forEach((btn) => {
      btn.onclick = async () => {
        try {
          const r = await api(`/api/admin/tasks/${encodeURIComponent(btn.dataset.runTask)}/run`, { method: 'POST' });
          toast(r.result || '执行完成');
          loadTasks();
        } catch (e) { toast(e.message, false); }
      };
    });
  }

  async function loadLibraries() {
    const libs = await api('/api/admin/libraries');
    allLibraries = libs;
    const el = $('#libraries-list');
    if (!libs.length) {
      el.innerHTML = '<div class="card muted">还没有配置媒体库，点击右上角「+ 添加媒体库」。</div>';
      return;
    }
    el.innerHTML = libs.map((l) => `
      <div class="lib-card">
        <div class="lib-meta">
          <div><strong>${escapeHtml(l.name)}</strong><span class="badge">${l.collection_type === 'tvshows' ? '剧集' : '电影'}</span>${l.enable_watch ? '<span class="badge ok">监听中</span>' : ''}</div>
          <div class="muted small">${(l.paths || []).map((p) => `<code>${escapeHtml(p)}</code>`).join(' ')}</div>
        </div>
        <div class="actions">
          <button class="btn primary small" data-scan-id="${escapeHtml(l.id)}">扫描</button>
          <button class="btn small" data-edit-id="${escapeHtml(l.id)}">编辑</button>
          <button class="btn danger small" data-del-id="${escapeHtml(l.id)}">删除</button>
        </div>
      </div>`).join('');
    el.querySelectorAll('[data-scan-id]').forEach((btn) => {
      btn.onclick = async () => {
        const r = await api(`/api/admin/libraries/${encodeURIComponent(btn.dataset.scanId)}/scan`, { method: 'POST' });
        toast(`扫描完成：处理 ${r.processed_files} 个文件`);
        loadHome();
      };
    });
    el.querySelectorAll('[data-edit-id]').forEach((btn) => {
      btn.onclick = () => {
        const lib = libs.find((x) => x.id === btn.dataset.editId);
        if (!lib) return;
        $('#lib-modal-title').textContent = '编辑媒体库';
        $('#lib-edit-id').value = lib.id;
        $('#lib-name').value = lib.name;
        $('#lib-type').value = lib.collection_type;
        $('#lib-type-wrap').classList.add('hidden');
        $('#lib-path').value = (lib.paths || [])[0] || '';
        $('#lib-prefer-nfo').checked = Boolean(lib.prefer_nfo);
        $('#lib-enable-watch').checked = Boolean(lib.enable_watch);
        $('#lib-modal').classList.remove('hidden');
        browseFs('');
      };
    });
    el.querySelectorAll('[data-del-id]').forEach((btn) => {
      btn.onclick = async () => {
        if (!confirm('确定移除此媒体库？（不会删除磁盘视频文件）')) return;
        await api(`/api/admin/libraries/${encodeURIComponent(btn.dataset.delId)}`, { method: 'DELETE' });
        toast('已删除媒体库');
        loadLibraries();
      };
    });
  }

  async function loadUsers() {
    const [users, libs] = await Promise.all([api('/api/admin/users'), api('/api/admin/libraries')]);
    allLibraries = libs;
    const el = $('#users-list');
    el.innerHTML = users.map((u) => {
      const checks = u.is_admin
        ? '<span class="muted small">管理员默认可见全部媒体库</span>'
        : libs.map((l) => `<label class="checkbox-row small"><input type="checkbox" data-perm-user="${escapeHtml(u.id)}" value="${escapeHtml(l.id)}" ${(u.library_ids || []).includes(l.id) ? 'checked' : ''}> ${escapeHtml(l.name)}</label>`).join(' ');
      return `
        <div class="lib-card">
          <div class="lib-meta" style="flex:1">
            <div><strong>${escapeHtml(u.username)}</strong><span class="badge ${u.is_admin ? 'accent' : ''}">${u.is_admin ? '管理员' : '普通用户'}</span></div>
            <div class="actions" style="margin-top:6px">${checks}</div>
          </div>
          <div class="actions">
            ${!u.is_admin ? `<button class="btn small" data-save-perms="${escapeHtml(u.id)}">保存权限</button>` : ''}
            <button class="btn small" data-plex-tok="${escapeHtml(u.id)}">生成 Plex Token</button>
            ${u.id !== currentUser?.id ? `<button class="btn danger small" data-del-user="${escapeHtml(u.id)}">删除</button>` : ''}
          </div>
        </div>`;
    }).join('');
    el.querySelectorAll('[data-save-perms]').forEach((btn) => {
      btn.onclick = async () => {
        const uid = btn.dataset.savePerms;
        const checked = Array.from(el.querySelectorAll(`input[data-perm-user="${uid}"]:checked`)).map((x) => x.value);
        await api(`/api/admin/users/${encodeURIComponent(uid)}/permissions`, {
          method: 'PUT',
          body: JSON.stringify({ library_ids: checked }),
        });
        toast('已更新可见媒体库权限');
      };
    });
    el.querySelectorAll('[data-plex-tok]').forEach((btn) => {
      btn.onclick = async () => {
        const r = await api(`/api/admin/users/${encodeURIComponent(btn.dataset.plexTok)}/plex-token`, { method: 'POST' });
        prompt('已生成 X-Plex-Token（请妥善保存，仅显示一次）：', r.token);
      };
    });
    el.querySelectorAll('[data-del-user]').forEach((btn) => {
      btn.onclick = async () => {
        if (!confirm('删除此用户？')) return;
        await api(`/api/admin/users/${encodeURIComponent(btn.dataset.delUser)}`, { method: 'DELETE' });
        toast('已删除用户');
        loadUsers();
      };
    });
  }

  async function loadSettings() {
    const s = await api('/api/admin/settings');
    $('#set-metadata-proxy-url').value = s.metadata_proxy_url || '';
    $('#set-metadata-proxy-token').value = s.metadata_proxy_token || '';
    $('#set-tmdb-key').value = s.tmdb_api_key || '';
    $('#set-tmdb-api-base').value = s.tmdb_api_base || 'https://api.themoviedb.org/3';
    $('#set-tmdb-image-base').value = s.tmdb_image_base || 'https://image.tmdb.org/t/p';
    $('#set-http-proxy').value = s.http_proxy || '';
    $('#set-language').value = s.language || 'zh-CN';
    $('#set-scan-interval').value = s.scan_interval_minutes || 0;
    $('#set-enable-ffprobe').checked = s.enable_ffprobe !== false;
    $('#set-gdm-enabled').checked = Boolean(s.gdm_enabled);
  }

  async function browseFs(path) {
    const params = path ? `?path=${encodeURIComponent(path)}` : '';
    const data = await api(`/api/admin/fs${params}`);
    fsCurrent = data.current;
    fsParent = data.parent;
    $('#fs-current').textContent = fsCurrent;
    const list = $('#fs-entries');
    list.innerHTML = data.directories?.length
      ? data.directories.map((d) => `<button type="button" class="fs-item" data-path="${escapeHtml(d.path)}">📁 ${escapeHtml(d.name)}</button>`).join('')
      : '<div class="muted small">无子目录</div>';
    list.querySelectorAll('.fs-item').forEach((btn) => {
      btn.onclick = () => browseFs(btn.dataset.path);
    });
  }

  // Events
  $('#login-form').onsubmit = async (e) => {
    e.preventDefault();
    $('#login-error').classList.add('hidden');
    try {
      const res = await fetch('/api/admin/login', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ username: $('#login-user').value.trim(), password: $('#login-pass').value }),
      });
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || '登录失败');
      token = data.token;
      currentUser = data.user;
      localStorage.setItem(TOKEN_KEY, token);
      showApp();
      connectWs();
      await loadHome();
    } catch (err) {
      $('#login-error').textContent = err.message;
      $('#login-error').classList.remove('hidden');
    }
  };

  $('#logout-btn').onclick = logout;
  $$('.nav-item').forEach((btn) => { btn.onclick = () => switchTab(btn.dataset.tab); });

  $('#home-refresh-btn').onclick = loadHome;
  $('#home-search').onkeydown = (e) => {
    if (e.key === 'Enter') {
      $('#browse-search').value = $('#home-search').value;
      switchTab('browse');
    }
  };
  $('#browse-refresh-btn').onclick = loadBrowse;
  $('#browse-lib-filter').onchange = loadBrowse;
  $('#browse-type-filter').onchange = loadBrowse;
  $('#browse-search').onkeydown = (e) => { if (e.key === 'Enter') loadBrowse(); };

  $('#copy-url-btn').onclick = async () => {
    try { await navigator.clipboard.writeText(window.location.origin); toast('已复制服务器地址'); }
    catch { toast('请手动复制', false); }
  };
  $('#gen-my-plex-token-btn').onclick = async () => {
    if (!currentUser) return;
    const r = await api(`/api/admin/users/${encodeURIComponent(currentUser.id)}/plex-token`, { method: 'POST' });
    prompt('已生成 X-Plex-Token：', r.token);
  };
  $('#scan-all-btn').onclick = async () => {
    const r = await api('/api/admin/scan', { method: 'POST' });
    toast(`全部扫描完成：处理 ${r.processed_files} 个文件`);
    loadDashboard();
  };

  $('#open-add-col-btn').onclick = async () => {
    const name = prompt('合集名称：');
    if (!name || !name.trim()) return;
    const overview = prompt('简介（可选）：') || '';
    await api('/api/admin/collections', { method: 'POST', body: JSON.stringify({ name: name.trim(), overview }) });
    toast('已创建合集');
    loadCollections();
  };

  $('#open-add-pl-btn').onclick = async () => {
    const name = prompt('播放列表名称：');
    if (!name || !name.trim()) return;
    const is_public = confirm('是否公开给其他用户？（取消则为私有）');
    await api('/api/admin/playlists', { method: 'POST', body: JSON.stringify({ name: name.trim(), is_public }) });
    toast('已创建播放列表');
    loadPlaylists();
  };

  $('#open-add-lib-btn').onclick = () => {
    $('#lib-modal-title').textContent = '添加媒体库';
    $('#lib-edit-id').value = '';
    $('#lib-form').reset();
    $('#lib-type-wrap').classList.remove('hidden');
    $('#lib-prefer-nfo').checked = true;
    $('#lib-enable-watch').checked = false;
    $('#lib-modal').classList.remove('hidden');
    browseFs('');
  };
  const closeLib = () => $('#lib-modal').classList.add('hidden');
  $('#close-lib-modal').onclick = closeLib;
  $('#cancel-lib-modal').onclick = closeLib;
  $('#fs-up-btn').onclick = () => { if (fsParent) browseFs(fsParent); };
  $('#fs-pick-btn').onclick = () => { $('#lib-path').value = fsCurrent; };
  $('#lib-form').onsubmit = async (e) => {
    e.preventDefault();
    const editId = $('#lib-edit-id').value;
    const payload = {
      name: $('#lib-name').value.trim(),
      paths: [$('#lib-path').value.trim()],
      prefer_nfo: $('#lib-prefer-nfo').checked,
      enable_watch: $('#lib-enable-watch').checked,
    };
    if (editId) {
      await api(`/api/admin/libraries/${encodeURIComponent(editId)}`, { method: 'PUT', body: JSON.stringify(payload) });
      toast('已更新媒体库');
    } else {
      payload.collection_type = $('#lib-type').value;
      await api('/api/admin/libraries', { method: 'POST', body: JSON.stringify(payload) });
      toast('已添加媒体库');
    }
    closeLib();
    loadLibraries();
  };

  $('#open-add-user-btn').onclick = async () => {
    const libs = await api('/api/admin/libraries');
    $('#new-user-libs').innerHTML = '<div class="muted small">允许可见的媒体库：</div>' +
      libs.map((l) => `<label class="checkbox-row small"><input type="checkbox" class="new-user-lib-chk" value="${escapeHtml(l.id)}"> ${escapeHtml(l.name)}</label>`).join('');
    $('#user-form').reset();
    $('#user-modal').classList.remove('hidden');
  };
  const closeUser = () => $('#user-modal').classList.add('hidden');
  $('#close-user-modal').onclick = closeUser;
  $('#cancel-user-modal').onclick = closeUser;
  $('#user-form').onsubmit = async (e) => {
    e.preventDefault();
    const library_ids = Array.from($$('.new-user-lib-chk:checked')).map((x) => x.value);
    await api('/api/admin/users', {
      method: 'POST',
      body: JSON.stringify({
        username: $('#new-user-name').value.trim(),
        password: $('#new-user-pass').value,
        is_admin: $('#new-user-admin').checked,
        library_ids,
      }),
    });
    closeUser();
    toast('已创建用户');
    loadUsers();
  };

  const closeRematch = () => $('#rematch-modal').classList.add('hidden');
  $('#close-rematch-modal').onclick = closeRematch;
  $('#cancel-rematch-modal').onclick = closeRematch;

  async function bindRematchTmdb(id, tmdbId) {
    await api(`/api/admin/media/${encodeURIComponent(id)}/rematch`, {
      method: 'POST',
      body: JSON.stringify({ tmdb_id: String(tmdbId).trim() }),
    });
    closeRematch();
    toast('已绑定并重新刮削');
    openDetail(id);
  }

  $('#rematch-search-form').onsubmit = async (e) => {
    e.preventDefault();
    const id = $('#rematch-item-id').value;
    const q = $('#rematch-search-query').value.trim();
    const year = $('#rematch-search-year').value.trim();
    const type = $('#rematch-search-type').value;
    const box = $('#rematch-results');
    if (!q) return;
    box.innerHTML = '<div class="muted small">正在搜索 TMDB 候选…</div>';
    try {
      const qs = new URLSearchParams({ q, type });
      if (year) qs.set('year', year);
      const list = await api(`/api/admin/tmdb/search?${qs.toString()}`);
      if (!Array.isArray(list) || !list.length) {
        box.innerHTML = '<div class="muted small">未找到高置信候选，可调整片名/年份或直接在下方输入 TMDB ID。</div>';
        return;
      }
      box.innerHTML = list.map((c) => {
        const safePoster = c.poster_url && /^https?:\/\//i.test(c.poster_url)
          ? `<img class="match-poster" src="${escapeHtml(c.poster_url)}" alt="" onerror="this.style.visibility='hidden'">`
          : `<div class="match-poster"></div>`;
        const sub = [c.original_title && c.original_title !== c.title ? c.original_title : null, c.year || null, `ID: ${c.tmdb_id}`]
          .filter(Boolean).map(escapeHtml).join(' · ');
        return `
          <div class="match-candidate" data-tmdb-id="${escapeHtml(c.tmdb_id)}">
            ${safePoster}
            <div class="match-info">
              <div class="match-title-row">
                <strong>${escapeHtml(c.title)}</strong>
                <span class="badge accent">${escapeHtml(String(c.score))} 分</span>
              </div>
              <div class="muted small">${sub}</div>
              ${c.overview ? `<div class="match-overview">${escapeHtml(c.overview)}</div>` : ''}
            </div>
            <button type="button" class="btn primary small" data-bind-tmdb="${escapeHtml(c.tmdb_id)}">绑定</button>
          </div>`;
      }).join('');
      box.querySelectorAll('[data-bind-tmdb]').forEach((btn) => {
        btn.onclick = async (ev) => {
          ev.stopPropagation();
          try { await bindRematchTmdb(id, btn.dataset.bindTmdb); }
          catch (err) { toast(err.message, false); }
        };
      });
      box.querySelectorAll('.match-candidate').forEach((card) => {
        card.onclick = async () => {
          try { await bindRematchTmdb(id, card.dataset.tmdbId); }
          catch (err) { toast(err.message, false); }
        };
      });
    } catch (err) {
      box.innerHTML = `<div class="error-text small">${escapeHtml(err.message || '搜索失败')}</div>`;
    }
  };

  $('#rematch-form').onsubmit = async (e) => {
    e.preventDefault();
    const id = $('#rematch-item-id').value;
    try {
      await bindRematchTmdb(id, $('#rematch-tmdb-id').value.trim());
    } catch (err) {
      toast(err.message, false);
    }
  };

  $('#settings-form').onsubmit = async (e) => {
    e.preventDefault();
    await api('/api/admin/settings', {
      method: 'PUT',
      body: JSON.stringify({
        metadata_proxy_url: $('#set-metadata-proxy-url').value.trim(),
        metadata_proxy_token: $('#set-metadata-proxy-token').value.trim(),
        tmdb_api_key: $('#set-tmdb-key').value.trim(),
        tmdb_api_base: $('#set-tmdb-api-base').value.trim(),
        tmdb_image_base: $('#set-tmdb-image-base').value.trim(),
        http_proxy: $('#set-http-proxy').value.trim(),
        language: $('#set-language').value.trim() || 'zh-CN',
        scan_interval_minutes: Number($('#set-scan-interval').value || 0),
        enable_ffprobe: $('#set-enable-ffprobe').checked,
        gdm_enabled: $('#set-gdm-enabled').checked,
      }),
    });
    toast('设置已保存');
  };

  $('#password-form').onsubmit = async (e) => {
    e.preventDefault();
    await api('/api/admin/password', {
      method: 'PUT',
      body: JSON.stringify({ old_password: $('#pwd-old').value, new_password: $('#pwd-new').value }),
    });
    $('#password-form').reset();
    toast('密码已更新');
  };

  // Boot
  (async () => {
    if (!token) return showLogin();
    try {
      const st = await api('/api/admin/status');
      currentUser = st.user;
      $('#server-ver').textContent = `v${st.version}`;
      showApp();
      connectWs();
      await loadHome();
    } catch {
      showLogin();
    }
  })();
})();
