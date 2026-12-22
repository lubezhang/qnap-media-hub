(() => {
  const { $, $$, escapeHtml, toast, api, state, connectWs, disconnectWs, libTypeIcon, icon, TOKEN_KEY } = window.QI;

  let currentHash = '#!/home';
  let libModalOnDone = null;
  let libModalPaths = [];
  let fsCurrent = '/';
  let fsParent = null;

  function isSettingsRoute(hash) {
    return hash.startsWith('#!/settings');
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
        ${item('#!/settings/webhooks', 'webhook', 'Webhooks')}
        ${isAdmin ? item('#!/settings/manage-library-access', 'users', '管理媒体库访问') : ''}

        <div class="nav-group-label">QnapInfuse Web</div>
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
          ${item('#!/settings/manage/troubleshooting', 'wrench', '故障排除')}
          ${item('#!/settings/manage/console', 'terminal', '控制台')}
          ${item('#!/settings/manage/extensions', 'puzzle', '扩展能力说明')}
        ` : ''}
      `;
    }

    $('#topbar-settings-btn').classList.toggle('active', inSettings);
    sb.querySelectorAll('[data-nav]').forEach((b) => {
      b.onclick = () => navigate(b.dataset.nav);
    });
  }

  async function renderRoute(hash) {
    $('#toast')?.classList.add('hidden');
    const root = $('#main-content');
    currentHash = hash || '#!/home';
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
      if (currentHash === '#!/settings/webhooks') return await window.QnapAccount.renderWebhooks(root);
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
      if (currentHash === '#!/settings/manage/troubleshooting') return await window.QnapManage.renderTroubleshooting(root);
      if (currentHash === '#!/settings/manage/console') return await window.QnapManage.renderConsole(root);
      if (currentHash === '#!/settings/manage/extensions') return window.QnapManage.renderExtensionsInfo(root);

      await window.QnapMedia.renderHome(root);
    } catch (e) {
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

  function showLogin() {
    $('#login-view').classList.remove('hidden');
    $('#app-view').classList.add('hidden');
    disconnectWs();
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
    $('#topbar-server-name').textContent = state.serverName || 'QnapInfuse';
  }

  function logout() {
    state.token = '';
    state.user = null;
    localStorage.removeItem(TOKEN_KEY);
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

  function openLibModal(existing, onDone) {
    libModalOnDone = onDone;
    $('#lib-modal-title').textContent = existing ? '编辑媒体库' : '添加媒体库';
    $('#lib-edit-id').value = existing?.id || '';
    $('#lib-name').value = existing?.name || '';
    $('#lib-type').value = existing?.collection_type || 'movies';
    $('#lib-type-wrap').classList.toggle('hidden', Boolean(existing));
    $('#lib-language').value = existing?.language || '';
    $('#lib-prefer-nfo').checked = existing ? Boolean(existing.prefer_nfo) : true;
    $('#lib-auto-col').checked = existing ? existing.auto_collections !== false : true;
    $('#lib-enable-watch').checked = Boolean(existing?.enable_watch);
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
    inp.oninput = () => {
      clearTimeout(timer);
      const q = inp.value.trim();
      if (!q) { dd.classList.add('hidden'); return; }
      timer = setTimeout(async () => {
        try {
          const r = await api(`/api/admin/media?types=Movie,Series&limit=8&q=${encodeURIComponent(q)}`);
          const items = r.items || [];
          dd.innerHTML = items.length ? items.map((it) => `
            <div class="search-item" data-s-id="${escapeHtml(it.id)}">
              <img src="/Items/${encodeURIComponent(it.id)}/Images/Primary" onerror="this.style.visibility='hidden'">
              <div style="min-width:0">
                <div style="font-weight:600;white-space:nowrap;overflow:hidden;text-overflow:ellipsis">${escapeHtml(it.title)}</div>
                <div class="muted small">${it.item_type === 'Series' ? '剧集' : '电影'}${it.year ? ` · ${it.year}` : ''}</div>
              </div>
            </div>`).join('') : '<div class="muted small" style="padding:10px">无匹配结果</div>';
          dd.classList.remove('hidden');
          dd.querySelectorAll('[data-s-id]').forEach((el) => {
            el.onclick = () => { dd.classList.add('hidden'); inp.value = ''; window.QnapMedia.openDetail(el.dataset.sId); };
          });
        } catch { dd.classList.add('hidden'); }
      }, 250);
    };
    document.addEventListener('click', (e) => {
      if (!e.target.closest('.topbar-search')) dd.classList.add('hidden');
      if (!e.target.closest('.user-menu-wrap')) $('#user-menu-dropdown').classList.add('hidden');
    });
  }

  // ---------- Fix Match Events ----------

  function setupRematchModal() {
    const close = () => $('#rematch-modal').classList.add('hidden');
    $('#close-rematch-modal').onclick = close;
    $('#cancel-rematch-modal').onclick = close;

    const applyBind = async (refId) => {
      const id = $('#rematch-item-id').value;
      await api(`/api/admin/media/${encodeURIComponent(id)}/rematch`, {
        method: 'POST', body: JSON.stringify({ tmdb_id: String(refId).trim() }),
      });
      toast('已绑定并锁定元数据'); close(); window.QnapMedia.openDetail(id);
    };

    $('#rematch-search-form').onsubmit = async (e) => {
      e.preventDefault();
      const q = $('#rematch-search-query').value.trim();
      const year = $('#rematch-search-year').value.trim();
      const type = $('#rematch-search-type').value;
      const box = $('#rematch-results');
      box.innerHTML = '<div class="muted small">正在搜索候选…</div>';
      try {
        const params = new URLSearchParams({ q, type });
        if (year) params.set('year', year);
        const list = await api(`/api/admin/tmdb/search?${params}`);
        if (!list.length) { box.innerHTML = '<div class="muted small">未找到匹配结果</div>'; return; }
        box.innerHTML = list.map((c) => `
          <div class="rematch-candidate">
            <div class="rematch-poster">${c.poster_url ? `<img src="${escapeHtml(c.poster_url)}">` : '无图'}</div>
            <div style="min-width:0">
              <div><strong>${escapeHtml(c.title)}</strong>${c.year ? ` <span class="muted">(${c.year})</span>` : ''} <span class="badge">${escapeHtml(c.source || 'TMDB')}</span></div>
              <div class="rematch-overview">${escapeHtml(c.overview || '')}</div>
            </div>
            <button type="button" class="btn primary small" data-pick-id="${escapeHtml(c.id)}">选择</button>
          </div>`).join('');
        box.querySelectorAll('[data-pick-id]').forEach((b) => {
          b.onclick = () => applyBind(b.dataset.pickId);
        });
      } catch (err) {
        box.innerHTML = `<div class="error-text">${escapeHtml(err.message)}</div>`;
      }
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
      const acc = await api('/api/admin/account');
      state.user = acc.user;
      state.libraries = acc.libraries || [];
      state.serverName = acc.server_name || 'QnapInfuse';
      showApp();
      connectWs();
      await renderRoute(window.location.hash || '#!/home');
    } catch {
      logout();
    }
  }

  document.addEventListener('DOMContentLoaded', () => {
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
    $('#topbar-activity-btn').onclick = () => navigate('#!/settings/server/dashboard');
    $('#topbar-settings-btn').onclick = () => {
      if (isSettingsRoute(currentHash)) navigate('#!/home');
      else navigate(state.user?.is_admin ? '#!/settings/server/dashboard' : '#!/settings/account');
    };
    $('#user-menu-btn').onclick = () => $('#user-menu-dropdown').classList.toggle('hidden');
    $$('#user-menu-dropdown [data-nav]').forEach((b) => {
      b.onclick = () => { $('#user-menu-dropdown').classList.add('hidden'); navigate(b.dataset.nav); };
    });
    $('#logout-btn').onclick = logout;
    $('#close-generic-modal').onclick = () => $('#generic-modal').classList.add('hidden');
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
      const payload = {
        name: $('#lib-name').value.trim(),
        paths,
        language: $('#lib-language').value.trim() || null,
        prefer_nfo: $('#lib-prefer-nfo').checked,
        auto_collections: $('#lib-auto-col').checked,
        enable_watch: $('#lib-enable-watch').checked,
        hidden_from_home: $('#lib-hidden-home').checked,
      };
      if (editId) {
        await api(`/api/admin/libraries/${encodeURIComponent(editId)}`, { method: 'PUT', body: JSON.stringify(payload) });
        toast('已更新媒体库');
      } else {
        payload.collection_type = $('#lib-type').value;
        await api('/api/admin/libraries', { method: 'POST', body: JSON.stringify(payload) });
        toast('已添加媒体库');
      }
      $('#lib-modal').classList.add('hidden');
      if (typeof libModalOnDone === 'function') libModalOnDone();
    };

    window.addEventListener('hashchange', () => {
      if (state.token && state.user) renderRoute(window.location.hash || '#!/home');
    });

    setupGlobalSearch();
    setupRematchModal();
    bootSession();
  });

  window.QnapApp = {
    navigate,
    logout,
    refreshSidebar: renderSidebar,
    reloadCurrent: () => renderRoute(currentHash),
    openLibModal,
  };
})();
