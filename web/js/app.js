(() => {
  const { $, $$, escapeHtml, toast, formatTime, api, proxyImageUrl, state, connectWs, disconnectWs, updateActivityIndicator, libTypeIcon, icon, dict, TOKEN_KEY } = window.QI;

  let currentHash = '#!/home';
  let libModalOnDone = null;
  let libModalPaths = [];
  let libModalOrig = null;
  let fsCurrent = '/';
  let fsParent = null;
  let activityMenuOpen = false;
  let activityCache = null;
  let activityRefreshTimer = null;
  let activityPollTimer = null;
  let activityWsBound = false;
  const liveJobsMap = new Map();
  let liveRefreshHandler = null;
  let liveRefreshInFlight = false;
  let liveRefreshQueued = false;
  let liveRefreshDeferred = false;
  let liveRefreshRetryTimer = null;
  let lastScrapeRefreshAt = 0;
  const lastScrapeProcessed = new Map();

  function isSettingsRoute(hash) {
    return hash.startsWith('#!/settings');
  }

  function isActivityRoute(hash) {
    return hash === '#!/settings/server/dashboard'
      || hash === '#!/settings/server/alerts'
      || hash === '#!/settings/server/jobs';
  }

  function syncTopbarActive() {
    const actBtn = $('#topbar-activity-btn');
    const setBtn = $('#topbar-settings-btn');
    if (actBtn) {
      const actActive = activityMenuOpen || isActivityRoute(currentHash);
      actBtn.classList.toggle('active', actActive);
      actBtn.setAttribute('aria-expanded', activityMenuOpen ? 'true' : 'false');
    }
    if (setBtn) {
      setBtn.classList.toggle('active', isSettingsRoute(currentHash) && !isActivityRoute(currentHash));
    }
  }

  function renderSidebar() {
    const sb = $('#sidebar');
    if (!sb || !state.user) return;
    const isAdmin = Boolean(state.user.is_admin);
    const inSettings = isSettingsRoute(currentHash);

    if (!inSettings) {
      const libsHtml = (state.libraries || []).map((l) => `
        <button class="nav-item ${currentHash === `#!/library/${encodeURIComponent(l.id)}` ? 'active' : ''}" data-nav="#!/library/${encodeURIComponent(l.id)}">
          <span class="nav-left">${libTypeIcon(l.collection_type)} ${escapeHtml(l.name)}</span>
        </button>`).join('');
      sb.innerHTML = `
        <div class="nav-group-label">观影</div>
        <button class="nav-item ${currentHash === '#!/home' ? 'active' : ''}" data-nav="#!/home"><span class="nav-left">${icon('home')}<span>海报墙首页</span></span></button>
        <button class="nav-item ${currentHash === '#!/library' ? 'active' : ''}" data-nav="#!/library"><span class="nav-left">${icon('grid')}<span>全部媒体</span></span></button>
        <button class="nav-item ${currentHash.startsWith('#!/collections') ? 'active' : ''}" data-nav="#!/collections"><span class="nav-left">${icon('collection')}<span>合集</span></span></button>
        <button class="nav-item ${currentHash.startsWith('#!/playlists') ? 'active' : ''}" data-nav="#!/playlists"><span class="nav-left">${icon('playlist')}<span>播放列表</span></span></button>
        <div class="nav-group-label">媒体库</div>
        ${libsHtml || '<div class="muted small" style="padding:4px 10px">暂无媒体库</div>'}
      `;
    } else {
      const item = (hash, ico, label) => `<button class="nav-item ${currentHash === hash ? 'active' : ''}" data-nav="${hash}"><span class="nav-left">${icon(ico)}<span>${label}</span></span></button>`;
      sb.innerHTML = `
        <button class="nav-item nav-back-btn" data-nav="#!/home"><span class="nav-left">${icon('chevron-left')}<span>返回海报墙</span></span></button>
        <div class="nav-group-label">账户</div>
        ${item('#!/settings/account', 'user', '账户')}
        ${item('#!/settings/devices', 'devices', '已授权设备')}
        ${isAdmin ? item('#!/settings/manage-library-access', 'users', '管理媒体库访问') : ''}

        <div class="nav-group-label">QnapMediaHub Web</div>
        ${item('#!/settings/web/general', 'sliders', '常规')}
        ${item('#!/settings/web/quality', 'zap', '画质与直连')}
        ${item('#!/settings/web/player', 'play-circle', '播放器')}
        ${item('#!/settings/web/debug', 'bug', '调试')}

        ${isAdmin ? `
          <div class="nav-group-label">状态</div>
          ${item('#!/settings/server/dashboard', 'dashboard', '仪表盘')}
          ${item('#!/settings/server/alerts', 'bell', '警报')}
          ${item('#!/settings/server/jobs', 'tasks', '后台作业')}

          <div class="nav-group-label">设置</div>
          ${item('#!/settings/server/general', 'server', '常规')}
          ${item('#!/settings/server/updates', 'download', '系统更新')}
          ${item('#!/settings/server/remote-access', 'globe', '远程访问')}
          ${item('#!/settings/server/agents', 'sparkles', '元数据代理')}
          ${item('#!/settings/server/library', 'library', '媒体库')}
          ${item('#!/settings/server/network', 'network', '网络')}
          ${item('#!/settings/server/languages', 'languages', '语言')}
          ${item('#!/settings/server/butler', 'clock', '计划任务')}
          ${item('#!/settings/server/extras', 'film', '花絮与合集')}
          ${item('#!/settings/server/direct-play', 'cpu', '转码器与 DLNA')}

          <div class="nav-group-label">管理</div>
          ${item('#!/settings/manage/libraries', 'library', '媒体库管理')}
          ${item('#!/settings/manage/health', 'sparkles', '体检与治理')}
          ${item('#!/settings/manage/troubleshooting', 'wrench', '故障排除')}
          ${item('#!/settings/manage/console', 'terminal', '控制台')}
        ` : ''}
      `;
    }

    syncTopbarActive();
    sb.querySelectorAll('[data-nav]').forEach((b) => {
      b.onclick = () => navigate(b.dataset.nav);
    });
  }

  let routeCleanups = [];

  function registerRouteCleanup(fn) {
    if (typeof fn === 'function') routeCleanups.push(fn);
  }

  function runRouteCleanups() {
    const list = routeCleanups;
    routeCleanups = [];
    for (const fn of list) {
      try { fn(); } catch { /* ignore */ }
    }
  }

  let routeSeq = 0;

  async function renderRoute(hash) {
    const myRouteSeq = ++routeSeq;
    runRouteCleanups();
    $('#toast')?.classList.add('hidden');
    const mainHost = $('#main-content');
    // 每次路由切换创建独立容器，切走后旧容器自动离屏（isConnected === false），彻底阻断慢请求回写覆盖新页面
    const root = document.createElement('div');
    root.className = 'route-view';
    root.style.display = 'contents';
    mainHost.replaceChildren(root);
    currentHash = hash || '#!/home';
    liveRefreshHandler = null;
    liveRefreshDeferred = false;
    clearTimeout(liveRefreshRetryTimer);
    liveRefreshRetryTimer = null;
    renderSidebar();

    try {
      window.QnapMediaMenu?.clearSelection();
      if (currentHash === '#!/home') return await window.QnapMedia.renderHome(root);
      const castRouteMatch = currentHash.match(/^#!\/item\/([^/?]+)\/cast$/);
      if (castRouteMatch) return await window.QnapMediaDetail.renderCastPage(root, decodeURIComponent(castRouteMatch[1]));
      if (currentHash.startsWith('#!/item/')) return await window.QnapMediaDetail.renderDetail(root, decodeURIComponent(currentHash.slice('#!/item/'.length)));
      if (currentHash === '#!/library') return await window.QnapMedia.renderLibrary(root, '');
      if (currentHash.startsWith('#!/library/')) return await window.QnapMedia.renderLibrary(root, decodeURIComponent(currentHash.slice('#!/library/'.length)));
      if (currentHash === '#!/collections') return await window.QnapMedia.renderCollections(root, '');
      if (currentHash.startsWith('#!/collections/')) return await window.QnapMedia.renderCollections(root, decodeURIComponent(currentHash.slice('#!/collections/'.length)));
      if (currentHash === '#!/playlists') return await window.QnapMedia.renderPlaylists(root, '');
      if (currentHash.startsWith('#!/playlists/')) return await window.QnapMedia.renderPlaylists(root, decodeURIComponent(currentHash.slice('#!/playlists/'.length)));

      // Account & Web
      if (currentHash === '#!/settings/account') return await window.QnapAccount.renderAccount(root);
      if (currentHash === '#!/settings/devices') return await window.QnapAccount.renderDevices(root);
      if (currentHash === '#!/settings/manage-library-access') return await window.QnapAccount.renderUsersAccess(root);
      if (currentHash === '#!/settings/web/general') return window.QnapAccount.renderWebSettings(root, 'general');
      if (currentHash === '#!/settings/web/quality') return window.QnapAccount.renderWebSettings(root, 'quality');
      if (currentHash === '#!/settings/web/player') return window.QnapAccount.renderWebSettings(root, 'player');
      if (currentHash === '#!/settings/web/debug') return window.QnapAccount.renderWebSettings(root, 'debug');

      // Status
      if (currentHash === '#!/settings/server/dashboard') return await window.QnapStatus.renderDashboard(root);
      if (currentHash === '#!/settings/server/alerts') return await window.QnapStatus.renderAlerts(root);
      if (currentHash === '#!/settings/server/jobs') return await window.QnapStatus.renderJobs(root);

      // Server Settings
      if (currentHash === '#!/settings/server/general') return await window.QnapServerSettings.renderGeneral(root);
      if (currentHash === '#!/settings/server/updates') return await window.QnapServerSettings.renderUpdates(root);
      if (currentHash === '#!/settings/server/remote-access') return await window.QnapServerSettings.renderRemoteAccess(root);
      if (currentHash === '#!/settings/server/agents') return await window.QnapServerSettings.renderAgents(root);
      if (currentHash === '#!/settings/server/library') return await window.QnapServerSettings.renderLibrarySettings(root);
      if (currentHash === '#!/settings/server/network') return await window.QnapServerSettings.renderNetwork(root);
      if (currentHash === '#!/settings/server/languages') return await window.QnapServerSettings.renderLanguages(root);
      if (currentHash === '#!/settings/server/butler') return await window.QnapServerSettings.renderButler(root);
      if (currentHash === '#!/settings/server/extras') return await window.QnapServerSettings.renderExtras(root);
      if (currentHash === '#!/settings/server/direct-play') return window.QnapServerSettings.renderDirectPlayInfo(root);

      // Manage
      if (currentHash === '#!/settings/manage/libraries') return await window.QnapManage.renderManageLibraries(root);
      if (currentHash === '#!/settings/manage/health') return await window.QnapHealth.renderLibraryHealth(root);
      if (currentHash === '#!/settings/manage/troubleshooting') return await window.QnapManage.renderTroubleshooting(root);
      if (currentHash === '#!/settings/manage/console') return await window.QnapManage.renderConsole(root);

      await window.QnapMedia.renderHome(root);
    } catch (e) {
      if (myRouteSeq !== routeSeq || e?.name === 'AbortError') return;
      root.innerHTML = `<div class="card"><h3 style="color:var(--danger)">加载失败</h3><p class="muted">${escapeHtml(e.message)}</p></div>`;
    }
  }

  function isMobile() {
    return window.innerWidth <= 760;
  }

  function syncSidebarBackdrop() {
    const sb = $('#sidebar');
    const bd = $('#sidebar-backdrop');
    if (!sb || !bd) return;
    const openOnMobile = isMobile() && !sb.classList.contains('collapsed');
    bd.classList.toggle('hidden', !openOnMobile);
  }

  function applyResponsiveSearchPlaceholder() {
    const inp = $('#global-search-input');
    if (!inp) return;
    inp.placeholder = isMobile() ? '搜索影片…' : '搜索电影、剧集、其他视频…';
  }

  function navigate(hash) {
    $('#toast')?.classList.add('hidden');
    if (isMobile()) {
      $('#sidebar')?.classList.add('collapsed');
      syncSidebarBackdrop();
    }
    if (window.location.hash === hash) {
      renderRoute(hash);
    } else {
      window.location.hash = hash;
    }
  }

  function setAuthPanelMode(needsSetup, serverName) {
    if (serverName) {
      const titleEl = $('#auth-server-name');
      if (titleEl) titleEl.textContent = serverName;
    }
    $('#setup-panel')?.classList.toggle('hidden', !needsSetup);
    $('#login-panel')?.classList.toggle('hidden', Boolean(needsSetup));
    if (needsSetup) {
      $('#login-error')?.classList.add('hidden');
    } else {
      $('#setup-error')?.classList.add('hidden');
    }
  }

  async function syncAuthBootstrapStatus() {
    try {
      const res = await fetch('/api/admin/bootstrap/status', { cache: 'no-store' });
      if (!res.ok) return;
      const data = await res.json();
      setAuthPanelMode(Boolean(data?.needs_setup), data?.server_name);
    } catch {
      // 网络暂不可达时保持当前面板，允许用户提交时再次探测
    }
  }

  function showLogin() {
    $('#login-view').classList.remove('hidden');
    $('#app-view').classList.add('hidden');
    disconnectWs();
    syncAuthBootstrapStatus();
  }

  function showApp() {
    $('#login-view').classList.add('hidden');
    $('#app-view').classList.remove('hidden');
    const isAdmin = Boolean(state.user?.is_admin);
    $$('.admin-only').forEach((el) => el.classList.toggle('hidden', !isAdmin));
    const uname = state.user?.username || 'user';
    $('#topbar-username').textContent = uname;
    $('#topbar-avatar').textContent = uname.charAt(0).toUpperCase();
    $('#menu-user-name').textContent = uname;
    $('#menu-user-role').textContent = isAdmin ? '管理员' : '普通用户';
    $('#topbar-server-name').textContent = state.serverName || 'QnapMediaHub';
  }

  function logout() {
    window.QnapPlayer?.close?.({ skipCallback: true });
    runRouteCleanups();
    if (activityPollTimer) { clearInterval(activityPollTimer); activityPollTimer = null; }
    clearTimeout(activityRefreshTimer);
    activityRefreshTimer = null;
    clearTimeout(libraryRefreshTimer);
    libraryRefreshTimer = null;
    clearTimeout(jobsViewRefreshTimer);
    jobsViewRefreshTimer = null;
    clearTimeout(liveRefreshRetryTimer);
    liveRefreshRetryTimer = null;
    liveRefreshHandler = null;
    liveJobsMap.clear();
    activityWsBound = false;
    state.logListeners = [];
    state.alertListeners = [];
    state.jobListeners = [];
    state.sessionListeners = [];
    state.token = '';
    state.user = null;
    localStorage.removeItem(TOKEN_KEY);
    dict?.reset?.();
    showLogin();
  }

  // ---------- Multi-path Library Modal ----------

  function renderLibPaths() {
    const box = $('#lib-paths-list');
    box.innerHTML = libModalPaths.map((p, idx) => `
      <div class="path-row">
        <input type="text" data-pidx="${idx}" value="${escapeHtml(p)}" placeholder="/share/Media/Movies" required>
        ${libModalPaths.length > 1 ? `<button type="button" class="btn danger small" data-rm-pidx="${idx}">移除</button>` : ''}
      </div>`).join('');
    box.querySelectorAll('[data-pidx]').forEach((inp) => {
      inp.oninput = () => { libModalPaths[Number(inp.dataset.pidx)] = inp.value; };
    });
    box.querySelectorAll('[data-rm-pidx]').forEach((b) => {
      b.onclick = () => { libModalPaths.splice(Number(b.dataset.rmPidx), 1); renderLibPaths(); };
    });
  }

  async function browseFs(path) {
    const params = path ? `?path=${encodeURIComponent(path)}` : '';
    const data = await api(`/api/admin/fs${params}`);
    fsCurrent = data.current;
    fsParent = data.parent;
    $('#fs-current').textContent = fsCurrent;
    const list = $('#fs-entries');
    list.innerHTML = data.directories?.length
      ? data.directories.map((d) => `<button type="button" class="fs-item" data-path="${escapeHtml(d.path)}">${icon('folder', 'sm')} <span>${escapeHtml(d.name)}</span></button>`).join('')
      : '<div class="muted small">无子目录</div>';
    list.querySelectorAll('.fs-item').forEach((btn) => { btn.onclick = () => browseFs(btn.dataset.path); });
  }

  function syncLibAgentOptions(collectionType, selectedAgent) {
    const sel = $('#lib-agent');
    if (!sel) return;
    const opts = dict.list('metadata_agents', { scope: collectionType });
    const fallback = dict.defaultAgentFor(collectionType);
    const val = (!selectedAgent || selectedAgent === 'auto') ? (opts[0]?.value || fallback) : selectedAgent;
    dict.fillSelect(sel, 'metadata_agents', val, { scope: collectionType, includeMissing: false });
    if (!opts.some((o) => o.value === val) && opts[0]) {
      sel.value = opts[0].value;
    }
  }

  function boolToTri(v) {
    return v === true ? 'true' : v === false ? 'false' : '';
  }

  function triToBool(v) {
    return v === 'true' ? true : v === 'false' ? false : null;
  }

  function openLibModal(existing, onDone) {
    libModalOnDone = onDone;
    libModalOrig = existing ? {
      paths: (existing.paths || []).map((p) => String(p).trim()).filter(Boolean),
      agent: String(existing.agent || '').trim(),
      language: String(existing.language || '').trim(),
    } : null;
    const colType = existing?.collection_type || 'movies';
    const prefs = existing?.agent_prefs || {};
    $('#lib-modal-title').textContent = existing ? '编辑媒体库' : '添加媒体库';
    $('#lib-edit-id').value = existing?.id || '';
    $('#lib-name').value = existing?.name || '';
    dict.fillSelect($('#lib-type'), 'library_types', colType);
    $('#lib-type-wrap').classList.toggle('hidden', Boolean(existing));
    dict.fillSelect($('#lib-language'), 'scrape_languages', existing?.language || '', { emptyLabel: '跟随全局' });
    syncLibAgentOptions(colType, existing?.agent);
    $('#lib-type').onchange = () => syncLibAgentOptions($('#lib-type').value, '');
    dict.fillSelect($('#lib-pref-country'), 'countries', prefs.country || '', { emptyLabel: '跟随全局' });
    dict.fillSelect($('#lib-pref-ratings'), 'ratings_sources', prefs.ratings_source || '', { emptyLabel: '跟随全局' });
    dict.fillSelect($('#lib-pref-ordering'), 'show_orderings', prefs.show_ordering || '', { emptyLabel: '跟随全局' });
    $('#lib-pref-col-threshold').value = prefs.auto_collection_threshold ?? 0;
    dict.fillSelect($('#lib-pref-orig-title'), 'tri_state_bool', boolToTri(prefs.use_original_title), { emptyLabel: '跟随全局' });
    dict.fillSelect($('#lib-pref-loc-art'), 'tri_state_bool', boolToTri(prefs.localized_artwork), { emptyLabel: '跟随全局' });
    dict.fillSelect($('#lib-pref-season-titles'), 'tri_state_bool', boolToTri(prefs.use_season_titles), { emptyLabel: '跟随默认（关闭，按第一季/第二季命名）' });
    dict.fillSelect($('#lib-pref-adult'), 'tri_state_bool', boolToTri(prefs.include_adult), { emptyLabel: '跟随全局' });
    $('#lib-agent-adv').open = Boolean(
      prefs.country || prefs.ratings_source || prefs.show_ordering
      || prefs.auto_collection_threshold
      || prefs.use_original_title != null || prefs.localized_artwork != null
      || prefs.use_season_titles != null || prefs.include_adult != null
    );
    $('#lib-prefer-nfo').checked = existing ? Boolean(existing.prefer_nfo) : true;
    $('#lib-auto-col').checked = existing ? existing.auto_collections !== false : true;
    $('#lib-enable-watch').checked = existing ? Boolean(existing.enable_watch) : true;
    $('#lib-hidden-home').checked = Boolean(existing?.hidden_from_home);
    libModalPaths = existing?.paths?.length ? [...existing.paths] : [''];
    renderLibPaths();
    $('#lib-modal').classList.remove('hidden');
    browseFs('');
  }

  // ---------- Global Search Dropdown ----------

  function setupGlobalSearch() {
    const inp = $('#global-search-input');
    const dd = $('#global-search-dropdown');
    let timer = null;
    let searchCtrl = null;
    let searchSeq = 0;
    inp.oninput = () => {
      clearTimeout(timer);
      const q = inp.value.trim();
      if (!q) {
        if (searchCtrl) { try { searchCtrl.abort(); } catch { /* ignore */ } }
        dd.classList.add('hidden');
        return;
      }
      timer = setTimeout(async () => {
        if (searchCtrl) { try { searchCtrl.abort(); } catch { /* ignore */ } }
        searchCtrl = new AbortController();
        const mySeq = ++searchSeq;
        try {
          const r = await api(`/api/admin/media?types=Movie,Series&limit=8&q=${encodeURIComponent(q)}`, { signal: searchCtrl.signal });
          if (mySeq !== searchSeq) return;
          const items = r.items || [];
          dd.innerHTML = items.length ? items.map((it) => `
            <div class="search-item" data-s-id="${escapeHtml(it.id)}">
              <img loading="lazy" src="/Items/${encodeURIComponent(it.id)}/Images/Primary${it.updated_at ? `?v=${encodeURIComponent(it.updated_at)}` : ''}" onerror="this.style.visibility='hidden'">
              <div style="min-width:0">
                <div style="font-weight:600;white-space:nowrap;overflow:hidden;text-overflow:ellipsis">${escapeHtml(it.title)}</div>
                <div class="muted small">${escapeHtml(dict.label('media_item_types', it.item_type, '电影'))}${it.year ? ` · ${it.year}` : ''}</div>
              </div>
            </div>`).join('') : '<div class="muted small" style="padding:10px">无匹配结果</div>';
          dd.classList.remove('hidden');
          dd.querySelectorAll('[data-s-id]').forEach((el) => {
            el.onclick = () => { dd.classList.add('hidden'); inp.value = ''; window.QnapMedia.openDetail(el.dataset.sId); };
          });
        } catch (e) {
          if (e?.name === 'AbortError' || mySeq !== searchSeq) return;
          dd.classList.add('hidden');
        }
      }, 250);
    };
    document.addEventListener('click', (e) => {
      if (!e.target.closest('.topbar-search')) dd.classList.add('hidden');
      if (!e.target.closest('.user-menu-wrap')) $('#user-menu-dropdown').classList.add('hidden');
      if (!e.target.closest('.activity-menu-wrap')) closeActivityMenu();
    });
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && activityMenuOpen) closeActivityMenu();
    });
  }

  // ---------- Activity Popover (Plex Web Style) ----------

  function findLibName(libId) {
    if (!libId) return '';
    const hit = (state.libraries || []).find((l) => l.id === libId);
    return hit ? hit.name : '';
  }

  function jobKeyFromEvent(ev) {
    if (ev.kind === 'scan_progress') {
      return ev.job_id != null ? `scan-${ev.job_id}` : `scan-${ev.library_id || 'all'}`;
    }
    return String(ev.job_id || `${ev.job_type || 'job'}-${ev.library_id || 'all'}`);
  }

  function jobKeyFromRecord(j) {
    if (j.job_id) return String(j.job_id);
    if (j.id != null) return `scan-${j.id}`;
    return `scan-${j.library_id || 'all'}`;
  }

  function syncActivityFallbackPoll() {
    const needPoll = activityMenuOpen
      && liveJobsMap.size > 0
      && state.ws?.readyState !== WebSocket.OPEN;
    if (needPoll && !activityPollTimer) {
      activityPollTimer = setInterval(() => {
        if (!activityMenuOpen || liveJobsMap.size === 0 || state.ws?.readyState === WebSocket.OPEN) {
          clearInterval(activityPollTimer);
          activityPollTimer = null;
          return;
        }
        refreshActivitySummary({ silent: true });
      }, 1500);
    } else if (!needPoll && activityPollTimer) {
      clearInterval(activityPollTimer);
      activityPollTimer = null;
    }
  }

  function closeActivityMenu() {
    const dd = $('#activity-menu-dropdown');
    if (dd) dd.classList.add('hidden');
    if (activityMenuOpen) {
      activityMenuOpen = false;
      syncTopbarActive();
      syncActivityFallbackPoll();
    }
  }

  function scheduleActivityRefresh() {
    if (!state.user?.is_admin) return;
    clearTimeout(activityRefreshTimer);
    activityRefreshTimer = setTimeout(() => {
      refreshActivitySummary({ silent: true });
    }, 350);
  }

  function handleJobEvent(ev) {
    if (!ev || !state.user?.is_admin) return;
    if (ev.kind === 'scan_progress' || ev.kind === 'job_update') {
      const key = jobKeyFromEvent(ev);
      if (ev.status === 'running' || ev.status === 'paused') {
        const existing = liveJobsMap.get(key);
        const isScan = ev.kind === 'scan_progress';
        liveJobsMap.set(key, {
          job_id: key,
          id: ev.job_id ?? existing?.id ?? null,
          job_type: isScan ? 'library.scan' : (ev.job_type || existing?.job_type || 'job'),
          library_id: ev.library_id ?? existing?.library_id ?? null,
          library_name: ev.library_name || existing?.library_name || findLibName(ev.library_id),
          status: ev.status,
          stage: ev.stage || (ev.status === 'paused' ? 'paused' : (isScan ? 'scraping' : 'running')),
          total_files: Number(ev.total ?? existing?.total_files ?? 0),
          processed_files: Number(ev.processed ?? existing?.processed_files ?? 0),
          matched_count: Number(ev.matched ?? existing?.matched_count ?? 0),
          failed_count: Number(ev.failed ?? existing?.failed_count ?? 0),
          current_item: ev.current_item ?? existing?.current_item ?? null,
          detail: ev.detail ?? existing?.detail ?? null,
          started_at: existing?.started_at || new Date().toISOString(),
          updated_at: new Date().toISOString(),
        });
        state.activeJobs = liveJobsMap.size;
        updateActivityIndicator();
        if (activityMenuOpen) {
          activityCache = {
            ...(activityCache || { server_name: state.serverName }),
            running_jobs: Array.from(liveJobsMap.values()),
          };
          renderActivityMenu(activityCache);
        }
        syncActivityFallbackPoll();
      } else if (ev.status === 'completed' || ev.status === 'failed' || ev.status === 'stopped') {
        liveJobsMap.delete(key);
        state.activeJobs = liveJobsMap.size;
        updateActivityIndicator();
        syncActivityFallbackPoll();
        scheduleActivityRefresh();
      }
    } else if (ev.kind === 'library_updated') {
      scheduleActivityRefresh();
    }
  }

  let libraryRefreshTimer = null;
  let jobsViewRefreshTimer = null;
  function setLiveRefreshHandler(handler) {
    liveRefreshHandler = handler || null;
  }

  function canRunSilentRefresh() {
    const isOpen = (sel) => {
      const el = $(sel);
      return el && !el.classList.contains('hidden');
    };
    if (isOpen('#confirm-modal') || isOpen('#player-modal') || isOpen('#generic-modal') || isOpen('#rematch-modal') || isOpen('#lib-modal')) {
      return false;
    }
    if (isOpen('#pp-sub-menu') || isOpen('#pp-nextup-popover') || Boolean(document.querySelector('.ctx-menu'))) {
      return false;
    }
    if (window.QnapMediaMenu?.hasSelection?.()) {
      return false;
    }
    return true;
  }

  async function triggerLiveViewRefresh() {
    if (!canRunSilentRefresh()) {
      const playerEl = $('#player-modal');
      const playerOpen = playerEl && !playerEl.classList.contains('hidden');
      if (!playerOpen) {
        liveRefreshDeferred = true;
        if (!liveRefreshRetryTimer) {
          liveRefreshRetryTimer = setTimeout(() => {
            liveRefreshRetryTimer = null;
            if (liveRefreshDeferred) triggerLiveViewRefresh();
          }, 1200);
        }
      }
      return;
    }
    liveRefreshDeferred = false;
    clearTimeout(liveRefreshRetryTimer);
    liveRefreshRetryTimer = null;
    if (liveRefreshInFlight) {
      liveRefreshQueued = true;
      return;
    }
    liveRefreshInFlight = true;
    try {
      if (liveRefreshHandler && typeof liveRefreshHandler.refresh === 'function') {
        await liveRefreshHandler.refresh();
      } else if (currentHash === '#!/settings/manage/libraries') {
        await renderRoute(currentHash);
      }
    } catch (_) { /* ignore transient refresh errors */ }
    finally {
      liveRefreshInFlight = false;
      if (liveRefreshQueued) {
        liveRefreshQueued = false;
        setTimeout(() => { triggerLiveViewRefresh(); }, 250);
      }
    }
  }

  async function syncLibrariesSidebar() {
    try {
      const libs = await api('/api/admin/libraries');
      state.libraries = libs || [];
      renderSidebar();
    } catch (_) { /* ignore */ }
  }

  function scheduleLibraryRefresh(ev) {
    if (!ev) return;
    const h = String(currentHash || '');
    if (h === '#!/settings/server/jobs' && (ev.kind === 'scan_progress' || ev.kind === 'job_update' || ev.kind === 'library_updated' || ev.kind === 'media_changed')) {
      const delay = ev.status === 'running' ? 900 : 250;
      clearTimeout(jobsViewRefreshTimer);
      jobsViewRefreshTimer = setTimeout(() => {
        if (currentHash === '#!/settings/server/jobs') renderRoute(currentHash);
      }, delay);
      return;
    }
    if (ev.kind === 'media_changed' && ev.reason === 'libraries_changed') {
      syncLibrariesSidebar();
      if (h === '#!/settings/manage/libraries') {
        clearTimeout(libraryRefreshTimer);
        libraryRefreshTimer = setTimeout(() => {
          triggerLiveViewRefresh();
        }, 250);
      }
    }
    if ((ev.kind === 'scan_progress' || ev.kind === 'job_update') && (ev.status === 'completed' || ev.status === 'failed' || ev.status === 'stopped')) {
      lastScrapeProcessed.delete(jobKeyFromEvent(ev));
    }

    const handler = liveRefreshHandler;
    if (!handler) {
      if (h === '#!/settings/manage/libraries' && ev.kind === 'media_changed' && ev.reason === 'libraries_changed') {
        clearTimeout(libraryRefreshTimer);
        libraryRefreshTimer = setTimeout(() => triggerLiveViewRefresh(), 250);
      }
      return;
    }

    const evLib = ev.library_id || '';
    const matchesTarget = (() => {
      if (handler.kind === 'home' || handler.kind === 'collections') return true;
      if (handler.kind === 'library') return !handler.libraryId || !evLib || handler.libraryId === evLib;
      if (handler.kind === 'detail') return !evLib || !handler.libraryId || handler.libraryId === evLib;
      return false;
    })();
    if (!matchesTarget) return;

    const isRunningScan = ev.kind === 'scan_progress'
      && ev.status === 'running'
      && (ev.stage === 'scraping' || ev.stage === 'cleaning');
    const isRunningJob = ev.kind === 'job_update'
      && ev.status === 'running'
      && ['library.refresh', 'subtitle.batch', 'library.analyze'].includes(String(ev.job_type || ''));
    if (isRunningScan || isRunningJob) {
      const key = jobKeyFromEvent(ev);
      const proc = Number(ev.processed || 0);
      const prevProc = lastScrapeProcessed.get(key) || 0;
      if (proc <= prevProc) return;
      lastScrapeProcessed.set(key, proc);
      const elapsed = Date.now() - lastScrapeRefreshAt;
      const waitMs = elapsed >= 2000 ? 100 : (2000 - elapsed);
      clearTimeout(libraryRefreshTimer);
      libraryRefreshTimer = setTimeout(() => {
        lastScrapeRefreshAt = Date.now();
        triggerLiveViewRefresh();
      }, waitMs);
      return;
    }

    const isDone = ev.kind === 'library_updated'
      || ev.kind === 'media_changed'
      || (ev.kind === 'scan_progress' && (ev.status === 'completed' || ev.status === 'stopped'))
      || (ev.kind === 'job_update' && (ev.status === 'completed' || ev.status === 'stopped'));
    if (!isDone) return;
    clearTimeout(libraryRefreshTimer);
    libraryRefreshTimer = setTimeout(() => {
      lastScrapeRefreshAt = Date.now();
      triggerLiveViewRefresh();
    }, 300);
  }

  function bindActivityWsListeners() {
    if (activityWsBound) return;
    activityWsBound = true;
    state.jobListeners.push(handleJobEvent);
    state.jobListeners.push(scheduleLibraryRefresh);
    state.sessionListeners.push(scheduleActivityRefresh);
    state.alertListeners.push(scheduleActivityRefresh);
  }

  function renderActivityMenu(data, errorMsg = '') {
    const dd = $('#activity-menu-dropdown');
    if (!dd) return;

    const serverName = (data && data.server_name) || state.serverName || 'QnapMediaHub';
    const sessions = (data && data.active_sessions) || [];
    const runningJobs = (data && data.running_jobs) || [];
    const recentJobs = (data && data.recent_jobs) || [];
    const errCount = Number((data && data.error_alerts_count) || 0);
    const warnCount = Number((data && data.warn_alerts_count) || 0);
    const alertTotal = errCount + warnCount;

    const statusParts = [];
    if (sessions.length) statusParts.push(`${sessions.length} 个正在播放`);
    if (runningJobs.length) statusParts.push(`${runningJobs.length} 个运行中`);
    const summaryText = errorMsg
      ? '状态同步失败'
      : (statusParts.length ? statusParts.join(' · ') : '当前空闲');

    const alertPillCls = errCount > 0 ? 'err' : (warnCount > 0 ? 'warn' : '');
    const jobStatusLabel = (st) => {
      const it = dict.item('job_statuses', st);
      if (it) return { text: it.label, cls: it.badge || '' };
      return { text: st || '未知', cls: '' };
    };

    const sessionsHtml = sessions.length
      ? sessions.slice(0, 3).map((s) => {
        const pct = s.duration_ms > 0 ? Math.min(100, Math.round((s.position_ms / s.duration_ms) * 100)) : 0;
        const protoText = dict.label('protocols', s.protocol, s.protocol || 'Direct');
        const stateText = dict.label('playback_states', s.state, s.state || 'playing');
        return `
          <button type="button" class="activity-entry" data-act-nav="#!/settings/server/dashboard">
            <div class="activity-entry-top">
              <strong class="activity-entry-title">${escapeHtml(s.item_title || '未知影片')}</strong>
              <span class="badge info">${escapeHtml(protoText)}</span>
            </div>
            <div class="muted small">${escapeHtml(s.username || '用户')} · ${escapeHtml(stateText)} · ${pct}%</div>
            <div class="activity-progress"><div class="activity-progress-fill" style="width:${pct}%"></div></div>
          </button>`;
      }).join('')
      : '<div class="activity-empty muted small">当前无活跃播放</div>';

    const jobStageBadge = (j) => {
      if (j.status === 'paused') return { text: '已暂停', cls: 'info' };
      if (j.job_type === 'library.refresh') return { text: '刷新中', cls: 'accent' };
      if (j.job_type === 'library.analyze') return { text: '分析中', cls: 'accent' };
      if (j.job_type === 'subtitle.batch') return { text: '字幕下载', cls: 'accent' };
      const st = String(j.stage || '');
      if (st === 'discovering') return { text: '发现文件', cls: 'info' };
      if (st === 'scraping') return { text: '刮削中', cls: 'accent' };
      if (st === 'cleaning') return { text: '整理中', cls: 'info' };
      return { text: '运行中', cls: 'accent' };
    };
    const jobEntryTitle = (j) => {
      const libName = j.library_name || findLibName(j.library_id) || '全部媒体库';
      if (j.job_type === 'library.refresh') return `${libName} · 刷新元数据`;
      if (j.job_type === 'library.analyze') return `${libName} · 轨道分析`;
      if (j.job_type === 'subtitle.batch') return `${libName} · 批量下载字幕`;
      return `${libName} · 资源刮削`;
    };

    let jobsHtml = '';
    if (runningJobs.length) {
      jobsHtml = runningJobs.slice(0, 4).map((j) => {
        const total = Number(j.total_files || 0);
        const proc = Number(j.processed_files || 0);
        const matched = Number(j.matched_count || 0);
        const failed = Number(j.failed_count || 0);
        const pct = total > 0 ? Math.min(100, Math.round((proc / total) * 100)) : 0;
        const badge = jobStageBadge(j);
        const isPaused = j.status === 'paused';
        const isIndeterminate = !isPaused && j.stage === 'discovering' && total === 0;
        const progressMeta = isIndeterminate
          ? '正在扫描目录发现媒体文件…'
          : `已处理 ${proc} / ${total}${(matched > 0 || failed > 0) ? ` · 匹配 ${matched}${failed > 0 ? ` · 失败 ${failed}` : ''}` : ''} · ${pct}%`;
        const ctrlJobId = j.job_id || (j.id != null ? `scan-${j.id}` : '');
        return `
          <div class="activity-entry activity-entry-card" data-act-nav="#!/settings/server/jobs">
            <div class="activity-entry-top">
              <strong class="activity-entry-title">${escapeHtml(jobEntryTitle(j))}</strong>
              <span class="badge ${badge.cls}">${escapeHtml(badge.text)}</span>
            </div>
            <div class="muted small">${escapeHtml(progressMeta)}</div>
            ${j.detail ? `<div class="activity-entry-detail muted small" title="${escapeHtml(j.detail)}">${escapeHtml(j.detail)}</div>` : ''}
            <div class="activity-progress"><div class="activity-progress-fill${isIndeterminate ? ' indeterminate' : ''}"${isIndeterminate ? '' : ` style="width:${pct}%"`}></div></div>
            ${ctrlJobId ? `
              <div class="activity-job-actions">
                ${isPaused
                  ? `<button type="button" class="btn primary small" data-act-job-id="${escapeHtml(ctrlJobId)}" data-act-job-action="resume">继续</button>`
                  : `<button type="button" class="btn small" data-act-job-id="${escapeHtml(ctrlJobId)}" data-act-job-action="pause">暂停</button>`}
                <button type="button" class="btn danger small" data-act-job-id="${escapeHtml(ctrlJobId)}" data-act-job-action="stop">停止</button>
              </div>` : ''}
          </div>`;
      }).join('');
    } else if (recentJobs.length) {
      jobsHtml = recentJobs.slice(0, 2).map((j) => {
        const st = jobStatusLabel(j.status);
        const libName = j.library_name || findLibName(j.library_id) || '全部媒体库';
        const matched = Number(j.matched_count || 0);
        const failed = Number(j.failed_count || 0);
        return `
          <button type="button" class="activity-entry" data-act-nav="#!/settings/server/jobs">
            <div class="activity-entry-top">
              <strong class="activity-entry-title">${escapeHtml(libName)} · 扫描刮削</strong>
              <span class="badge ${st.cls}">${escapeHtml(st.text)}</span>
            </div>
            <div class="muted small">${j.processed_files || 0} / ${j.total_files || 0} · 匹配 ${matched}${failed > 0 ? ` · 失败 ${failed}` : ''} · ${escapeHtml(formatTime(j.finished_at || j.started_at))}</div>
          </button>`;
      }).join('');
    } else {
      jobsHtml = '<div class="activity-empty muted small">暂无最近扫描任务</div>';
    }

    dd.innerHTML = `
      <div class="activity-head">
        <div style="min-width:0">
          <strong class="activity-server-name">${escapeHtml(serverName)}</strong>
          <div class="muted small">${escapeHtml(summaryText)}</div>
        </div>
        <button type="button" class="icon-btn sm" id="act-menu-refresh" title="刷新状态" aria-label="刷新状态">${icon('refresh', 'sm')}</button>
      </div>
      ${errorMsg ? `<div class="activity-error"><span>${escapeHtml(errorMsg)}</span><button type="button" class="btn small" id="act-menu-retry">重试</button></div>` : ''}
      <div class="dropdown-sep"></div>
      <div class="activity-nav-list">
        <button type="button" class="activity-nav-item" data-act-nav="#!/settings/server/dashboard" role="menuitem">
          <span class="activity-nav-left">${icon('dashboard', 'sm')}<span>仪表盘</span></span>
          <span class="activity-pill ${sessions.length > 0 ? 'accent' : ''}">${sessions.length}</span>
        </button>
        <button type="button" class="activity-nav-item" data-act-nav="#!/settings/server/jobs" role="menuitem">
          <span class="activity-nav-left">${icon('tasks', 'sm')}<span>后台作业</span></span>
          <span class="activity-pill ${runningJobs.length > 0 ? 'accent' : ''}">${runningJobs.length}</span>
        </button>
        <button type="button" class="activity-nav-item" data-act-nav="#!/settings/server/alerts" role="menuitem">
          <span class="activity-nav-left">${icon('bell', 'sm')}<span>警报</span></span>
          <span class="activity-pill ${alertPillCls}">${alertTotal}</span>
        </button>
      </div>
      <div class="dropdown-sep"></div>
      <div class="activity-section-title">正在播放</div>
      ${sessionsHtml}
      <div class="activity-section-title" style="margin-top:6px">后台活动</div>
      ${jobsHtml}
      <div class="dropdown-sep"></div>
      <div class="activity-footer">
        <button type="button" class="btn small" id="act-menu-scan">扫描全部媒体库</button>
        <button type="button" class="btn primary small" id="act-menu-dashboard">打开仪表盘</button>
      </div>
    `;

    dd.querySelectorAll('[data-act-job-action]').forEach((btn) => {
      btn.onclick = async (e) => {
        e.stopPropagation();
        const jobId = btn.dataset.actJobId;
        const action = btn.dataset.actJobAction;
        if (!jobId || !action) return;
        btn.disabled = true;
        try {
          await api(`/api/admin/jobs/${encodeURIComponent(jobId)}/${action}`, { method: 'POST' });
          const msg = action === 'pause' ? '已请求暂停任务' : (action === 'resume' ? '已恢复任务运行' : '已请求停止任务');
          toast(msg);
          await refreshActivitySummary({ silent: true });
          if (currentHash === '#!/settings/server/jobs') renderRoute(currentHash);
        } catch (err) {
          toast(err.message || '操作失败', false);
          btn.disabled = false;
        }
      };
    });
    dd.querySelectorAll('[data-act-nav]').forEach((btn) => {
      btn.onclick = (e) => {
        if (e.target.closest('[data-act-job-action]')) return;
        closeActivityMenu();
        navigate(btn.dataset.actNav);
      };
    });
    const refreshBtn = $('#act-menu-refresh', dd);
    if (refreshBtn) refreshBtn.onclick = () => refreshActivitySummary();
    const retryBtn = $('#act-menu-retry', dd);
    if (retryBtn) retryBtn.onclick = () => refreshActivitySummary();
    const openDashBtn = $('#act-menu-dashboard', dd);
    if (openDashBtn) {
      openDashBtn.onclick = () => {
        closeActivityMenu();
        navigate('#!/settings/server/dashboard');
      };
    }
    const scanBtn = $('#act-menu-scan', dd);
    if (scanBtn) {
      scanBtn.onclick = async () => {
        scanBtn.disabled = true;
        try {
          const r = await api('/api/admin/scan', { method: 'POST' });
          toast(r.status === 'stopped'
            ? `扫描已停止（已处理 ${r.processed_files} 个文件）`
            : `全部扫描完成：处理 ${r.processed_files} 个文件`);
          await refreshActivitySummary({ silent: true });
        } catch (err) {
          toast(err.message || '启动扫描失败', false);
        } finally {
          scanBtn.disabled = false;
        }
      };
    }
  }

  async function refreshActivitySummary({ silent = false } = {}) {
    if (!state.user?.is_admin) return;
    try {
      const prevJobs = new Map();
      liveJobsMap.forEach((v, k) => {
        prevJobs.set(k, {
          processed: Number(v.processed_files || 0),
          library_id: v.library_id || null,
        });
      });
      const data = await api('/api/admin/activity');
      liveJobsMap.clear();
      const nextJobs = data.running_jobs || [];
      nextJobs.forEach((j) => {
        liveJobsMap.set(jobKeyFromRecord(j), j);
      });
      if (state.ws?.readyState !== WebSocket.OPEN && prevJobs.size > 0) {
        let progressed = false;
        let finishedLibId = null;
        prevJobs.forEach((prev, key) => {
          const cur = liveJobsMap.get(key);
          if (!cur) {
            progressed = true;
            finishedLibId = prev.library_id;
          } else if (Number(cur.processed_files || 0) > prev.processed) {
            progressed = true;
          }
        });
        if (progressed) {
          scheduleLibraryRefresh({
            kind: 'library_updated',
            library_id: finishedLibId,
          });
        }
      }
      activityCache = data;
      state.activeSessions = (data.active_sessions || []).length;
      state.activeJobs = liveJobsMap.size;
      updateActivityIndicator();
      if (activityMenuOpen) renderActivityMenu(data);
      syncActivityFallbackPoll();
    } catch (err) {
      if (activityMenuOpen && !silent) {
        renderActivityMenu(activityCache, err.message || '加载失败');
      }
    }
  }

  function openActivityMenu() {
    if (!state.user?.is_admin) return;
    $('#user-menu-dropdown')?.classList.add('hidden');
    $('#global-search-dropdown')?.classList.add('hidden');
    const dd = $('#activity-menu-dropdown');
    if (!dd) return;
    activityMenuOpen = true;
    dd.classList.remove('hidden');
    syncTopbarActive();
    if (activityCache) {
      renderActivityMenu(activityCache);
    } else {
      dd.innerHTML = '<div class="activity-empty muted small">正在加载活动状态…</div>';
    }
    refreshActivitySummary();
  }

  function toggleActivityMenu() {
    if (activityMenuOpen) closeActivityMenu();
    else openActivityMenu();
  }

  // ---------- Fix Match Events ----------

  function setupRematchModal() {
    const modal = $('#rematch-modal');
    const pendingRematchIds = new Set();
    let searchSeq = 0;
    const close = () => {
      searchSeq += 1;
      const searchBtn = $('#rematch-search-btn');
      if (searchBtn) {
        searchBtn.disabled = false;
        searchBtn.textContent = '搜索候选';
      }
      modal.classList.add('hidden');
    };
    $('#close-rematch-modal').onclick = close;
    $('#cancel-rematch-modal').onclick = close;

    const shouldRefreshView = (itemId) => {
      const h = String(currentHash || '');
      const enc = encodeURIComponent(itemId);
      if (
        h === `#!/item/${enc}`
        || h === `#!/item/${itemId}`
        || h === `#!/item/${enc}/cast`
        || h === `#!/item/${itemId}/cast`
      ) {
        return true;
      }
      return (
        h.startsWith('#!/home')
        || h.startsWith('#!/library')
        || h.startsWith('#!/collections')
        || h.startsWith('#!/playlists')
      );
    };

    const applyBind = (refId, pickedTitle = '') => {
      const id = $('#rematch-item-id').value;
      const label = (pickedTitle || $('#rematch-search-query')?.value || '').trim() || '影片';
      close();
      if (!id) return;
      if (pendingRematchIds.has(id)) {
        toast(`「${label}」正在后台匹配中，请稍候…`);
        return;
      }
      pendingRematchIds.add(id);
      toast(`已在后台匹配「${label}」，完成后自动更新影片信息…`);
      (async () => {
        try {
          const updated = await api(`/api/admin/media/${encodeURIComponent(id)}/rematch`, {
            method: 'POST', body: JSON.stringify({ tmdb_id: String(refId).trim() }),
          });
          pendingRematchIds.delete(id);
          if (shouldRefreshView(id)) {
            await renderRoute(currentHash);
          }
          toast(`「${updated?.title || label}」影片信息已更新`);
        } catch (err) {
          pendingRematchIds.delete(id);
          toast(`「${label}」匹配失败：${err?.message || '未知错误'}`, false);
        }
      })();
    };

    const sourceLabel = (src) => dict.label('rematch_agents', String(src || 'tmdb').toLowerCase(), 'TMDB');

    const runSearch = async () => {
      const q = $('#rematch-search-query').value.trim();
      const year = $('#rematch-search-year').value.trim();
      const type = $('#rematch-search-type').value;
      const agent = $('#rematch-search-agent')?.value || 'auto';
      const libId = $('#rematch-library-id')?.value || '';
      const box = $('#rematch-results');
      if (!q) {
        box.innerHTML = '<div class="muted small">请输入片名后点击「搜索候选」。</div>';
        return;
      }
      const seq = ++searchSeq;
      const searchBtn = $('#rematch-search-btn');
      if (searchBtn) {
        searchBtn.disabled = true;
        searchBtn.textContent = '搜索中…';
      }
      box.innerHTML = `<div class="rematch-loading"><span class="qi-spinner" aria-hidden="true"></span><span>正在搜索「${escapeHtml(q)}」候选元数据…</span></div>`;
      try {
        const params = new URLSearchParams({ q, type, agent });
        if (year) params.set('year', year);
        if (libId) params.set('library_id', libId);
        const list = await api(`/api/admin/tmdb/search?${params}`);
        if (seq !== searchSeq || modal.classList.contains('hidden')) return;
        if (!list.length) { box.innerHTML = '<div class="muted small">未找到匹配结果</div>'; return; }
        box.innerHTML = list.map((c) => `
          <div class="rematch-candidate">
            <div class="rematch-poster">${c.poster_url ? `<img src="${escapeHtml(proxyImageUrl(c.poster_url))}" loading="lazy" alt="" onerror="this.parentElement.textContent='无图'">` : '无图'}</div>
            <div style="min-width:0">
              <div><strong>${escapeHtml(c.title)}</strong>${c.year ? ` <span class="muted">(${c.year})</span>` : ''} <span class="badge">${escapeHtml(sourceLabel(c.source))}</span></div>
              <div class="rematch-overview">${escapeHtml(c.overview || '')}</div>
            </div>
            <button type="button" class="btn primary small" data-pick-id="${escapeHtml(c.tmdb_id || c.id || '')}" data-pick-title="${escapeHtml(c.title || '')}">选择</button>
          </div>`).join('');
        box.querySelectorAll('[data-pick-id]').forEach((b) => {
          b.onclick = () => { if (b.dataset.pickId) applyBind(b.dataset.pickId, b.dataset.pickTitle || ''); };
        });
      } catch (err) {
        if (seq !== searchSeq || modal.classList.contains('hidden')) return;
        box.innerHTML = `<div class="error-text">${escapeHtml(err.message)}</div>`;
      } finally {
        if (seq === searchSeq && searchBtn) {
          searchBtn.disabled = false;
          searchBtn.textContent = '搜索候选';
        }
      }
    };

    if (window.QnapApp) window.QnapApp.triggerRematchSearch = runSearch;

    $('#rematch-search-form').onsubmit = (e) => {
      e.preventDefault();
      runSearch();
    };

    $('#rematch-form').onsubmit = (e) => {
      e.preventDefault();
      const id = $('#rematch-tmdb-id').value.trim();
      if (id) applyBind(id);
    };
  }

  // ---------- Bootstrap ----------

  async function bootSession() {
    if (!state.token) return showLogin();
    try {
      const [acc] = await Promise.all([
        api('/api/admin/account'),
        dict.load().catch(() => null),
      ]);
      dict.fillSelect($('#rematch-search-type'), 'rematch_media_types', $('#rematch-search-type')?.value || 'movie');
      dict.fillSelect($('#rematch-search-agent'), 'rematch_agents', $('#rematch-search-agent')?.value || 'auto');
      state.user = acc.user;
      state.libraries = acc.libraries || [];
      state.serverName = acc.server_name || 'QnapMediaHub';
      showApp();
      connectWs();
      if (state.user?.is_admin) {
        bindActivityWsListeners();
        refreshActivitySummary({ silent: true });
      }
      await renderRoute(window.location.hash || '#!/home');
    } catch {
      logout();
    }
  }

  document.addEventListener('DOMContentLoaded', () => {
    $('#setup-form').onsubmit = async (e) => {
      e.preventDefault();
      const errEl = $('#setup-error');
      const btn = $('#setup-submit-btn');
      errEl.classList.add('hidden');
      const pairingCode = $('#setup-pairing-code').value.trim();
      const username = $('#setup-user').value.trim();
      const password = $('#setup-pass').value;
      const confirmPw = $('#setup-pass-confirm').value;

      if (!pairingCode) {
        errEl.textContent = '请输入首次启动生成的初始化配对码';
        errEl.classList.remove('hidden');
        return;
      }
      if (!username || /\s/.test(username)) {
        errEl.textContent = '管理员账号名不能为空且不能包含空格';
        errEl.classList.remove('hidden');
        return;
      }
      if (password.length < 6) {
        errEl.textContent = '管理员密码至少需要 6 位';
        errEl.classList.remove('hidden');
        return;
      }
      if (password !== confirmPw) {
        errEl.textContent = '两次输入的管理员密码不一致，请重新确认';
        errEl.classList.remove('hidden');
        return;
      }

      btn.disabled = true;
      const origText = btn.textContent;
      btn.textContent = '正在验证配对码…';
      try {
        const res = await fetch('/api/admin/bootstrap/setup', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ pairing_code: pairingCode, username, password }),
        });
        const data = await res.json().catch(() => ({}));
        if (res.status === 409) {
          setAuthPanelMode(false);
          $('#login-user').value = username || 'admin';
          toast('管理员账号已完成初始化，请直接登录');
          return;
        }
        if (!res.ok) {
          throw new Error(data.error || '配对初始化失败，请核对配对码后重试');
        }
        $('#setup-pairing-code').value = '';
        $('#setup-pass').value = '';
        $('#setup-pass-confirm').value = '';
        setAuthPanelMode(false);
        state.token = data.token;
        state.user = data.user;
        localStorage.setItem(TOKEN_KEY, state.token);
        await bootSession();
        toast('管理员密码设置成功，一次性配对码已销毁');
      } catch (err) {
        errEl.textContent = err.message;
        errEl.classList.remove('hidden');
      } finally {
        btn.disabled = false;
        btn.textContent = origText;
      }
    };

    $('#login-form').onsubmit = async (e) => {
      e.preventDefault();
      $('#login-error').classList.add('hidden');
      try {
        const res = await fetch('/api/admin/login', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ username: $('#login-user').value.trim(), password: $('#login-pass').value }),
        });
        const data = await res.json().catch(() => ({}));
        if (data && data.needs_setup) {
          setAuthPanelMode(true);
          $('#setup-error').textContent = data.error || '请先输入配对码完成初始管理员设置';
          $('#setup-error').classList.remove('hidden');
          return;
        }
        if (!res.ok) throw new Error(data.error || '登录失败');
        state.token = data.token;
        state.user = data.user;
        localStorage.setItem(TOKEN_KEY, state.token);
        await bootSession();
      } catch (err) {
        $('#login-error').textContent = err.message;
        $('#login-error').classList.remove('hidden');
      }
    };

    $('#sidebar-toggle-btn').onclick = () => {
      $('#sidebar').classList.toggle('collapsed');
      syncSidebarBackdrop();
    };
    $('#sidebar-backdrop').onclick = () => {
      $('#sidebar').classList.add('collapsed');
      syncSidebarBackdrop();
    };
    if (isMobile()) {
      $('#sidebar').classList.add('collapsed');
    }
    applyResponsiveSearchPlaceholder();
    window.addEventListener('resize', () => {
      applyResponsiveSearchPlaceholder();
      syncSidebarBackdrop();
    });
    $('#brand-home-btn').onclick = () => navigate('#!/home');
    $('#topbar-activity-btn').onclick = (e) => {
      e.stopPropagation();
      toggleActivityMenu();
    };
    $('#topbar-settings-btn').onclick = () => {
      closeActivityMenu();
      if (isSettingsRoute(currentHash) && !isActivityRoute(currentHash)) navigate('#!/home');
      else navigate(state.user?.is_admin ? '#!/settings/server/general' : '#!/settings/account');
    };
    $('#user-menu-btn').onclick = () => {
      closeActivityMenu();
      $('#user-menu-dropdown').classList.toggle('hidden');
    };
    $$('#user-menu-dropdown [data-nav]').forEach((b) => {
      b.onclick = () => { $('#user-menu-dropdown').classList.add('hidden'); navigate(b.dataset.nav); };
    });
    $('#logout-btn').onclick = logout;
    $('#close-generic-modal').onclick = () => window.QI.closeModal();
    $('#close-lib-modal').onclick = () => $('#lib-modal').classList.add('hidden');
    $('#cancel-lib-modal').onclick = () => $('#lib-modal').classList.add('hidden');
    $('#lib-add-path-btn').onclick = () => { libModalPaths.push(''); renderLibPaths(); };
    $('#fs-up-btn').onclick = () => { if (fsParent) browseFs(fsParent); };
    $('#fs-pick-btn').onclick = () => {
      if (!libModalPaths.includes(fsCurrent)) {
        const emptyIdx = libModalPaths.findIndex((p) => !p.trim());
        if (emptyIdx >= 0) libModalPaths[emptyIdx] = fsCurrent;
        else libModalPaths.push(fsCurrent);
        renderLibPaths();
      }
    };
    $('#lib-form').onsubmit = async (e) => {
      e.preventDefault();
      const editId = $('#lib-edit-id').value;
      const paths = libModalPaths.map((p) => p.trim()).filter(Boolean);
      if (!paths.length) return toast('请至少填写一个目录路径', false);
      const colThresholdRaw = Number($('#lib-pref-col-threshold').value || 0);
      const payload = {
        name: $('#lib-name').value.trim(),
        paths,
        language: $('#lib-language').value.trim() || null,
        agent: $('#lib-agent').value || 'auto',
        auto_scan: true,
        agent_prefs: {
          country: $('#lib-pref-country').value.trim().toUpperCase(),
          ratings_source: $('#lib-pref-ratings').value,
          show_ordering: $('#lib-pref-ordering').value,
          auto_collection_threshold: colThresholdRaw > 0 ? colThresholdRaw : null,
          use_original_title: triToBool($('#lib-pref-orig-title').value),
          localized_artwork: triToBool($('#lib-pref-loc-art').value),
          use_season_titles: triToBool($('#lib-pref-season-titles').value),
          include_adult: triToBool($('#lib-pref-adult').value),
        },
        prefer_nfo: $('#lib-prefer-nfo').checked,
        auto_collections: $('#lib-auto-col').checked,
        enable_watch: $('#lib-enable-watch').checked,
        hidden_from_home: $('#lib-hidden-home').checked,
      };
      const submitBtn = $('#lib-form button[type="submit"]');
      if (submitBtn) submitBtn.disabled = true;
      try {
        let shouldOpenActivity = false;
        if (editId) {
          const orig = libModalOrig;
          const pathsChanged = !orig
            || orig.paths.length !== paths.length
            || orig.paths.some((p, idx) => p !== paths[idx]);
          const agentChanged = !orig || orig.agent !== payload.agent;
          const langChanged = !orig || orig.language !== (payload.language || '');
          shouldOpenActivity = pathsChanged || agentChanged || langChanged;
          await api(`/api/admin/libraries/${encodeURIComponent(editId)}`, { method: 'PUT', body: JSON.stringify(payload) });
          toast(shouldOpenActivity ? '已更新媒体库，已自动开启扫描与资源刮削' : '已更新媒体库');
        } else {
          payload.collection_type = $('#lib-type').value;
          shouldOpenActivity = true;
          await api('/api/admin/libraries', { method: 'POST', body: JSON.stringify(payload) });
          toast('已添加媒体库，已自动开启扫描与资源刮削');
        }
        $('#lib-modal').classList.add('hidden');
        if (typeof libModalOnDone === 'function') libModalOnDone();
        if (shouldOpenActivity && state.user?.is_admin) {
          setTimeout(() => openActivityMenu(), 0);
        }
      } catch (err) {
        toast(err.message || '保存媒体库失败', false);
      } finally {
        if (submitBtn) submitBtn.disabled = false;
      }
    };

    window.addEventListener('hashchange', () => {
      if (state.token && state.user) renderRoute(window.location.hash || '#!/home');
    });

    dict.fillSelect($('#rematch-search-type'), 'rematch_media_types', 'movie');
    dict.fillSelect($('#rematch-search-agent'), 'rematch_agents', 'auto');
    setupGlobalSearch();
    setupRematchModal();
    bootSession();
  });

  window.QnapApp = {
    navigate,
    logout,
    registerRouteCleanup,
    refreshSidebar: renderSidebar,
    reloadCurrent: () => renderRoute(currentHash),
    setLiveRefreshHandler,
    openLibModal,
    triggerRematchSearch: null,
  };
})();
