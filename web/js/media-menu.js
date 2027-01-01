(() => {
  const { $, escapeHtml, toast, formatBytes, formatDuration, formatTime, api, proxyImageUrl, openModal, closeModal, state, icon, dict } = window.QI;

  let activeMenuEl = null;
  let selectionIds = new Set();
  let lastSelectedId = null;
  let selectionItemsMap = new Map();
  let currentContainerIds = [];
  let onDataChangedCb = null;

  function setChangeHandler(fn) {
    onDataChangedCb = fn;
  }

  function triggerRefresh() {
    if (typeof onDataChangedCb === 'function') onDataChangedCb();
    else if (window.QnapApp?.reloadCurrent) window.QnapApp.reloadCurrent();
  }

  // ---------- Context Menu / More Menu ----------

  function closeContextMenu() {
    if (activeMenuEl) {
      activeMenuEl.remove();
      activeMenuEl = null;
      document.removeEventListener('scroll', closeContextMenu, true);
    }
  }

  document.addEventListener('click', (e) => {
    if (activeMenuEl && !e.target.closest('.ctx-menu')) closeContextMenu();
  });
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') closeContextMenu();
  });

  function positionMenu(menu, x, y) {
    document.addEventListener('scroll', closeContextMenu, true);
    document.body.appendChild(menu);
    const mw = menu.offsetWidth || 220;
    const mh = menu.offsetHeight || 280;
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    let left = x;
    let top = y;
    if (left + mw > vw - 8) left = Math.max(8, vw - mw - 8);
    if (top + mh > vh - 8) top = Math.max(8, vh - mh - 8);
    menu.style.left = `${left}px`;
    menu.style.top = `${top}px`;
  }

  async function openContextMenuForItem(item, x, y, opts = {}) {
    closeContextMenu();
    if (!item || !item.id) return;
    const isAdmin = Boolean(state.user?.is_admin);
    const ud = item.user_data || {};
    const t = item.item_type || 'Movie';
    const isPlayable = t === 'Movie' || t === 'Episode';
    const hasProgress = (ud.position_ticks || 0) > 0 && !ud.played;
    const fileCount = item.file_count ?? (opts.files?.length || 0);
    const isSeriesOrSeason = t === 'Series' || t === 'Season';

    const menu = document.createElement('div');
    menu.className = 'ctx-menu';
    menu.setAttribute('role', 'menu');

    const rows = [];
    const addItem = (ico, label, handler, extraCls = '') => {
      rows.push({ ico, label, handler, extraCls });
    };
    const addSep = () => {
      if (rows.length && rows[rows.length - 1] !== 'sep') rows.push('sep');
    };

    // 播放组
    if (isPlayable) {
      addItem('play', hasProgress ? '继续播放' : '立即播放', () => playItemById(item.id, opts.selectedFile));
      if (fileCount > 1) {
        addItem('layers', '选择版本播放…', () => openPlayVersionModal(item.id));
      }
      addItem('copy', '复制直连 URL', () => copyDirectUrlById(item.id, opts.selectedFile));
      addSep();
    } else if (isSeriesOrSeason) {
      addItem('play', '播放下一待看集', () => playNextInTree(item.id));
      addSep();
    }

    // 观影状态组
    if (ud.played && !isSeriesOrSeason) {
      addItem('eye-off', '标为未观看', () => toggleWatched(item.id, false, isSeriesOrSeason));
    } else {
      addItem('check-circle', isSeriesOrSeason ? '全部标为已观看' : '标为已观看', () => toggleWatched(item.id, true, isSeriesOrSeason));
      if (isSeriesOrSeason) {
        addItem('eye-off', '全部标为未观看', () => toggleWatched(item.id, false, true));
      }
    }
    if (hasProgress) {
      addItem('x-circle', '从继续观看移除', () => resetProgress(item.id));
    }
    addItem(ud.is_favorite ? 'heart-filled' : 'heart', ud.is_favorite ? '取消收藏' : '收藏', () => toggleFavorite(item.id, !ud.is_favorite));
    addSep();

    // 导航与归类组
    if (t === 'Episode' && item.series_id) {
      addItem('tv', '转到剧集', () => window.QnapApp.navigate(`#!/item/${encodeURIComponent(item.series_id)}`));
    }
    if (t === 'Episode' && item.parent_id) {
      addItem('layers', '转到所属季', () => window.QnapApp.navigate(`#!/item/${encodeURIComponent(item.parent_id)}`));
    }
    if (t === 'Season' && item.series_id) {
      addItem('tv', '转到剧集', () => window.QnapApp.navigate(`#!/item/${encodeURIComponent(item.series_id)}`));
    }
    addItem('list-plus', '添加到播放列表…', () => openAddToPlaylistModal([item.id]));
    if (isAdmin) {
      addItem('folder-plus', '添加到合集…', () => openAddToCollectionModal([item.id]));
    }
    addSep();

    // 元数据管理组（管理员）
    if (isAdmin) {
      addItem('edit', '编辑元数据…', () => openEditMetadataModal(item.id));
      if (t === 'Movie' || t === 'Series' || t === 'Season') {
        addItem('image', '调整封面…', () => openEditMetadataModal(item.id, { initialTab: 'poster' }));
      }
      addItem('refresh', '刷新元数据', () => refreshSingleItem(item.id));
      if (isPlayable || isSeriesOrSeason) {
        addItem('activity', '分析媒体', () => analyzeSingleItem(item.id));
      }
      if (t === 'Movie' || t === 'Series') {
        const hasMatchId = Boolean(item.tmdb_id || item.imdb_id || item.plex_guid);
        addItem('sparkles', hasMatchId ? '修复匹配…' : '匹配元数据…', () => openFixMatchModal(item));
        if (hasMatchId) {
          addItem('unlock', '取消匹配', () => unmatchItem(item.id));
        }
      }
      if (t === 'Movie' || t === 'Series' || t === 'Episode') {
        addItem('download', '导出 NFO（含海报）', async () => {
          try {
            const r = await api(`/api/admin/media/${encodeURIComponent(item.id)}/export-nfo`, {
              method: 'POST',
              body: JSON.stringify({ include_artwork: true, include_episodes: true, overwrite: true }),
            });
            toast(`已导出 NFO ${r.nfo_written} 份、海报/剧照 ${r.artwork_written} 份`);
          } catch (e) { toast(e.message, false); }
        });
      }
      if (isPlayable && fileCount > 1) {
        addItem('split', '拆分多个版本', () => splitVersions(item.id));
      }
      addSep();
    }

    // 字幕、信息与文件组
    if (isAdmin && isSeriesOrSeason) {
      addItem('subtitles', '批量下载中文字幕…', () => openBatchSubtitleModal(item.id));
      addItem('upload', '上传字幕包 (.zip)…', () => openSubtitlePackModal(item.id));
    }
    if (isPlayable) {
      if (isAdmin && t === 'Movie') {
        addItem('download', '一键下载中文字幕…', () => openBatchSubtitleModal(item.id));
        addItem('upload', '上传字幕包 (.zip)…', () => openSubtitlePackModal(item.id));
      }
      addItem('search', '搜索字幕…', () => openSubtitleSearchModal(item.id));
      addItem('subtitles', '字幕管理 / 上传…', () => openSubtitleManagerModal(item.id));
    }
    addItem('info', '媒体信息 (Get Info)', () => openMediaInfoModal(item.id));
    addItem('code', '查看 XML', () => openXmlModal(item.id, item.title));
    if (isPlayable) {
      addItem('download', '下载原文件', () => downloadPrimaryFile(item.id));
    }
    addItem('history', '观看记录', () => openHistoryModal(item.id, item.title));

    if (isAdmin) {
      addSep();
      addItem('trash', '删除条目…', () => openDeleteModal(item.id), 'danger');
    }

    if (rows[rows.length - 1] === 'sep') rows.pop();
    menu.innerHTML = rows.map((r, idx) => r === 'sep'
      ? '<div class="ctx-sep"></div>'
      : `<button type="button" class="ctx-item ${r.extraCls}" data-ctx-idx="${idx}">${icon(r.ico, 'sm')}<span>${escapeHtml(r.label)}</span></button>`).join('');

    menu.querySelectorAll('[data-ctx-idx]').forEach((btn) => {
      const r = rows[Number(btn.dataset.ctxIdx)];
      btn.onclick = (e) => {
        e.stopPropagation();
        closeContextMenu();
        r.handler();
      };
    });

    activeMenuEl = menu;
    positionMenu(menu, x, y);
  }

  // ---------- Card Action Helpers ----------

  async function fetchDetail(itemId) {
    return api(`/api/admin/media/${encodeURIComponent(itemId)}`);
  }

  async function playItemById(itemId, forcedFile = null) {
    try {
      const d = await fetchDetail(itemId);
      const files = d.files || [];
      if (!files.length) return toast('此条目暂无可播放文件', false);
      const file = forcedFile || files[0];
      const ud = d.user_data || {};
      window.QnapPlayer.open({
        item: d.item,
        file,
        startTicks: ud.played ? 0 : (ud.position_ticks || 0),
        selectedSubtitleKey: file.selected_subtitle_stream_key || null,
        token: state.token,
        onClose: triggerRefresh,
      });
    } catch (e) { toast(e.message, false); }
  }

  async function playNextInTree(itemId) {
    try {
      const d = await fetchDetail(itemId);
      const ep = d.next_up_episode || d.episodes?.[0] || d.seasons?.[0]?.episodes?.[0];
      if (!ep) return toast('没有找到可播放的剧集', false);
      await playItemById(ep.id);
    } catch (e) { toast(e.message, false); }
  }

  async function openPlayVersionModal(itemId) {
    const d = await fetchDetail(itemId);
    const files = d.files || [];
    const body = openModal('选择版本播放', `
      <div class="card-list">${files.map((f, i) => `
        <div class="row-card">
          <div class="row-meta">
            <strong>${escapeHtml(f.version_label || `${f.width ? `${f.height}p ` : ''}${String(f.container || '').toUpperCase()}`)}</strong>
            <div class="muted small">${escapeHtml(f.path)} · ${formatBytes(f.size)}${f.bitrate ? ` · ${Math.round(f.bitrate / 1000)} kbps` : ''}</div>
          </div>
          <button class="btn primary small" data-pv-idx="${i}">${icon('play', 'sm')} 播放</button>
        </div>`).join('')}</div>`, { size: 'small-modal' });
    body.querySelectorAll('[data-pv-idx]').forEach((b) => {
      b.onclick = () => {
        closeModal();
        const f = files[Number(b.dataset.pvIdx)];
        window.QnapPlayer.open({
          item: d.item,
          file: f,
          startTicks: d.user_data?.played ? 0 : (d.user_data?.position_ticks || 0),
          selectedSubtitleKey: f.selected_subtitle_stream_key || null,
          token: state.token,
          onClose: triggerRefresh,
        });
      };
    });
  }

  async function copyDirectUrlById(itemId, forcedFile = null) {
    try {
      const d = await fetchDetail(itemId);
      const f = forcedFile || d.files?.[0];
      if (!f) return toast('无关联媒体文件', false);
      const url = window.location.origin + window.QnapPlayer.directUrl(itemId, f.id, state.token);
      try { await navigator.clipboard.writeText(url); toast('已复制直连 URL（可用于 Infuse / IINA / VLC）'); }
      catch { prompt('请复制直连 URL：', url); }
    } catch (e) { toast(e.message, false); }
  }

  async function downloadPrimaryFile(itemId, fileId = null) {
    try {
      const d = await fetchDetail(itemId);
      const targetFile = fileId
        ? d.files?.find((f) => f.id === fileId)
        : d.files?.[0];
      const fid = targetFile?.id || fileId;
      if (!fid) return toast('无关联媒体文件', false);
      const url = `/api/admin/media/${encodeURIComponent(itemId)}/files/${encodeURIComponent(fid)}/download`;
      const fname = targetFile?.path?.split(/[\\/]/).pop() || 'media-file';
      await window.QI.streamDownload(
        url,
        { kind: 'media_file', item_id: itemId, file_id: fid },
        fname
      );
    } catch (e) { toast(e.message, false); }
  }

  async function toggleWatched(itemId, played, recursive = false) {
    try {
      if (recursive) {
        await api(`/api/admin/media/${encodeURIComponent(itemId)}/watched`, { method: played ? 'POST' : 'DELETE' });
      } else {
        await api(`/Users/${encodeURIComponent(state.user.id)}/PlayedItems/${encodeURIComponent(itemId)}`, { method: played ? 'POST' : 'DELETE' });
      }
      toast(played ? '已标为已观看' : '已标为未观看');
      triggerRefresh();
    } catch (e) { toast(e.message, false); }
  }

  async function resetProgress(itemId) {
    try {
      await api(`/api/admin/media/${encodeURIComponent(itemId)}/reset-progress`, { method: 'POST' });
      toast('已从继续观看移除');
      triggerRefresh();
    } catch (e) { toast(e.message, false); }
  }

  async function toggleFavorite(itemId, fav) {
    try {
      await api(`/Users/${encodeURIComponent(state.user.id)}/FavoriteItems/${encodeURIComponent(itemId)}`, { method: fav ? 'POST' : 'DELETE' });
      toast(fav ? '已收藏' : '已取消收藏');
      triggerRefresh();
    } catch (e) { toast(e.message, false); }
  }

  async function refreshSingleItem(itemId) {
    try {
      toast('正在刷新元数据…');
      await api(`/api/admin/media/${encodeURIComponent(itemId)}/refresh`, { method: 'POST' });
      toast('元数据已刷新（已保留锁定字段）');
      triggerRefresh();
    } catch (e) { toast(e.message, false); }
  }

  async function analyzeSingleItem(itemId) {
    try {
      toast('正在分析媒体轨与字幕…');
      const r = await api(`/api/admin/media/${encodeURIComponent(itemId)}/analyze`, { method: 'POST' });
      toast(`分析完成：处理 ${r.analyzed_files} 个文件`);
      triggerRefresh();
    } catch (e) { toast(e.message, false); }
  }

  async function unmatchItem(itemId) {
    if (!confirm('确认取消匹配？将清空 TMDB / IMDb ID 并解除所有字段锁定。')) return;
    try {
      await api(`/api/admin/media/${encodeURIComponent(itemId)}/unmatch`, { method: 'POST' });
      toast('已取消匹配');
      triggerRefresh();
    } catch (e) { toast(e.message, false); }
  }

  async function splitVersions(itemId) {
    if (!confirm('确认拆分多版本？每个视频文件将成为独立的媒体条目。')) return;
    try {
      const r = await api(`/api/admin/media/${encodeURIComponent(itemId)}/split`, { method: 'POST' });
      toast(`已拆分为 ${(r.created?.length || 0) + 1} 个独立条目`);
      triggerRefresh();
    } catch (e) { toast(e.message, false); }
  }

  function openFixMatchModal(item) {
    $('#rematch-item-id').value = item.id;
    if ($('#rematch-library-id')) $('#rematch-library-id').value = item.library_id || '';
    if ($('#rematch-search-agent')) $('#rematch-search-agent').value = 'auto';
    $('#rematch-title').textContent = `当前条目：${item.title}${item.year ? ` (${item.year})` : ''}`;
    $('#rematch-tmdb-id').value = item.tmdb_id || item.imdb_id || item.plex_guid || '';
    $('#rematch-search-query').value = item.title || '';
    $('#rematch-search-year').value = item.year || '';
    $('#rematch-search-type').value = item.item_type === 'Series' ? 'tv' : 'movie';
    $('#rematch-modal').classList.remove('hidden');
    if (item.title && item.title.trim()) {
      window.QnapApp?.triggerRematchSearch?.();
    } else {
      $('#rematch-results').innerHTML = '<div class="muted small">请输入片名后点击「搜索候选」。</div>';
    }
  }

  async function openAddToPlaylistModal(itemIds) {
    const pls = await api('/api/admin/playlists');
    if (!pls.length) return toast('请先创建一个播放列表', false);
    const body = openModal(`添加到播放列表（${itemIds.length} 项）`, `
      <div class="card-list">${pls.map((p) => `
        <div class="row-card">
          <div><strong>${escapeHtml(p.name)}</strong> <span class="badge">${p.item_count} 条</span></div>
          <button class="btn primary small" data-pick-pl="${escapeHtml(p.id)}">加入</button>
        </div>`).join('')}</div>`, { size: 'small-modal' });
    body.querySelectorAll('[data-pick-pl]').forEach((b) => {
      b.onclick = async () => {
        try {
          await api('/api/admin/media/batch', {
            method: 'POST',
            body: JSON.stringify({ action: 'add_playlist', item_ids: itemIds, target_id: b.dataset.pickPl }),
          });
          toast('已加入播放列表');
          closeModal();
          clearSelection();
        } catch (e) { toast(e.message, false); }
      };
    });
  }

  async function openAddToCollectionModal(itemIds) {
    const cols = await api('/api/admin/collections');
    const body = openModal(`添加到合集（${itemIds.length} 项）`, `
      <div class="card-list">
        ${cols.map((c) => `
          <div class="row-card">
            <div><strong>${escapeHtml(c.name)}</strong> <span class="badge">${c.item_count} 部</span></div>
            <button class="btn primary small" data-pick-col="${escapeHtml(c.id)}">加入</button>
          </div>`).join('')}
      </div>
      <div class="rematch-divider"><span>或新建合集并加入</span></div>
      <form id="quick-col-form" class="inline-controls">
        <input type="text" id="qc-name" placeholder="新合集名称" style="flex:1" required>
        <button type="submit" class="btn primary small">创建并加入</button>
      </form>`, { size: 'small-modal' });
    body.querySelectorAll('[data-pick-col]').forEach((b) => {
      b.onclick = async () => {
        try {
          await api('/api/admin/media/batch', {
            method: 'POST',
            body: JSON.stringify({ action: 'add_collection', item_ids: itemIds, target_id: b.dataset.pickCol }),
          });
          toast('已加入合集');
          closeModal();
          clearSelection();
          triggerRefresh();
        } catch (e) { toast(e.message, false); }
      };
    });
    $('#quick-col-form', body).onsubmit = async (e) => {
      e.preventDefault();
      try {
        const col = await api('/api/admin/collections', {
          method: 'POST', body: JSON.stringify({ name: $('#qc-name', body).value.trim(), overview: '' }),
        });
        await api('/api/admin/media/batch', {
          method: 'POST',
          body: JSON.stringify({ action: 'add_collection', item_ids: itemIds, target_id: col.id }),
        });
        toast('已创建并加入合集');
        closeModal();
        clearSelection();
        triggerRefresh();
      } catch (err) { toast(err.message, false); }
    };
  }

  // ---------- Multi-Select Toolbar ----------

  function bindCardSelection(item, card) {
    selectionItemsMap.set(item.id, item);
    card.classList.toggle('selected', selectionIds.has(item.id));
    const chk = card.querySelector('.card-select-btn');
    if (chk) {
      chk.onclick = (e) => {
        e.stopPropagation();
        if (e.shiftKey && lastSelectedId && currentContainerIds.length) {
          const a = currentContainerIds.indexOf(lastSelectedId);
          const b = currentContainerIds.indexOf(item.id);
          if (a >= 0 && b >= 0) {
            const [lo, hi] = a < b ? [a, b] : [b, a];
            for (let i = lo; i <= hi; i++) selectionIds.add(currentContainerIds[i]);
          }
        } else {
          if (selectionIds.has(item.id)) selectionIds.delete(item.id);
          else selectionIds.add(item.id);
        }
        lastSelectedId = item.id;
        syncSelectionUI();
      };
    }
  }

  function setContainerOrder(items) {
    currentContainerIds = (items || []).map((i) => i.id);
    (items || []).forEach((i) => selectionItemsMap.set(i.id, i));
  }

  function clearSelection() {
    selectionIds.clear();
    lastSelectedId = null;
    syncSelectionUI();
  }

  function syncSelectionUI() {
    document.querySelectorAll('.poster-card[data-item-id]').forEach((el) => {
      el.classList.toggle('selected', selectionIds.has(el.dataset.itemId));
    });
    let bar = $('#multi-select-bar');
    if (selectionIds.size === 0) {
      if (bar) bar.remove();
      return;
    }
    const isAdmin = Boolean(state.user?.is_admin);
    const ids = Array.from(selectionIds);
    if (!bar) {
      bar = document.createElement('div');
      bar.id = 'multi-select-bar';
      bar.className = 'multi-select-bar';
      document.body.appendChild(bar);
    }
    bar.innerHTML = `
      <span class="ms-count">已选 <strong>${ids.length}</strong> 项</span>
      <button class="btn small" data-ms="all">全选</button>
      <button class="btn small" data-ms="played">${icon('check-circle', 'sm')} 已看</button>
      <button class="btn small" data-ms="unplayed">${icon('eye-off', 'sm')} 未看</button>
      <button class="btn small" data-ms="playlist">${icon('list-plus', 'sm')} 播放列表</button>
      ${isAdmin ? `
        <button class="btn small" data-ms="collection">${icon('folder-plus', 'sm')} 合集</button>
        ${ids.length >= 2 ? `<button class="btn small" data-ms="merge">${icon('merge', 'sm')} 合并版本</button>` : ''}
        <button class="btn small" data-ms="refresh">${icon('refresh', 'sm')} 刷新</button>
        <button class="btn small" data-ms="analyze">${icon('activity', 'sm')} 分析</button>
        <button class="btn danger small" data-ms="delete">${icon('trash', 'sm')} 删除</button>
      ` : ''}
      <button class="btn ghost small" data-ms="clear">取消</button>
    `;
    bar.querySelectorAll('[data-ms]').forEach((b) => {
      b.onclick = async () => {
        const act = b.dataset.ms;
        if (act === 'clear') return clearSelection();
        if (act === 'all') {
          currentContainerIds.forEach((id) => selectionIds.add(id));
          return syncSelectionUI();
        }
        if (act === 'playlist') return openAddToPlaylistModal(ids);
        if (act === 'collection') return openAddToCollectionModal(ids);
        if (act === 'delete') {
          if (!confirm(`确定从媒体库删除所选的 ${ids.length} 个条目？`)) return;
          await api('/api/admin/media/batch', { method: 'POST', body: JSON.stringify({ action: 'delete', item_ids: ids }) });
          toast(`已删除 ${ids.length} 项`);
          clearSelection();
          return triggerRefresh();
        }
        if (act === 'merge') {
          if (!confirm(`确定将这 ${ids.length} 个条目合并为一个多版本条目？（以第一个选中项为主条目）`)) return;
          try {
            await api('/api/admin/media/batch', { method: 'POST', body: JSON.stringify({ action: 'merge', item_ids: ids }) });
            toast('已合并为多版本条目');
            clearSelection();
            triggerRefresh();
          } catch (e) { toast(e.message, false); }
          return;
        }
        const map = { played: 'mark_played', unplayed: 'mark_unplayed', refresh: 'refresh', analyze: 'analyze' };
        if (map[act]) {
          try {
            await api('/api/admin/media/batch', { method: 'POST', body: JSON.stringify({ action: map[act], item_ids: ids }) });
            toast('批量操作完成');
            clearSelection();
            triggerRefresh();
          } catch (e) { toast(e.message, false); }
        }
      };
    });
  }

  // ---------- 5-Tab Edit Metadata Modal (Plex Style + Field Locks) ----------

  async function openEditMetadataModal(itemId, opts = {}) {
    const [d, allCols] = await Promise.all([
      fetchDetail(itemId),
      api('/api/admin/collections').catch(() => []),
    ]);
    const item = d.item;
    const lockedSet = new Set(item.locked_fields || []);
    const assignedCols = new Set((d.collections || []).map((c) => c.id));
    const people = item.people || [];
    const directors = people.filter((p) => p.person_type === 'Director').map((p) => p.name).join(', ');
    const writers = people.filter((p) => p.person_type === 'Writer').map((p) => p.name).join(', ');
    const actors = people.filter((p) => p.person_type !== 'Director' && p.person_type !== 'Writer');
    const prefs = item.item_prefs || {};

    const lockBtn = (field) => {
      const locked = lockedSet.has(field);
      return `<button type="button" class="field-lock-btn ${locked ? 'locked' : ''}" data-lock-field="${field}" title="${locked ? '已锁定（点击解锁）' : '点击锁定此字段'}">${icon(locked ? 'lock' : 'unlock', 'sm')}</button>`;
    };

    const renderFooterLockStatus = (globalLocked) => {
      if (globalLocked) return `${icon('lock', 'sm')} 已全局锁定元数据`;
      if (lockedSet.size > 0) return `${icon('lock', 'sm')} 已锁定 ${lockedSet.size} 个字段`;
      return `${icon('unlock', 'sm')} 未锁定字段`;
    };

    const body = openModal(`编辑 · ${item.title}`, `
      <div class="edit-tabs" role="tablist">
        <button type="button" class="edit-tab active" data-etab="general">常规</button>
        <button type="button" class="edit-tab" data-etab="tags">标签与演职员</button>
        <button type="button" class="edit-tab" data-etab="poster">海报</button>
        <button type="button" class="edit-tab" data-etab="backdrop">背景图</button>
        <button type="button" class="edit-tab" data-etab="advanced">高级</button>
      </div>
      <form id="edit-meta-form">
        <div class="edit-pane-scroll">
          <div class="edit-pane" data-epane="general">
            <div class="edit-section">
              <div class="edit-section-head">
                <span class="edit-section-title">基础信息</span>
              </div>
              <div class="form-row-2">
                <label class="lockable-label"><span>标题 ${lockBtn('title')}</span><input type="text" id="em-title" value="${escapeHtml(item.title)}" required></label>
                <label class="lockable-label"><span>排序标题 ${lockBtn('sort_title')}</span><input type="text" id="em-sort" value="${escapeHtml(item.sort_title || '')}"></label>
              </div>
              <div class="form-row-2">
                <label class="lockable-label"><span>原标题 ${lockBtn('original_title')}</span><input type="text" id="em-orig" value="${escapeHtml(item.original_title || '')}"></label>
                <label class="lockable-label"><span>标语 (Tagline) ${lockBtn('tagline')}</span><input type="text" id="em-tagline" value="${escapeHtml(item.tagline || '')}"></label>
              </div>
              <div class="form-row-4">
                <label class="lockable-label"><span>年份 ${lockBtn('year')}</span><input type="number" id="em-year" value="${item.year || ''}"></label>
                <label class="lockable-label"><span>首映日期 ${lockBtn('premiere_date')}</span><input type="text" id="em-prem" value="${escapeHtml(item.premiere_date || '')}" placeholder="YYYY-MM-DD"></label>
                <label class="lockable-label"><span>分级 ${lockBtn('content_rating')}</span><input type="text" id="em-cr" value="${escapeHtml(item.content_rating || '')}" placeholder="PG-13 / TV-MA"></label>
                <label class="lockable-label"><span>评分 (0-10) ${lockBtn('rating')}</span><input type="number" step="0.1" min="0" max="10" id="em-rating" value="${item.rating ?? ''}"></label>
              </div>
            </div>
            <div class="edit-section">
              <div class="edit-section-head">
                <span class="edit-section-title">出品与简介</span>
              </div>
              <label class="lockable-label">
                <span><span class="edit-field-title">制片厂 / 出品方 <span class="edit-field-hint">逗号分隔</span></span>${lockBtn('studios')}</span>
                <input type="text" id="em-studios" value="${escapeHtml((item.studios || []).join(', '))}">
              </label>
              <label class="lockable-label">
                <span>简介 ${lockBtn('overview')}</span>
                <textarea id="em-overview" rows="4">${escapeHtml(item.overview || '')}</textarea>
              </label>
            </div>
          </div>

          <div class="edit-pane hidden" data-epane="tags">
            <div class="edit-section">
              <div class="edit-section-head">
                <span class="edit-section-title">分类与标签</span>
              </div>
              <div class="form-row-2">
                <label class="lockable-label">
                  <span><span class="edit-field-title">类型 / 流派 <span class="edit-field-hint">逗号分隔</span></span>${lockBtn('genres')}</span>
                  <input type="text" id="em-genres" value="${escapeHtml((item.genres || []).join(', '))}">
                </label>
                <label>
                  <span class="edit-field-head"><span class="edit-field-title">共享 / 分类标签 <span class="edit-field-hint">Labels · 逗号分隔</span></span></span>
                  <input type="text" id="em-labels" value="${escapeHtml((item.labels || []).join(', '))}" placeholder="例如：家庭必看, 4K收藏">
                </label>
              </div>
            </div>

            <div class="edit-section">
              <div class="edit-section-head">
                <span class="edit-section-title">演职员</span>
                <span class="edit-section-meta" style="display:inline-flex;align-items:center;gap:4px">锁定演职员 ${lockBtn('people')}</span>
              </div>
              <div class="form-row-2">
                <label>
                  <span class="edit-field-head"><span class="edit-field-title">导演 <span class="edit-field-hint">逗号分隔</span></span></span>
                  <input type="text" id="em-directors" value="${escapeHtml(directors)}">
                </label>
                <label>
                  <span class="edit-field-head"><span class="edit-field-title">编剧 <span class="edit-field-hint">逗号分隔</span></span></span>
                  <input type="text" id="em-writers" value="${escapeHtml(writers)}">
                </label>
              </div>
              <label>
                <span class="edit-field-head"><span>主演</span><span class="edit-field-hint">每行一人，格式：姓名 | 饰演角色</span></span>
                <textarea id="em-actors" class="edit-textarea-actors" rows="5" placeholder="张三 | 男主角">${escapeHtml(actors.map((a) => a.role ? `${a.name} | ${a.role}` : a.name).join('\n'))}</textarea>
              </label>
            </div>

            <div class="edit-section">
              <div class="edit-section-head">
                <span class="edit-section-title">所属合集 <span class="edit-section-meta" id="em-col-count">已选 ${assignedCols.size} / ${allCols.length}</span></span>
                ${allCols.length > 6 ? `<div class="collection-picker-tools"><input type="search" id="em-col-filter" class="collection-filter-input" placeholder="筛选合集…"></div>` : ''}
              </div>
              <div class="collection-picker-body">
                <div class="check-chips" id="em-col-list">${allCols.length ? allCols.map((c) => {
                  const checked = assignedCols.has(c.id);
                  return `<label class="chip-check ${checked ? 'is-checked' : ''}" data-col-name="${escapeHtml(String(c.name || '').toLowerCase())}"><input type="checkbox" data-em-col="${escapeHtml(c.id)}" ${checked ? 'checked' : ''}><span>${escapeHtml(c.name)}</span></label>`;
                }).join('') : '<span class="muted small">暂无合集</span>'}</div>
                <div class="muted small hidden" id="em-col-empty">未找到匹配的合集</div>
              </div>
            </div>
          </div>

          <div class="edit-pane hidden" data-epane="poster">
            <div class="art-toolbar">
              <div class="art-filter-tabs" id="art-filters-primary"></div>
              <div class="art-toolbar-actions">
                <span class="art-lock-pill"><span>锁定海报</span>${lockBtn('poster')}</span>
                <button type="button" class="btn small ghost" id="art-refresh-primary" title="刷新候选海报">${icon('refresh', 'sm')} 刷新</button>
                <button type="button" class="btn small danger" id="art-del-primary">${icon('trash', 'sm')} 清除并解锁</button>
              </div>
            </div>
            <div class="art-upload-zone" id="art-upload-primary">
              <div class="art-upload-prompt">
                <label class="art-upload-link">${icon('upload', 'sm')} 选择图片<input type="file" id="art-file-primary" accept="image/jpeg,image/png,image/webp,image/gif" multiple hidden></label>
                <span class="art-upload-sep">·</span>
                <span>拖拽图片到此处上传（支持多选）</span>
                <span class="art-upload-sep">·</span>
                <button type="button" class="art-upload-link" id="art-url-toggle-primary">输入图片网址</button>
              </div>
              <div class="art-upload-progress" id="art-prog-primary">正在上传海报…</div>
              <div class="art-upload-success">
                <span>海报已上传并设为当前</span>
                <span class="art-upload-sep">·</span>
                <button type="button" class="art-upload-link" data-art-reset="primary">继续上传</button>
              </div>
              <div class="art-upload-error">
                <span id="art-err-primary">上传失败</span>
                <span class="art-upload-sep">·</span>
                <button type="button" class="art-upload-link" data-art-reset="primary">重试</button>
              </div>
              <div class="art-upload-form" id="art-form-primary">
                <div class="art-upload-url-row">
                  <input type="url" id="art-url-primary" placeholder="输入海报 URL (https://...)">
                  <button type="button" class="btn small primary" id="art-apply-url-primary">下载并应用</button>
                  <button type="button" class="btn small" id="art-url-cancel-primary">取消</button>
                </div>
                <div class="art-upload-help">
                  <span>按 Esc 取消</span>
                  <span>按 Enter 立即下载并导入历史库</span>
                </div>
              </div>
            </div>
            <div class="art-gallery" id="art-gal-primary"><div class="art-empty">正在加载候选海报…</div></div>
          </div>

          <div class="edit-pane hidden" data-epane="backdrop">
            <div class="art-toolbar">
              <div class="art-filter-tabs" id="art-filters-backdrop"></div>
              <div class="art-toolbar-actions">
                <span class="art-lock-pill"><span>锁定背景</span>${lockBtn('backdrop')}</span>
                <button type="button" class="btn small ghost" id="art-refresh-backdrop" title="刷新候选背景图">${icon('refresh', 'sm')} 刷新</button>
                <button type="button" class="btn small danger" id="art-del-backdrop">${icon('trash', 'sm')} 清除并解锁</button>
              </div>
            </div>
            <div class="art-upload-zone" id="art-upload-backdrop">
              <div class="art-upload-prompt">
                <label class="art-upload-link">${icon('upload', 'sm')} 选择图片<input type="file" id="art-file-backdrop" accept="image/jpeg,image/png,image/webp,image/gif" multiple hidden></label>
                <span class="art-upload-sep">·</span>
                <span>拖拽图片到此处上传（支持多选）</span>
                <span class="art-upload-sep">·</span>
                <button type="button" class="art-upload-link" id="art-url-toggle-backdrop">输入图片网址</button>
              </div>
              <div class="art-upload-progress" id="art-prog-backdrop">正在上传背景图…</div>
              <div class="art-upload-success">
                <span>背景图已上传并设为当前</span>
                <span class="art-upload-sep">·</span>
                <button type="button" class="art-upload-link" data-art-reset="backdrop">继续上传</button>
              </div>
              <div class="art-upload-error">
                <span id="art-err-backdrop">上传失败</span>
                <span class="art-upload-sep">·</span>
                <button type="button" class="art-upload-link" data-art-reset="backdrop">重试</button>
              </div>
              <div class="art-upload-form" id="art-form-backdrop">
                <div class="art-upload-url-row">
                  <input type="url" id="art-url-backdrop" placeholder="输入背景图 URL (https://...)">
                  <button type="button" class="btn small primary" id="art-apply-url-backdrop">下载并应用</button>
                  <button type="button" class="btn small" id="art-url-cancel-backdrop">取消</button>
                </div>
                <div class="art-upload-help">
                  <span>按 Esc 取消</span>
                  <span>按 Enter 立即下载并导入历史库</span>
                </div>
              </div>
            </div>
            <div class="art-gallery backdrop-gal" id="art-gal-backdrop"><div class="art-empty">正在加载候选背景图…</div></div>
          </div>

          <div class="edit-pane hidden" data-epane="advanced">
            <div class="edit-global-lock">
              <label class="checkbox-row"><input type="checkbox" id="em-lock-all" ${item.metadata_locked ? 'checked' : ''}> <span>全局锁定元数据（刷新与重新扫描不覆盖此条目）</span></label>
            </div>
            <div class="edit-section">
              <div class="edit-section-head">
                <span class="edit-section-title">播放偏好</span>
              </div>
              ${item.item_type === 'Series' ? `
                <div class="form-row-2">
                  <label>剧集排序方式
                    <select id="em-pref-sort">${dict.optionsHtml('episode_sortings', prefs.episode_sorting === 'newest' ? 'newest' : 'oldest', { includeMissing: false })}</select>
                  </label>
                  <label>季显示偏好
                    <select id="em-pref-season">${dict.optionsHtml('season_displays', prefs.season_display === 'flat' ? 'flat' : 'default', { includeMissing: false })}</select>
                  </label>
                </div>` : ''}
              <div class="form-row-2">
                <label>条目默认音轨语言偏好
                  <select id="em-pref-audio">${dict.optionsHtml('media_languages', prefs.preferred_audio_language || '', { emptyLabel: '跟随用户全局设置' })}</select>
                </label>
                <label>条目默认字幕语言偏好
                  <select id="em-pref-sub">${dict.optionsHtml('media_languages', prefs.preferred_subtitle_language || '', { emptyLabel: '跟随用户全局设置' })}</select>
                </label>
              </div>
            </div>
            <div class="edit-section">
              <div class="edit-section-head">
                <span class="edit-section-title">刮削覆盖</span>
              </div>
              <div class="form-row-2">
                <label>条目刮削语言覆盖 (languageOverride)
                  <select id="em-pref-lang">${dict.optionsHtml('scrape_languages', prefs.languageOverride || prefs.language_override || '', { emptyLabel: '跟随媒体库' })}</select>
                </label>
                <label>使用原始片名 (useOriginalTitle)
                  <select id="em-pref-orig-title">${dict.optionsHtml('tri_state_bool', (prefs.useOriginalTitle === true || prefs.use_original_title === true) ? 'true' : (prefs.useOriginalTitle === false || prefs.use_original_title === false) ? 'false' : '', { emptyLabel: '跟随媒体库', includeMissing: false })}</select>
                </label>
              </div>
              ${item.item_type === 'Series' ? `
                <div class="form-row-2">
                  <label>刮削分集排序 (showOrdering)
                    <select id="em-pref-show-ordering">${dict.optionsHtml('show_orderings', prefs.showOrdering || prefs.show_ordering || '', { emptyLabel: '跟随媒体库' })}</select>
                  </label>
                  <label>TMDB 季分组 (Episode Group)
                    <div class="inline-controls">
                      <input id="em-pref-tmdb-group" value="${escapeHtml(prefs.tmdbEpisodeGroupId || prefs.tmdb_episode_group_id || '')}" placeholder="可选，如 5ab53c6a..." list="em-tmdb-group-list">
                      <button type="button" class="btn small" id="em-fetch-tmdb-groups">获取分组</button>
                    </div>
                    <datalist id="em-tmdb-group-list"></datalist>
                    <div id="em-tmdb-group-hint" class="muted small" style="margin-top:4px"></div>
                  </label>
                </div>` : ''}
            </div>
            <div class="edit-id-card">
              <div class="small muted">外部标识</div>
              <div class="small" style="margin-top:4px">Plex GUID：<code>${escapeHtml(item.plex_guid || '未匹配')}</code> · TMDB ID：<code>${escapeHtml(item.tmdb_id || '未匹配')}</code> · IMDb ID：<code>${escapeHtml(item.imdb_id || '未匹配')}</code></div>
              <div class="small muted" style="margin-top:6px">当前已锁定字段：<span id="em-locked-summary">${lockedSet.size ? escapeHtml(Array.from(lockedSet).join(', ')) : '无'}</span></div>
            </div>
          </div>
        </div>

        <div class="edit-modal-footer">
          <div class="edit-footer-status ${item.metadata_locked || lockedSet.size ? 'is-locked' : ''}" id="em-footer-lock-status">${renderFooterLockStatus(Boolean(item.metadata_locked))}</div>
          <div class="edit-footer-actions">
            <button type="button" class="btn" id="em-cancel">取消</button>
            <button type="submit" class="btn primary">保存更改</button>
          </div>
        </div>
      </form>`, { size: 'large-modal edit-meta-modal' });

    const syncLockUI = () => {
      const globalLocked = Boolean($('#em-lock-all', body)?.checked);
      const sum = $('#em-locked-summary', body);
      if (sum) sum.textContent = lockedSet.size ? Array.from(lockedSet).join(', ') : '无';
      const footerStatus = $('#em-footer-lock-status', body);
      if (footerStatus) {
        footerStatus.classList.toggle('is-locked', globalLocked || lockedSet.size > 0);
        footerStatus.innerHTML = renderFooterLockStatus(globalLocked);
      }
      body.querySelectorAll('[data-lock-field]').forEach((btn) => {
        const isLocked = lockedSet.has(btn.dataset.lockField);
        btn.classList.toggle('locked', isLocked);
        btn.title = isLocked ? '已锁定（点击解锁）' : '点击锁定此字段';
        btn.innerHTML = icon(isLocked ? 'lock' : 'unlock', 'sm');
      });
    };

    const lockAllChk = $('#em-lock-all', body);
    if (lockAllChk) lockAllChk.onchange = syncLockUI;

    const colCountEl = $('#em-col-count', body);
    const colEmptyEl = $('#em-col-empty', body);
    const colChips = Array.from(body.querySelectorAll('#em-col-list .chip-check'));
    const syncColCount = () => {
      const checkedCount = body.querySelectorAll('[data-em-col]:checked').length;
      if (colCountEl) colCountEl.textContent = `已选 ${checkedCount} / ${allCols.length}`;
    };
    colChips.forEach((chip) => {
      const chk = chip.querySelector('input[data-em-col]');
      if (!chk) return;
      chk.onchange = () => {
        chip.classList.toggle('is-checked', chk.checked);
        syncColCount();
      };
    });
    const colFilterInp = $('#em-col-filter', body);
    if (colFilterInp) {
      colFilterInp.oninput = () => {
        const kw = colFilterInp.value.trim().toLowerCase();
        let visible = 0;
        colChips.forEach((chip) => {
          const match = !kw || (chip.dataset.colName || '').includes(kw);
          chip.classList.toggle('hidden', !match);
          if (match) visible += 1;
        });
        if (colEmptyEl) colEmptyEl.classList.toggle('hidden', visible > 0 || !allCols.length);
      };
    }

    const fetchGrpBtn = $('#em-fetch-tmdb-groups', body);
    if (fetchGrpBtn) {
      fetchGrpBtn.onclick = async () => {
        const hint = $('#em-tmdb-group-hint', body);
        const dl = $('#em-tmdb-group-list', body);
        const tid = String(item.tmdb_id || '').trim();
        if (!/^\d+$/.test(tid)) {
          hint.textContent = '当前剧集尚未绑定数字 TMDB ID，请先使用「修复匹配」。';
          return;
        }
        hint.textContent = '正在从 TMDB 获取可用分组…';
        try {
          const list = await api(`/api/admin/tmdb/tv/${encodeURIComponent(tid)}/episode-groups`);
          if (!Array.isArray(list) || !list.length) {
            hint.textContent = 'TMDB 暂无该剧集的自定义分组。';
            return;
          }
          dl.innerHTML = list.map((g) => `<option value="${escapeHtml(g.id)}">${escapeHtml(`${g.name} · ${g.group_type_label} (${g.group_count}组/${g.episode_count}集)`)}</option>`).join('');
          const first = list[0];
          hint.innerHTML = `找到 ${list.length} 个分组：` + list.slice(0, 6).map((g) => `<button type="button" class="btn ghost small" data-pick-eg="${escapeHtml(g.id)}">${escapeHtml(g.name)} (${escapeHtml(g.group_type_label)})</button>`).join(' ');
          hint.querySelectorAll('[data-pick-eg]').forEach((b) => {
            b.onclick = () => {
              $('#em-pref-tmdb-group', body).value = b.dataset.pickEg;
              toast(`已选中分组 ${b.textContent}`);
            };
          });
          if (!$('#em-pref-tmdb-group', body).value && first) {
            $('#em-pref-tmdb-group', body).focus();
          }
        } catch (e) {
          hint.textContent = e.message;
        }
      };
    }

    // Tab switching + full Plex-style artwork manager
    let artLoaded = false;
    const artData = { primary: [], backdrop: [] };
    const artFilter = { primary: 'all', backdrop: 'all' };
    const artSourceNames = {
      all: '全部',
      upload: '已上传',
      local: '本地',
      current: '当前',
      plex: 'Plex',
      tmdb: 'TMDB',
    };
    const artworkSrc = (raw) => {
      const u = String(raw || '').trim();
      if (!u) return '';
      if (u.startsWith('/api/admin/') && state.token && !u.includes('api_key=')) {
        return `${u}${u.includes('?') ? '&' : '?'}api_key=${encodeURIComponent(state.token)}`;
      }
      return proxyImageUrl(u);
    };

    const openArtLightbox = (cand, kind) => {
      const existing = document.querySelector('.art-lightbox');
      if (existing) existing.remove();
      const el = document.createElement('div');
      el.className = 'art-lightbox';
      const fullUrl = (cand.apply_url && /^https?:\/\//i.test(cand.apply_url)) ? cand.apply_url : cand.url;
      const src = artworkSrc(fullUrl);
      const canApply = Boolean(cand.apply_url) && !cand.selected;
      const infoParts = [];
      const srcLabel = artSourceNames[cand.source] || cand.source;
      const detailLabel = cand.label || cand.language;
      if (srcLabel) infoParts.push(srcLabel);
      if (detailLabel && detailLabel.toLowerCase() !== String(srcLabel || '').toLowerCase()) infoParts.push(detailLabel);
      if (cand.dimensions) infoParts.push(cand.dimensions);
      el.innerHTML = `
        <img class="art-lightbox-img" src="${escapeHtml(src)}" alt="">
        <div class="art-lightbox-bar">
          <span>${escapeHtml(infoParts.join(' · '))}</span>
          ${canApply ? `<button type="button" class="btn small primary" data-lb-apply="1">设为当前${kind === 'backdrop' ? '背景图' : '海报'}</button>` : ''}
          <button type="button" class="btn small" data-lb-close="1">关闭</button>
        </div>`;
      const closeLb = () => el.remove();
      el.onclick = (e) => { if (e.target === el) closeLb(); };
      el.querySelector('[data-lb-close]').onclick = closeLb;
      const applyBtn = el.querySelector('[data-lb-apply]');
      if (applyBtn) {
        applyBtn.onclick = async () => {
          await applyArtworkSelection(kind, cand.apply_url);
          closeLb();
        };
      }
      document.body.appendChild(el);
    };

    const syncLockedFromServer = (list) => {
      if (!Array.isArray(list)) return;
      lockedSet.clear();
      list.forEach((f) => lockedSet.add(f));
      syncLockUI();
    };

    const renderArtGallery = (kind) => {
      const galEl = $(`#art-gal-${kind}`, body);
      const filterEl = $(`#art-filters-${kind}`, body);
      const all = artData[kind] || [];

      const counts = { all: all.length };
      all.forEach((c) => { counts[c.source] = (counts[c.source] || 0) + 1; });
      if (!counts[artFilter[kind]]) artFilter[kind] = 'all';

      if (filterEl) {
        const order = ['all', 'upload', 'local', 'current', 'plex', 'tmdb'].filter((k) => k === 'all' || counts[k] > 0);
        filterEl.innerHTML = order.map((k) => `
          <button type="button" class="art-filter-btn ${artFilter[kind] === k ? 'active' : ''}" data-art-filter="${k}">
            ${escapeHtml(artSourceNames[k] || k)} (${counts[k] || 0})
          </button>`).join('');
        filterEl.querySelectorAll('[data-art-filter]').forEach((btn) => {
          btn.onclick = () => {
            artFilter[kind] = btn.dataset.artFilter;
            renderArtGallery(kind);
          };
        });
      }

      const shown = artFilter[kind] === 'all' ? all : all.filter((c) => c.source === artFilter[kind]);
      if (!shown.length) {
        galEl.innerHTML = `<div class="art-empty">${kind === 'backdrop' ? '暂无候选背景图，可直接拖拽上传或输入 URL 导入' : '暂无候选海报，可直接拖拽上传或输入 URL 导入'}</div>`;
        return;
      }

      galEl.innerHTML = shown.map((c, idx) => {
        const src = artworkSrc(c.url);
        const badgeText = c.source === 'upload'
          ? '已上传'
          : c.source === 'local'
            ? (c.label || '本地')
            : c.source === 'current'
              ? (kind === 'backdrop' ? '当前背景' : '当前海报')
              : (c.label || c.language || (c.source === 'plex' ? 'Plex' : '无文字'));
        return `
          <div class="art-cand ${c.selected ? 'active' : ''}" data-art-idx="${idx}" title="点击设为当前${kind === 'backdrop' ? '背景图' : '海报'}">
            <div class="art-cand-thumb">
              <img src="${escapeHtml(src)}" loading="lazy" alt="" onerror="this.parentElement.classList.add('is-broken')">
              <span class="art-cand-fallback">加载失败</span>
              <div class="art-cand-actions">
                <button type="button" class="art-cand-btn" data-art-zoom="${idx}" title="查看大图">⤢</button>
                ${c.deletable ? `<button type="button" class="art-cand-btn danger" data-art-rm="${idx}" title="删除此上传图">${icon('trash', 'sm')}</button>` : ''}
              </div>
            </div>
            <div class="art-cand-meta">
              <span class="art-cand-label" title="${escapeHtml(c.label || '')}">${escapeHtml(badgeText)}</span>
              ${c.dimensions ? `<span class="art-cand-dim">${escapeHtml(c.dimensions)}</span>` : ''}
            </div>
          </div>`;
      }).join('');

      galEl.querySelectorAll('.art-cand').forEach((card) => {
        const cand = shown[Number(card.dataset.artIdx)];
        card.onclick = async (e) => {
          if (e.target.closest('.art-cand-actions')) return;
          if (!cand || cand.selected || !cand.apply_url) return;
          await applyArtworkSelection(kind, cand.apply_url);
        };
      });
      galEl.querySelectorAll('[data-art-zoom]').forEach((btn) => {
        btn.onclick = (e) => {
          e.stopPropagation();
          const cand = shown[Number(btn.dataset.artZoom)];
          if (cand) openArtLightbox(cand, kind);
        };
      });
      galEl.querySelectorAll('[data-art-rm]').forEach((btn) => {
        btn.onclick = async (e) => {
          e.stopPropagation();
          const cand = shown[Number(btn.dataset.artRm)];
          if (!cand?.key) return;
          if (!confirm('确认永久删除这张已上传的图片？')) return;
          try {
            await api(`/api/admin/media/${encodeURIComponent(item.id)}/artwork/upload?image_type=${kind}&key=${encodeURIComponent(cand.key)}`, { method: 'DELETE' });
            toast('已删除上传图片');
            await loadArtCandidates(true);
            triggerRefresh();
          } catch (err) { toast(err.message, false); }
        };
      });
    };

    const loadArtCandidates = async (force = false) => {
      if (artLoaded && !force) return;
      artLoaded = true;
      if (force) {
        $('#art-gal-primary', body).innerHTML = '<div class="art-empty">正在刷新候选海报…</div>';
        $('#art-gal-backdrop', body).innerHTML = '<div class="art-empty">正在刷新候选背景图…</div>';
      }
      try {
        const qs = force ? '?refresh=1' : '';
        const res = await api(`/api/admin/media/${encodeURIComponent(item.id)}/artwork/candidates${qs}`);
        artData.primary = Array.isArray(res.posters) ? res.posters : [];
        artData.backdrop = Array.isArray(res.backdrops) ? res.backdrops : [];
        renderArtGallery('primary');
        renderArtGallery('backdrop');
      } catch (e) {
        const errHtml = `<div class="art-empty error-text">${escapeHtml(e.message)}</div>`;
        $('#art-gal-primary', body).innerHTML = errHtml;
        $('#art-gal-backdrop', body).innerHTML = errHtml;
      }
    };

    const applyArtworkSelection = async (kind, key) => {
      try {
        const res = await api(`/api/admin/media/${encodeURIComponent(item.id)}/artwork/select`, {
          method: 'PUT',
          body: JSON.stringify({ image_type: kind, key }),
        });
        syncLockedFromServer(res?.locked_fields);
        toast(`已切换当前${kind === 'backdrop' ? '背景图' : '海报'}`);
        await loadArtCandidates(true);
        triggerRefresh();
      } catch (e) {
        toast(e.message, false);
      }
    };

    const scrollArea = $('.edit-pane-scroll', body);
    const activateTab = (key) => {
      const targetTab = body.querySelector(`.edit-tab[data-etab="${key}"]`);
      if (!targetTab) return;
      body.querySelectorAll('.edit-tab').forEach((t) => t.classList.toggle('active', t === targetTab));
      body.querySelectorAll('.edit-pane').forEach((p) => p.classList.toggle('hidden', p.dataset.epane !== key));
      if (scrollArea) scrollArea.scrollTop = 0;
      if (key === 'poster' || key === 'backdrop') loadArtCandidates();
    };
    body.querySelectorAll('.edit-tab').forEach((tab) => {
      tab.onclick = () => activateTab(tab.dataset.etab);
    });
    if (opts?.initialTab) {
      activateTab(opts.initialTab);
    }

    // Field lock toggles
    body.querySelectorAll('[data-lock-field]').forEach((btn) => {
      btn.onclick = (e) => {
        e.preventDefault();
        e.stopPropagation();
        const k = btn.dataset.lockField;
        if (lockedSet.has(k)) lockedSet.delete(k);
        else lockedSet.add(k);
        syncLockUI();
      };
    });

    // Artwork 3-in-1 drag-and-drop / multi-file / URL uploader
    const wireArt = (kind) => {
      const paneKey = kind === 'backdrop' ? 'backdrop' : 'poster';
      const pane = body.querySelector(`.edit-pane[data-epane="${paneKey}"]`);
      const zone = $(`#art-upload-${kind}`, body);
      const fileInp = $(`#art-file-${kind}`, body);
      const urlToggle = $(`#art-url-toggle-${kind}`, body);
      const urlCancel = $(`#art-url-cancel-${kind}`, body);
      const urlInp = $(`#art-url-${kind}`, body);
      const urlBtn = $(`#art-apply-url-${kind}`, body);
      const progEl = $(`#art-prog-${kind}`, body);
      const errEl = $(`#art-err-${kind}`, body);
      const refreshBtn = $(`#art-refresh-${kind}`, body);
      const delBtn = $(`#art-del-${kind}`, body);

      const resetZone = () => zone.classList.remove('show-form', 'show-progress', 'show-success', 'show-error', 'drag-hover');
      zone.querySelectorAll(`[data-art-reset="${kind}"]`).forEach((b) => { b.onclick = resetZone; });

      const uploadFiles = async (fileList) => {
        const files = Array.from(fileList || []).filter((f) => /^image\//i.test(f.type) || /\.(jpe?g|png|webp|gif)$/i.test(f.name || ''));
        if (!files.length) {
          resetZone();
          errEl.textContent = '请选择有效的图片文件 (JPG / PNG / WebP / GIF)';
          zone.classList.add('show-error');
          return;
        }
        resetZone();
        zone.classList.add('show-progress');
        let lastLocked = null;
        let okCount = 0;
        let lastErr = '';
        for (let i = 0; i < files.length; i += 1) {
          progEl.textContent = files.length > 1 ? `正在上传 (${i + 1}/${files.length})…` : `正在上传${kind === 'backdrop' ? '背景图' : '海报'}…`;
          try {
            const resp = await fetch(`/api/admin/media/${encodeURIComponent(item.id)}/artwork/upload?image_type=${kind}`, {
              method: 'POST',
              headers: state.token ? { 'X-Emby-Token': state.token } : {},
              body: files[i],
            });
            if (resp.status === 401) { window.QnapApp?.logout?.(); throw new Error('登录已过期'); }
            const data = await resp.json().catch(() => ({}));
            if (!resp.ok) throw new Error(data.error || '上传失败');
            okCount += 1;
            if (Array.isArray(data.locked_fields)) lastLocked = data.locked_fields;
          } catch (e) {
            lastErr = e.message;
          }
        }
        zone.classList.remove('show-progress');
        if (lastLocked) syncLockedFromServer(lastLocked);
        if (okCount > 0) {
          zone.classList.add('show-success');
          toast(okCount === 1 ? '图片已上传并设为当前' : `已上传 ${okCount} 张图片`);
          await loadArtCandidates(true);
          triggerRefresh();
        } else {
          errEl.textContent = lastErr || '上传失败';
          zone.classList.add('show-error');
        }
        fileInp.value = '';
      };

      const submitUrl = async () => {
        const u = urlInp.value.trim();
        if (!u) { zone.classList.remove('show-form'); return; }
        resetZone();
        zone.classList.add('show-progress');
        progEl.textContent = '正在从 URL 下载并校验图片…';
        try {
          const res = await api(`/api/admin/media/${encodeURIComponent(item.id)}/artwork`, {
            method: 'POST',
            body: JSON.stringify({ image_type: kind, url: u }),
          });
          urlInp.value = '';
          zone.classList.remove('show-progress');
          zone.classList.add('show-success');
          syncLockedFromServer(res?.locked_fields);
          toast('图片已导入并设为当前');
          await loadArtCandidates(true);
          triggerRefresh();
        } catch (e) {
          zone.classList.remove('show-progress');
          errEl.textContent = e.message || '下载失败';
          zone.classList.add('show-error');
        }
      };

      let dragDepth = 0;
      pane.addEventListener('dragenter', (e) => {
        e.preventDefault();
        dragDepth += 1;
        zone.classList.add('drag-hover');
      });
      pane.addEventListener('dragover', (e) => { e.preventDefault(); });
      pane.addEventListener('dragleave', () => {
        dragDepth = Math.max(0, dragDepth - 1);
        if (dragDepth === 0) zone.classList.remove('drag-hover');
      });
      pane.addEventListener('drop', (e) => {
        e.preventDefault();
        e.stopPropagation();
        dragDepth = 0;
        zone.classList.remove('drag-hover');
        uploadFiles(e.dataTransfer?.files);
      });

      fileInp.onchange = () => uploadFiles(fileInp.files);
      urlToggle.onclick = () => {
        resetZone();
        zone.classList.add('show-form');
        urlInp.focus();
      };
      urlCancel.onclick = () => zone.classList.remove('show-form');
      urlBtn.onclick = submitUrl;
      urlInp.onkeydown = (e) => {
        if (e.key === 'Enter') { e.preventDefault(); e.stopPropagation(); submitUrl(); }
        if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); zone.classList.remove('show-form'); }
      };
      refreshBtn.onclick = () => loadArtCandidates(true);
      delBtn.onclick = async () => {
        if (!confirm(`确认清除当前${kind === 'backdrop' ? '背景图' : '海报'}并解除锁定？`)) return;
        try {
          const res = await api(`/api/admin/media/${encodeURIComponent(item.id)}/artwork?image_type=${kind}&unlock=1`, { method: 'DELETE' });
          syncLockedFromServer(res?.locked_fields);
          toast('已清除并解锁');
          await loadArtCandidates(true);
          triggerRefresh();
        } catch (e) { toast(e.message, false); }
      };
    };
    wireArt('primary');
    wireArt('backdrop');

    $('#em-cancel', body).onclick = closeModal;
    $('#edit-meta-form', body).onsubmit = async (e) => {
      e.preventDefault();
      const splitComma = (s) => String(s || '').split(/[,，]/).map((x) => x.trim()).filter(Boolean);
      const thumbByTypeAndName = new Map();
      const thumbByName = new Map();
      (item.people || []).forEach((p) => {
        if (!p || !p.name || !p.thumb) return;
        const nameKey = String(p.name).trim().toLowerCase();
        thumbByTypeAndName.set(`${p.person_type || 'Actor'}|${nameKey}`, p.thumb);
        if (!thumbByName.has(nameKey)) thumbByName.set(nameKey, p.thumb);
      });
      const findThumb = (type, name) => {
        const nameKey = String(name).trim().toLowerCase();
        return thumbByTypeAndName.get(`${type}|${nameKey}`) || thumbByName.get(nameKey) || null;
      };
      const nextPeople = [];
      splitComma($('#em-directors', body).value).forEach((name) => nextPeople.push({ name, role: null, person_type: 'Director', thumb: findThumb('Director', name) }));
      splitComma($('#em-writers', body).value).forEach((name) => nextPeople.push({ name, role: null, person_type: 'Writer', thumb: findThumb('Writer', name) }));
      $('#em-actors', body).value.split(/\r?\n/).forEach((line) => {
        const t = line.trim();
        if (!t) return;
        const [name, role] = t.split('|').map((x) => x.trim());
        if (name) nextPeople.push({ name, role: role || null, person_type: 'Actor', thumb: findThumb('Actor', name) });
      });
      const collectionIds = Array.from(body.querySelectorAll('[data-em-col]:checked')).map((c) => c.dataset.emCol);
      const nextPrefs = {
        ...prefs,
        preferred_audio_language: $('#em-pref-audio', body).value.trim(),
        preferred_subtitle_language: $('#em-pref-sub', body).value.trim(),
      };
      if ($('#em-pref-sort', body)) nextPrefs.episode_sorting = $('#em-pref-sort', body).value;
      if ($('#em-pref-season', body)) nextPrefs.season_display = $('#em-pref-season', body).value;
      const langOv = $('#em-pref-lang', body)?.value.trim() || '';
      if (langOv) { nextPrefs.languageOverride = langOv; } else { delete nextPrefs.languageOverride; delete nextPrefs.language_override; }
      const origOv = $('#em-pref-orig-title', body)?.value || '';
      if (origOv === 'true') nextPrefs.useOriginalTitle = true;
      else if (origOv === 'false') nextPrefs.useOriginalTitle = false;
      else { delete nextPrefs.useOriginalTitle; delete nextPrefs.use_original_title; }
      if ($('#em-pref-show-ordering', body)) {
        const soOv = $('#em-pref-show-ordering', body).value;
        if (soOv) nextPrefs.showOrdering = soOv;
        else { delete nextPrefs.showOrdering; delete nextPrefs.show_ordering; }
      }
      if ($('#em-pref-tmdb-group', body)) {
        const gid = $('#em-pref-tmdb-group', body).value.trim();
        if (gid) nextPrefs.tmdbEpisodeGroupId = gid;
        else { delete nextPrefs.tmdbEpisodeGroupId; delete nextPrefs.tmdb_episode_group_id; }
      }

      const nextTitle = $('#em-title', body).value.trim();
      if (nextTitle && nextTitle !== String(item.title || '').trim()) {
        lockedSet.add('title');
      }
      try {
        await api(`/api/admin/media/${encodeURIComponent(item.id)}`, {
          method: 'PUT',
          body: JSON.stringify({
            title: nextTitle,
            sort_title: $('#em-sort', body).value.trim(),
            original_title: $('#em-orig', body).value.trim(),
            year: $('#em-year', body).value ? Number($('#em-year', body).value) : null,
            premiere_date: $('#em-prem', body).value.trim(),
            content_rating: $('#em-cr', body).value.trim(),
            rating: $('#em-rating', body).value ? Number($('#em-rating', body).value) : null,
            tagline: $('#em-tagline', body).value.trim(),
            studios: splitComma($('#em-studios', body).value),
            overview: $('#em-overview', body).value.trim(),
            genres: splitComma($('#em-genres', body).value),
            labels: splitComma($('#em-labels', body).value),
            people: nextPeople,
            collection_ids: collectionIds,
            locked_fields: Array.from(lockedSet),
            item_prefs: nextPrefs,
            metadata_locked: $('#em-lock-all', body).checked,
          }),
        });
        toast('元数据已保存');
        closeModal();
        triggerRefresh();
      } catch (err) { toast(err.message, false); }
    };
  }

  // ---------- Subtitle Manager Modal ----------

  async function openSubtitleManagerModal(itemId, initialFileId = null) {
    const d = await fetchDetail(itemId);
    const files = d.files || [];
    if (!files.length) return toast('此条目暂无关联视频文件', false);
    const isAdmin = Boolean(state.user?.is_admin);
    let currentFile = files.find((f) => f.id === initialFileId) || files[0];

    const renderBody = (body) => {
      const embedded = (currentFile.streams || []).filter((s) => s.stream_type === 'Subtitle');
      const external = currentFile.subtitles || [];
      body.innerHTML = `
        ${files.length > 1 ? `
          <label style="margin-bottom:12px">选择视频版本
            <select id="sm-file-sel">${files.map((f) => `<option value="${escapeHtml(f.id)}" ${f.id === currentFile.id ? 'selected' : ''}>${escapeHtml(f.version_label || f.container.toUpperCase())} (${formatBytes(f.size)})</option>`).join('')}</select>
          </label>` : ''}
        ${isAdmin ? `
          <div class="sub-upload-zone" id="sm-dropzone">
            <div class="inline-controls" style="justify-content:center;flex-wrap:wrap">
              <select id="sm-lang" style="width:auto">${dict.optionsHtml('media_languages', 'zh', { emptyLabel: '自动识别' })}</select>
              <input type="text" id="sm-title" placeholder="字幕标题（可选）" style="width:160px">
              <label class="checkbox-row"><input type="checkbox" id="sm-forced"> 强制 (Forced)</label>
              <label class="checkbox-row"><input type="checkbox" id="sm-default" checked> 设为默认</label>
            </div>
            <div class="inline-controls" style="justify-content:center;margin-top:10px">
              <button type="button" class="btn primary small" id="sm-online-search-btn">${icon('search', 'sm')} 在线搜索字幕…</button>
              <label class="btn small">${icon('upload', 'sm')} 选择并上传字幕<input type="file" id="sm-file-input" accept=".srt,.ass,.ssa,.vtt,.sub" hidden></label>
              <button type="button" class="btn small" id="sm-rescan-btn">${icon('refresh', 'sm')} 重扫同目录字幕</button>
            </div>
            <div class="muted small" style="margin-top:6px">支持拖放 .srt / .ass / .ssa / .vtt / .sub，Web 播放器原生兼容 SRT/VTT/ASS</div>
          </div>` : ''}

        <h4 style="margin:14px 0 8px">外挂字幕 (${external.length})</h4>
        ${external.length ? `
          <table class="data-table">
            <thead><tr><th>#</th><th>格式</th><th>语言</th><th>标题</th><th>大小</th><th>操作</th></tr></thead>
            <tbody>${external.map((s) => `
              <tr>
                <td>${s.sub_index}</td>
                <td><span class="badge accent">${escapeHtml(String(s.format || '').toUpperCase())}</span>${s.is_default ? ' <span class="badge ok">默认</span>' : ''}${s.is_forced ? ' <span class="badge">强制</span>' : ''}</td>
                <td>${escapeHtml(s.language ? dict.formatLanguage(s.language).detail : '-')}</td>
                <td class="small">${escapeHtml(s.title || s.path.split('/').pop())}</td>
                <td class="small muted">${formatBytes(s.size)}</td>
                <td>
                  <div class="inline-controls">
                    <button type="button" class="btn small" data-sub-use="${s.sub_index}" title="设为当前播放选中">选中</button>
                    <button type="button" class="btn small" data-sub-dl="${s.sub_index}" data-sub-name="${escapeHtml(s.path.split('/').pop() || 'subtitle.srt')}" title="下载字幕">${icon('download', 'sm')}</button>
                    ${isAdmin ? `
                      <button type="button" class="btn small" data-sub-edit="${s.sub_index}">${icon('edit', 'sm')}</button>
                      <button type="button" class="btn danger small" data-sub-del="${s.sub_index}">${icon('trash', 'sm')}</button>
                    ` : ''}
                  </div>
                </td>
              </tr>`).join('')}</tbody>
          </table>` : '<div class="muted small">暂无外挂字幕</div>'}

        <h4 style="margin:16px 0 8px">内封字幕轨道 (${embedded.length})</h4>
        ${embedded.length ? `
          <table class="data-table">
            <thead><tr><th>#</th><th>编码</th><th>语言</th><th>标题</th><th>操作</th></tr></thead>
            <tbody>${embedded.map((s) => `
              <tr>
                <td>${s.stream_index}</td>
                <td><span class="badge">${escapeHtml(String(s.codec || '').toUpperCase())}</span>${s.is_default ? ' <span class="badge ok">默认</span>' : ''}${s.is_forced ? ' <span class="badge">强制</span>' : ''}</td>
                <td>${escapeHtml(s.language ? dict.formatLanguage(s.language).detail : '-')}</td>
                <td class="small">${escapeHtml(s.title || '-')}</td>
                <td><button type="button" class="btn small" data-int-use="${s.stream_index}">设为默认轨</button></td>
              </tr>`).join('')}</tbody>
          </table>` : '<div class="muted small">暂无内封字幕轨道</div>'}
      `;

      const sel = $('#sm-file-sel', body);
      if (sel) {
        sel.onchange = () => {
          currentFile = files.find((f) => f.id === sel.value) || currentFile;
          renderBody(body);
        };
      }
      body.querySelectorAll('[data-sub-dl]').forEach((btn) => {
        btn.onclick = () => {
          const idx = btn.dataset.subDl;
          const fname = btn.dataset.subName || 'subtitle.srt';
          window.QI.downloadFile(`/api/admin/media/${encodeURIComponent(itemId)}/files/${encodeURIComponent(currentFile.id)}/subtitles/${encodeURIComponent(idx)}/download`, fname).catch((e) => toast(e.message, false));
        };
      });

      const doUpload = async (file) => {
        if (!file) return;
        const q = new URLSearchParams({
          filename: file.name,
          language: $('#sm-lang', body).value,
          title: $('#sm-title', body).value.trim(),
          forced: $('#sm-forced', body).checked ? '1' : '0',
          default: $('#sm-default', body).checked ? '1' : '0',
        });
        try {
          const resp = await fetch(`/api/admin/media/${encodeURIComponent(itemId)}/files/${encodeURIComponent(currentFile.id)}/subtitles/upload?${q}`, {
            method: 'POST',
            headers: state.token ? { 'X-Emby-Token': state.token } : {},
            body: file,
          });
          if (resp.status === 401) { window.QnapApp?.logout?.(); throw new Error('登录已过期'); }
          if (!resp.ok) throw new Error((await resp.json().catch(() => ({}))).error || '上传失败');
          toast('字幕上传成功');
          const nd = await fetchDetail(itemId);
          currentFile = (nd.files || []).find((f) => f.id === currentFile.id) || nd.files?.[0];
          renderBody(body);
          triggerRefresh();
        } catch (e) { toast(e.message, false); }
      };

      const inp = $('#sm-file-input', body);
      if (inp) inp.onchange = () => doUpload(inp.files?.[0]);

      const dz = $('#sm-dropzone', body);
      if (dz) {
        dz.ondragover = (e) => { e.preventDefault(); dz.classList.add('dragover'); };
        dz.ondragleave = () => dz.classList.remove('dragover');
        dz.ondrop = (e) => {
          e.preventDefault();
          dz.classList.remove('dragover');
          doUpload(e.dataTransfer?.files?.[0]);
        };
      }

      const osBtn = $('#sm-online-search-btn', body);
      if (osBtn) osBtn.onclick = () => openSubtitleSearchModal(itemId, currentFile.id);

      const rescan = $('#sm-rescan-btn', body);
      if (rescan) {
        rescan.onclick = async () => {
          try {
            const r = await api(`/api/admin/media/${encodeURIComponent(itemId)}/files/${encodeURIComponent(currentFile.id)}/subtitles/rescan`, { method: 'POST' });
            toast(`已重扫字幕：发现 ${r.count} 个外挂字幕`);
            currentFile.subtitles = r.subtitles || [];
            renderBody(body);
            triggerRefresh();
          } catch (e) { toast(e.message, false); }
        };
      }

      body.querySelectorAll('[data-sub-use]').forEach((b) => {
        b.onclick = async () => {
          await api(`/api/admin/media/${encodeURIComponent(itemId)}/files/${encodeURIComponent(currentFile.id)}/streams`, {
            method: 'PUT', body: JSON.stringify({ subtitle_stream_key: `ext:${b.dataset.subUse}` }),
          });
          toast('已设为默认播放字幕');
          triggerRefresh();
        };
      });
      body.querySelectorAll('[data-int-use]').forEach((b) => {
        b.onclick = async () => {
          await api(`/api/admin/media/${encodeURIComponent(itemId)}/files/${encodeURIComponent(currentFile.id)}/streams`, {
            method: 'PUT', body: JSON.stringify({ subtitle_stream_key: `int:${b.dataset.intUse}` }),
          });
          toast('已记录默认内封字幕偏好');
          triggerRefresh();
        };
      });
      body.querySelectorAll('[data-sub-edit]').forEach((b) => {
        b.onclick = () => {
          const idx = Number(b.dataset.subEdit);
          const s = (currentFile.subtitles || []).find((x) => x.sub_index === idx);
          if (!s) return;
          const oldEditor = $('#sm-inline-edit', body);
          if (oldEditor) oldEditor.remove();
          const tr = b.closest('tr');
          if (!tr) return;
          const editRow = document.createElement('tr');
          editRow.id = 'sm-inline-edit';
          editRow.innerHTML = `
            <td colspan="6" style="background:var(--bg-soft, rgba(255,255,255,0.03));padding:10px">
              <div class="inline-controls" style="flex-wrap:wrap;justify-content:space-between">
                <div class="inline-controls" style="flex-wrap:wrap;flex:1">
                  <select id="sm-edit-lang" style="width:auto">${dict.optionsHtml('media_languages', s.language || '', { emptyLabel: '未指定语言' })}</select>
                  <input type="text" id="sm-edit-title" value="${escapeHtml(s.title || '')}" placeholder="字幕显示标题" style="flex:1;min-width:160px">
                </div>
                <div class="inline-controls">
                  <button type="button" class="btn primary small" id="sm-edit-save">保存</button>
                  <button type="button" class="btn small" id="sm-edit-cancel">取消</button>
                </div>
              </div>
            </td>`;
          tr.insertAdjacentElement('afterend', editRow);
          $('#sm-edit-cancel', editRow).onclick = () => editRow.remove();
          $('#sm-edit-save', editRow).onclick = async () => {
            const lang = $('#sm-edit-lang', editRow).value;
            const title = $('#sm-edit-title', editRow).value.trim();
            try {
              await api(`/api/admin/media/${encodeURIComponent(itemId)}/files/${encodeURIComponent(currentFile.id)}/subtitles/${idx}`, {
                method: 'PUT', body: JSON.stringify({ language: lang, title }),
              });
              toast('字幕信息已更新');
              const nd = await fetchDetail(itemId);
              currentFile = (nd.files || []).find((f) => f.id === currentFile.id) || nd.files?.[0];
              renderBody(body);
            } catch (e) { toast(e.message, false); }
          };
        };
      });
      body.querySelectorAll('[data-sub-del]').forEach((b) => {
        b.onclick = async () => {
          const idx = Number(b.dataset.subDel);
          const delDisk = confirm('同时删除磁盘上的字幕文件吗？\n（确定 = 删记录并删文件；取消 = 仅中止，不会删除）');
          if (!delDisk) return;
          try {
            await api(`/api/admin/media/${encodeURIComponent(itemId)}/files/${encodeURIComponent(currentFile.id)}/subtitles/${idx}?delete_file=true`, { method: 'DELETE' });
            toast('已删除外挂字幕');
            const nd = await fetchDetail(itemId);
            currentFile = (nd.files || []).find((f) => f.id === currentFile.id) || nd.files?.[0];
            renderBody(body);
            triggerRefresh();
          } catch (e) { toast(e.message, false); }
        };
      });
    };

    const body = openModal(`字幕管理 · ${d.item.title}`, '', { size: 'large-modal' });
    renderBody(body);
  }

  // ---------- Media Info (Get Info) + View XML ----------

  async function openMediaInfoModal(itemId) {
    const d = await fetchDetail(itemId);
    const files = d.files || [];
    const isAdmin = Boolean(state.user?.is_admin);
    const blocks = files.length ? files.map((f, idx) => `
      <div class="card" style="background:var(--bg);margin-bottom:12px">
        <div class="row-card-head" style="margin-bottom:8px">
          <div style="min-width:0;flex:1">
            <strong>版本 ${idx + 1}${f.version_label ? ` · ${escapeHtml(f.version_label)}` : ''}</strong>
            ${f.file_exists === false ? '<span class="badge danger">磁盘文件缺失</span>' : ''}
            <div class="small" style="word-break:break-all;margin-top:4px"><code>${escapeHtml(f.path)}</code></div>
          </div>
          <div class="inline-controls">
            <button type="button" class="btn small" data-info-dl="${escapeHtml(f.id)}" data-info-name="${escapeHtml(f.path.split('/').pop() || 'media-file')}">${icon('download', 'sm')} 下载</button>
            ${isAdmin ? `<button type="button" class="btn danger small" data-del-ver="${escapeHtml(f.id)}">${icon('trash', 'sm')} 移除版本</button>` : ''}
          </div>
        </div>
        <div class="kv-grid small">
          <div><span class="muted">大小</span><span>${formatBytes(f.size)}</span></div>
          <div><span class="muted">容器</span><span>${escapeHtml(String(f.container || '-').toUpperCase())}</span></div>
          <div><span class="muted">总码率</span><span>${f.bitrate ? `${Math.round(f.bitrate / 1000)} kbps` : '-'}</span></div>
          <div><span class="muted">分辨率</span><span>${f.width && f.height ? `${f.width}×${f.height}` : '-'}</span></div>
          <div><span class="muted">时长</span><span>${f.duration_ms ? formatDuration(f.duration_ms / 1000) : '-'}</span></div>
          <div><span class="muted">探测状态</span><span>${escapeHtml(dict.label('probe_statuses', f.probe_status, f.probe_status))}</span></div>
        </div>
        <table class="data-table" style="margin-top:10px">
          <thead><tr><th>#</th><th>类型</th><th>编码</th><th>语言</th><th>详细参数</th></tr></thead>
          <tbody>
            ${(f.streams || []).map((s) => `
              <tr>
                <td>${s.stream_index}</td>
                <td>${escapeHtml(dict.label('stream_types', s.stream_type, s.stream_type))}</td>
                <td>${escapeHtml(s.codec_long_name || s.codec || '-')}</td>
                <td>${escapeHtml(s.language ? dict.formatLanguage(s.language).detail : '-')}</td>
                <td class="muted small">${escapeHtml([
                  s.profile,
                  s.width && s.height ? `${s.width}×${s.height}` : null,
                  s.bit_depth ? `${s.bit_depth}bit` : null,
                  s.video_range,
                  s.color_primaries,
                  s.channel_layout || (s.channels ? `${s.channels}ch` : null),
                  s.is_default ? '默认' : null,
                  s.is_forced ? '强制' : null,
                  s.title,
                ].filter(Boolean).join(' · '))}</td>
              </tr>`).join('')}
            ${(f.subtitles || []).map((s) => `
              <tr>
                <td>ext:${s.sub_index}</td>
                <td>外挂字幕</td>
                <td>${escapeHtml(String(s.format || '').toUpperCase())}</td>
                <td>${escapeHtml(s.language ? dict.formatLanguage(s.language).detail : '-')}</td>
                <td class="muted small">${escapeHtml([formatBytes(s.size), s.is_default ? '默认' : null, s.is_forced ? '强制' : null, s.title].filter(Boolean).join(' · '))}</td>
              </tr>`).join('')}
          </tbody>
        </table>
      </div>`).join('') : '<div class="muted">此条目为容器节点（剧集/季），无直接视频文件。</div>';

    const body = openModal(`媒体信息 (Get Info) · ${d.item.title}`, `
      ${blocks}
      <div class="actions" style="justify-content:space-between;margin-top:12px">
        <button type="button" class="btn small" id="mi-view-xml">${icon('code', 'sm')} 查看 XML</button>
        <button type="button" class="btn" id="mi-close">关闭</button>
      </div>`, { size: 'large-modal' });
    $('#mi-close', body).onclick = closeModal;
    $('#mi-view-xml', body).onclick = () => openXmlModal(itemId, d.item.title);
    body.querySelectorAll('[data-info-dl]').forEach((b) => {
      b.onclick = () => {
        const fid = b.dataset.infoDl;
        const fname = b.dataset.infoName || 'media-file';
        window.QI.streamDownload(
          `/api/admin/media/${encodeURIComponent(itemId)}/files/${encodeURIComponent(fid)}/download`,
          { kind: 'media_file', item_id: itemId, file_id: fid },
          fname
        ).catch((e) => toast(e.message, false));
      };
    });
    body.querySelectorAll('[data-del-ver]').forEach((b) => {
      b.onclick = async () => {
        if (!confirm('确认从媒体库移除此版本文件记录？（仅移除数据库记录，不删除磁盘文件）')) return;
        try {
          const r = await api(`/api/admin/media/${encodeURIComponent(itemId)}/files/${encodeURIComponent(b.dataset.delVer)}?delete_file=false`, { method: 'DELETE' });
          toast(r.item_deleted ? '已移除最后一个版本，条目已清空' : '已移除该版本');
          closeModal();
          if (r.item_deleted) window.QnapApp.navigate('#!/home');
          else triggerRefresh();
        } catch (e) { toast(e.message, false); }
      };
    });
  }

  async function openXmlModal(itemId, title = '') {
    try {
      const resp = await fetch(`/api/admin/media/${encodeURIComponent(itemId)}/xml`, {
        headers: state.token ? { 'X-Emby-Token': state.token } : {},
      });
      if (resp.status === 401) { window.QnapApp?.logout?.(); throw new Error('登录已过期'); }
      if (!resp.ok) throw new Error('获取 XML 失败');
      const xmlText = await resp.text();
      const body = openModal(`查看 XML · ${title}`, `
        <pre class="xml-viewer">${escapeHtml(xmlText)}</pre>
        <div class="actions" style="justify-content:space-between;margin-top:12px">
          <div class="inline-controls">
            <button type="button" class="btn small" id="xml-copy">${icon('copy', 'sm')} 复制 XML</button>
            <a class="btn small" href="/library/metadata/${encodeURIComponent(itemId)}?X-Plex-Token=${encodeURIComponent(state.token)}" target="_blank" rel="noopener noreferrer">新标签打开原生端点</a>
          </div>
          <button type="button" class="btn" id="xml-close">关闭</button>
        </div>`, { size: 'large-modal' });
      $('#xml-close', body).onclick = closeModal;
      $('#xml-copy', body).onclick = async () => {
        try { await navigator.clipboard.writeText(xmlText); toast('已复制 XML'); }
        catch { toast('复制失败，请手动选中复制', false); }
      };
    } catch (e) { toast(e.message, false); }
  }

  async function openHistoryModal(itemId, title = '') {
    const rows = await api(`/api/admin/media/${encodeURIComponent(itemId)}/history`);
    const body = openModal(`观看记录 · ${title}`, rows.length ? `
      <table class="data-table">
        <thead><tr><th>时间</th><th>用户</th><th>条目</th><th>客户端 / 协议</th><th>观看时长</th><th>流量</th></tr></thead>
        <tbody>${rows.map((r) => `
          <tr>
            <td class="small muted">${escapeHtml(formatTime(r.started_at))}</td>
            <td>${escapeHtml(r.username || r.user_id)}</td>
            <td class="small">${escapeHtml(r.item_title || '-')}</td>
            <td class="small">${escapeHtml(r.client_name || r.device_name || '-')} <span class="badge">${escapeHtml(r.protocol)}</span></td>
            <td class="small">${r.duration_watched_sec ? formatDuration(r.duration_watched_sec) : '-'}</td>
            <td class="small">${formatBytes(r.bytes_sent)}</td>
          </tr>`).join('')}</tbody>
      </table>` : '<div class="muted">暂无观看记录</div>', { size: 'large-modal' });
    body.insertAdjacentHTML('beforeend', '<div class="actions end" style="margin-top:12px"><button class="btn" id="his-close">关闭</button></div>');
    $('#his-close', body).onclick = closeModal;
  }

  async function openDeleteModal(itemId) {
    const d = await fetchDetail(itemId);
    const settings = await api('/api/admin/settings').catch(() => ({ allow_media_deletion: false }));
    const paths = (d.files || []).map((f) => f.path);
    const body = openModal(`删除条目 · ${d.item.title}`, `
      <p>确定要删除 <strong>${escapeHtml(d.item.title)}</strong> 吗？</p>
      ${paths.length ? `<div class="card" style="background:var(--bg);margin:10px 0"><div class="small muted">关联文件 (${paths.length})：</div>${paths.map((p) => `<div class="small" style="word-break:break-all"><code>${escapeHtml(p)}</code></div>`).join('')}</div>` : ''}
      ${settings.allow_media_deletion ? `
        <label class="checkbox-row" style="margin:10px 0;color:var(--danger)">
          <input type="checkbox" id="del-disk-chk"> 同时永久删除上述磁盘文件（不可恢复）
        </label>` : '<div class="muted small" style="margin:10px 0">提示：全局设置未开启「允许从磁盘删除媒体文件」，本次仅移除数据库索引记录。</div>'}
      <div class="actions end" style="margin-top:14px">
        <button type="button" class="btn" id="del-cancel">取消</button>
        <button type="button" class="btn danger" id="del-confirm">确认删除</button>
      </div>`, { size: 'small-modal' });
    $('#del-cancel', body).onclick = closeModal;
    $('#del-confirm', body).onclick = async () => {
      const delDisk = Boolean($('#del-disk-chk', body)?.checked);
      try {
        const r = await api(`/api/admin/media/${encodeURIComponent(itemId)}?delete_files=${delDisk}`, { method: 'DELETE' });
        toast(delDisk ? `已删除条目与 ${r.files_removed || 0} 个磁盘文件` : '已从媒体库移除条目');
        closeModal();
        if (window.location.hash.startsWith('#!/item/')) window.QnapApp.navigate('#!/home');
        else triggerRefresh();
      } catch (e) { toast(e.message, false); }
    };
  }

  // ---------- Online Subtitle Search Modal (Plex Style) ----------

  async function openSubtitleSearchModal(itemId, initialFileId = null) {
    const d = await fetchDetail(itemId);
    const files = d.files || [];
    if (!files.length) return toast('此条目暂无关联视频文件', false);
    const isAdmin = Boolean(state.user?.is_admin);
    let currentFile = files.find((f) => f.id === initialFileId) || files[0];
    const item = d.item;
    const defaultQuery = [
      item.original_title || item.title,
      item.item_type === 'Episode' && item.season_number && item.episode_number
        ? `S${String(item.season_number).padStart(2, '0')}E${String(item.episode_number).padStart(2, '0')}`
        : (item.year || ''),
    ].filter(Boolean).join(' ');

    const body = openModal(`搜索字幕 · ${item.title}`, `
      ${files.length > 1 ? `
        <label style="margin-bottom:10px">目标视频版本
          <select id="ss-file-sel">${files.map((f) => `<option value="${escapeHtml(f.id)}" ${f.id === currentFile.id ? 'selected' : ''}>${escapeHtml(f.version_label || f.container.toUpperCase())} (${formatBytes(f.size)})</option>`).join('')}</select>
        </label>` : ''}
      <form id="ss-form" class="sub-search-bar">
        <input type="text" id="ss-query" value="${escapeHtml(defaultQuery)}" placeholder="输入片名 / 英文名 / S01E01…" required>
        <select id="ss-lang">${dict.optionsHtml('subtitle_search_languages', 'zh-CN', { includeMissing: false })}</select>
        <button type="submit" class="btn primary small">${icon('search', 'sm')} 搜索</button>
      </form>
      <div class="sub-search-opts small muted">
        <label class="checkbox-row"><input type="checkbox" id="ss-forced"> 仅强制字幕 (Forced)</label>
        <label class="checkbox-row"><input type="checkbox" id="ss-hi"> 仅听障字幕 (SDH/HI)</label>
        <span class="sub-search-hint small">默认启用迅雷 / 射手精确 Hash 与 SubtitleCat 免 Key 搜索</span>
      </div>
      <div id="ss-providers" class="sub-provider-pills"></div>
      <div id="ss-results" class="sub-results"><div class="muted small">准备搜索…</div></div>
      <div class="actions" style="justify-content:space-between;margin-top:12px">
        <div class="inline-controls">
          <button type="button" class="btn small" id="ss-upload-btn">${icon('upload', 'sm')} 上传本地字幕…</button>
          ${isAdmin ? `<button type="button" class="btn ghost small" id="ss-cfg-btn">配置 API Key</button>` : ''}
        </div>
        <button type="button" class="btn" id="ss-close">关闭</button>
      </div>`, { size: 'large-modal' });

    const runSearch = async () => {
      const provEl = $('#ss-providers', body);
      const resEl = $('#ss-results', body);
      provEl.innerHTML = '';
      resEl.innerHTML = '<div class="muted small" style="padding:18px;text-align:center">正在并发检索迅雷 / 射手 / SubtitleCat 等多源字幕…</div>';
      const q = new URLSearchParams({
        q: $('#ss-query', body).value.trim(),
        language: $('#ss-lang', body).value,
      });
      if ($('#ss-forced', body).checked) q.set('forced', '1');
      if ($('#ss-hi', body).checked) q.set('hearing_impaired', '1');
      try {
        const resp = await api(`/api/admin/media/${encodeURIComponent(itemId)}/files/${encodeURIComponent(currentFile.id)}/subtitles/search?${q}`);
        provEl.innerHTML = (resp.providers_status || []).map((p) => {
          const cls = p.status === 'ok' ? (p.count > 0 ? 'ok' : '') : (p.status === 'error' ? 'err' : 'skip');
          const txt = p.status === 'ok' ? `${p.count} 条` : (p.status === 'skipped' ? (p.message || '未启用') : (p.message || '失败'));
          return `<span class="prov-pill ${cls}" title="${escapeHtml(p.message || '')}">${escapeHtml(p.label)}: ${escapeHtml(txt)}</span>`;
        }).join('');

        const list = resp.results || [];
        if (!list.length) {
          resEl.innerHTML = '<div class="muted small" style="padding:20px;text-align:center">暂未搜到匹配字幕，可尝试切换英文原名、去掉年份，或点击左下角上传本地字幕。</div>';
          return;
        }
        resEl.innerHTML = list.map((r) => `
          <div class="sub-result-row">
            <div class="sub-result-meta">
              <div class="sub-result-title" title="${escapeHtml(r.title)}">${escapeHtml(r.title)}</div>
              <div class="sub-result-badges">
                <span class="badge accent">${escapeHtml(String(r.format || 'SRT').toUpperCase())}</span>
                <span class="badge">${escapeHtml(r.language_label || r.language)}</span>
                <span class="badge">${escapeHtml(r.provider_label || r.provider)}</span>
                ${r.perfect_match ? '<span class="badge ok">Hash 精确匹配</span>' : ''}
                ${r.forced ? '<span class="badge">强制</span>' : ''}
                ${r.hearing_impaired ? '<span class="badge">SDH</span>' : ''}
                ${r.downloads ? `<span class="muted small">${r.downloads} 次下载</span>` : ''}
                <span class="muted small">匹配度 ${Math.round(r.score)}</span>
              </div>
            </div>
            ${isAdmin ? `<button type="button" class="btn primary small" data-dl-cid="${escapeHtml(r.candidate_id)}">${icon('download', 'sm')} 下载并应用</button>` : '<span class="muted small">仅管理员可下载</span>'}
          </div>`).join('');

        resEl.querySelectorAll('[data-dl-cid]').forEach((btn) => {
          btn.onclick = async () => {
            const orig = btn.innerHTML;
            btn.disabled = true;
            btn.textContent = '下载中…';
            try {
              await api(`/api/admin/media/${encodeURIComponent(itemId)}/files/${encodeURIComponent(currentFile.id)}/subtitles/download-online`, {
                method: 'POST',
                body: JSON.stringify({ candidate_id: btn.dataset.dlCid, set_default: true }),
              });
              toast('字幕已下载保存并设为默认选中');
              closeModal();
              triggerRefresh();
            } catch (e) {
              btn.disabled = false;
              btn.innerHTML = orig;
              toast(e.message, false);
            }
          };
        });
      } catch (e) {
        resEl.innerHTML = `<div class="error-text small" style="padding:14px">${escapeHtml(e.message)}</div>`;
      }
    };

    const fsel = $('#ss-file-sel', body);
    if (fsel) fsel.onchange = () => { currentFile = files.find((f) => f.id === fsel.value) || currentFile; runSearch(); };
    $('#ss-form', body).onsubmit = (e) => { e.preventDefault(); runSearch(); };
    $('#ss-upload-btn', body).onclick = () => openSubtitleManagerModal(itemId, currentFile.id);
    if ($('#ss-cfg-btn', body)) {
      $('#ss-cfg-btn', body).onclick = () => { closeModal(); window.QnapApp.navigate('#!/settings/server/agents'); };
    }
    $('#ss-close', body).onclick = closeModal;

    await runSearch();
  }

  // ---------- Batch Chinese Subtitle Download Modal ----------

  function fmtEpCode(sn, en) {
    if (sn != null && en != null) {
      return `S${String(sn).padStart(2, '0')}E${String(en).padStart(2, '0')}`;
    }
    if (en != null) return `E${String(en).padStart(2, '0')}`;
    return '';
  }

  function subStatusMeta(st) {
    switch (st) {
      case 'downloaded': return { text: '已下载', cls: 'ok' };
      case 'skipped': return { text: '已跳过', cls: 'info' };
      case 'not_found': return { text: '未命中', cls: 'warn' };
      case 'cancelled': return { text: '已取消', cls: '' };
      case 'failed': return { text: '失败', cls: 'err' };
      default: return { text: st || '处理中', cls: '' };
    }
  }

  async function openBatchSubtitleModal(itemId) {
    const body = openModal('批量下载中文字幕', '<div class="loading-box muted">正在分析字幕覆盖情况…</div>', { size: 'large-modal' });
    const myModalSeq = window.QI.getModalSeq?.();
    let pollTimer = null;
    let currentJobId = null;
    const stopPoll = () => {
      if (pollTimer) {
        clearInterval(pollTimer);
        pollTimer = null;
      }
    };

    let summary;
    try {
      summary = await api(`/api/admin/media/${encodeURIComponent(itemId)}/subtitles/summary`);
    } catch (e) {
      if (myModalSeq !== undefined && window.QI.getModalSeq?.() !== myModalSeq) return;
      body.innerHTML = `<div class="error-text">${escapeHtml(e.message)}</div><div class="actions"><button type="button" class="btn" id="bs-close">关闭</button></div>`;
      $('#bs-close', body).onclick = closeModal;
      return;
    }
    if (myModalSeq !== undefined && window.QI.getModalSeq?.() !== myModalSeq) return;

    const isSeriesLike = summary.item_type === 'Series' || summary.item_type === 'Season';
    const prov = summary.providers || {};
    const titleEl = $('#generic-modal-title');
    if (titleEl) titleEl.textContent = `${isSeriesLike ? '批量下载中文字幕' : '一键下载中文字幕'} · ${summary.title}`;

    body.innerHTML = `
      <div class="sub-batch-summary">
        <div class="sub-stat-card"><span class="muted small">总文件</span><strong>${summary.total}</strong></div>
        <div class="sub-stat-card"><span class="muted small">已有内封中字</span><strong>${summary.has_embedded_zh}</strong></div>
        <div class="sub-stat-card"><span class="muted small">已有外挂中字</span><strong>${summary.has_external_zh}</strong></div>
        <div class="sub-stat-card accent"><span class="muted small">待补中文字幕</span><strong>${summary.missing_zh}</strong></div>
      </div>
      <div class="sub-provider-pills" style="margin:10px 0">
        <span class="prov-pill ok">迅雷 CID: 已启用</span>
        <span class="prov-pill ok">射手 Hash: 已启用</span>
        <span class="prov-pill ok">SubtitleCat: 已启用</span>
        <span class="prov-pill ${prov.assrt_configured ? 'ok' : 'skip'}">伪射手 Assrt: ${prov.assrt_configured ? '已配置' : '未配置 Token'}</span>
        <span class="prov-pill ${prov.opensubtitles_configured ? 'ok' : 'skip'}">OpenSubtitles: ${prov.opensubtitles_configured ? '已配置' : '未配置 Key'}</span>
      </div>
      ${(!prov.assrt_configured && isSeriesLike) ? `
        <div class="sub-tip-banner small">
          提示：剧集与动漫未配置伪射手 (Assrt) Token 时，仅靠免 Key 源命中率有限。可在
          <button type="button" class="link-btn" id="bs-go-agents">设置 → 刮削代理</button>
          填写免费 Token，或点击下方「上传字幕包 (.zip)」一次关联全剧。
        </div>` : ''}
      <div id="bs-config-panel" class="sub-batch-form">
        <div class="sub-form-row">
          <label class="inline-label">目标语言
            <select id="bs-lang">
              <option value="zh-CN">简体中文</option>
              <option value="zh-TW">繁体中文</option>
            </select>
          </label>
        </div>
        <div class="sub-form-checks">
          <label class="checkbox-row"><input type="checkbox" id="bs-skip-zh" checked> 跳过已有中文字幕（内封/外挂）</label>
          <label class="checkbox-row"><input type="checkbox" id="bs-prefer-ass" ${summary.is_anime_hint ? 'checked' : ''}> 优先 ASS 特效/双语字幕</label>
          <label class="checkbox-row"><input type="checkbox" id="bs-set-default" checked> 设为默认字幕</label>
          ${isSeriesLike ? `<label class="checkbox-row"><input type="checkbox" id="bs-pack-search" checked> 优先匹配整季字幕包</label>` : ''}
        </div>
      </div>
      <div id="bs-progress-area" class="hidden" style="margin-top:14px">
        <div class="sub-progress-head">
          <strong id="bs-status-text">准备中…</strong>
          <span class="muted small" id="bs-progress-pct">0%</span>
        </div>
        <div class="activity-progress" style="height:8px;margin:8px 0"><div class="activity-progress-fill" id="bs-progress-fill" style="width:0%"></div></div>
        <div class="muted small" id="bs-progress-detail"></div>
        <div id="bs-notes" class="sub-notes small"></div>
        <div id="bs-items-wrap" class="sub-batch-list"></div>
      </div>
      <div class="actions" style="justify-content:space-between;margin-top:16px">
        <div class="inline-controls">
          <button type="button" class="btn small" id="bs-open-pack">${icon('upload', 'sm')} 上传字幕包 (.zip)…</button>
        </div>
        <div class="inline-controls">
          <button type="button" class="btn hidden" id="bs-cancel-btn">取消任务</button>
          <button type="button" class="btn primary" id="bs-start-btn">${icon('download', 'sm')} ${isSeriesLike ? '开始批量下载' : '开始下载'}</button>
          <button type="button" class="btn" id="bs-close-btn">关闭</button>
        </div>
      </div>`;

    const renderJob = (job) => {
      if (!job) return;
      currentJobId = job.job_id;
      $('#bs-config-panel', body)?.classList.add('hidden');
      $('#bs-progress-area', body)?.classList.remove('hidden');
      $('#bs-start-btn', body)?.classList.add('hidden');

      const pct = job.total > 0 ? Math.min(100, Math.round((job.processed / job.total) * 100)) : 0;
      const isRunning = job.status === 'running';
      $('#bs-cancel-btn', body)?.classList.toggle('hidden', !isRunning);
      const statusMap = {
        running: `正在下载中文字幕 (${job.processed}/${job.total})`,
        completed: `已完成 · 成功 ${job.downloaded}，跳过 ${job.skipped}，未命中 ${job.not_found}，失败 ${job.failed}`,
        cancelled: `已取消 · 成功 ${job.downloaded}，跳过 ${job.skipped}`,
        failed: '任务执行失败',
      };
      $('#bs-status-text', body).textContent = statusMap[job.status] || job.status;
      $('#bs-progress-pct', body).textContent = `${pct}%`;
      $('#bs-progress-fill', body).style.width = `${pct}%`;
      $('#bs-progress-detail', body).textContent = job.detail || '';

      const notesEl = $('#bs-notes', body);
      notesEl.innerHTML = (job.provider_notes || []).map((n) => `<div class="sub-note-item">• ${escapeHtml(n)}</div>`).join('');

      const listEl = $('#bs-items-wrap', body);
      const items = job.items || [];
      if (items.length) {
        listEl.innerHTML = `
          <table class="data-table compact">
            <thead><tr><th>条目</th><th>状态</th><th>来源 / 说明</th><th style="text-align:right">操作</th></tr></thead>
            <tbody>
              ${items.map((it) => {
                const sm = subStatusMeta(it.status);
                const code = fmtEpCode(it.season_number, it.episode_number);
                const provTxt = it.provider === 'assrt_pack' ? '伪射手季包' : (it.provider || '');
                const desc = [provTxt, it.format ? it.format.toUpperCase() : '', it.message || it.subtitle_title || ''].filter(Boolean).join(' · ');
                return `
                  <tr>
                    <td>${code ? `<span class="badge">${escapeHtml(code)}</span> ` : ''}${escapeHtml(it.title)}</td>
                    <td><span class="badge ${sm.cls}">${escapeHtml(sm.text)}</span></td>
                    <td class="small muted">${escapeHtml(desc || '-')}</td>
                    <td style="text-align:right">
                      ${(it.status === 'not_found' || it.status === 'failed')
                        ? `<button type="button" class="btn ghost small" data-manual-search="${escapeHtml(it.item_id)}" data-manual-file="${escapeHtml(it.file_id)}">手动搜索</button>`
                        : ''}
                    </td>
                  </tr>`;
              }).join('')}
            </tbody>
          </table>`;
        listEl.querySelectorAll('[data-manual-search]').forEach((btn) => {
          btn.onclick = () => {
            stopPoll();
            openSubtitleSearchModal(btn.dataset.manualSearch, btn.dataset.manualFile);
          };
        });
      }

      if (!isRunning) {
        stopPoll();
        if (job.downloaded > 0) triggerRefresh();
      }
    };

    const startPolling = (jobId) => {
      stopPoll();
      window.QI?.onModalClose?.(stopPoll);
      pollTimer = setInterval(async () => {
        const modal = $('#generic-modal');
        if (!document.body.contains(body) || !modal || modal.classList.contains('hidden')) {
          stopPoll();
          return;
        }
        try {
          const j = await api(`/api/admin/subtitles/jobs/${encodeURIComponent(jobId)}`);
          renderJob(j);
        } catch (_) {
          stopPoll();
        }
      }, 1200);
    };

    if ($('#bs-go-agents', body)) {
      $('#bs-go-agents', body).onclick = () => {
        stopPoll();
        closeModal();
        window.QnapApp.navigate('#!/settings/server/agents');
      };
    }
    $('#bs-open-pack', body).onclick = () => {
      stopPoll();
      openSubtitlePackModal(itemId);
    };
    $('#bs-close-btn', body).onclick = () => {
      stopPoll();
      closeModal();
    };
    $('#bs-cancel-btn', body).onclick = async () => {
      if (!currentJobId) return;
      try {
        const r = await api(`/api/admin/subtitles/jobs/${encodeURIComponent(currentJobId)}/cancel`, { method: 'POST' });
        if (r.job) renderJob(r.job);
      } catch (e) { toast(e.message, false); }
    };
    $('#bs-start-btn', body).onclick = async () => {
      const btn = $('#bs-start-btn', body);
      btn.disabled = true;
      try {
        const r = await api(`/api/admin/media/${encodeURIComponent(itemId)}/subtitles/batch-download`, {
          method: 'POST',
          body: JSON.stringify({
            language: $('#bs-lang', body).value,
            skip_existing_zh: $('#bs-skip-zh', body).checked,
            prefer_ass: $('#bs-prefer-ass', body).checked,
            set_default: $('#bs-set-default', body).checked,
            enable_pack_search: Boolean($('#bs-pack-search', body)?.checked ?? true),
            overwrite_existing: !$('#bs-skip-zh', body).checked,
            trigger_source: 'manual',
          }),
        });
        if (r.job) {
          renderJob(r.job);
          if (r.job.status === 'running') startPolling(r.job.job_id);
        }
      } catch (e) {
        btn.disabled = false;
        toast(e.message, false);
      }
    };

    if (summary.running_job && summary.running_job.status === 'running') {
      renderJob(summary.running_job);
      startPolling(summary.running_job.job_id);
    }
  }

  // ---------- Subtitle ZIP Pack Upload & Episode Matching Modal ----------

  async function openSubtitlePackModal(itemId) {
    const d = await fetchDetail(itemId);
    const item = d.item;
    const isSeriesLike = item.item_type === 'Series' || item.item_type === 'Season';
    const body = openModal(`上传字幕包 (.zip) · ${item.title}`, `
      <div class="sub-pack-upload">
        <div class="sub-pack-bar">
          <label class="inline-label">目标语言
            <select id="sp-lang">
              <option value="zh-CN">简体中文</option>
              <option value="zh-TW">繁体中文</option>
            </select>
          </label>
          <label class="checkbox-row"><input type="checkbox" id="sp-prefer-ass" checked> 优先 ASS 特效/双语字幕</label>
        </div>
        <div id="sp-dropzone" class="sub-pack-dropzone">
          <div>${icon('upload', 'lg')}</div>
          <div style="margin-top:6px"><strong>拖拽 .zip 字幕压缩包到此处，或点击选择文件</strong></div>
          <div class="muted small" style="margin-top:4px">自动兼容 Windows GBK 中文文件名、GB18030/Big5/UTF-16 转 UTF-8，按季集号智能预览匹配（上限 50MB）</div>
          <input type="file" id="sp-file-input" accept=".zip,application/zip" hidden>
        </div>
      </div>
      <div id="sp-preview-area" class="hidden" style="margin-top:14px"></div>
      <div class="actions" style="justify-content:space-between;margin-top:16px">
        <div class="inline-controls">
          <button type="button" class="btn small" id="sp-back-batch">${icon('subtitles', 'sm')} 在线批量下载</button>
        </div>
        <div class="inline-controls">
          <button type="button" class="btn primary hidden" id="sp-apply-btn">${icon('check', 'sm')} 导入并关联已匹配字幕</button>
          <button type="button" class="btn" id="sp-close-btn">关闭</button>
        </div>
      </div>`, { size: 'large-modal' });

    let previewData = null;

    const uploadAndPreview = async (file) => {
      if (!file) return;
      if (!file.name.toLowerCase().endsWith('.zip')) {
        return toast('请选择标准 .zip 字幕压缩包', false);
      }
      const prevEl = $('#sp-preview-area', body);
      prevEl.classList.remove('hidden');
      prevEl.innerHTML = '<div class="muted small" style="padding:18px;text-align:center">正在上传并解析字幕包、智能匹配剧集…</div>';
      const q = new URLSearchParams({
        filename: file.name,
        language: $('#sp-lang', body).value,
        prefer_ass: $('#sp-prefer-ass', body).checked ? '1' : '0',
      });
      try {
        const resp = await fetch(`/api/admin/media/${encodeURIComponent(itemId)}/subtitles/pack/preview?${q}`, {
          method: 'POST',
          headers: {
            'X-Emby-Token': state.token,
            'Content-Type': 'application/octet-stream',
          },
          body: await file.arrayBuffer(),
        });
        const json = await resp.json().catch(() => ({}));
        if (!resp.ok) throw new Error(json.error || `上传解析失败 (HTTP ${resp.status})`);
        previewData = json;
        renderPreview(json);
      } catch (e) {
        prevEl.innerHTML = `<div class="error-text small" style="padding:12px">${escapeHtml(e.message)}</div>`;
      }
    };

    const renderPreview = (data) => {
      const prevEl = $('#sp-preview-area', body);
      const entries = data.entries || [];
      const suggestions = data.suggestions || [];
      const entryOptsHtml = (selectedIdx) => [
        `<option value="">— 跳过不关联 —</option>`,
        ...entries.map((e) => {
          const epTag = fmtEpCode(e.season, e.episode);
          const langTag = e.language && e.language !== 'und' ? e.language : '';
          const label = [epTag, e.rel_path, langTag ? `[${langTag}]` : ''].filter(Boolean).join(' ');
          return `<option value="${e.entry_index}" ${e.entry_index === selectedIdx ? 'selected' : ''}>${escapeHtml(label)}</option>`;
        }),
      ].join('');

      prevEl.innerHTML = `
        <div class="sub-batch-summary">
          <div class="sub-stat-card"><span class="muted small">包内字幕文件</span><strong>${data.entry_count}</strong></div>
          <div class="sub-stat-card"><span class="muted small">目标视频数</span><strong>${data.target_count}</strong></div>
          <div class="sub-stat-card accent"><span class="muted small">自动匹配成功</span><strong>${data.matched_count}</strong></div>
        </div>
        <div class="sub-pack-opts">
          <label class="checkbox-row"><input type="checkbox" id="sp-skip-zh" ${isSeriesLike ? 'checked' : ''}> 跳过已有中文字幕的视频</label>
          <label class="checkbox-row"><input type="checkbox" id="sp-set-default" checked> 设为默认字幕</label>
          <label class="checkbox-row"><input type="checkbox" id="sp-overwrite"> 覆盖同名旧外挂</label>
        </div>
        <div class="sub-batch-list">
          <table class="data-table compact">
            <thead><tr><th>目标视频</th><th>关联压缩包字幕</th><th>匹配说明</th></tr></thead>
            <tbody>
              ${suggestions.map((s) => {
                const code = fmtEpCode(s.season_number, s.episode_number);
                const existBadge = (s.has_embedded_zh || s.has_external_zh)
                  ? `<span class="badge info">已有中字</span>` : '';
                return `
                  <tr>
                    <td>
                      <div>${code ? `<span class="badge">${escapeHtml(code)}</span> ` : ''}<strong>${escapeHtml(s.title)}</strong> ${existBadge}</div>
                      <div class="muted small" title="${escapeHtml(s.video_filename)}">${escapeHtml(s.video_filename)}</div>
                    </td>
                    <td>
                      <select class="sp-map-sel" data-file-id="${escapeHtml(s.file_id)}" style="max-width:340px;width:100%">
                        ${entryOptsHtml(s.matched_entry_index)}
                      </select>
                    </td>
                    <td class="small">
                      <span class="badge ${s.matched_entry_index != null ? 'ok' : 'warn'}">${escapeHtml(s.match_reason)}</span>
                    </td>
                  </tr>`;
              }).join('')}
            </tbody>
          </table>
        </div>`;
      $('#sp-apply-btn', body).classList.remove('hidden');
    };

    const dz = $('#sp-dropzone', body);
    const fi = $('#sp-file-input', body);
    dz.onclick = () => fi.click();
    fi.onchange = () => uploadAndPreview(fi.files?.[0]);
    dz.ondragover = (e) => { e.preventDefault(); dz.classList.add('dragover'); };
    dz.ondragleave = () => dz.classList.remove('dragover');
    dz.ondrop = (e) => {
      e.preventDefault();
      dz.classList.remove('dragover');
      const f = e.dataTransfer?.files?.[0];
      if (f) uploadAndPreview(f);
    };

    $('#sp-back-batch', body).onclick = () => openBatchSubtitleModal(itemId);
    $('#sp-close-btn', body).onclick = closeModal;
    $('#sp-apply-btn', body).onclick = async () => {
      if (!previewData?.pack_id) return;
      const mappings = [];
      body.querySelectorAll('.sp-map-sel').forEach((sel) => {
        if (sel.value !== '') {
          mappings.push({
            file_id: sel.dataset.fileId,
            entry_index: Number(sel.value),
          });
        }
      });
      if (!mappings.length) return toast('请至少选择一条要关联的字幕', false);
      const btn = $('#sp-apply-btn', body);
      btn.disabled = true;
      btn.textContent = '导入中…';
      try {
        const r = await api(`/api/admin/media/${encodeURIComponent(itemId)}/subtitles/pack/apply`, {
          method: 'POST',
          body: JSON.stringify({
            pack_id: previewData.pack_id,
            language: $('#sp-lang', body).value,
            set_default: $('#sp-set-default', body).checked,
            skip_existing_zh: Boolean($('#sp-skip-zh', body)?.checked),
            overwrite_existing: Boolean($('#sp-overwrite', body)?.checked),
            mappings,
          }),
        });
        toast(`字幕包导入完成：成功 ${r.applied}，跳过 ${r.skipped}${r.failed ? `，失败 ${r.failed}` : ''}`);
        closeModal();
        triggerRefresh();
      } catch (e) {
        btn.disabled = false;
        btn.innerHTML = `${icon('check', 'sm')} 导入并关联已匹配字幕`;
        toast(e.message, false);
      }
    };
  }

  window.QnapMediaMenu = {
    setChangeHandler,
    closeContextMenu,
    openContextMenuForItem,
    bindCardSelection,
    setContainerOrder,
    clearSelection,
    hasSelection: () => selectionIds.size > 0,
    playItemById,
    playNextInTree,
    openPlayVersionModal,
    copyDirectUrlById,
    downloadPrimaryFile,
    toggleWatched,
    resetProgress,
    toggleFavorite,
    refreshSingleItem,
    analyzeSingleItem,
    unmatchItem,
    splitVersions,
    openFixMatchModal,
    openAddToPlaylistModal,
    openAddToCollectionModal,
    openEditMetadataModal,
    openSubtitleManagerModal,
    openSubtitleSearchModal,
    openBatchSubtitleModal,
    openSubtitlePackModal,
    openMediaInfoModal,
    openXmlModal,
    openHistoryModal,
    openDeleteModal,
  };
})();
