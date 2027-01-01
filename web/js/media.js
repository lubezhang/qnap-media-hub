(() => {
  const { $, escapeHtml, toast, formatBytes, formatDuration, getWebPrefs, api, openModal, closeModal, state, libTypeLabel, libTypeIcon, icon, dict } = window.QI;

  function posterBadgeText(item) {
    const b = item.badges || {};
    if (b.height >= 2160) return '4K';
    if (b.height >= 1080) return '1080P';
    if (b.video_range === 'DOVI') return 'DV';
    if (b.video_range === 'HDR10' || b.video_range === 'HDR10+') return 'HDR';
    return '';
  }

  function densityClass() {
    const d = getWebPrefs().density || 'normal';
    return d === 'compact' ? 'poster-row compact' : d === 'large' ? 'poster-row large' : 'poster-row';
  }

  function renderPosterCard(item, extraBtnHtml = '') {
    const ver = item.updated_at ? `?v=${encodeURIComponent(item.updated_at)}` : '';
    const imgUrl = `/Items/${encodeURIComponent(item.id)}/Images/Primary${ver}`;
    const badge = posterBadgeText(item);
    const pct = item.user_data?.played_percentage || 0;
    const isSeries = item.item_type === 'Series' || item.item_type === 'Season';
    const unwatched = item.unwatched_count || 0;
    const isPlayed = Boolean(item.user_data?.played);
    const isAdmin = Boolean(state.user?.is_admin);
    const isPlayable = item.item_type === 'Movie' || item.item_type === 'Episode';
    const sub = item.item_type === 'Episode'
      ? `S${item.season_number || 1}E${item.episode_number || 1}`
      : (item.year || dict.label('media_item_types', item.item_type, '电影'));
    const fallbackIcon = isSeries ? 'tv' : 'movie';
    return `
      <div class="poster-card" data-item-id="${escapeHtml(item.id)}">
        <div class="poster-art">
          <div class="poster-fallback">${icon(fallbackIcon, 'xl')}<span>${escapeHtml(item.title)}</span></div>
          <img src="${imgUrl}" alt="${escapeHtml(item.title)}" loading="lazy" onerror="this.remove()">
          ${badge ? `<span class="poster-badge">${escapeHtml(badge)}</span>` : ''}
          ${isSeries && unwatched > 0 ? `<span class="unwatched-badge">${unwatched}</span>` : (isPlayed ? `<span class="card-watched-badge" title="已观看">${icon('check', 'sm')}</span>` : '')}
          <button type="button" class="card-select-btn" title="选择（支持 Shift 连选）" aria-label="选择">${icon('check', 'sm')}</button>
          <button type="button" class="card-play-overlay" data-quick-play="${escapeHtml(item.id)}" data-playable="${isPlayable ? '1' : '0'}" title="播放">${icon('play', 'lg')}</button>
          <div class="card-hover-actions">
            ${isAdmin ? `<button type="button" class="card-mini-btn" data-quick-edit="${escapeHtml(item.id)}" title="编辑元数据">${icon('edit', 'sm')}</button>` : ''}
            <button type="button" class="card-mini-btn" data-quick-more="${escapeHtml(item.id)}" title="更多操作">${icon('more-vertical', 'sm')}</button>
          </div>
          ${pct > 0 && !isPlayed ? `<div class="poster-progress"><span style="width:${Math.min(100, pct)}%"></span></div>` : ''}
        </div>
        <div class="poster-meta">
          <div class="poster-title" title="${escapeHtml(item.title)}">${escapeHtml(item.title)}</div>
          <div class="poster-sub">${escapeHtml(sub)}${item.file_count > 1 ? ` · ${item.file_count}版` : ''}${isPlayed ? ' · 已看' : ''}${item.metadata_locked ? ` ${icon('lock', 'sm')}` : ''}</div>
          ${extraBtnHtml}
        </div>
      </div>`;
  }

  function bindPosterClicks(container, itemsList = null) {
    const map = new Map();
    if (Array.isArray(itemsList)) {
      itemsList.forEach((it) => map.set(it.id, it));
    }
    const menu = window.QnapMediaMenu;
    container.querySelectorAll('.poster-card[data-item-id]').forEach((card) => {
      const id = card.dataset.itemId;
      const itemObj = map.get(id) || { id, title: card.querySelector('.poster-title')?.textContent || '', item_type: 'Movie' };
      card.onclick = (e) => {
        if (e.target.closest('button')) return;
        openDetail(id);
      };
      card.oncontextmenu = (e) => {
        e.preventDefault();
        if (menu) menu.openContextMenuForItem(itemObj, e.clientX, e.clientY);
      };
      const qp = card.querySelector('[data-quick-play]');
      if (qp && menu) {
        qp.onclick = (e) => {
          e.stopPropagation();
          if (qp.dataset.playable === '1') menu.playItemById(id);
          else menu.playNextInTree(id);
        };
      }
      const qe = card.querySelector('[data-quick-edit]');
      if (qe && menu) {
        qe.onclick = (e) => {
          e.stopPropagation();
          menu.openEditMetadataModal(id);
        };
      }
      const qm = card.querySelector('[data-quick-more]');
      if (qm && menu) {
        qm.onclick = (e) => {
          e.stopPropagation();
          const r = qm.getBoundingClientRect();
          menu.openContextMenuForItem(itemObj, r.left, r.bottom + 4);
        };
      }
      if (menu) menu.bindCardSelection(itemObj, card);
    });
  }

  function itemsFingerprint(items) {
    return (items || []).map((i) => [
      i.id,
      i.updated_at || '',
      i.title || '',
      i.unwatched_count || 0,
      i.file_count || 0,
      i.user_data?.played ? 1 : 0,
      Math.round(Number(i.user_data?.played_percentage || 0)),
    ].join(':')).join('|');
  }

  async function renderHome(root) {
    let lastFp = '';
    const loadHome = async ({ silent = false } = {}) => {
      const data = await api('/api/admin/home');
      if (silent && !$('#home-latest', root)?.isConnected) return;
      const libs = data.libraries || [];
      const fp = [
        libs.map((l) => `${l.id}:${l.name}:${l.hidden_from_home ? 1 : 0}:${l.collection_type}`).join(','),
        itemsFingerprint(data.continue_watching),
        itemsFingerprint(data.next_up),
        itemsFingerprint(data.latest),
        (data.collections || []).map((c) => `${c.id}:${c.name}:${c.item_count}`).join(','),
      ].join('#');
      if (silent && fp === lastFp) return;
      lastFp = fp;

      const prevScroll = root.scrollTop;
      state.libraries = libs;
      window.QnapApp.refreshSidebar();
      const visibleLibs = state.libraries.filter((l) => !l.hidden_from_home);

      root.innerHTML = `
        <div class="page-head">
          <div>
            <h2>海报墙首页</h2>
            <div class="page-subtitle">纯 Direct Play 零转码 · 进度与 Infuse / Plex 实时互通</div>
          </div>
          <button class="btn" id="home-refresh-btn">刷新</button>
        </div>
        ${data.continue_watching?.length ? `
          <div class="section-block">
            <h3>继续观看</h3>
            <div class="${densityClass()}" id="home-cw">${data.continue_watching.map((i) => renderPosterCard(i)).join('')}</div>
          </div>` : ''}
        ${data.next_up?.length ? `
          <div class="section-block">
            <h3>接下来看</h3>
            <div class="${densityClass()}" id="home-nu">${data.next_up.map((i) => renderPosterCard(i)).join('')}</div>
          </div>` : ''}
        <div class="section-block">
          <h3>我的媒体库</h3>
          <div class="chip-grid" id="home-libs">
            ${visibleLibs.length ? visibleLibs.map((l) => `
              <div class="lib-chip" data-lib-nav="${escapeHtml(l.id)}">
                <strong class="heading-with-icon">${libTypeIcon(l.collection_type)} ${escapeHtml(l.name)}</strong>
                <span class="muted small">${libTypeLabel(l.collection_type)}</span>
              </div>`).join('') : '<span class="muted">暂无可用媒体库</span>'}
          </div>
        </div>
        <div class="section-block">
          <h3>最新入库</h3>
          <div class="${densityClass()}" id="home-latest">
            ${data.latest?.length ? data.latest.map((i) => renderPosterCard(i)).join('') : '<div class="muted">还没有扫描到媒体内容</div>'}
          </div>
        </div>
        ${data.collections?.length ? `
          <div class="section-block">
            <h3>精选合集</h3>
            <div class="chip-grid" id="home-cols">
              ${data.collections.map((c) => `
                <div class="lib-chip" data-col-nav="${escapeHtml(c.id)}">
                  <strong class="heading-with-icon">${icon('collection', 'sm')} ${escapeHtml(c.name)}</strong>
                  <span class="muted small">${c.item_count} 部影片</span>
                </div>`).join('')}
            </div>
          </div>` : ''}
      `;

      $('#home-refresh-btn', root).onclick = () => loadHome();
      const homeItems = [...(data.continue_watching || []), ...(data.next_up || []), ...(data.latest || [])];
      window.QnapMediaMenu?.setChangeHandler(() => loadHome({ silent: true }));
      window.QnapMediaMenu?.setContainerOrder(homeItems);
      bindPosterClicks(root, homeItems);
      root.querySelectorAll('[data-lib-nav]').forEach((el) => {
        el.onclick = () => window.QnapApp.navigate(`#!/library/${encodeURIComponent(el.dataset.libNav)}`);
      });
      root.querySelectorAll('[data-col-nav]').forEach((el) => {
        el.onclick = () => window.QnapApp.navigate(`#!/collections/${encodeURIComponent(el.dataset.colNav)}`);
      });
      if (silent) root.scrollTop = prevScroll;
    };

    window.QnapApp?.setLiveRefreshHandler?.({
      kind: 'home',
      libraryId: '',
      refresh: () => loadHome({ silent: true }),
    });
    await loadHome();
  }

  async function renderLibrary(root, libIdRaw = '') {
    const [libId, qs] = String(libIdRaw || '').split('?');
    const paramsObj = new URLSearchParams(qs || '');
    const initGenre = paramsObj.get('genre') || '';
    const initPerson = paramsObj.get('person') || '';
    const libObj = state.libraries.find((l) => l.id === libId);
    const headingHtml = libObj
      ? `${libTypeIcon(libObj.collection_type, 'lg')} ${escapeHtml(libObj.name)}`
      : `${icon('grid', 'lg')} 全部媒体`;
    root.innerHTML = `
      <div class="page-head">
        <div>
          <h2 class="heading-with-icon">${headingHtml}</h2>
          <div class="page-subtitle">${libObj ? `${escapeHtml(libTypeLabel(libObj.collection_type))} · ${escapeHtml((libObj.paths || []).join(' / '))}` : '跨媒体库检索与筛选'}${initGenre ? ` · 类型：${escapeHtml(initGenre)}` : ''}${initPerson ? ` · 演职员：${escapeHtml(initPerson)}` : ''}</div>
        </div>
        <div class="inline-controls">
          <select id="b-type">${dict.optionsHtml('media_browse_types', 'Movie,Series', { includeMissing: false })}</select>
          <select id="b-filter">${dict.optionsHtml('media_browse_filters', '', { includeMissing: false })}</select>
          <select id="b-sort">${dict.optionsHtml('media_browse_sorts', 'DateCreated:desc', { includeMissing: false })}</select>
          <input type="search" id="b-search" placeholder="筛选片名…">
          ${initGenre ? `<button class="btn small" id="b-clear-genre">清除类型筛选</button>` : ''}
          ${initPerson ? `<button class="btn small" id="b-clear-person">清除演职员筛选</button>` : ''}
          ${state.user?.is_admin && libObj ? `<button class="btn primary small" id="b-scan-lib">扫描此库</button>` : ''}
        </div>
      </div>
      <div id="b-grid" class="${densityClass()}"><div class="muted">加载中…</div></div>
      <div id="b-more-wrap" style="text-align:center;margin:18px 0"></div>
    `;

    let activeGenre = initGenre;
    let activePerson = initPerson;
    let lastGridFp = '';
    const PAGE_SIZE = 200;
    let currentItems = [];
    let currentTotal = 0;
    let reloadSeq = 0;
    let reloadCtrl = null;
    let searchDebounceTimer = null;
    const updateMoreWrap = () => {
      const moreWrap = $('#b-more-wrap', root);
      if (!moreWrap) return;
      if (currentItems.length < currentTotal) {
        moreWrap.innerHTML = `<button type="button" class="btn" id="b-load-more">加载更多（已显示 ${currentItems.length} / ${currentTotal}）</button>`;
        $('#b-load-more', moreWrap).onclick = () => reload({ append: true });
      } else {
        moreWrap.innerHTML = '';
      }
    };
    const renderItemsView = (items, { appended = null } = {}) => {
      const grid = $('#b-grid', root);
      if (!grid || !grid.isConnected) return;
      grid.className = densityClass();
      if (appended && appended.length && grid.querySelector('[data-item-id]')) {
        const frag = document.createElement('div');
        frag.innerHTML = appended.map((i) => renderPosterCard(i)).join('');
        bindPosterClicks(frag, appended);
        const newNodes = Array.from(frag.children);
        newNodes.forEach((n) => grid.appendChild(n));
      } else {
        grid.innerHTML = items.length ? items.map((i) => renderPosterCard(i)).join('') : '<div class="muted">未找到匹配媒体</div>';
        bindPosterClicks(grid, items);
      }
      window.QnapMediaMenu?.setChangeHandler(() => reload({ silent: true }));
      window.QnapMediaMenu?.setContainerOrder(items);
      updateMoreWrap();
    };
    const reload = async ({ silent = false, append = false } = {}) => {
      const gridEl = $('#b-grid', root);
      if (silent && (!gridEl || !gridEl.isConnected)) return;
      if (reloadCtrl) { try { reloadCtrl.abort(); } catch { /* ignore */ } }
      reloadCtrl = new AbortController();
      const mySeq = ++reloadSeq;
      const [sort_by, order] = $('#b-sort', root).value.split(':');
      const offset = append ? currentItems.length : 0;
      const limit = (silent && !append)
        ? Math.min(500, Math.max(PAGE_SIZE, currentItems.length))
        : PAGE_SIZE;
      const params = new URLSearchParams({
        types: $('#b-type', root).value,
        limit: String(limit),
        offset: String(offset),
        sort_by,
        sort_order: order,
      });
      if (libId) params.set('library_id', libId);
      if (activePerson) params.set('person', activePerson);
      if (activeGenre) params.set('genre', activeGenre);
      const flt = $('#b-filter', root).value;
      if (flt === 'played') params.set('played', 'true');
      if (flt === 'unplayed') params.set('unplayed', 'true');
      if (flt === 'favorite') params.set('favorite', 'true');
      const q = $('#b-search', root).value.trim();
      if (q) params.set('q', q);
      let data;
      try {
        data = await api(`/api/admin/media?${params}`, { signal: reloadCtrl.signal });
      } catch (e) {
        if (e?.name === 'AbortError' || mySeq !== reloadSeq) return;
        throw e;
      }
      if (mySeq !== reloadSeq) return;
      const grid = $('#b-grid', root);
      if (!grid || !grid.isConnected) return;
      const pageItems = data.items || [];
      currentTotal = typeof data.total === 'number' ? data.total : (offset + pageItems.length);
      currentItems = append ? currentItems.concat(pageItems) : pageItems;
      const fp = `${currentTotal}:${itemsFingerprint(currentItems)}`;
      if (silent && !append && fp === lastGridFp) return;
      lastGridFp = fp;
      const prevScroll = root.scrollTop;
      renderItemsView(currentItems, { appended: append ? pageItems : null });
      if (silent) root.scrollTop = prevScroll;
    };

    window.QnapApp?.registerRouteCleanup?.(() => {
      clearTimeout(searchDebounceTimer);
      if (reloadCtrl) { try { reloadCtrl.abort(); } catch { /* ignore */ } }
    });

    window.QnapApp?.setLiveRefreshHandler?.({
      kind: 'library',
      libraryId: libId,
      refresh: () => reload({ silent: true }),
    });

    if ($('#b-clear-genre', root)) {
      $('#b-clear-genre', root).onclick = () => {
        activeGenre = '';
        window.QnapApp.navigate(libId ? `#!/library/${encodeURIComponent(libId)}` : '#!/library');
      };
    }
    if ($('#b-clear-person', root)) {
      $('#b-clear-person', root).onclick = () => {
        activePerson = '';
        window.QnapApp.navigate(libId ? `#!/library/${encodeURIComponent(libId)}` : '#!/library');
      };
    }

    $('#b-type', root).onchange = () => reload();
    $('#b-filter', root).onchange = () => reload();
    $('#b-sort', root).onchange = () => reload();
    $('#b-search', root).oninput = () => {
      clearTimeout(searchDebounceTimer);
      searchDebounceTimer = setTimeout(() => reload(), 300);
    };
    $('#b-search', root).onkeydown = (e) => {
      if (e.key === 'Enter') {
        clearTimeout(searchDebounceTimer);
        reload();
      }
    };
    if ($('#b-scan-lib', root)) {
      $('#b-scan-lib', root).onclick = async () => {
        try {
          const r = await api(`/api/admin/libraries/${encodeURIComponent(libId)}/scan`, { method: 'POST' });
          toast(`扫描完成：处理 ${r.processed_files} 个文件`);
          reload();
        } catch (e) { toast(e.message, false); }
      };
    }
    await reload();
  }

  async function openDetail(itemId) {
    window.QnapApp.navigate(`#!/item/${encodeURIComponent(itemId)}`);
  }

  async function renderCollections(root, colId = '') {
    window.QnapApp?.setLiveRefreshHandler?.({
      kind: 'collections',
      libraryId: '',
      refresh: async () => {
        const y = root.scrollTop;
        await renderCollections(root, colId);
        root.scrollTop = y;
      },
    });
    if (colId) {
      const d = await api(`/api/admin/collections/${encodeURIComponent(colId)}`);
      const c = d.collection;
      root.innerHTML = `
        <div class="page-head">
          <div>
            <h2 class="heading-with-icon">${icon('collection', 'lg')} ${escapeHtml(c.name)}</h2>
            <div class="page-subtitle">${escapeHtml(c.overview || (c.is_manual ? '手动合集' : '自动聚合合集'))}</div>
          </div>
          <div class="inline-controls">
            <button class="btn" id="col-back-btn">${icon('chevron-left', 'sm')} 返回合集列表</button>
            ${state.user?.is_admin ? `<button class="btn" id="col-edit-btn">编辑合集</button><button class="btn danger" id="col-del-btn">删除合集</button>` : ''}
          </div>
        </div>
        <div class="${densityClass()}" id="col-items-grid">
          ${(d.items || []).length ? d.items.map((it) => renderPosterCard(it, state.user?.is_admin ? `<button class="btn danger small" style="margin-top:6px;width:100%;justify-content:center" data-rm-col-item="${escapeHtml(it.id)}">移出合集</button>` : '')).join('') : '<div class="muted">此合集暂无影片</div>'}
        </div>`;
      $('#col-back-btn', root).onclick = () => window.QnapApp.navigate('#!/collections');
      window.QnapMediaMenu?.setChangeHandler(() => renderCollections(root, colId));
      window.QnapMediaMenu?.setContainerOrder(d.items || []);
      bindPosterClicks(root, d.items || []);
      root.querySelectorAll('[data-rm-col-item]').forEach((b) => {
        b.onclick = async () => {
          await api(`/api/admin/collections/${encodeURIComponent(colId)}/items/${encodeURIComponent(b.dataset.rmColItem)}`, { method: 'DELETE' });
          toast('已从合集移除');
          renderCollections(root, colId);
        };
      });
      if ($('#col-edit-btn', root)) {
        $('#col-edit-btn', root).onclick = () => {
          const body = openModal('编辑合集', `
            <form id="ce-form">
              <label>合集名称 <input id="ce-name" value="${escapeHtml(c.name)}" required></label>
              <label>简介 <textarea id="ce-ov">${escapeHtml(c.overview || '')}</textarea></label>
              <div class="actions end"><button type="submit" class="btn primary">保存</button></div>
            </form>`, { size: 'small-modal' });
          $('#ce-form', body).onsubmit = async (e) => {
            e.preventDefault();
            await api(`/api/admin/collections/${encodeURIComponent(colId)}`, {
              method: 'PUT', body: JSON.stringify({ name: $('#ce-name', body).value.trim(), overview: $('#ce-ov', body).value.trim() }),
            });
            closeModal(); toast('已更新合集'); renderCollections(root, colId);
          };
        };
      }
      if ($('#col-del-btn', root)) {
        $('#col-del-btn', root).onclick = async () => {
          if (!confirm('确认删除此合集？')) return;
          await api(`/api/admin/collections/${encodeURIComponent(colId)}`, { method: 'DELETE' });
          toast('已删除合集');
          window.QnapApp.navigate('#!/collections');
        };
      }
      return;
    }

    const cols = await api('/api/admin/collections');
    root.innerHTML = `
      <div class="page-head">
        <h2>合集</h2>
        ${state.user?.is_admin ? `<button class="btn primary" id="add-col-btn">+ 新建合集</button>` : ''}
      </div>
      <div class="card-list">
        ${cols.length ? cols.map((c) => `
          <div class="row-card">
            <div class="row-meta">
              <div><strong class="heading-with-icon">${icon('collection', 'sm')} ${escapeHtml(c.name)}</strong><span class="badge">${c.is_manual ? '手动' : '自动聚合'}</span><span class="badge accent">${c.item_count} 部</span></div>
              <div class="muted small">${escapeHtml(c.overview || '')}</div>
            </div>
            <div class="actions">
              <button class="btn primary small" data-open-col="${escapeHtml(c.id)}">查看影片</button>
              ${state.user?.is_admin ? `<button class="btn danger small" data-del-col="${escapeHtml(c.id)}">删除</button>` : ''}
            </div>
          </div>`).join('') : '<div class="card muted">暂无合集（扫描含 NFO &lt;set&gt; 或 TMDB 系列的电影后会自动生成）</div>'}
      </div>`;
    if ($('#add-col-btn', root)) {
      $('#add-col-btn', root).onclick = () => {
        const body = openModal('新建合集', `
          <form id="nc-form">
            <label>合集名称 <input id="nc-name" required></label>
            <label>简介 <textarea id="nc-ov"></textarea></label>
            <div class="actions end"><button type="submit" class="btn primary">创建</button></div>
          </form>`, { size: 'small-modal' });
        $('#nc-form', body).onsubmit = async (e) => {
          e.preventDefault();
          await api('/api/admin/collections', {
            method: 'POST', body: JSON.stringify({ name: $('#nc-name', body).value.trim(), overview: $('#nc-ov', body).value.trim() }),
          });
          closeModal(); toast('已创建合集'); renderCollections(root);
        };
      };
    }
    root.querySelectorAll('[data-open-col]').forEach((b) => {
      b.onclick = () => window.QnapApp.navigate(`#!/collections/${encodeURIComponent(b.dataset.openCol)}`);
    });
    root.querySelectorAll('[data-del-col]').forEach((b) => {
      b.onclick = async () => {
        if (!confirm('删除此合集？')) return;
        await api(`/api/admin/collections/${encodeURIComponent(b.dataset.delCol)}`, { method: 'DELETE' });
        toast('已删除'); renderCollections(root);
      };
    });
  }

  async function renderPlaylists(root, plId = '') {
    if (plId) {
      const d = await api(`/api/admin/playlists/${encodeURIComponent(plId)}`);
      const p = d.playlist;
      root.innerHTML = `
        <div class="page-head">
          <div>
            <h2 class="heading-with-icon">${icon('playlist', 'lg')} ${escapeHtml(p.name)}</h2>
            <div class="page-subtitle">${p.is_public ? '公开列表' : '私有列表'} · ${escapeHtml(p.summary || '')}</div>
          </div>
          <div class="inline-controls">
            <button class="btn" id="pl-back-btn">${icon('chevron-left', 'sm')} 返回列表</button>
            <button class="btn" id="pl-edit-btn">编辑</button>
            <button class="btn danger" id="pl-del-btn">删除</button>
          </div>
        </div>
        <div class="${densityClass()}">
          ${(d.items || []).length ? d.items.map((e) => renderPosterCard(e.item, `<button class="btn danger small" style="margin-top:6px;width:100%;justify-content:center" data-rm-pl-item="${escapeHtml(e.item.id)}">移除</button>`)).join('') : '<div class="muted">播放列表为空</div>'}
        </div>`;
      $('#pl-back-btn', root).onclick = () => window.QnapApp.navigate('#!/playlists');
      const plItems = (d.items || []).map((e) => e.item);
      window.QnapMediaMenu?.setChangeHandler(() => renderPlaylists(root, plId));
      window.QnapMediaMenu?.setContainerOrder(plItems);
      bindPosterClicks(root, plItems);
      root.querySelectorAll('[data-rm-pl-item]').forEach((b) => {
        b.onclick = async () => {
          await api(`/api/admin/playlists/${encodeURIComponent(plId)}/items/${encodeURIComponent(b.dataset.rmPlItem)}`, { method: 'DELETE' });
          toast('已移除'); renderPlaylists(root, plId);
        };
      });
      $('#pl-edit-btn', root).onclick = () => {
        const body = openModal('编辑播放列表', `
          <form id="pe-form">
            <label>名称 <input id="pe-name" value="${escapeHtml(p.name)}" required></label>
            <label>简介 <textarea id="pe-sum">${escapeHtml(p.summary || '')}</textarea></label>
            <label class="checkbox-row"><input type="checkbox" id="pe-pub" ${p.is_public ? 'checked' : ''}> 公开给其他用户</label>
            <div class="actions end"><button type="submit" class="btn primary">保存</button></div>
          </form>`, { size: 'small-modal' });
        $('#pe-form', body).onsubmit = async (e) => {
          e.preventDefault();
          await api(`/api/admin/playlists/${encodeURIComponent(plId)}`, {
            method: 'PUT', body: JSON.stringify({ name: $('#pe-name', body).value.trim(), summary: $('#pe-sum', body).value.trim(), is_public: $('#pe-pub', body).checked }),
          });
          closeModal(); toast('已更新'); renderPlaylists(root, plId);
        };
      };
      $('#pl-del-btn', root).onclick = async () => {
        if (!confirm('删除此播放列表？')) return;
        await api(`/api/admin/playlists/${encodeURIComponent(plId)}`, { method: 'DELETE' });
        toast('已删除'); window.QnapApp.navigate('#!/playlists');
      };
      return;
    }

    const pls = await api('/api/admin/playlists');
    root.innerHTML = `
      <div class="page-head">
        <h2>播放列表</h2>
        <button class="btn primary" id="add-pl-btn">+ 新建播放列表</button>
      </div>
      <div class="card-list">
        ${pls.length ? pls.map((p) => `
          <div class="row-card">
            <div class="row-meta">
              <div><strong class="heading-with-icon">${icon('playlist', 'sm')} ${escapeHtml(p.name)}</strong><span class="badge">${p.is_public ? '公开' : '私有'}</span><span class="badge accent">${p.item_count} 条</span></div>
              <div class="muted small">${escapeHtml(p.summary || '')}</div>
            </div>
            <div class="actions">
              <button class="btn primary small" data-open-pl="${escapeHtml(p.id)}">查看内容</button>
              <button class="btn danger small" data-del-pl="${escapeHtml(p.id)}">删除</button>
            </div>
          </div>`).join('') : '<div class="card muted">暂无播放列表</div>'}
      </div>`;
    $('#add-pl-btn', root).onclick = () => {
      const body = openModal('新建播放列表', `
        <form id="np-form">
          <label>名称 <input id="np-name" required></label>
          <label>简介 <textarea id="np-sum"></textarea></label>
          <label class="checkbox-row"><input type="checkbox" id="np-pub"> 公开给其他用户</label>
          <div class="actions end"><button type="submit" class="btn primary">创建</button></div>
        </form>`, { size: 'small-modal' });
      $('#np-form', body).onsubmit = async (e) => {
        e.preventDefault();
        await api('/api/admin/playlists', {
          method: 'POST', body: JSON.stringify({ name: $('#np-name', body).value.trim(), summary: $('#np-sum', body).value.trim(), is_public: $('#np-pub', body).checked }),
        });
        closeModal(); toast('已创建'); renderPlaylists(root);
      };
    };
    root.querySelectorAll('[data-open-pl]').forEach((b) => {
      b.onclick = () => window.QnapApp.navigate(`#!/playlists/${encodeURIComponent(b.dataset.openPl)}`);
    });
    root.querySelectorAll('[data-del-pl]').forEach((b) => {
      b.onclick = async () => {
        if (!confirm('删除此播放列表？')) return;
        await api(`/api/admin/playlists/${encodeURIComponent(b.dataset.delPl)}`, { method: 'DELETE' });
        toast('已删除'); renderPlaylists(root);
      };
    });
  }

  window.QnapMedia = { renderHome, renderLibrary, renderCollections, renderPlaylists, openDetail, renderPosterCard, bindPosterClicks };
})();
