(() => {
  const { $, escapeHtml, toast, formatBytes, formatTime, api, downloadFile, state, libTypeLabel, libTypeIcon, dict } = window.QI;

  function libAgentBadge(agent, collectionType) {
    const a = String(agent || '').trim();
    const fallbackId = dict.defaultAgentFor(collectionType);
    if (a && a.toLowerCase() !== 'auto') {
      return dict.shortLabel('metadata_agents', a, dict.shortLabel('metadata_agents', fallbackId, 'Plex Movie'));
    }
    return dict.shortLabel('metadata_agents', fallbackId, 'Plex Movie');
  }

  async function renderManageLibraries(root) {
    const libs = await api('/api/admin/libraries');
    state.libraries = libs;
    window.QnapApp.refreshSidebar();

    root.innerHTML = `
      <div class="page-head">
        <div>
          <h2>媒体库管理</h2>
          <div class="page-subtitle">共 ${libs.length} 个媒体库 · 支持电影 / 剧集 / 其他视频与多目录挂载</div>
        </div>
        <div class="inline-controls">
          <button class="btn" id="ml-scan-all">扫描全部</button>
          <button class="btn primary" id="ml-add-btn">+ 添加媒体库</button>
        </div>
      </div>
      <div class="card-list">
        ${libs.length ? libs.map((l) => `
          <div class="row-card">
            <div class="row-meta">
              <div>
                <strong class="heading-with-icon">${libTypeIcon(l.collection_type)} ${escapeHtml(l.name)}</strong>
                <span class="badge">${libTypeLabel(l.collection_type)}</span>
                <span class="badge info">${escapeHtml(libAgentBadge(l.agent, l.collection_type))}</span>
                ${l.enable_watch ? '<span class="badge ok">监听中</span>' : ''}
                ${l.hidden_from_home ? '<span class="badge">首页隐藏</span>' : ''}
                ${l.language ? `<span class="badge info">${escapeHtml(dict.shortLabel('scrape_languages', l.language, l.language))}</span>` : ''}
              </div>
              <div class="muted small" style="margin-top:4px">${(l.paths || []).map((p) => `<code>${escapeHtml(p)}</code>`).join(' ')}</div>
            </div>
            <div class="actions lib-actions">
              <button class="btn primary small" data-scan-id="${escapeHtml(l.id)}">扫描</button>
              <button class="btn small" data-scanpath-id="${escapeHtml(l.id)}">局部扫描</button>
              <button class="btn small" data-refmeta-id="${escapeHtml(l.id)}">刷新元数据</button>
              <button class="btn small" data-exportnfo-id="${escapeHtml(l.id)}">导出 NFO</button>
              <button class="btn small" data-trash-id="${escapeHtml(l.id)}">清空回收站</button>
              <button class="btn small" data-edit-id="${escapeHtml(l.id)}">编辑</button>
              <button class="btn danger small" data-del-id="${escapeHtml(l.id)}">删除</button>
            </div>
          </div>`).join('') : '<div class="card muted">还没有配置媒体库，点击右上角「+ 添加媒体库」。</div>'}
      </div>`;

    $('#ml-add-btn', root).onclick = () => window.QnapApp.openLibModal(null, () => renderManageLibraries(root));
    $('#ml-scan-all', root).onclick = async () => {
      const r = await api('/api/admin/scan', { method: 'POST' });
      toast(r.status === 'stopped'
        ? `扫描已停止（已处理 ${r.processed_files} 个文件）`
        : `全部扫描完成：处理 ${r.processed_files} 个文件`);
    };
    root.querySelectorAll('[data-scan-id]').forEach((b) => {
      b.onclick = async () => {
        try {
          const r = await api(`/api/admin/libraries/${encodeURIComponent(b.dataset.scanId)}/scan`, { method: 'POST' });
          toast(r.status === 'stopped'
            ? `扫描已停止（已处理 ${r.processed_files} 个文件）`
            : `扫描完成：处理 ${r.processed_files} 个文件`);
        } catch (e) { toast(e.message, false); }
      };
    });
    root.querySelectorAll('[data-scanpath-id]').forEach((b) => {
      b.onclick = () => {
        const lib = libs.find((x) => x.id === b.dataset.scanpathId);
        if (!lib) return;
        const firstRoot = (lib.paths || [])[0] || '';
        const example = `curl -X POST "${location.origin}/api/admin/libraries/${encodeURIComponent(lib.id)}/scan-path" \\\n  -H "X-Emby-Token: <管理员Token>" -H "Content-Type: application/json" \\\n  -d '{"path":"${firstRoot}/某部影片或剧集目录"}'`;
        const body = window.QI.openModal(`局部扫描 · ${lib.name}`, `
          <div class="muted small" style="margin-bottom:10px">仅递归扫描指定子目录（适合联动 MoviePilot / Radarr / Sonarr 入库回调，减少机械盘唤醒）。</div>
          <label>目标子目录或文件路径（须位于媒体库根目录内）
            <input id="sp-path-input" value="${escapeHtml(firstRoot)}" placeholder="/share/Media/Movies/NewMovie">
          </label>
          <div class="small muted" style="margin-top:10px">自动化联动示例：</div>
          <pre class="console-box" style="max-height:110px;font-size:11px;margin-top:4px">${escapeHtml(example)}</pre>
          <div class="actions end" style="margin-top:12px">
            <button type="button" class="btn" id="sp-cancel">取消</button>
            <button type="button" class="btn primary" id="sp-run">开始局部扫描</button>
          </div>`);
        $('#sp-cancel', body).onclick = () => window.QI.closeModal();
        $('#sp-run', body).onclick = async () => {
          const p = $('#sp-path-input', body).value.trim();
          if (!p) return toast('请输入目标路径', false);
          try {
            const r = await api(`/api/admin/libraries/${encodeURIComponent(lib.id)}/scan-path`, {
              method: 'POST',
              body: JSON.stringify({ path: p }),
            });
            window.QI.closeModal();
            toast(`局部扫描完成：处理 ${r.processed_files} 个文件`);
          } catch (e) { toast(e.message, false); }
        };
      };
    });
    root.querySelectorAll('[data-exportnfo-id]').forEach((b) => {
      b.onclick = async () => {
        if (!confirm('确认导出该媒体库所有电影/剧集的 Kodi 兼容 .nfo 到对应视频目录？（已有 NFO 默认跳过）')) return;
        try {
          const r = await api(`/api/admin/libraries/${encodeURIComponent(b.dataset.exportnfoId)}/export-nfo`, {
            method: 'POST',
            body: JSON.stringify({ overwrite: false }),
          });
          toast(`导出完成：写入 NFO ${r.nfo_written} 份、图片 ${r.artwork_written} 份、跳过 ${r.skipped} 份`);
        } catch (e) { toast(e.message, false); }
      };
    });
    root.querySelectorAll('[data-refmeta-id]').forEach((b) => {
      b.onclick = async () => {
        try {
          const r = await api(`/api/admin/libraries/${encodeURIComponent(b.dataset.refmetaId)}/refresh-metadata`, { method: 'POST' });
          toast(`已刷新 ${r.refreshed} 个未锁定条目元数据`);
        } catch (e) { toast(e.message, false); }
      };
    });
    root.querySelectorAll('[data-trash-id]').forEach((b) => {
      b.onclick = async () => {
        try {
          const r = await api(`/api/admin/libraries/${encodeURIComponent(b.dataset.trashId)}/empty-trash`, { method: 'POST' });
          toast(`已清空该库回收站（移除 ${r.removed} 条）`);
        } catch (e) { toast(e.message, false); }
      };
    });
    root.querySelectorAll('[data-edit-id]').forEach((b) => {
      b.onclick = () => {
        const lib = libs.find((x) => x.id === b.dataset.editId);
        if (lib) window.QnapApp.openLibModal(lib, () => renderManageLibraries(root));
      };
    });
    root.querySelectorAll('[data-del-id]').forEach((b) => {
      b.onclick = async () => {
        if (!confirm('确定移除此媒体库？（不会删除磁盘视频文件）')) return;
        await api(`/api/admin/libraries/${encodeURIComponent(b.dataset.delId)}`, { method: 'DELETE' });
        toast('已删除媒体库'); renderManageLibraries(root);
      };
    });
  }

  async function renderTroubleshooting(root) {
    const backups = await api('/api/admin/maintenance/backups');
    root.innerHTML = `
      <div class="page-head">
        <div>
          <h2>故障排除</h2>
          <div class="page-subtitle">诊断日志下载、SQLite 热备份、优化数据库、清理孤立缓存与全局回收站</div>
        </div>
      </div>

      <div class="card">
        <h3>诊断导出</h3>
        <div class="job-row">
          <div><strong>下载诊断日志</strong><div class="muted small">导出脱敏后的内存日志缓冲与系统版本诊断头（绝不含明文密码/完整 Token）</div></div>
          <button class="btn" id="ts-dl-logs">下载日志</button>
        </div>
        <div class="job-row">
          <div><strong>下载数据库一致快照</strong><div class="muted small">在线执行 <code>VACUUM INTO data/tmp/</code> 导出完整 SQLite 数据库备份并自动清理临时文件</div></div>
          <button class="btn" id="ts-dl-db">下载数据库</button>
        </div>
      </div>

      <div class="card">
        <h3>数据库与缓存维护</h3>
        <div class="job-row">
          <div><strong>立即备份数据库</strong><div class="muted small">生成热备份文件保存于 <code>data/db/backups/</code></div></div>
          <button class="btn primary small" id="ts-bak-db">立即备份</button>
        </div>
        <div class="job-row">
          <div><strong>优化数据库 (Optimize Database)</strong><div class="muted small">执行 SQLite <code>PRAGMA optimize</code> 提升查询索引效率</div></div>
          <button class="btn small" id="ts-opt-db">优化数据库</button>
        </div>
        <div class="job-row">
          <div><strong>清理缓存包 (Clean Bundles)</strong><div class="muted small">清理未被引用的孤立海报缓存与超过 24 小时的 <code>data/tmp/</code> 残留文件</div></div>
          <button class="btn small" id="ts-clean">清理缓存包</button>
        </div>
        <div class="job-row">
          <div><strong>清空全局回收站 (Empty Trash)</strong><div class="muted small">彻底清除所有标记缺失的软删除记录、空季/空剧及空自动合集</div></div>
          <button class="btn danger small" id="ts-trash">清空回收站</button>
        </div>
      </div>

      <div class="card">
        <h3>历史数据库备份（${backups.length} 份）</h3>
        ${backups.length ? `
          <table class="data-table">
            <thead><tr><th>文件名</th><th>大小</th><th>创建时间</th><th style="width:90px">操作</th></tr></thead>
            <tbody>
              ${backups.map((b) => `<tr><td><code>${escapeHtml(b.name)}</code></td><td>${formatBytes(b.size)}</td><td class="muted small">${formatTime(b.modified_at)}</td><td><button type="button" class="btn small danger" data-restore-name="${escapeHtml(b.name)}">还原</button></td></tr>`).join('')}
            </tbody>
          </table>` : '<div class="muted">暂无本地备份文件</div>'}
        <div class="job-row" style="margin-top:12px">
          <div><strong>上传 .db 备份文件还原</strong><div class="muted small">自动校验 SQLite 完整性与管理员账号，并先行生成 <code>pre-restore-*.db</code> 安全快照</div></div>
          <div class="inline-controls">
            <input type="file" id="ts-restore-file" accept=".db,.sqlite,.sqlite3" style="max-width:220px">
            <button type="button" class="btn danger small" id="ts-restore-upload">上传并还原</button>
          </div>
        </div>
      </div>

      <div class="card">
        <h3>观影进度迁移（导入 / 导出）</h3>
        <div class="job-row">
          <div><strong>导出我的观影进度</strong><div class="muted small">导出标准化 JSON（含 TMDB/IMDb/剧集季集号），便于备份或跨实例迁移</div></div>
          <button type="button" class="btn small" id="ts-exp-prog">导出进度 JSON</button>
        </div>
        <div style="margin-top:10px;display:grid;grid-template-columns:repeat(auto-fit,minmax(160px,1fr));gap:10px">
          <label>来源格式
            <select id="ts-imp-fmt">
              <option value="auto">自动识别</option>
              <option value="qnap_hub">QnapMediaHub 原生</option>
              <option value="trakt">Trakt JSON</option>
              <option value="jellyfin">Jellyfin / Emby Items</option>
              <option value="plex">Plex MediaContainer</option>
            </select>
          </label>
          <label>合并策略
            <select id="ts-imp-mode">
              <option value="merge">智能合并（保留已看与最大进度）</option>
              <option value="overwrite">覆盖目标条目进度</option>
            </select>
          </label>
          <label>选择进度 JSON 文件
            <input type="file" id="ts-imp-file" accept=".json,application/json">
          </label>
        </div>
        <div class="inline-controls" style="margin-top:10px">
          <button type="button" class="btn small" id="ts-imp-preview">预览匹配</button>
          <button type="button" class="btn primary small" id="ts-imp-run">确认导入</button>
        </div>
        <div id="ts-imp-result" class="muted small" style="margin-top:8px"></div>
      </div>`;

    $('#ts-dl-logs', root).onclick = async () => {
      try { await downloadFile('/api/admin/diagnostics/logs/download', 'qnap-media-hub-logs.txt'); toast('开始下载日志'); }
      catch (e) { toast(e.message, false); }
    };
    $('#ts-dl-db', root).onclick = async () => {
      try { await downloadFile('/api/admin/diagnostics/database/download', 'qnap-media-hub-backup.db'); toast('开始下载数据库快照'); }
      catch (e) { toast(e.message, false); }
    };
    $('#ts-bak-db', root).onclick = async () => {
      try { const r = await api('/api/admin/maintenance/backup-db', { method: 'POST' }); toast(r.message); renderTroubleshooting(root); }
      catch (e) { toast(e.message, false); }
    };
    $('#ts-opt-db', root).onclick = async () => {
      try { const r = await api('/api/admin/maintenance/optimize-db', { method: 'POST' }); toast(r.message); }
      catch (e) { toast(e.message, false); }
    };
    $('#ts-clean', root).onclick = async () => {
      try { const r = await api('/api/admin/maintenance/clean-bundles', { method: 'POST' }); toast(r.message); }
      catch (e) { toast(e.message, false); }
    };
    $('#ts-trash', root).onclick = async () => {
      if (!confirm('确认清空全局回收站？')) return;
      try { const r = await api('/api/admin/maintenance/empty-trash', { method: 'POST' }); toast(r.message); }
      catch (e) { toast(e.message, false); }
    };
    root.querySelectorAll('[data-restore-name]').forEach((b) => {
      b.onclick = async () => {
        const name = b.dataset.restoreName;
        if (!confirm(`确定将数据库还原为「${name}」？\n系统会自动在 backups/ 保留当前数据库的前置快照。`)) return;
        try {
          const r = await api('/api/admin/maintenance/restore-db', {
            method: 'POST',
            body: JSON.stringify({ name }),
          });
          toast(r.message || '数据库已还原');
          renderTroubleshooting(root);
        } catch (e) { toast(e.message, false); }
      };
    });
    $('#ts-restore-upload', root).onclick = async () => {
      const f = $('#ts-restore-file', root).files?.[0];
      if (!f) return toast('请先选择 .db 备份文件', false);
      if (!confirm(`确定上传「${f.name}」并覆盖当前数据库？\n系统会先校验完整性并保留前置快照。`)) return;
      try {
        const res = await fetch('/api/admin/maintenance/restore-db/upload', {
          method: 'POST',
          headers: state.token ? { 'X-Emby-Token': state.token } : {},
          body: f,
        });
        const data = await res.json().catch(() => ({}));
        if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
        toast(data.message || '数据库已还原');
        renderTroubleshooting(root);
      } catch (e) { toast(e.message, false); }
    };
    $('#ts-exp-prog', root).onclick = async () => {
      try { await downloadFile('/api/admin/migration/progress/export', 'qnap-media-hub-progress.json'); toast('已开始导出观影进度'); }
      catch (e) { toast(e.message, false); }
    };
    const runProgImport = async (dryRun) => {
      const f = $('#ts-imp-file', root).files?.[0];
      if (!f) return toast('请先选择进度 JSON 文件', false);
      let parsed;
      try { parsed = JSON.parse(await f.text()); }
      catch { return toast('JSON 文件格式无效', false); }
      const box = $('#ts-imp-result', root);
      try {
        const r = await api('/api/admin/migration/progress/import', {
          method: 'POST',
          body: JSON.stringify({
            format: $('#ts-imp-fmt', root).value,
            merge_mode: $('#ts-imp-mode', root).value,
            dry_run: dryRun,
            data: parsed,
          }),
        });
        const sample = (r.unmatched_samples || []).slice(0, 6).join('、');
        box.innerHTML = `${dryRun ? '预览完成' : '导入完成'}（格式 <code>${escapeHtml(r.format_detected)}</code>）：总计 ${r.total_records} 条，匹配 ${r.matched} 条，${dryRun ? '预计更新' : '已更新'} ${r.updated} 条，跳过 ${r.skipped} 条，未匹配 ${r.unmatched} 条${sample ? `（示例：${escapeHtml(sample)}）` : ''}`;
        toast(dryRun ? '预览匹配完成' : `已导入 ${r.updated} 条观影进度`);
      } catch (e) { toast(e.message, false); }
    };
    $('#ts-imp-preview', root).onclick = () => runProgImport(true);
    $('#ts-imp-run', root).onclick = () => runProgImport(false);
  }

  let consoleCleanup = null;

  async function renderConsole(root) {
    if (consoleCleanup) { consoleCleanup(); consoleCleanup = null; }
    let paused = false;
    let levelFilter = 'TRACE';
    let qFilter = '';
    let logs = await api('/api/admin/logs?limit=300');

    root.innerHTML = `
      <div class="page-head">
        <div>
          <h2>控制台（实时日志）</h2>
          <div class="page-subtitle">通过 WebSocket 实时订阅后端 tracing 日志流（敏感字段自动脱敏）</div>
        </div>
      </div>
      <div class="console-toolbar">
        <select id="con-level">${dict.optionsHtml('log_levels', levelFilter)}</select>
        <input type="search" id="con-search" placeholder="过滤关键字…" style="min-width:200px">
        <button class="btn small" id="con-pause">暂停滚动</button>
        <button class="btn small" id="con-clear">清屏</button>
        <button class="btn small" id="con-copy">复制全部</button>
      </div>
      <div class="console-box" id="con-box"></div>`;

    const box = $('#con-box', root);
    const rankOf = (lvl) => dict.item('log_levels', String(lvl || '').toUpperCase())?.rank ?? 2;

    const match = (e) => {
      if (rankOf(e.level) < (dict.item('log_levels', levelFilter)?.rank ?? 0)) return false;
      if (qFilter) {
        const ql = qFilter.toLowerCase();
        return (e.message || '').toLowerCase().includes(ql) || (e.target || '').toLowerCase().includes(ql);
      }
      return true;
    };

    const lineHtml = (e) => `<div class="log-line"><span class="log-ts">${escapeHtml((e.timestamp || '').slice(11, 23))}</span><span class="log-lvl-${escapeHtml(e.level)}">[${escapeHtml(e.level)}]</span> <span class="log-target">${escapeHtml(e.target)}</span>${escapeHtml(e.message)}</div>`;

    const redraw = () => {
      box.innerHTML = logs.filter(match).map(lineHtml).join('') || '<div class="muted">暂无匹配日志</div>';
      if (!paused) box.scrollTop = box.scrollHeight;
    };
    redraw();

    const onLog = (entry) => {
      logs.push(entry);
      if (logs.length > 1000) logs.shift();
      if (!paused && match(entry)) {
        box.insertAdjacentHTML('beforeend', lineHtml(entry));
        while (box.childElementCount > 1000) {
          box.firstElementChild?.remove();
        }
        box.scrollTop = box.scrollHeight;
      }
    };
    state.logListeners.push(onLog);
    consoleCleanup = () => {
      state.logListeners = state.logListeners.filter((f) => f !== onLog);
    };
    window.QnapApp?.registerRouteCleanup?.(consoleCleanup);

    $('#con-level', root).onchange = (e) => { levelFilter = e.target.value; redraw(); };
    $('#con-search', root).oninput = (e) => { qFilter = e.target.value.trim(); redraw(); };
    $('#con-pause', root).onclick = (e) => {
      paused = !paused;
      e.target.textContent = paused ? '恢复滚动' : '暂停滚动';
      e.target.classList.toggle('primary', paused);
    };
    $('#con-clear', root).onclick = () => { logs = []; redraw(); };
    $('#con-copy', root).onclick = async () => {
      const txt = logs.filter(match).map((e) => `${e.timestamp} [${e.level}] ${e.target} ${e.message}`).join('\n');
      try { await navigator.clipboard.writeText(txt); toast('已复制日志'); }
      catch { toast('复制失败', false); }
    };
  }

  window.QnapManage = { renderManageLibraries, renderTroubleshooting, renderConsole };
})();
