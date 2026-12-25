(() => {
  const { $, escapeHtml, toast, formatBytes, api, state } = window.QI;

  const TABS = [
    { key: 'unmatched', label: '未匹配' },
    { key: 'incomplete', label: '刮削残缺' },
    { key: 'missing_episodes', label: '剧集断集' },
    { key: 'duplicates', label: '重复影片' },
    { key: 'missing_subtitles', label: '缺中文字幕' },
  ];

  const MISSING_FIELD_LABELS = {
    poster: '缺海报',
    overview: '缺简介',
    title: '疑似文件名标题',
  };

  async function renderLibraryHealth(root) {
    let selectedLib = '';
    let activeTab = 'unmatched';
    let offset = 0;
    const limit = 50;

    if (!state.libraries || !state.libraries.length) {
      try { state.libraries = await api('/api/admin/libraries'); } catch { state.libraries = []; }
    }

    const loadAndRender = async () => {
      const qs = new URLSearchParams({
        tab: activeTab,
        limit: String(limit),
        offset: String(offset),
      });
      if (selectedLib) qs.set('library_id', selectedLib);
      const res = await api(`/api/admin/audit?${qs.toString()}`);
      const s = res.summary || {};

      const kpiHtml = [
        { key: 'unmatched', label: '未匹配', val: s.unmatched_count || 0, sub: '无 TMDB / IMDb / Plex 标识' },
        { key: 'incomplete', label: '刮削残缺', val: s.incomplete_count || 0, sub: '缺海报 / 简介 / 原文件名' },
        { key: 'missing_episodes', label: '剧集断集', val: s.missing_episodes_count || 0, sub: '正片季存在跳号缺集' },
        { key: 'duplicates', label: '重复影片', val: s.duplicate_groups_count || 0, sub: `可回收约 ${formatBytes(s.duplicate_reclaimable_bytes || 0)}` },
        { key: 'missing_subtitles', label: '缺中文字幕', val: s.missing_subtitles_count || 0, sub: '无中文内封/外挂字幕' },
      ].map((k) => `
        <button type="button" class="card kpi-card ${activeTab === k.key ? 'active' : ''}" data-audit-tab="${k.key}" style="text-align:left;cursor:pointer;border:${activeTab === k.key ? '1px solid var(--accent)' : '1px solid var(--border)'}">
          <div class="muted small">${escapeHtml(k.label)}</div>
          <div style="font-size:24px;font-weight:700;margin:4px 0">${k.val}</div>
          <div class="muted small">${escapeHtml(k.sub)}</div>
        </button>`).join('');

      const rows = Array.isArray(res.items) ? res.items : [];
      let bodyHtml = '';
      if (!rows.length) {
        bodyHtml = '<div class="card muted" style="text-align:center;padding:28px">太棒了，当前维度未发现问题。</div>';
      } else if (activeTab === 'unmatched') {
        bodyHtml = `
          <div class="card"><table class="data-table">
            <thead><tr><th>标题</th><th>类型</th><th>媒体库</th><th>年份</th><th>海报</th><th style="width:180px">操作</th></tr></thead>
            <tbody>
              ${rows.map((it) => `
                <tr>
                  <td><a href="#!/item/${encodeURIComponent(it.id)}">${escapeHtml(it.title)}</a></td>
                  <td><span class="badge">${it.item_type === 'Series' ? '剧集' : '电影'}</span></td>
                  <td class="muted small">${escapeHtml(it.library_name)}</td>
                  <td class="muted small">${it.year || '-'}</td>
                  <td>${it.has_poster ? '<span class="badge ok">有</span>' : '<span class="badge warn">无</span>'}</td>
                  <td>
                    <button type="button" class="btn small primary" data-fix-id="${escapeHtml(it.id)}">修复匹配</button>
                    <button type="button" class="btn small" data-edit-id="${escapeHtml(it.id)}">编辑</button>
                  </td>
                </tr>`).join('')}
            </tbody>
          </table></div>`;
      } else if (activeTab === 'incomplete') {
        bodyHtml = `
          <div class="card"><table class="data-table">
            <thead><tr><th>标题</th><th>类型</th><th>媒体库</th><th>缺失项</th><th style="width:180px">操作</th></tr></thead>
            <tbody>
              ${rows.map((it) => `
                <tr>
                  <td><a href="#!/item/${encodeURIComponent(it.id)}">${escapeHtml(it.title)}</a></td>
                  <td><span class="badge">${it.item_type === 'Series' ? '剧集' : '电影'}</span></td>
                  <td class="muted small">${escapeHtml(it.library_name)}</td>
                  <td>${(it.missing_fields || []).map((f) => `<span class="badge warn">${escapeHtml(MISSING_FIELD_LABELS[f] || f)}</span>`).join(' ')}</td>
                  <td>
                    <button type="button" class="btn small" data-ref-id="${escapeHtml(it.id)}">刷新元数据</button>
                    <button type="button" class="btn small" data-edit-id="${escapeHtml(it.id)}">编辑</button>
                  </td>
                </tr>`).join('')}
            </tbody>
          </table></div>`;
      } else if (activeTab === 'missing_episodes') {
        bodyHtml = `
          <div class="card"><table class="data-table">
            <thead><tr><th>剧集</th><th>季</th><th>已有/最大集</th><th>缺失集号</th><th style="width:120px">操作</th></tr></thead>
            <tbody>
              ${rows.map((g) => `
                <tr>
                  <td><a href="#!/item/${encodeURIComponent(g.series_id)}">${escapeHtml(g.series_title)}</a><div class="muted small">${escapeHtml(g.library_name)}</div></td>
                  <td>第 ${g.season_number} 季</td>
                  <td class="muted small">${g.existing_count} / ${g.max_episode}</td>
                  <td>${(g.missing_episodes || []).slice(0, 20).map((n) => `<span class="badge warn">E${String(n).padStart(2, '0')}</span>`).join(' ')}${(g.missing_episodes || []).length > 20 ? ` <span class="muted small">…共 ${g.missing_episodes.length} 集</span>` : ''}</td>
                  <td><a class="btn small" href="#!/item/${encodeURIComponent(g.series_id)}">查看剧集</a></td>
                </tr>`).join('')}
            </tbody>
          </table></div>`;
      } else if (activeTab === 'duplicates') {
        bodyHtml = rows.map((g) => `
          <div class="card" style="margin-bottom:10px">
            <div style="display:flex;justify-content:space-between;align-items:center;gap:12px;margin-bottom:8px">
              <div><strong>${escapeHtml(g.title)}</strong> ${g.year ? `<span class="muted small">(${g.year})</span>` : ''} <span class="badge">${g.file_count} 份文件</span> <span class="muted small">${escapeHtml(g.library_name)}</span></div>
              <div class="badge warn">可回收 ${formatBytes(g.reclaimable_bytes || 0)}</div>
            </div>
            <table class="data-table">
              <thead><tr><th>规格</th><th>体积</th><th>文件路径</th><th style="width:90px">详情</th></tr></thead>
              <tbody>
                ${(g.files || []).map((f) => `
                  <tr>
                    <td class="small">${f.height ? `${f.height}p` : '-'} ${escapeHtml(f.video_codec || '')} ${escapeHtml(f.version_label || '')}</td>
                    <td class="small">${formatBytes(f.size || 0)}</td>
                    <td class="muted small"><code>${escapeHtml(f.path)}</code></td>
                    <td><a class="btn small" href="#!/item/${encodeURIComponent(f.item_id)}">打开</a></td>
                  </tr>`).join('')}
              </tbody>
            </table>
          </div>`).join('');
      } else {
        bodyHtml = `
          <div class="card"><table class="data-table">
            <thead><tr><th>标题</th><th>类型</th><th>媒体库</th><th>缺失情况</th><th style="width:160px">操作</th></tr></thead>
            <tbody>
              ${rows.map((it) => `
                <tr>
                  <td><a href="#!/item/${encodeURIComponent(it.id)}">${escapeHtml(it.title)}</a></td>
                  <td><span class="badge">${it.item_type === 'Series' ? '剧集' : '电影'}</span></td>
                  <td class="muted small">${escapeHtml(it.library_name)}</td>
                  <td class="small">${it.item_type === 'Series' ? `缺 ${it.missing_ep_count} / ${it.total_ep_count} 集` : '无中文字幕'}</td>
                  <td>
                    <button type="button" class="btn small primary" data-sub-id="${escapeHtml(it.id)}" data-sub-type="${escapeHtml(it.item_type)}">${it.item_type === 'Series' ? '批量找字幕' : '搜索字幕'}</button>
                  </td>
                </tr>`).join('')}
            </tbody>
          </table></div>`;
      }

      const totalPages = Math.max(1, Math.ceil((res.total || 0) / limit));
      const curPage = Math.floor(offset / limit) + 1;
      const pagerHtml = (res.total || 0) > limit ? `
        <div class="inline-controls" style="justify-content:flex-end;margin-top:12px">
          <button type="button" class="btn small" id="audit-prev" ${offset <= 0 ? 'disabled' : ''}>上一页</button>
          <span class="muted small">第 ${curPage} / ${totalPages} 页（共 ${res.total} 条）</span>
          <button type="button" class="btn small" id="audit-next" ${offset + limit >= res.total ? 'disabled' : ''}>下一页</button>
        </div>` : '';

      root.innerHTML = `
        <div class="page-head">
          <div>
            <h2>体检与治理中心</h2>
            <div class="page-subtitle">一站式巡检未匹配、刮削残缺、剧集断集、重复影片占用空间及缺中文字幕条目</div>
          </div>
          <div class="inline-controls">
            <select id="audit-lib-filter">
              <option value="">全部媒体库</option>
              ${(state.libraries || []).map((l) => `<option value="${escapeHtml(l.id)}" ${selectedLib === l.id ? 'selected' : ''}>${escapeHtml(l.name)}</option>`).join('')}
            </select>
            <button type="button" class="btn primary" id="audit-refresh-btn">重新体检</button>
          </div>
        </div>
        <div style="display:grid;grid-template-columns:repeat(auto-fit,minmax(160px,1fr));gap:10px;margin-bottom:14px">${kpiHtml}</div>
        <div class="inline-controls" style="margin-bottom:10px">
          ${TABS.map((t) => `<button type="button" class="btn small ${activeTab === t.key ? 'primary' : ''}" data-audit-tab="${t.key}">${escapeHtml(t.label)}</button>`).join('')}
        </div>
        ${bodyHtml}
        ${pagerHtml}`;

      $('#audit-lib-filter', root).onchange = (e) => {
        selectedLib = e.target.value;
        offset = 0;
        loadAndRender();
      };
      $('#audit-refresh-btn', root).onclick = () => loadAndRender();
      root.querySelectorAll('[data-audit-tab]').forEach((b) => {
        b.onclick = () => {
          activeTab = b.dataset.auditTab;
          offset = 0;
          loadAndRender();
        };
      });
      if ($('#audit-prev', root)) {
        $('#audit-prev', root).onclick = () => { offset = Math.max(0, offset - limit); loadAndRender(); };
      }
      if ($('#audit-next', root)) {
        $('#audit-next', root).onclick = () => { offset += limit; loadAndRender(); };
      }
      root.querySelectorAll('[data-fix-id]').forEach((b) => {
        b.onclick = () => {
          const it = rows.find((x) => x.id === b.dataset.fixId);
          if (it) window.QnapMediaMenu.openFixMatchModal(it);
        };
      });
      root.querySelectorAll('[data-edit-id]').forEach((b) => {
        b.onclick = () => window.QnapMediaMenu.openEditMetadataModal(b.dataset.editId);
      });
      root.querySelectorAll('[data-ref-id]').forEach((b) => {
        b.onclick = async () => {
          try {
            await api(`/api/admin/media/${encodeURIComponent(b.dataset.refId)}/refresh`, { method: 'POST' });
            toast('已刷新元数据');
            loadAndRender();
          } catch (e) { toast(e.message, false); }
        };
      });
      root.querySelectorAll('[data-sub-id]').forEach((b) => {
        b.onclick = () => {
          const id = b.dataset.subId;
          if (b.dataset.subType === 'Series') {
            window.QnapMediaMenu.openBatchSubtitleModal(id);
          } else {
            window.QnapMediaMenu.openSubtitleSearchModal(id);
          }
        };
      });
    };

    await loadAndRender();
  }

  window.QnapHealth = { renderLibraryHealth };
})();
