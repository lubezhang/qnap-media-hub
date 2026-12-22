(() => {
  const { $, escapeHtml, toast, formatBytes, formatTime, api, downloadFile, state, libTypeLabel, libTypeIcon } = window.QI;

  function libAgentBadge(agent, collectionType) {
    const a = String(agent || '').toLowerCase();
    const map = {
      'tv.plex.agents.movie': 'Plex Movie',
      'tv.plex.agents.series': 'Plex Series',
      'tv.plex.agents.localmedia': '本地媒体',
      'tv.plex.agents.none': '个人媒体',
      tmdb: 'TMDB',
      public: '公开源',
    };
    if (map[a]) return map[a];
    if (collectionType === 'tvshows') return 'Plex Series';
    if (collectionType === 'other') return '个人媒体';
    return 'Plex Movie';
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
                ${l.language ? `<span class="badge info">${escapeHtml(l.language)}</span>` : ''}
              </div>
              <div class="muted small" style="margin-top:4px">${(l.paths || []).map((p) => `<code>${escapeHtml(p)}</code>`).join(' ')}</div>
            </div>
            <div class="actions">
              <button class="btn primary small" data-scan-id="${escapeHtml(l.id)}">扫描</button>
              <button class="btn small" data-refmeta-id="${escapeHtml(l.id)}">刷新元数据</button>
              <button class="btn small" data-analyze-id="${escapeHtml(l.id)}">分析轨道</button>
              <button class="btn small" data-trash-id="${escapeHtml(l.id)}">清空回收站</button>
              <button class="btn small" data-edit-id="${escapeHtml(l.id)}">编辑</button>
              <button class="btn danger small" data-del-id="${escapeHtml(l.id)}">删除</button>
            </div>
          </div>`).join('') : '<div class="card muted">还没有配置媒体库，点击右上角「+ 添加媒体库」。</div>'}
      </div>`;

    $('#ml-add-btn', root).onclick = () => window.QnapApp.openLibModal(null, () => renderManageLibraries(root));
    $('#ml-scan-all', root).onclick = async () => {
      const r = await api('/api/admin/scan', { method: 'POST' });
      toast(`全部扫描完成：处理 ${r.processed_files} 个文件`);
    };
    root.querySelectorAll('[data-scan-id]').forEach((b) => {
      b.onclick = async () => {
        try {
          const r = await api(`/api/admin/libraries/${encodeURIComponent(b.dataset.scanId)}/scan`, { method: 'POST' });
          toast(`扫描完成：处理 ${r.processed_files} 个文件`);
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
    root.querySelectorAll('[data-analyze-id]').forEach((b) => {
      b.onclick = async () => {
        try {
          const r = await api(`/api/admin/libraries/${encodeURIComponent(b.dataset.analyzeId)}/analyze`, { method: 'POST' });
          toast(`轨道分析完成：探测 ${r.probed} 个文件`);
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
            <thead><tr><th>文件名</th><th>大小</th><th>创建时间</th></tr></thead>
            <tbody>
              ${backups.map((b) => `<tr><td><code>${escapeHtml(b.name)}</code></td><td>${formatBytes(b.size)}</td><td class="muted small">${formatTime(b.modified_at)}</td></tr>`).join('')}
            </tbody>
          </table>` : '<div class="muted">暂无本地备份文件</div>'}
      </div>`;

    $('#ts-dl-logs', root).onclick = async () => {
      try { await downloadFile('/api/admin/diagnostics/logs/download', 'qnap-infuse-logs.txt'); toast('开始下载日志'); }
      catch (e) { toast(e.message, false); }
    };
    $('#ts-dl-db', root).onclick = async () => {
      try { await downloadFile('/api/admin/diagnostics/database/download', 'qnap-infuse-backup.db'); toast('开始下载数据库快照'); }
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
        <select id="con-level">
          <option value="TRACE">全部 (TRACE+)</option>
          <option value="DEBUG">DEBUG+</option>
          <option value="INFO">INFO+</option>
          <option value="WARN">WARN+</option>
          <option value="ERROR">ERROR</option>
        </select>
        <input type="search" id="con-search" placeholder="过滤关键字…" style="min-width:200px">
        <button class="btn small" id="con-pause">暂停滚动</button>
        <button class="btn small" id="con-clear">清屏</button>
        <button class="btn small" id="con-copy">复制全部</button>
      </div>
      <div class="console-box" id="con-box"></div>`;

    const box = $('#con-box', root);
    const rank = { TRACE: 0, DEBUG: 1, INFO: 2, WARN: 3, ERROR: 4 };

    const match = (e) => {
      if ((rank[e.level] ?? 2) < (rank[levelFilter] ?? 0)) return false;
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
        box.scrollTop = box.scrollHeight;
      }
    };
    state.logListeners.push(onLog);
    consoleCleanup = () => {
      state.logListeners = state.logListeners.filter((f) => f !== onLog);
    };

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

  function renderExtensionsInfo(root) {
    root.innerHTML = `
      <div class="page-head">
        <div>
          <h2>扩展能力说明</h2>
          <div class="page-subtitle">与 Plex Media Server 可选/历史模块的对应关系</div>
        </div>
      </div>
      <div class="two-col">
        <div class="card">
          <h3>优化版本 (Optimized Versions)</h3>
          <p class="muted small" style="line-height:1.6">当前为纯 Direct Play 架构，不提供后台预转码任务。如同一电影有 4K Remux 与 1080p 两个文件，扫描器会自动聚合为多版本，客户端可直接切换版本播放。</p>
        </div>
        <div class="card">
          <h3>Live TV & DVR</h3>
          <p class="muted small" style="line-height:1.6">面向 QNAP 无电视卡硬件环境已精简移除，避免常驻 Tuner 服务与数据库表膨胀。</p>
        </div>
        <div class="card">
          <h3>旧版插件 (Python 2.7 Agents)</h3>
          <p class="muted small" style="line-height:1.6">Plex 官方已废弃旧版 Python 插件框架；本项目以 Rust 原生高速刮削与自建 <code>/services/tmdb</code> 元数据代签代理替代，零外部运行库依赖。</p>
        </div>
        <div class="card">
          <h3>现代扩展方式</h3>
          <p class="muted small" style="line-height:1.6">推荐使用 <strong>Webhooks</strong> 对接 Telegram / 企业微信 / 飞书 / Home Assistant，或使用原生 Jellyfin / Plex API 对接外部自动化工具。</p>
        </div>
      </div>`;
  }

  window.QnapManage = { renderManageLibraries, renderTroubleshooting, renderConsole, renderExtensionsInfo };
})();
