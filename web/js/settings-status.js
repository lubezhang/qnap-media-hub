(() => {
  const { $, escapeHtml, toast, formatBytes, formatDuration, formatTime, api, state, updateActivityIndicator, icon, dict } = window.QI;

  function renderSvgTrend(daily, valueKey, color, formatter) {
    if (!daily || !daily.length) return '<div class="muted small">暂无趋势数据</div>';
    const w = 640, h = 160, pad = 28;
    const realMax = Math.max(0, ...daily.map((d) => Number(d[valueKey] || 0)));
    const scaleMax = Math.max(1, realMax);
    const stepX = daily.length > 1 ? (w - pad * 2) / (daily.length - 1) : 0;
    const pts = daily.map((d, i) => {
      const x = pad + i * stepX;
      const y = h - pad - ((Number(d[valueKey] || 0) / scaleMax) * (h - pad * 2));
      return { x, y, label: d.date.slice(5), val: Number(d[valueKey] || 0) };
    });
    const linePath = pts.map((p, i) => `${i === 0 ? 'M' : 'L'}${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(' ');
    const areaPath = `${linePath} L${pts[pts.length - 1].x.toFixed(1)},${h - pad} L${pts[0].x.toFixed(1)},${h - pad} Z`;
    return `
      <svg viewBox="0 0 ${w} ${h}" style="width:100%;height:170px;display:block">
        <line x1="${pad}" y1="${h - pad}" x2="${w - pad}" y2="${h - pad}" stroke="#343a40" />
        <line x1="${pad}" y1="${pad}" x2="${w - pad}" y2="${pad}" stroke="rgba(255,255,255,0.06)" stroke-dasharray="3,3" />
        <path d="${areaPath}" fill="${color}" fill-opacity="0.16" />
        <path d="${linePath}" fill="none" stroke="${color}" stroke-width="2.2" />
        ${pts.map((p, i) => `
          <circle cx="${p.x.toFixed(1)}" cy="${p.y.toFixed(1)}" r="3.2" fill="${color}">
            <title>${p.label}: ${escapeHtml(formatter(p.val))}</title>
          </circle>
          ${(i === 0 || i === pts.length - 1 || i % Math.ceil(pts.length / 6) === 0) ? `<text x="${p.x.toFixed(1)}" y="${h - 8}" fill="#98a2ab" font-size="10" text-anchor="middle">${p.label}</text>` : ''}
        `).join('')}
        <text x="${pad}" y="${pad - 8}" fill="#98a2ab" font-size="10">峰值: ${escapeHtml(formatter(realMax))}</text>
      </svg>`;
  }

  let dashDays = 7;

  async function renderDashboard(root) {
    const d = await api(`/api/admin/dashboard?days=${dashDays}`);
    state.activeSessions = (d.active_sessions || []).length;
    updateActivityIndicator();

    const an = d.analytics || { summary: {}, daily: [], protocols: [], top_users: [], top_items: [] };
    const totalProtoPlays = Math.max(1, (an.protocols || []).reduce((a, b) => a + b.plays, 0));
    const maxUserPlays = Math.max(1, ...(an.top_users || []).map((u) => u.plays));
    const maxItemPlays = Math.max(1, ...(an.top_items || []).map((i) => i.plays));
    const st = d.storage || {};

    root.innerHTML = `
      <div class="page-head">
        <div>
          <h2>仪表盘</h2>
          <div class="page-subtitle">实时播放活动、${dashDays} 天统计趋势与系统健康 · v${escapeHtml(d.version)} · Schema v${d.schema_version}</div>
        </div>
        <div class="inline-controls">
          <button class="btn small ${dashDays === 7 ? 'primary' : ''}" data-days="7">近 7 天</button>
          <button class="btn small ${dashDays === 30 ? 'primary' : ''}" data-days="30">近 30 天</button>
          <button class="btn primary small" id="dash-scan-all">扫描全部媒体库</button>
          <button class="btn small" id="dash-refresh">刷新</button>
        </div>
      </div>

      <div class="stats-grid">
        <div class="stat-card"><span class="muted small">电影 / 视频</span><strong>${d.stats.movies}</strong></div>
        <div class="stat-card"><span class="muted small">剧集</span><strong>${d.stats.series}</strong></div>
        <div class="stat-card"><span class="muted small">分集</span><strong>${d.stats.episodes}</strong></div>
        <div class="stat-card"><span class="muted small">合集 / 列表</span><strong>${d.collections_count} / ${d.playlists_count}</strong></div>
        <div class="stat-card"><span class="muted small">活跃会话</span><strong>${state.activeSessions}</strong></div>
        <div class="stat-card"><span class="muted small">${dashDays} 天播放次数</span><strong>${an.summary.total_plays || 0}</strong></div>
        <div class="stat-card"><span class="muted small">${dashDays} 天直连流量</span><strong>${formatBytes(an.summary.total_bytes_sent || 0)}</strong></div>
        <div class="stat-card"><span class="muted small">回收站待清理</span><strong>${d.trashed_count || 0}</strong></div>
      </div>

      <div class="card">
        <h3>正在播放（实时会话）</h3>
        ${(d.active_sessions || []).length ? d.active_sessions.map((s) => {
          const pct = s.duration_ms > 0 ? Math.min(100, Math.round((s.position_ms / s.duration_ms) * 100)) : 0;
          return `
            <div class="job-row">
              <div style="flex:1;min-width:220px">
                <div><strong>${escapeHtml(s.username)}</strong> 正在观看 <strong>${escapeHtml(s.item_title)}</strong>
                  <span class="badge info">${escapeHtml(dict.label('protocols', s.protocol, s.protocol))}</span>
                  <span class="badge ok">${escapeHtml(dict.label('playback_states', s.state, s.state))}</span>
                  <span class="badge">DirectPlay</span>
                </div>
                <div class="muted small" style="margin-top:4px">${escapeHtml(s.client_name || '未知客户端')} · ${escapeHtml(s.device_name || '')} · 进度 ${pct}% · 已传 ${formatBytes(s.bytes_sent)}</div>
                <div class="bar-track" style="margin-top:6px"><div class="bar-fill" style="width:${pct}%"></div></div>
              </div>
              <button class="btn danger small" data-kill-session="${escapeHtml(s.session_key)}">断开会话</button>
            </div>`;
        }).join('') : '<div class="muted">当前无活跃播放</div>'}
      </div>

      <div class="two-col">
        <div class="card">
          <h3>每日播放次数趋势（${dashDays} 天）</h3>
          <div class="chart-wrap">${renderSvgTrend(an.daily, 'plays', '#e5a00d', (v) => `${v} 次`)}</div>
        </div>
        <div class="card">
          <h3>每日直连带宽流量（${dashDays} 天）</h3>
          <div class="chart-wrap">${renderSvgTrend(an.daily, 'bytes_sent', '#3498db', (v) => formatBytes(v))}</div>
        </div>
      </div>

      <div class="two-col">
        <div class="card">
          <h3>协议占比 & 热门用户</h3>
          ${(an.protocols || []).length ? an.protocols.map((p) => `
            <div class="bar-row">
              <span class="bar-label heading-with-icon">${icon('network', 'sm')} ${escapeHtml(dict.label('protocols', p.protocol, p.protocol))}</span>
              <div class="bar-track"><div class="bar-fill info" style="width:${Math.round((p.plays / totalProtoPlays) * 100)}%"></div></div>
              <span class="bar-val">${p.plays} 次</span>
            </div>`).join('') : '<div class="muted small">暂无数据</div>'}
          <div style="height:12px"></div>
          ${(an.top_users || []).map((u) => `
            <div class="bar-row">
              <span class="bar-label heading-with-icon">${icon('user', 'sm')} ${escapeHtml(u.username)}</span>
              <div class="bar-track"><div class="bar-fill" style="width:${Math.round((u.plays / maxUserPlays) * 100)}%"></div></div>
              <span class="bar-val">${u.plays} 次</span>
            </div>`).join('')}
        </div>
        <div class="card">
          <h3>热门影片（Top 10）</h3>
          ${(an.top_items || []).length ? an.top_items.map((it) => `
            <div class="bar-row">
              <span class="bar-label" title="${escapeHtml(it.title)}">${escapeHtml(it.title)}</span>
              <div class="bar-track"><div class="bar-fill" style="width:${Math.round((it.plays / maxItemPlays) * 100)}%"></div></div>
              <span class="bar-val">${it.plays} 次</span>
            </div>`).join('') : '<div class="muted small">暂无播放统计</div>'}
        </div>
      </div>

      <div class="two-col">
        <div class="card">
          <h3>双协议快速连接（纯 Direct Play）</h3>
          <div class="kv-grid small">
            <div><span class="muted">Jellyfin / Emby（Infuse）</span><code>${escapeHtml(window.location.origin)}</code></div>
            <div><span class="muted">Plex 原生 API</span><code>${escapeHtml(window.location.origin)}/library/sections</code></div>
            <div><span class="muted">Server ID</span><code>${escapeHtml(d.server_id)}</code></div>
            <div><span class="muted">局域网地址</span><code>${escapeHtml(d.lan_ip ? `http://${d.lan_ip}:${d.port}` : '-')}</code></div>
          </div>
          <div class="actions">
            <button class="btn small" id="dash-copy-url">复制服务器地址</button>
            <button class="btn small" id="dash-gen-plex">生成 X-Plex-Token</button>
          </div>
        </div>
        <div class="card">
          <h3>服务器健康与存储占用</h3>
          <div class="kv-grid small">
            <div><span class="muted">运行时长</span><span>${formatDuration(d.uptime_sec)}</span></div>
            <div><span class="muted">ffprobe 探测</span><span>${d.ffprobe_available ? '可用（精确轨道）' : '未安装（轻量解析）'}</span></div>
            <div><span class="muted">主数据库</span><span>${formatBytes(st.db_bytes)}</span></div>
            <div><span class="muted">图片缓存</span><span>${formatBytes(st.cache_bytes)}</span></div>
            <div><span class="muted">日志文件</span><span>${formatBytes(st.logs_bytes)}</span></div>
            <div><span class="muted">备份目录</span><span>${formatBytes(st.backups_bytes)}</span></div>
            ${d.device_model ? `<div><span class="muted">NAS 型号</span><span>${escapeHtml(d.device_model)}</span></div>` : ''}
            ${d.platform_version ? `<div><span class="muted">系统版本</span><span>${escapeHtml(d.platform_version)}</span></div>` : ''}
          </div>
        </div>
      </div>

      <div class="card">
        <h3>最近播放历史</h3>
        ${(d.history || []).length ? `
          <table class="data-table">
            <thead><tr><th>用户</th><th>影片</th><th>协议</th><th>客户端</th><th>流量</th><th>时长</th><th>开始时间</th></tr></thead>
            <tbody>
              ${d.history.slice(0, 15).map((h) => `
                <tr>
                  <td>${escapeHtml(h.username || h.user_id)}</td>
                  <td>${escapeHtml(h.item_title || h.item_id)}</td>
                  <td><span class="badge">${escapeHtml(dict.label('protocols', h.protocol, h.protocol))}</span></td>
                  <td class="muted small">${escapeHtml(h.client_name || '-')}</td>
                  <td>${formatBytes(h.bytes_sent)}</td>
                  <td>${formatDuration(h.duration_watched_sec)}</td>
                  <td class="muted small">${formatTime(h.started_at)}</td>
                </tr>`).join('')}
            </tbody>
          </table>` : '<div class="muted">暂无播放历史</div>'}
      </div>
    `;

    root.querySelectorAll('[data-days]').forEach((b) => {
      b.onclick = () => { dashDays = Number(b.dataset.days); renderDashboard(root); };
    });
    $('#dash-refresh', root).onclick = () => renderDashboard(root);
    $('#dash-scan-all', root).onclick = async () => {
      const r = await api('/api/admin/scan', { method: 'POST' });
      toast(`全部扫描完成：处理 ${r.processed_files} 个文件`);
      renderDashboard(root);
    };
    $('#dash-copy-url', root).onclick = async () => {
      try { await navigator.clipboard.writeText(window.location.origin); toast('已复制地址'); }
      catch { prompt('复制地址：', window.location.origin); }
    };
    $('#dash-gen-plex', root).onclick = async () => {
      const r = await api(`/api/admin/users/${encodeURIComponent(state.user.id)}/plex-token`, { method: 'POST' });
      prompt('已生成 X-Plex-Token（仅显示一次）：', r.token);
    };
    root.querySelectorAll('[data-kill-session]').forEach((b) => {
      b.onclick = async () => {
        await api(`/api/admin/sessions/${encodeURIComponent(b.dataset.killSession)}`, { method: 'DELETE' });
        toast('已断开该会话');
        renderDashboard(root);
      };
    });
  }

  async function renderAlerts(root) {
    let levelFilter = 'all';
    const draw = async () => {
      const alerts = await api(`/api/admin/alerts?level=${levelFilter}&limit=200`);
      root.innerHTML = `
        <div class="page-head">
          <div>
            <h2>警报</h2>
            <div class="page-subtitle">实时捕获扫描异常、备份与维护通知</div>
          </div>
          <div class="inline-controls">
            <select id="al-level">${dict.optionsHtml('alert_levels', levelFilter, { includeMissing: false })}</select>
            <button class="btn" id="al-refresh">刷新</button>
            <button class="btn danger" id="al-clear">清空警报</button>
          </div>
        </div>
        <div class="card">
          ${alerts.length ? alerts.map((a) => `
            <div class="job-row">
              <div>
                ${(() => { const lv = dict.item('alert_levels', a.level); return `<span class="badge ${escapeHtml(lv?.badge || 'info')}">${escapeHtml(lv?.label || String(a.level || '').toUpperCase())}</span>`; })()}
                <span class="badge">${escapeHtml(a.category)}</span>
                <strong style="margin-left:6px">${escapeHtml(a.title)}</strong>
                ${a.detail ? `<div class="muted small" style="margin-top:4px">${escapeHtml(a.detail)}</div>` : ''}
              </div>
              <div class="muted small">${formatTime(a.created_at)}</div>
            </div>`).join('') : '<div class="muted">暂无系统警报</div>'}
        </div>`;
      $('#al-level', root).onchange = (e) => { levelFilter = e.target.value; draw(); };
      $('#al-refresh', root).onclick = draw;
      $('#al-clear', root).onclick = async () => {
        if (!confirm('确认清空所有警报？')) return;
        await api('/api/admin/alerts', { method: 'DELETE' });
        toast('已清空警报'); draw();
      };
    };
    await draw();
  }

  async function renderJobs(root) {
    const data = await api('/api/admin/jobs');
    const otherActive = (data.active_jobs || []).filter((j) => j.job_type !== 'library.scan');
    const jobTypeTitle = (jt) => {
      if (jt === 'library.refresh') return '刷新元数据';
      if (jt === 'library.analyze') return '轨道分析';
      if (jt === 'subtitle.batch') return '批量下载字幕';
      return jt || '后台任务';
    };
    root.innerHTML = `
      <div class="page-head">
        <div>
          <h2>后台作业与转换说明</h2>
          <div class="page-subtitle">实时扫描作业与 Butler 计划任务运行状态</div>
        </div>
        <button class="btn" id="jobs-refresh">刷新</button>
      </div>
      <div class="notice info">
        <strong>纯 Direct Play 零转码架构：</strong>本项目不包含服务端视频转码队列（Conversions）。所有客户端（Infuse / IINA / VLC / Safari）均通过异步 HTTP 206 范围流直连播放原盘画质，在 ARM64 2–4GB QNAP NAS 上实现极低 CPU 与常驻内存占用。
      </div>
      ${otherActive.length ? `
      <div class="card">
        <h3>运行中的其他任务</h3>
        ${otherActive.map((j) => {
          const st = dict.item('job_statuses', j.status);
          const pct = j.total > 0 ? Math.min(100, Math.round((j.processed / j.total) * 100)) : 0;
          return `
            <div class="job-row">
              <div style="flex:1;min-width:220px">
                <div>
                  <strong>${escapeHtml(jobTypeTitle(j.job_type))}</strong>
                  <span class="badge ${escapeHtml(st?.badge || 'accent')}">${escapeHtml(st?.label || j.status)}</span>
                </div>
                <div class="muted small" style="margin-top:4px">${j.processed} / ${j.total}${j.total > 0 ? ` (${pct}%)` : ''}${j.detail ? ` · ${escapeHtml(j.detail)}` : ''}</div>
              </div>
              <div class="job-ops-cell">
                ${j.status === 'paused'
                  ? `<button type="button" class="btn primary small" data-job-id="${escapeHtml(j.job_id)}" data-job-action="resume">继续</button>`
                  : `<button type="button" class="btn small" data-job-id="${escapeHtml(j.job_id)}" data-job-action="pause">暂停</button>`}
                <button type="button" class="btn danger small" data-job-id="${escapeHtml(j.job_id)}" data-job-action="stop">停止</button>
              </div>
            </div>`;
        }).join('')}
      </div>` : ''}
      <div class="card">
        <h3>Butler 计划任务</h3>
        ${(data.scheduled_tasks || []).map((t) => `
          <div class="job-row">
            <div>
              <strong>${escapeHtml(t.label || t.name)}</strong> <code class="small">${escapeHtml(t.name)}</code>
              <div class="muted small">${escapeHtml(t.description)} ${t.last_result ? `· 上次：${escapeHtml(t.last_result)}` : ''}</div>
            </div>
            <button class="btn small" data-run-task="${escapeHtml(t.name)}">立即执行</button>
          </div>`).join('')}
      </div>
      <div class="card">
        <h3>最近扫描任务</h3>
        ${(data.scan_jobs || []).length ? `
          <table class="data-table">
            <thead><tr><th>#</th><th>状态</th><th>媒体库</th><th>进度</th><th>匹配</th><th>失败</th><th>开始时间</th><th>操作</th></tr></thead>
            <tbody>
              ${data.scan_jobs.map((j) => {
                const ctrlJobId = j.job_id || `scan-${j.id}`;
                const st = dict.item('job_statuses', j.status);
                const isRunning = j.status === 'running';
                const isPaused = j.status === 'paused';
                return `
                <tr>
                  <td>${j.id}</td>
                  <td><span class="badge ${escapeHtml(st?.badge || '')}">${escapeHtml(st?.label || j.status)}</span></td>
                  <td>${escapeHtml(j.library_name || j.library_id || '全部媒体库')}</td>
                  <td>
                    <div>${j.processed_files} / ${j.total_files}${j.total_files > 0 ? ` <span class="muted small">(${Math.min(100, Math.round((j.processed_files / j.total_files) * 100))}%)</span>` : ''}</div>
                    ${(isRunning || isPaused) && j.detail ? `<div class="muted small">${escapeHtml(j.detail)}</div>` : ''}
                    ${j.status === 'stopped' && j.error_message ? `<div class="muted small">${escapeHtml(j.error_message)}</div>` : ''}
                  </td>
                  <td>${j.matched_count}</td>
                  <td>${j.failed_count}</td>
                  <td class="muted small">${formatTime(j.started_at)}</td>
                  <td>
                    ${(isRunning || isPaused) ? `
                      <div class="job-ops-cell">
                        ${isPaused
                          ? `<button type="button" class="btn primary small" data-job-id="${escapeHtml(ctrlJobId)}" data-job-action="resume">继续</button>`
                          : `<button type="button" class="btn small" data-job-id="${escapeHtml(ctrlJobId)}" data-job-action="pause">暂停</button>`}
                        <button type="button" class="btn danger small" data-job-id="${escapeHtml(ctrlJobId)}" data-job-action="stop">停止</button>
                      </div>` : '<span class="muted small">—</span>'}
                  </td>
                </tr>`;
              }).join('')}
            </tbody>
          </table>` : '<div class="muted">暂无扫描记录</div>'}
      </div>`;
    $('#jobs-refresh', root).onclick = () => renderJobs(root);
    root.querySelectorAll('[data-job-action]').forEach((b) => {
      b.onclick = async () => {
        const jobId = b.dataset.jobId;
        const action = b.dataset.jobAction;
        if (!jobId || !action) return;
        b.disabled = true;
        try {
          await api(`/api/admin/jobs/${encodeURIComponent(jobId)}/${action}`, { method: 'POST' });
          const msg = action === 'pause' ? '已请求暂停任务' : (action === 'resume' ? '已恢复任务运行' : '已请求停止任务');
          toast(msg);
          setTimeout(() => renderJobs(root), 150);
        } catch (e) {
          toast(e.message || '操作失败', false);
          b.disabled = false;
        }
      };
    });
    root.querySelectorAll('[data-run-task]').forEach((b) => {
      b.onclick = async () => {
        try {
          const r = await api(`/api/admin/tasks/${encodeURIComponent(b.dataset.runTask)}/run`, { method: 'POST' });
          toast(r.result || '执行完成');
          renderJobs(root);
        } catch (e) { toast(e.message, false); }
      };
    });
  }

  window.QnapStatus = { renderDashboard, renderAlerts, renderJobs };
})();
