(() => {
  const { $, escapeHtml, toast, api, state, dict, confirmDialog } = window.QI;

  function advToggleHtml() {
    return `<button class="btn small ${state.showAdvanced ? 'primary' : ''}" id="toggle-adv-btn">${state.showAdvanced ? '隐藏高级' : '显示高级'}</button>`;
  }

  function bindAdvToggle(root) {
    const b = $('#toggle-adv-btn', root);
    if (b) {
      b.onclick = () => {
        state.showAdvanced = !state.showAdvanced;
        localStorage.setItem('qnap_media_hub_adv', state.showAdvanced ? '1' : '0');
        b.classList.toggle('primary', state.showAdvanced);
        b.textContent = state.showAdvanced ? '隐藏高级' : '显示高级';
        root.querySelectorAll('.card').forEach((card) => {
          card.classList.toggle('show-advanced', state.showAdvanced);
        });
      };
    }
  }

  async function savePatch(current, patch) {
    const merged = Object.assign({}, current, patch);
    const saved = await api('/api/admin/settings', { method: 'PUT', body: JSON.stringify(merged) });
    if (saved && typeof saved === 'object') Object.assign(current, saved);
    if (saved.friendly_name && saved.friendly_name.trim()) {
      state.serverName = saved.friendly_name.trim();
      const el = $('#topbar-server-name');
      if (el) el.textContent = state.serverName;
    }
    toast('设置已保存');
    return saved;
  }

  function settingShell(root, title, subtitle, innerHtml, { hasSave = true, extraHead = '' } = {}) {
    root.innerHTML = `
      <div class="page-head">
        <div>
          <h2>${escapeHtml(title)}</h2>
          <div class="page-subtitle">${escapeHtml(subtitle)}</div>
        </div>
        <div class="inline-controls">${extraHead}${advToggleHtml()}</div>
      </div>
      <div class="card ${state.showAdvanced ? 'show-advanced' : ''}">
        <form id="srv-set-form">
          ${innerHtml}
          ${hasSave ? `<div class="actions end" style="margin-top:16px"><button type="submit" class="btn primary">保存更改</button></div>` : ''}
        </form>
      </div>`;
  }

  async function renderGeneral(root) {
    const [s, upd] = await Promise.all([
      api('/api/admin/settings'),
      api('/api/admin/updater/status').catch(() => null),
    ]);
    const verBanner = upd ? `
      <div class="notice ${upd.update_available ? 'ok' : 'info'}" style="display:flex;align-items:center;justify-content:space-between;gap:12px;margin-bottom:12px">
        <div>
          当前版本：<code>v${escapeHtml(upd.current_version)}</code>${upd.git_sha ? ` <span class="muted small">(${escapeHtml(upd.git_sha)})</span>` : ''}
          ${upd.update_available && upd.latest_release ? ` · <span class="badge ok">发现新版本 v${escapeHtml(upd.latest_release.version)}</span>` : ' · <span class="muted small">可前往系统更新页检查 GitHub 新版本</span>'}
        </div>
        <button type="button" class="btn small ${upd.update_available ? 'primary' : ''}" id="btn-goto-updates">前往系统更新</button>
      </div>` : '';
    settingShell(root, '常规', '服务器显示名称、日志级别与诊断轮转设置', `
      ${verBanner}
      <div class="setting-row">
        <div class="setting-info"><strong>友好名称</strong><div class="muted small">在 Infuse、Plex 客户端、GDM 发现与顶栏中显示的名称（留空使用 config.toml 默认值）</div></div>
        <div class="setting-control"><input id="s-friendly" value="${escapeHtml(s.friendly_name || '')}" placeholder="例如：客厅 QNAP 影院"></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>启用调试日志 (Debug)</strong><div class="muted small">记录更详细的 HTTP、扫描与刮削调试日志（实时推送至「控制台」）</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-debug" ${s.log_debug ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>启用详尽日志 (Verbose)</strong><div class="muted small">排查极端兼容性问题时临时开启</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-verbose" ${s.log_verbose ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>日志文件轮转保留数</strong><div class="muted small">单文件超过 5MB 自动轮转，存放于 <code>data/logs/</code>（绝不写 QTS /tmp）</div></div>
        <div class="setting-control narrow"><input type="number" min="1" max="20" id="s-logfiles" value="${s.log_max_files || 5}"></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>启用可选 ffprobe 精准轨道探测</strong><div class="muted small">自动发现宿主机的 ffprobe 提取 HDR10/DV/声道与章节信息；缺失时平滑降级轻量解析</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-ffprobe" ${s.enable_ffprobe !== false ? 'checked' : ''}> 开启</label></div>
      </div>`);
    bindAdvToggle(root);
    const gotoUpd = $('#btn-goto-updates', root);
    if (gotoUpd) gotoUpd.onclick = () => { location.hash = '#!/settings/server/updates'; };
    $('#srv-set-form', root).onsubmit = async (e) => {
      e.preventDefault();
      await savePatch(s, {
        friendly_name: $('#s-friendly', root).value.trim(),
        log_debug: $('#s-debug', root).checked,
        log_verbose: $('#s-verbose', root).checked,
        log_max_files: Number($('#s-logfiles', root).value || 5),
        enable_ffprobe: $('#s-ffprobe', root).checked,
      });
    };
  }

  async function renderRemoteAccess(root) {
    const s = await api('/api/admin/settings');
    settingShell(root, '远程访问', '零云端外网直连配置（反向代理 / DDNS / 端口映射自检，无 plex.tv Relay）', `
      <div id="remote-check-box" class="notice info">点击右上角「检测连通性」可实时探测局域网地址与公网 URL 可达性。</div>
      <div class="setting-row">
        <div class="setting-info"><strong>标记已启用远程访问</strong><div class="muted small">用于仪表盘状态指示与自定义访问入口管理</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-rem-en" ${s.remote_access_enabled ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>公网访问 URL</strong><div class="muted small">如 <code>https://nas.example.com:8620</code>（推荐前置 Caddy/Nginx/Cloudflare Tunnel）</div></div>
        <div class="setting-control"><input id="s-pub-url" value="${escapeHtml(s.public_url || '')}" placeholder="https://your-ddns:8620"></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>手动指定公网端口</strong><div class="muted small">0 表示与监听端口一致</div></div>
        <div class="setting-control narrow"><input type="number" min="0" max="65535" id="s-pub-port" value="${s.public_port || 0}"></div>
      </div>`, { extraHead: `<button type="button" class="btn small" id="btn-test-remote">检测连通性</button>` });
    bindAdvToggle(root);
    $('#btn-test-remote', root).onclick = async () => {
      const box = $('#remote-check-box', root);
      box.textContent = '正在检测…';
      try {
        const r = await api('/api/admin/network/test-remote', { method: 'POST' });
        const pc = r.public_check || {};
        box.className = `notice ${pc.reachable ? 'ok' : 'info'}`;
        box.innerHTML = `局域网直连：<code>${escapeHtml(r.local_url)}</code> · 公网自检：${pc.configured === false ? '未配置公网 URL' : pc.reachable ? `连通正常（HTTP ${pc.status}，${pc.latency_ms} ms）` : `不可达（${escapeHtml(pc.error || pc.status || '超时')}）`}`;
      } catch (e) { box.textContent = e.message; }
    };
    $('#srv-set-form', root).onsubmit = async (e) => {
      e.preventDefault();
      await savePatch(s, {
        remote_access_enabled: $('#s-rem-en', root).checked,
        public_url: $('#s-pub-url', root).value.trim(),
        public_port: Number($('#s-pub-port', root).value || 0),
      });
    };
  }

  async function renderAgents(root) {
    const s = await api('/api/admin/settings');
    const rs = s.plex_ratings_source || 'auto';
    const so = s.plex_show_ordering || 'tmdbAiring';
    settingShell(root, '元数据代理', 'Plex 默认刮削服务（Plex Movie / Plex Series）、TMDB API 与本地 NFO 优先级', `
      <div id="agent-test-box" class="notice info">优先级：本地 NFO/海报 → Plex 默认刮削（已配置 Token/提供端） → TMDB API v3 → 公共兜底刮削。</div>
      <div class="setting-group-head" style="margin:12px 0 6px;font-weight:600;color:var(--accent)">Plex 默认刮削服务（Plex Movie / Plex Series）</div>
      <div class="setting-row">
        <div class="setting-info"><strong>启用 Plex 默认刮削服务</strong><div class="muted small">对接 <code>tv.plex.provider.metadata</code> 自描述协议（仅支持自有 Token 或兼容提供端，未配置时自动平滑回退）</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-plex-en" ${s.plex_metadata_enabled !== false ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>Plex Metadata Token</strong><div class="muted small">填写自有 <code>X-Plex-Token</code>；留空时自动回退下方 TMDB / 公开源</div></div>
        <div class="setting-control"><input type="password" id="s-plex-tok" value="${escapeHtml(s.plex_metadata_token || '')}" placeholder="可选，自有 X-Plex-Token"></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>Plex Metadata Provider URL</strong><div class="muted small">默认官方地址 <code>https://metadata.provider.plex.tv</code>，也可填写自建兼容提供端（自定义地址允许无 Token）</div></div>
        <div class="setting-control"><input id="s-plex-url" value="${escapeHtml(s.plex_metadata_url || 'https://metadata.provider.plex.tv')}" placeholder="https://metadata.provider.plex.tv"></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>默认国家/地区 (X-Plex-Country)</strong><div class="muted small">如 CN / US / JP / HK / TW</div></div>
        <div class="setting-control">
          <select id="s-plex-country">${dict.optionsHtml('countries', s.plex_metadata_country || 'CN')}</select>
        </div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>默认评分来源</strong><div class="muted small">按 Plex <code>ratingsSource</code> 优先级选取影片评分</div></div>
        <div class="setting-control">
          <select id="s-plex-ratings">${dict.optionsHtml('ratings_sources', rs)}</select>
        </div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>默认剧集排序 (showOrdering)</strong><div class="muted small">传递给 metadata provider 的 <code>episodeOrder</code></div></div>
        <div class="setting-control">
          <select id="s-plex-ordering">${dict.optionsHtml('show_orderings', so)}</select>
        </div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>使用原始片名</strong><div class="muted small">优先展示影片原语种标题（<code>useOriginalTitle</code>）</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-plex-orig-title" ${s.plex_use_original_title ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>优先本地化海报/背景</strong><div class="muted small">按语言偏好挑选本地化海报与背景图（<code>localizedArtwork</code>）</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-plex-loc-art" ${s.plex_localized_artwork !== false ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>包含成人内容</strong><div class="muted small">搜索匹配时是否包含成人条目（<code>includeAdultContent</code>）</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-plex-adult" ${s.plex_include_adult ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-group-head" style="margin:18px 0 6px;font-weight:600;color:var(--muted)">回退刮削源与字幕服务</div>
      <div class="setting-row">
        <div class="setting-info"><strong>TMDB API Key (v3)</strong><div class="muted small">可选，作为 Plex 刮削未配置时的回退源</div></div>
        <div class="setting-control"><input id="s-tmdb-key" value="${escapeHtml(s.tmdb_api_key || '')}"></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>刮削语言</strong><div class="muted small">默认 zh-CN</div></div>
        <div class="setting-control">
          <select id="s-lang">${dict.optionsHtml('scrape_languages', s.language || 'zh-CN')}</select>
        </div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>TMDB API Base URL</strong></div>
        <div class="setting-control"><input id="s-tmdb-api" value="${escapeHtml(s.tmdb_api_base || 'https://api.themoviedb.org/3')}"></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>TMDB 图片 CDN Base URL</strong></div>
        <div class="setting-control"><input id="s-tmdb-img" value="${escapeHtml(s.tmdb_image_base || 'https://image.tmdb.org/t/p')}"></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>优先读取本地媒体资源</strong><div class="muted small">优先使用影片目录内的 .nfo、poster.jpg、fanart.jpg</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-local-assets" ${s.prefer_local_assets !== false ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>保存/修正元数据时自动回写 NFO</strong><div class="muted small">默认关闭；开启后在编辑元数据或修复匹配成功时自动写出 Kodi 兼容 .nfo 到媒体目录</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-write-nfo" ${s.write_nfo_on_save ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>导出 NFO 时同步写入本地海报/背景图</strong><div class="muted small">默认关闭；开启后导出 NFO 时一并写入 poster.jpg / fanart.jpg / thumb.jpg</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-write-art" ${s.write_artwork_on_export ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>无 Key 时启用公共元数据兜底</strong><div class="muted small">使用 TVmaze / IMDb 公开建议接口辅助搜索</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-pub-fb" ${s.enable_public_fallback !== false ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>OpenSubtitles API Key（可选）</strong><div class="muted small">留空时仍默认启用免 Key 的迅雷 / 射手精确 Hash 与 SubtitleCat 字幕搜索</div></div>
        <div class="setting-control"><input type="password" id="s-os-key" value="${escapeHtml(s.opensubtitles_api_key || '')}" placeholder="可选，在 opensubtitles.com 获取"></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>伪射手 Assrt Token（可选）</strong><div class="muted small">配置后可额外检索国内中文字幕聚合库</div></div>
        <div class="setting-control"><input type="password" id="s-assrt-tok" value="${escapeHtml(s.assrt_token || '')}" placeholder="可选，在 assrt.net 获取"></div>
      </div>`, { extraHead: `<div class="inline-controls"><button type="button" class="btn small" id="btn-test-plex">测试 Plex 刮削</button><button type="button" class="btn small" id="btn-test-agent">测试代理连通</button></div>` });
    bindAdvToggle(root);
    const collectPatch = () => ({
      plex_metadata_enabled: $('#s-plex-en', root).checked,
      plex_metadata_token: $('#s-plex-tok', root).value.trim(),
      plex_metadata_url: $('#s-plex-url', root).value.trim() || 'https://metadata.provider.plex.tv',
      plex_metadata_country: ($('#s-plex-country', root).value.trim() || 'CN').toUpperCase(),
      plex_ratings_source: $('#s-plex-ratings', root).value || 'auto',
      plex_show_ordering: $('#s-plex-ordering', root).value || 'tmdbAiring',
      plex_use_original_title: $('#s-plex-orig-title', root).checked,
      plex_localized_artwork: $('#s-plex-loc-art', root).checked,
      plex_include_adult: $('#s-plex-adult', root).checked,
      tmdb_api_key: $('#s-tmdb-key', root).value.trim(),
      language: $('#s-lang', root).value.trim() || 'zh-CN',
      tmdb_api_base: $('#s-tmdb-api', root).value.trim() || 'https://api.themoviedb.org/3',
      tmdb_image_base: $('#s-tmdb-img', root).value.trim() || 'https://image.tmdb.org/t/p',
      prefer_local_assets: $('#s-local-assets', root).checked,
      write_nfo_on_save: $('#s-write-nfo', root).checked,
      write_artwork_on_export: $('#s-write-art', root).checked,
      enable_public_fallback: $('#s-pub-fb', root).checked,
      opensubtitles_api_key: $('#s-os-key', root).value.trim(),
      assrt_token: $('#s-assrt-tok', root).value.trim(),
    });
    const runAgentTest = async (url, pendingText) => {
      const box = $('#agent-test-box', root);
      box.className = 'notice info';
      box.textContent = pendingText;
      try {
        await savePatch(s, collectPatch());
        const r = await api(url, { method: 'POST' });
        box.className = `notice ${r.ok ? 'ok' : ''}`;
        box.textContent = r.message || (r.ok ? '连通正常' : '连接失败');
      } catch (e) { box.className = 'notice'; box.textContent = e.message; }
    };
    $('#btn-test-plex', root).onclick = () => runAgentTest('/api/admin/network/test-agent?target=plex', '正在保存配置并测试 Plex 默认刮削服务连通性…');
    $('#btn-test-agent', root).onclick = () => runAgentTest('/api/admin/network/test-agent', '正在保存配置并测试代理连通性…');
    $('#srv-set-form', root).onsubmit = async (e) => {
      e.preventDefault();
      await savePatch(s, collectPatch());
    };
  }

  async function renderLibrarySettings(root) {
    const s = await api('/api/admin/settings');
    settingShell(root, '媒体库', '扫描策略、回收站、删除保护与自定义忽略规则', `
      <div class="setting-row">
        <div class="setting-info"><strong>定时扫描间隔（分钟）</strong><div class="muted small">0 表示关闭定时扫描（保护机械硬盘休眠）</div></div>
        <div class="setting-control narrow"><input type="number" min="0" id="s-scan-iv" value="${s.scan_interval_minutes || 0}"></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>检测到变化时自动扫描</strong><div class="muted small">配合各媒体库「实时目录监听」开关使用</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-auto-scan" ${s.auto_scan_on_change ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>变更时仅执行局部扫描</strong></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-part-scan" ${s.partial_scan_on_change !== false ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>每次扫描后自动清空回收站</strong><div class="muted small">关闭时，缺失文件将先进入软删除回收站（适合外接硬盘临时离线场景）</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-auto-trash" ${s.auto_empty_trash !== false ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>允许从磁盘删除媒体文件</strong><div class="muted small">安全防护开关，默认关闭避免误删</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-allow-del" ${s.allow_media_deletion ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>自动标记已看阈值 (%)</strong><div class="muted small">Jellyfin / Plex 播放进度超过该百分比自动标记已看</div></div>
        <div class="setting-control narrow"><input type="number" min="50" max="99" id="s-watched-pct" value="${s.watched_threshold_percent || 90}"></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>追加自定义忽略规则（每行一条）</strong><div class="muted small">内置 <code>.@__thumb</code>、<code>@Recycle</code>、<code>#recycle</code>、<code>@Recently-Snapshot</code> 强制永久过滤，不可关闭</div></div>
        <div class="setting-control"><textarea id="s-ignores" placeholder="例如：\n*sample*\nextras\n预告片">${escapeHtml(s.custom_ignore_patterns || '')}</textarea></div>
      </div>`);
    bindAdvToggle(root);
    $('#srv-set-form', root).onsubmit = async (e) => {
      e.preventDefault();
      await savePatch(s, {
        scan_interval_minutes: Number($('#s-scan-iv', root).value || 0),
        auto_scan_on_change: $('#s-auto-scan', root).checked,
        partial_scan_on_change: $('#s-part-scan', root).checked,
        auto_empty_trash: $('#s-auto-trash', root).checked,
        allow_media_deletion: $('#s-allow-del', root).checked,
        watched_threshold_percent: Number($('#s-watched-pct', root).value || 90),
        custom_ignore_patterns: $('#s-ignores', root).value,
      });
    };
  }

  async function renderNetwork(root) {
    const s = await api('/api/admin/settings');
    settingShell(root, '网络', 'GDM 局域网发现、HTTP 代理与局域网段配置', `
      <div class="setting-row">
        <div class="setting-info"><strong>开启 Plex GDM 局域网广播发现 (UDP 32414)</strong><div class="muted small">允许局域网内 Plex 兼容客户端自动发现本服务器</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-gdm" ${s.gdm_enabled ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>出站 HTTP / SOCKS5 代理</strong><div class="muted small">供 TMDB 刮削与代理测速使用（如 <code>http://127.0.0.1:7890</code>）</div></div>
        <div class="setting-control"><input id="s-http-proxy" value="${escapeHtml(s.http_proxy || '')}" placeholder="http://127.0.0.1:7890"></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>局域网网段 (LAN Networks)</strong><div class="muted small">逗号分隔 CIDR，对齐 Plex <code>LanNetworksBandwidth</code></div></div>
        <div class="setting-control"><input id="s-lan" value="${escapeHtml(s.lan_networks || '')}"></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>自定义服务器访问 URL</strong><div class="muted small">逗号分隔，用于通知客户端直连地址</div></div>
        <div class="setting-control"><input id="s-custom-conn" value="${escapeHtml(s.custom_connections || '')}" placeholder="http://192.168.1.10:8620"></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>允许免鉴权网段 (慎用)</strong><div class="muted small">默认留空，推荐始终启用 Token 鉴权</div></div>
        <div class="setting-control"><input id="s-no-auth" value="${escapeHtml(s.allowed_networks_no_auth || '')}"></div>
      </div>`);
    bindAdvToggle(root);
    $('#srv-set-form', root).onsubmit = async (e) => {
      e.preventDefault();
      await savePatch(s, {
        gdm_enabled: $('#s-gdm', root).checked,
        http_proxy: $('#s-http-proxy', root).value.trim(),
        lan_networks: $('#s-lan', root).value.trim(),
        custom_connections: $('#s-custom-conn', root).value.trim(),
        allowed_networks_no_auth: $('#s-no-auth', root).value.trim(),
      });
    };
  }

  async function renderLanguages(root) {
    const s = await api('/api/admin/settings');
    settingShell(root, '语言', '全局默认音轨、字幕偏好与自动选择规则', `
      <div class="setting-row">
        <div class="setting-info"><strong>自动选择音轨与字幕</strong></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-auto-aud" ${s.auto_select_audio !== false ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>首选音轨语言</strong></div>
        <div class="setting-control">
          <select id="s-aud-lang">${dict.optionsHtml('media_languages', s.default_audio_language || 'zh')}</select>
        </div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>首选字幕语言</strong></div>
        <div class="setting-control">
          <select id="s-sub-lang">${dict.optionsHtml('media_languages', s.default_subtitle_language || 'zh')}</select>
        </div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>默认字幕模式</strong></div>
        <div class="setting-control">
          <select id="s-sub-mode">${dict.optionsHtml('subtitle_modes', String(s.default_subtitle_mode ?? 1))}</select>
        </div>
      </div>`);
    bindAdvToggle(root);
    $('#srv-set-form', root).onsubmit = async (e) => {
      e.preventDefault();
      await savePatch(s, {
        auto_select_audio: $('#s-auto-aud', root).checked,
        default_audio_language: $('#s-aud-lang', root).value.trim() || 'zh',
        default_subtitle_language: $('#s-sub-lang', root).value.trim() || 'zh',
        default_subtitle_mode: Number($('#s-sub-mode', root).value),
      });
    };
  }

  async function renderButler(root) {
    const [s, tasks] = await Promise.all([api('/api/admin/settings'), api('/api/admin/tasks')]);
    settingShell(root, '计划任务 (Butler)', '每日夜间维护窗口及自动备份/优化/清理策略', `
      <div class="setting-row">
        <div class="setting-info"><strong>维护窗口起始小时 (0–23)</strong></div>
        <div class="setting-control narrow"><input type="number" min="0" max="23" id="s-b-start" value="${s.butler_start_hour ?? 2}"></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>维护窗口结束小时 (0–23)</strong></div>
        <div class="setting-control narrow"><input type="number" min="0" max="23" id="s-b-end" value="${s.butler_end_hour ?? 5}"></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>自动热备份数据库</strong><div class="muted small">使用 SQLite <code>VACUUM INTO</code> 备份至 <code>data/db/backups/</code></div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-b-bak" ${s.butler_backup_db !== false ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>保留历史备份份数</strong></div>
        <div class="setting-control narrow"><input type="number" min="1" max="30" id="s-b-keep" value="${s.butler_backup_keep || 4}"></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>自动优化数据库 (PRAGMA optimize)</strong></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-b-opt" ${s.butler_optimize_db !== false ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>自动清空回收站</strong></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-b-trash" ${s.butler_empty_trash !== false ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>自动清理过期缩略图缓存 (30天)</strong></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-b-thumb" ${s.butler_cleanup_thumbs !== false ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>每 5 分钟回收过期播放会话</strong></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-b-ses" ${s.butler_cleanup_sessions !== false ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>窗口内定期刷新未锁定条目元数据</strong></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-b-meta" ${s.butler_refresh_metadata ? 'checked' : ''}> 开启</label></div>
      </div>`);
    bindAdvToggle(root);
    $('#srv-set-form', root).onsubmit = async (e) => {
      e.preventDefault();
      await savePatch(s, {
        butler_start_hour: Number($('#s-b-start', root).value || 2),
        butler_end_hour: Number($('#s-b-end', root).value || 5),
        butler_backup_db: $('#s-b-bak', root).checked,
        butler_backup_keep: Number($('#s-b-keep', root).value || 4),
        butler_optimize_db: $('#s-b-opt', root).checked,
        butler_empty_trash: $('#s-b-trash', root).checked,
        butler_cleanup_thumbs: $('#s-b-thumb', root).checked,
        butler_cleanup_sessions: $('#s-b-ses', root).checked,
        butler_refresh_metadata: $('#s-b-meta', root).checked,
      });
    };

    const taskCard = document.createElement('div');
    taskCard.className = 'card';
    taskCard.innerHTML = `<h3>立即执行维护任务</h3>` + tasks.map((t) => `
      <div class="job-row">
        <div><strong>${escapeHtml(t.label || t.name)}</strong><div class="muted small">${escapeHtml(t.description)} ${t.last_result ? `· 上次：${escapeHtml(t.last_result)}` : ''}</div></div>
        <button class="btn small" data-run-task="${escapeHtml(t.name)}">立即运行</button>
      </div>`).join('');
    root.appendChild(taskCard);
    taskCard.querySelectorAll('[data-run-task]').forEach((b) => {
      b.onclick = async () => {
        try {
          const r = await api(`/api/admin/tasks/${encodeURIComponent(b.dataset.runTask)}/run`, { method: 'POST' });
          toast(r.result || '已完成'); renderButler(root);
        } catch (err) { toast(err.message, false); }
      };
    });
  }

  async function renderExtras(root) {
    const s = await api('/api/admin/settings');
    settingShell(root, '花絮与合集', '自动系列合集聚合与本地花絮检测选项', `
      <div class="setting-row">
        <div class="setting-info"><strong>自动生成合集</strong><div class="muted small">扫描 NFO <code>&lt;set&gt;</code> 与 TMDB <code>belongs_to_collection</code> 时自动聚合</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-ac-en" ${s.auto_collections_enabled !== false ? 'checked' : ''}> 开启</label></div>
      </div>
      <div class="setting-row adv-only">
        <div class="setting-info"><strong>合集最小影片数量</strong><div class="muted small">达到该数量时在合集视图中聚合展示</div></div>
        <div class="setting-control narrow"><input type="number" min="1" max="20" id="s-ac-min" value="${s.min_collection_size || 1}"></div>
      </div>
      <div class="setting-row">
        <div class="setting-info"><strong>识别本地花絮目录</strong><div class="muted small">扫描时识别本地 Trailers / Featurettes 辅助素材标记</div></div>
        <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="s-ext" ${s.detect_local_extras !== false ? 'checked' : ''}> 开启</label></div>
      </div>`);
    bindAdvToggle(root);
    $('#srv-set-form', root).onsubmit = async (e) => {
      e.preventDefault();
      await savePatch(s, {
        auto_collections_enabled: $('#s-ac-en', root).checked,
        min_collection_size: Number($('#s-ac-min', root).value || 1),
        detect_local_extras: $('#s-ext', root).checked,
      });
    };
  }

  function renderDirectPlayInfo(root) {
    root.innerHTML = `
      <div class="page-head">
        <div>
          <h2>转码器与 DLNA（架构说明）</h2>
          <div class="page-subtitle">为何 QnapMediaHub 坚持纯 Direct Play 零转码设计</div>
        </div>
      </div>
      <div class="card">
        <h3>纯直连零转码 (Zero-Transcode Direct Play)</h3>
        <p class="muted" style="line-height:1.7">
          ARM64 QNAP NAS 通常配备 2–4 GB 内存与较弱 CPU，服务端软件转码会迅速拉满 CPU、消耗大量内存并在 QTS 上产生数十 GB 临时分片。
          而 Apple 生态的 <strong>Infuse</strong> 以及桌面端 <strong>IINA / VLC / MPV</strong> 原生支持 4K Remux、HEVC 10-bit、杜比视界、TrueHD、DTS-HD 与 ASS 特效字幕的本地硬解播放。
        </p>
        <div class="kv-grid small" style="margin-top:12px">
          <div><span class="muted">转码器 (Transcoder)</span><span class="badge ok">已禁用 · 纯直连 206 流</span></div>
          <div><span class="muted">优化版本 (Optimized Versions)</span><span class="badge">不需要预转码副本</span></div>
          <div><span class="muted">DLNA / UPnP 服务端</span><span class="badge">推荐使用 Jellyfin / Plex 协议直连</span></div>
          <div><span class="muted">Live TV & DVR / 旧版插件</span><span class="badge">不捆绑闭源与 Python 2.7 包袱</span></div>
        </div>
      </div>
      <div class="card">
        <h3>推荐客户端连接方式</h3>
        <div class="kv-grid small">
          <div><span class="muted">iOS / iPadOS / macOS / Apple TV</span><strong>Infuse Direct Mode（Jellyfin 或 Emby 协议）</strong></div>
          <div><span class="muted">Plex 兼容客户端</span><strong>原生 Plex API（XML/JSON + X-Plex-Token）</strong></div>
          <div><span class="muted">浏览器在线观看</span><strong>MP4 / H.264 / AAC 原生直连 + 外挂 SRT 自动转 VTT</strong></div>
        </div>
      </div>`;
  }

  let updatePollTimer = null;
  let reconnectTimer = null;

  function clearUpdateTimers() {
    if (updatePollTimer) { clearInterval(updatePollTimer); updatePollTimer = null; }
    if (reconnectTimer) { clearInterval(reconnectTimer); reconnectTimer = null; }
  }

  async function renderUpdates(root) {
    clearUpdateTimers();
    window.QnapApp?.registerRouteCleanup?.(clearUpdateTimers);
    const [s, status0] = await Promise.all([
      api('/api/admin/settings'),
      api('/api/admin/updater/status'),
    ]);
    let st = status0;
    let logOpen = false;
    let logContent = '';
    let logLoading = false;
    let releaseNotesOpen = null;
    const EMPTY_LOG_HINT = '（暂无执行日志：完成检查更新或一键升级后会在此记录运行过程）';

    const phaseLabel = (p) => ({
      idle: '空闲',
      checking: '检查中',
      downloading: '下载中',
      verifying: '校验中',
      backing_up: '备份数据库',
      installing: '安装重启中',
      ready: '已就绪',
      failed: '失败',
    }[p] || p || '空闲');

    const renderReleaseNotesHtml = (raw) => {
      const fmtInline = (escaped) => escaped
        .replace(/`([^`]+)`/g, '<code>$1</code>')
        .replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>')
        .replace(/(https:\/\/[^\s<)"'&]+)/g, '<a href="$1" target="_blank" rel="noopener noreferrer">$1</a>');
      const lines = String(raw || '').replace(/\r\n/g, '\n').split('\n');
      const out = [];
      let inList = false;
      const closeList = () => {
        if (inList) { out.push('</ul>'); inList = false; }
      };
      for (const rawLine of lines) {
        const line = rawLine.trim();
        if (!line) {
          closeList();
          continue;
        }
        const headingMatch = line.match(/^#{2,4}\s+(.+)$/);
        if (headingMatch) {
          closeList();
          out.push(`<div class="rn-heading">${fmtInline(escapeHtml(headingMatch[1]))}</div>`);
          continue;
        }
        const itemMatch = line.match(/^[-*]\s+(.+)$/);
        if (itemMatch) {
          if (!inList) { out.push('<ul class="rn-list">'); inList = true; }
          out.push(`<li>${fmtInline(escapeHtml(itemMatch[1]))}</li>`);
          continue;
        }
        closeList();
        out.push(`<p class="rn-p">${fmtInline(escapeHtml(line))}</p>`);
      }
      closeList();
      return out.join('');
    };

    const renderStatusCard = (data) => {
      const rel = data.latest_release;
      const isBusy = ['checking', 'downloading', 'verifying', 'backing_up'].includes(data.phase);
      const isInstalling = data.phase === 'installing';
      const hasFile = Boolean(data.downloaded_file);
      const pct = Math.min(100, Math.max(0, Number(data.progress_percent || 0)));
      const qtsBadge = data.qts && data.qts.is_qts
        ? `<span class="badge ok">QNAP QTS</span>`
        : `<span class="badge">独立部署（非 QTS）</span>`;
      const updateBadge = data.update_available
        ? `<span class="badge ok">有可用更新</span>`
        : `<span class="badge">${escapeHtml(phaseLabel(data.phase))}</span>`;
      const lastInst = data.last_install_state;
      const fmtBytes = window.QI.formatBytes || ((n) => `${n} B`);
      const fmtTime = window.QI.formatTime || ((t) => t || '-');

      return `
        <div class="card" id="updater-status-card">
          <div style="display:flex;align-items:center;justify-content:space-between;gap:12px;flex-wrap:wrap;margin-bottom:12px">
            <div style="display:flex;align-items:center;gap:8px;flex-wrap:wrap">
              <strong>当前版本：<code>v${escapeHtml(data.current_version)}</code></strong>
              ${data.git_sha ? `<span class="muted small">(${escapeHtml(data.git_sha)})</span>` : ''}
              ${qtsBadge}
              ${updateBadge}
            </div>
            <div class="inline-controls">
              <button type="button" class="btn small" id="btn-upd-check" ${isBusy || isInstalling ? 'disabled' : ''}>立即检查更新</button>
              <button type="button" class="btn small primary" id="btn-upd-install" ${!rel || isBusy || isInstalling ? 'disabled' : ''}>
                ${data.qts && data.qts.is_qts ? '一键下载并安装' : '下载并校验更新包'}
              </button>
              ${hasFile ? `<button type="button" class="btn small" id="btn-upd-download">下载 .qpkg 文件</button>` : ''}
              <button type="button" class="btn small" id="btn-upd-log">${logOpen ? '收起执行日志' : '查看执行日志'}</button>
            </div>
          </div>

          ${data.message ? `<div class="notice ${data.phase === 'failed' ? 'err' : (data.update_available || data.phase === 'ready' || isInstalling ? 'ok' : 'info')}" style="margin-bottom:12px">${escapeHtml(data.message)}</div>` : ''}

          ${isBusy ? `
            <div style="margin-bottom:12px">
              <div style="height:8px;background:rgba(255,255,255,0.08);border-radius:999px;overflow:hidden">
                <div style="height:100%;width:${pct}%;background:var(--accent);transition:width .25s ease"></div>
              </div>
              <div class="muted small" style="margin-top:6px">
                ${escapeHtml(phaseLabel(data.phase))} · ${pct}%
                ${data.total_bytes > 0 ? ` (${escapeHtml(fmtBytes(data.downloaded_bytes))} / ${escapeHtml(fmtBytes(data.total_bytes))})` : ''}
              </div>
            </div>` : ''}

          ${isInstalling ? `
            <div class="notice info" id="upd-reconnect-tip" style="margin-bottom:12px">
              服务正在重启完成升级，恢复后页面将自动刷新…
            </div>` : ''}

          <div class="kv-grid small" style="margin-bottom:12px">
            <div><span class="muted">更新渠道</span><strong>${data.channel === 'prerelease' ? '包含预发布版本 (All Releases)' : '正式版本 (Latest Releases)'}</strong></div>
            <div><span class="muted">GitHub 仓库</span><code>${escapeHtml(data.github_repo || 'lubezhang/qnap-media-hub')}</code></div>
            <div><span class="muted">上次检查时间</span><span>${escapeHtml(data.last_checked_at ? fmtTime(data.last_checked_at) : '尚未检查')}</span></div>
            <div><span class="muted">GitHub 最新版本</span><span>${rel ? `<code>v${escapeHtml(rel.version)}</code> (${escapeHtml(rel.tag_name)})` : '未知'}</span></div>
            ${rel && rel.published_at ? `<div><span class="muted">发布时间</span><span>${escapeHtml(fmtTime(rel.published_at))}</span></div>` : ''}
            ${rel ? `<div><span class="muted">更新包</span><code>${escapeHtml(rel.asset_name)}</code> (${escapeHtml(fmtBytes(rel.asset_size))})</div>` : ''}
            ${data.downloaded_sha256 ? `<div style="grid-column:1 / -1"><span class="muted">已校验 SHA-256</span><code style="word-break:break-all">${escapeHtml(data.downloaded_sha256)}</code></div>` : ''}
          </div>

          ${rel && rel.body ? (() => {
            const notesOpen = releaseNotesOpen === null ? Boolean(data.update_available) : releaseNotesOpen;
            return `
            <details id="upd-release-notes" ${notesOpen ? 'open' : ''} style="margin-top:8px">
              <summary class="small" style="cursor:pointer;color:var(--accent)">版本更新说明（Release Notes）</summary>
              <div class="release-notes-box">${renderReleaseNotesHtml(rel.body)}</div>
            </details>`;
          })() : ''}

          ${lastInst ? `
            <div class="muted small" style="margin-top:10px;border-top:1px solid rgba(255,255,255,0.06);padding-top:8px">
              上次安装记录：<code>${escapeHtml(lastInst.status)}</code> · 目标版本 <code>${escapeHtml(lastInst.target_version)}</code> · ${escapeHtml(lastInst.message || '')}
              ${lastInst.finished_at ? `（${escapeHtml(fmtTime(lastInst.finished_at))}）` : ''}
            </div>` : ''}

          <div id="upd-log-box" class="${logOpen ? '' : 'hidden'}" style="margin-top:12px">
            <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:6px">
              <div class="muted small">升级执行日志（<code>data/logs/updater.log</code>）</div>
              <button type="button" class="btn small ghost" id="btn-upd-log-refresh">刷新</button>
            </div>
            <pre id="upd-log-content" style="white-space:pre-wrap;font-size:12px;line-height:1.45;padding:10px;border-radius:8px;background:rgba(0,0,0,0.3);max-height:260px;overflow:auto">${escapeHtml(logLoading ? '正在加载日志…' : (logContent || EMPTY_LOG_HINT))}</pre>
          </div>
        </div>`;
    };

    const fetchUpdaterLog = async ({ showLoading = false } = {}) => {
      if (showLoading) {
        logLoading = true;
        const preLoading = $('#upd-log-content', root);
        if (preLoading) preLoading.textContent = '正在加载日志…';
      }
      try {
        const r = await api('/api/admin/updater/log?lines=200');
        logContent = r.log || '';
      } catch (e) {
        logContent = `加载日志失败：${e.message}`;
      } finally {
        logLoading = false;
      }
      if (root.isConnected && location.hash === '#!/settings/server/updates') {
        const pre = $('#upd-log-content', root);
        if (pre) {
          pre.textContent = logContent || EMPTY_LOG_HINT;
          pre.scrollTop = pre.scrollHeight;
        }
      }
    };

    const startPollingIfNeeded = (data) => {
      clearUpdateTimers();
      if (!root.isConnected || location.hash !== '#!/settings/server/updates') return;
      if (['checking', 'downloading', 'verifying', 'backing_up'].includes(data.phase)) {
        updatePollTimer = setInterval(async () => {
          if (!root.isConnected || location.hash !== '#!/settings/server/updates') {
            clearUpdateTimers();
            return;
          }
          try {
            st = await api('/api/admin/updater/status');
            if (logOpen) await fetchUpdaterLog();
            if (!root.isConnected || location.hash !== '#!/settings/server/updates') {
              clearUpdateTimers();
              return;
            }
            refreshStatusCard();
          } catch (_) { /* ignore transient */ }
        }, 1200);
      } else if (data.phase === 'installing') {
        const oldVer = data.current_version;
        const oldSha = data.git_sha || '';
        const oldInstStartedAt = data.last_install_state?.started_at || '';
        let oldStartedAt = null;
        let sawDown = false;
        let inFlight = false;
        let ticks = 0;
        reconnectTimer = setInterval(async () => {
          if (!root.isConnected || location.hash !== '#!/settings/server/updates') {
            clearUpdateTimers();
            return;
          }
          if (inFlight) return;
          inFlight = true;
          ticks += 1;
          const ctrl = new AbortController();
          const timer = setTimeout(() => ctrl.abort(), 2500);
          try {
            const resp = await fetch('/healthz', { cache: 'no-store', signal: ctrl.signal });
            clearTimeout(timer);
            if (resp.ok) {
              const info = await resp.json();
              const restarted = sawDown
                || (info.build_version && info.build_version !== oldVer)
                || (oldSha && info.git_sha && info.git_sha !== oldSha)
                || (oldStartedAt && info.started_at && info.started_at !== oldStartedAt);
              if (!restarted && oldStartedAt === null && info.started_at) {
                oldStartedAt = info.started_at;
              }
              if (restarted) {
                clearUpdateTimers();
                const verText = info.build_version || info.version || '';
                const tip = $('#upd-reconnect-tip', root);
                if (tip) tip.textContent = `服务已升级至 v${verText} 并恢复运行，正在自动刷新页面…`;
                toast(`服务已恢复（当前版本 v${verText}），正在刷新页面…`);
                setTimeout(() => window.location.reload(), 800);
                return;
              }
              if (logOpen) fetchUpdaterLog().catch(() => {});
              if (ticks >= 3) {
                const curSt = await api('/api/admin/updater/status').catch(() => null);
                if (curSt && curSt.phase !== 'installing') {
                  clearUpdateTimers();
                  st = curSt;
                  refreshStatusCard();
                  return;
                }
                if (
                  curSt?.last_install_state?.status === 'failed'
                  && curSt.last_install_state.started_at >= oldInstStartedAt
                ) {
                  clearUpdateTimers();
                  st = curSt;
                  refreshStatusCard();
                  toast(curSt.last_install_state.message || '升级安装失败', false);
                  return;
                }
              }
            } else {
              sawDown = true;
            }
          } catch (_) {
            clearTimeout(timer);
            sawDown = true;
          } finally {
            inFlight = false;
          }
        }, 2000);
      }
    };

    const bindStatusActions = () => {
      const notesEl = $('#upd-release-notes', root);
      if (notesEl) {
        notesEl.ontoggle = () => {
          releaseNotesOpen = notesEl.open;
        };
      }
      const btnCheck = $('#btn-upd-check', root);
      if (btnCheck) {
        btnCheck.onclick = async () => {
          btnCheck.disabled = true;
          try {
            st = await api('/api/admin/updater/check', { method: 'POST' });
            toast(st.update_available ? `发现新版本 v${st.latest_release?.version}` : '当前已是最新版本');
          } catch (e) {
            toast(e.message, false);
            st = await api('/api/admin/updater/status').catch(() => st);
          }
          refreshStatusCard();
          if (logOpen) fetchUpdaterLog();
        };
      }
      const btnInst = $('#btn-upd-install', root);
      if (btnInst) {
        btnInst.onclick = async () => {
          const isQts = Boolean(st.qts && st.qts.is_qts);
          const rel = st.latest_release;
          const fmtBytes = window.QI.formatBytes || ((n) => `${n} B`);
          const details = [
            { label: '当前版本', value: `v${st.current_version}`, code: true },
            { label: '目标版本', value: `v${rel?.version || ''}`, code: true },
          ];
          if (rel?.asset_name) {
            details.push({
              label: '更新包',
              value: `${rel.asset_name}${rel.asset_size ? ` (${fmtBytes(rel.asset_size)})` : ''}`,
              code: true,
            });
          }
          const ok = await confirmDialog(isQts ? {
            title: '确认下载并安装更新',
            iconName: 'download',
            tone: 'primary',
            message: '即将从 GitHub Releases 下载更新包并执行 4 重完整性校验，校验通过后开始安装升级。',
            details,
            hint: '升级前会自动热备份数据库，安装完成后服务将自动重启，页面恢复后会自动刷新。',
            hintTone: 'info',
            confirmText: '确认下载并安装',
            cancelText: '取消',
          } : {
            title: '确认下载并校验更新包',
            iconName: 'download',
            tone: 'primary',
            message: '当前非 QNAP QTS 环境，仅下载更新包并执行 4 重完整性校验，不会自动安装或重启服务。',
            details,
            confirmText: '开始下载并校验',
            cancelText: '取消',
          });
          if (!ok) return;
          const curBtn = $('#btn-upd-install', root) || btnInst;
          curBtn.disabled = true;
          try {
            st = await api('/api/admin/updater/install', {
              method: 'POST',
              body: JSON.stringify({ download_only: !isQts }),
            });
            toast(isQts ? '已开始下载与升级任务' : '已开始下载与校验任务');
          } catch (e) {
            toast(e.message, false);
            st = await api('/api/admin/updater/status').catch(() => st);
          }
          refreshStatusCard();
        };
      }
      const btnDl = $('#btn-upd-download', root);
      if (btnDl) {
        btnDl.onclick = async () => {
          try {
            const resp = await fetch('/api/admin/updater/download', {
              headers: { 'X-Emby-Token': state.token },
            });
            if (!resp.ok) throw new Error(`下载失败 (HTTP ${resp.status})`);
            const blob = await resp.blob();
            const url = URL.createObjectURL(blob);
            const a = document.createElement('a');
            a.href = url;
            a.download = st.downloaded_file || 'QnapMediaHub.qpkg';
            document.body.appendChild(a);
            a.click();
            a.remove();
            setTimeout(() => URL.revokeObjectURL(url), 5000);
          } catch (e) {
            toast(e.message, false);
          }
        };
      }
      const btnLog = $('#btn-upd-log', root);
      if (btnLog) {
        btnLog.onclick = async () => {
          const box = $('#upd-log-box', root);
          if (!box) return;
          logOpen = !logOpen;
          box.classList.toggle('hidden', !logOpen);
          btnLog.textContent = logOpen ? '收起执行日志' : '查看执行日志';
          if (logOpen) {
            await fetchUpdaterLog({ showLoading: !logContent });
          }
        };
      }
      const btnLogRefresh = $('#btn-upd-log-refresh', root);
      if (btnLogRefresh) {
        btnLogRefresh.onclick = async () => {
          await fetchUpdaterLog({ showLoading: false });
        };
      }
    };

    const refreshStatusCard = () => {
      const slot = $('#updater-status-slot', root);
      if (!slot) return;
      slot.innerHTML = renderStatusCard(st);
      if (logOpen) {
        const pre = $('#upd-log-content', root);
        if (pre) pre.scrollTop = pre.scrollHeight;
      }
      bindStatusActions();
      startPollingIfNeeded(st);
    };

    root.innerHTML = `
      <div class="page-head">
        <div>
          <h2>系统更新</h2>
          <div class="page-subtitle">从 GitHub Releases 自动检查、4 重校验并更新 QNAP ARM64 插件包</div>
        </div>
        <div class="inline-controls">${advToggleHtml()}</div>
      </div>
      <div id="updater-status-slot">${renderStatusCard(st)}</div>
      <div class="card">
        <h3 style="margin-bottom:6px">手动上传更新包（离线升级）</h3>
        <div class="muted small" style="margin-bottom:12px">适用于无法直连 GitHub 或离线环境；上传后将自动执行 QPKG 完整性、包标识及版本号检查（默认仅允许升级到高于当前运行版本的更新包）。</div>
        <div style="display:flex;align-items:center;gap:12px;flex-wrap:wrap">
          <input type="file" id="upd-upload-file" accept=".qpkg" style="max-width:340px">
          <label class="checkbox-row small"><input type="checkbox" id="upd-allow-downgrade"> 允许覆盖同版本或降级安装</label>
          <button type="button" class="btn primary small" id="btn-upd-upload">${st.qts && st.qts.is_qts ? '上传并安装更新包' : '上传并校验更新包'}</button>
        </div>
        <div id="upd-upload-progress" class="hidden" style="margin-top:12px">
          <div style="height:8px;background:rgba(255,255,255,0.08);border-radius:999px;overflow:hidden">
            <div id="upd-upload-bar" style="height:100%;width:0%;background:var(--accent);transition:width .15s ease"></div>
          </div>
          <div class="muted small" id="upd-upload-ptext" style="margin-top:6px">准备上传…</div>
        </div>
        <div id="upd-upload-result" class="hidden" style="margin-top:12px"></div>
      </div>
      <div class="card ${state.showAdvanced ? 'show-advanced' : ''}">
        <h3 style="margin-bottom:8px">自动更新策略</h3>
        <form id="srv-upd-form">
          <div class="setting-row">
            <div class="setting-info"><strong>启用定时自动检查更新</strong><div class="muted small">按设定周期从 GitHub Releases 检测新版本并发送警报通知</div></div>
            <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="u-auto-en" ${s.auto_update_enabled !== false ? 'checked' : ''}> 开启</label></div>
          </div>
          <div class="setting-row">
            <div class="setting-info"><strong>维护窗口无人观影时自动安装</strong><div class="muted small">仅在 QNAP QTS 环境、Butler 夜间维护窗口且无活跃播放会话时执行静默升级（自动热备数据库）</div></div>
            <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="u-auto-inst" ${s.auto_update_install ? 'checked' : ''}> 开启</label></div>
          </div>
          <div class="setting-row">
            <div class="setting-info"><strong>更新频道</strong><div class="muted small"><code>stable</code> 仅接收正式发行版（<code>/releases/latest</code>），<code>prerelease</code> 额外接收预发布构建</div></div>
            <div class="setting-control">
              <select id="u-channel">
                <option value="stable" ${s.update_channel !== 'prerelease' ? 'selected' : ''}>正式版本（Latest Releases，推荐）</option>
                <option value="prerelease" ${s.update_channel === 'prerelease' ? 'selected' : ''}>包含预发布版本（All Releases）</option>
              </select>
            </div>
          </div>
          <div class="setting-row">
            <div class="setting-info"><strong>自动检查间隔</strong></div>
            <div class="setting-control narrow">
              <select id="u-interval">
                ${[6, 12, 24, 168].map((h) => `<option value="${h}" ${Number(s.update_check_interval_hours || 24) === h ? 'selected' : ''}>每 ${h === 168 ? '7 天' : `${h} 小时`}</option>`).join('')}
              </select>
            </div>
          </div>
          <div class="setting-row adv-only">
            <div class="setting-info"><strong>GitHub 仓库</strong><div class="muted small">格式为 <code>owner/repo</code>，默认 <code>lubezhang/qnap-media-hub</code></div></div>
            <div class="setting-control"><input id="u-repo" value="${escapeHtml(s.update_github_repo || 'lubezhang/qnap-media-hub')}" placeholder="lubezhang/qnap-media-hub"></div>
          </div>
          <div class="setting-row adv-only">
            <div class="setting-info"><strong>GitHub 下载加速镜像前缀</strong><div class="muted small">可选，如 <code>https://ghproxy.example.com</code>，留空直连（同时支持系统设置中的 HTTP/SOCKS5 代理）</div></div>
            <div class="setting-control"><input id="u-proxy" value="${escapeHtml(s.update_github_proxy || '')}" placeholder="https://mirror.example.com"></div>
          </div>
          <div class="actions end" style="margin-top:16px"><button type="submit" class="btn primary">保存更新策略</button></div>
        </form>
      </div>`;

    bindAdvToggle(root);
    bindStatusActions();
    startPollingIfNeeded(st);

    const btnUpload = $('#btn-upd-upload', root);
    if (btnUpload) {
      btnUpload.onclick = async () => {
        const fileInp = $('#upd-upload-file', root);
        const allowDownEl = $('#upd-allow-downgrade', root);
        const progWrap = $('#upd-upload-progress', root);
        const progBar = $('#upd-upload-bar', root);
        const progText = $('#upd-upload-ptext', root);
        const resBox = $('#upd-upload-result', root);
        const file = fileInp?.files?.[0];
        if (!file) {
          toast('请先选择本地 .qpkg 更新包文件', false);
          return;
        }
        if (!file.name.toLowerCase().endsWith('.qpkg')) {
          toast('仅支持上传 .qpkg 格式的插件包', false);
          return;
        }
        if (file.size <= 0 || file.size > 128 * 1024 * 1024) {
          toast('更新包大小无效（须为非空且不超过 128 MB）', false);
          return;
        }
        const isQts = Boolean(st.qts && st.qts.is_qts);
        const allowDowngrade = Boolean(allowDownEl?.checked);
        const fmtBytes = window.QI.formatBytes || ((n) => `${n} B`);
        const ok = await confirmDialog({
          title: isQts ? '确认上传并安装更新包' : '确认上传并校验更新包',
          iconName: 'upload',
          tone: 'primary',
          message: isQts
            ? '即将上传并校验本地 .qpkg 更新包，校验通过后开始安装升级。'
            : '当前非 QNAP QTS 环境，仅执行完整性与版本检查（不执行安装）。',
          details: [
            { label: '更新包文件', value: file.name, code: true },
            { label: '文件大小', value: fmtBytes(file.size) },
            { label: '当前版本', value: `v${st.current_version}`, code: true },
          ],
          hint: isQts
            ? (allowDowngrade
              ? '注意：已勾选允许覆盖同版本或降级安装。校验通过后将自动热备份数据库并重启服务完成升级。'
              : '校验通过后将自动热备份数据库并重启服务完成升级。')
            : '',
          hintTone: allowDowngrade ? 'warn' : 'info',
          confirmText: isQts ? '确认上传并安装' : '确认上传并校验',
          cancelText: '取消',
        });
        if (!ok) return;

        btnUpload.disabled = true;
        if (resBox) { resBox.classList.add('hidden'); resBox.className = 'hidden'; resBox.textContent = ''; }
        if (progWrap) progWrap.classList.remove('hidden');
        if (progBar) progBar.style.width = '0%';
        if (progText) progText.textContent = `正在上传 ${file.name}… 0%`;

        const qs = new URLSearchParams({
          filename: file.name,
          allow_downgrade: allowDowngrade ? 'true' : 'false',
          download_only: isQts ? 'false' : 'true',
        });
        const xhr = new XMLHttpRequest();
        xhr.open('POST', `/api/admin/updater/upload?${qs.toString()}`);
        xhr.setRequestHeader('X-Emby-Token', state.token);
        xhr.setRequestHeader('Content-Type', 'application/octet-stream');
        xhr.upload.onprogress = (ev) => {
          if (ev.lengthComputable && ev.total > 0) {
            const p = Math.min(100, Math.round((ev.loaded / ev.total) * 100));
            if (progBar) progBar.style.width = `${p}%`;
            if (progText) {
              progText.textContent = p >= 100
                ? '上传完成，正在校验 QPKG 完整性、包标识与版本号…'
                : `正在上传 ${file.name}… ${p}% (${fmtBytes(ev.loaded)} / ${fmtBytes(ev.total)})`;
            }
          }
        };
        xhr.onload = async () => {
          btnUpload.disabled = false;
          let payload = {};
          try { payload = JSON.parse(xhr.responseText || '{}'); } catch (_) {}
          if (xhr.status >= 200 && xhr.status < 300) {
            st = payload;
            const ver = payload.uploaded_version ? `v${payload.uploaded_version}` : '';
            const relLabel = payload.version_relation === 'downgrade'
              ? '（降级）'
              : (payload.version_relation === 'same' ? '（同版本覆盖）' : '（升级）');
            const okText = payload.phase === 'installing'
              ? `更新包校验通过 ${ver}${relLabel}，正在热备数据库并安装重启…`
              : `更新包校验通过 ${ver}${relLabel}`;
            if (progText) progText.textContent = '校验完成';
            if (progBar) progBar.style.width = '100%';
            if (resBox) {
              resBox.className = 'notice ok';
              resBox.textContent = okText;
            }
            if (fileInp) fileInp.value = '';
            toast(okText);
            refreshStatusCard();
            if (logOpen) fetchUpdaterLog().catch(() => {});
          } else {
            const errMsg = payload.error || `上传失败 (HTTP ${xhr.status})`;
            if (progWrap) progWrap.classList.add('hidden');
            if (resBox) {
              resBox.className = 'notice err';
              resBox.textContent = errMsg;
            }
            toast(errMsg, false);
            st = await api('/api/admin/updater/status').catch(() => st);
            refreshStatusCard();
            if (logOpen) fetchUpdaterLog().catch(() => {});
          }
        };
        xhr.onerror = async () => {
          btnUpload.disabled = false;
          const errMsg = '网络中断，上传失败';
          if (progWrap) progWrap.classList.add('hidden');
          if (resBox) {
            resBox.className = 'notice err';
            resBox.textContent = errMsg;
          }
          toast(errMsg, false);
          st = await api('/api/admin/updater/status').catch(() => st);
          refreshStatusCard();
        };
        xhr.send(file);
      };
    }

    $('#srv-upd-form', root).onsubmit = async (e) => {
      e.preventDefault();
      await savePatch(s, {
        auto_update_enabled: $('#u-auto-en', root).checked,
        auto_update_install: $('#u-auto-inst', root).checked,
        update_channel: $('#u-channel', root).value,
        update_check_interval_hours: Number($('#u-interval', root).value || 24),
        update_github_repo: $('#u-repo', root).value.trim() || 'lubezhang/qnap-media-hub',
        update_github_proxy: $('#u-proxy', root).value.trim(),
      });
      st = await api('/api/admin/updater/status').catch(() => st);
      refreshStatusCard();
    };
  }

  window.QnapServerSettings = {
    renderGeneral,
    renderUpdates,
    renderRemoteAccess,
    renderAgents,
    renderLibrarySettings,
    renderNetwork,
    renderLanguages,
    renderButler,
    renderExtras,
    renderDirectPlayInfo,
  };
})();
