(() => {
  const { $, escapeHtml, toast, formatBytes, formatDuration, api, state, icon, dict } = window.QI;
  const M = () => window.QnapMediaMenu;

  let epViewMode = localStorage.getItem('qnap_ep_view_mode') || 'grid';
  let lastDetailState = { itemId: null, snapshot: '', selectedFileIdx: 0 };
  let lastCastState = { itemId: null, snapshot: '', activeTab: 'cast' };

  function buildTechBadges(file) {
    if (!file) return '';
    const badges = [];
    const streams = file.streams || [];
    const vs = streams.find((s) => s.stream_type === 'Video');
    const aus = streams.find((s) => s.stream_type === 'Audio');
    const h = vs?.height || file.height;
    if (h >= 2160) badges.push('<span class="badge accent">4K</span>');
    else if (h >= 1080) badges.push('<span class="badge">1080P</span>');
    else if (h >= 720) badges.push('<span class="badge">720P</span>');
    if (vs?.video_range && vs.video_range !== 'SDR') badges.push(`<span class="badge accent">${escapeHtml(vs.video_range)}</span>`);
    if (vs?.codec || file.video_codec) badges.push(`<span class="badge">${escapeHtml((vs?.codec || file.video_codec).toUpperCase())}</span>`);
    if (aus?.codec || file.audio_codec) {
      const ch = aus?.channels === 8 ? ' 7.1' : aus?.channels === 6 ? ' 5.1' : aus?.channels === 2 ? ' 2.0' : '';
      badges.push(`<span class="badge">${escapeHtml((aus?.codec || file.audio_codec).toUpperCase() + ch)}</span>`);
    }
    if (file.container) badges.push(`<span class="badge">${escapeHtml(String(file.container).toUpperCase())}</span>`);
    const subCnt = (file.subtitles || []).length + streams.filter((s) => s.stream_type === 'Subtitle').length;
    if (subCnt > 0) badges.push(`<span class="badge">字幕 ${subCnt}</span>`);
    const probeMeta = dict.item('probe_statuses', file.probe_status);
    badges.push(`<span class="badge ${escapeHtml(probeMeta?.badge || '')}">${escapeHtml(probeMeta?.label || file.probe_status || '轻量解析')}</span>`);
    return badges.join('');
  }

  function formatStreamVideo(file) {
    const vs = (file?.streams || []).find((s) => s.stream_type === 'Video');
    if (!vs && !file) return '未知视频轨';
    const res = vs?.height || file?.height ? `${vs?.height || file?.height}p` : '';
    const codec = (vs?.codec || file?.video_codec || '').toUpperCase();
    const range = vs?.video_range && vs.video_range !== 'SDR' ? vs.video_range : '';
    const br = file?.bitrate ? `${(file.bitrate / 1_000_000).toFixed(1)} Mbps` : '';
    return [res, codec, range, br].filter(Boolean).join(' · ') || '原始直连视频流';
  }

  function formatAudioLabel(s) {
    const ch = s.channel_layout || (s.channels === 8 ? '7.1' : s.channels === 6 ? '5.1' : s.channels === 2 ? 'Stereo' : s.channels ? `${s.channels}ch` : '');
    const langText = s.language ? dict.formatLanguage(s.language).main : '未知语言';
    return [langText, (s.codec || '').toUpperCase(), ch, s.title].filter(Boolean).join(' · ');
  }

  function formatShortLang(code) {
    const info = dict.formatLanguage(code);
    return { main: info.main || code || '未知语言', detail: info.detail || code || '' };
  }

  function formatSubtitleOption(prefix, idx, format, language, title, isForced, isDefault) {
    const fmt = String(format || 'SRT').toUpperCase();
    const { main, detail } = formatShortLang(language);
    const subParts = [];
    if (title && title !== detail) subParts.push(title);
    else if (detail && detail !== main) subParts.push(detail);
    if (isForced) subParts.push('强制');
    if (isDefault) subParts.push('默认');
    subParts.push(prefix === 'ext' ? '外挂' : '内封');
    return {
      key: `${prefix}:${idx}`,
      label: `${main} (${fmt})`,
      subLabel: subParts.join(' · '),
      isExt: prefix === 'ext',
      subIdx: idx,
    };
  }

  function buildSubPickerData(f) {
    const intSubs = (f.streams || []).filter((s) => s.stream_type === 'Subtitle');
    const extSubs = f.subtitles || [];
    const options = [
      ...extSubs.map((s) => formatSubtitleOption('ext', s.sub_index, s.format, s.language, s.title, s.is_forced, s.is_default)),
      ...intSubs.map((s) => formatSubtitleOption('int', s.stream_index, s.codec, s.language, s.title, s.is_forced, s.is_default)),
    ];
    const selSub = f.selected_subtitle_stream_key || (extSubs.find((s) => s.is_default) ? `ext:${extSubs.find((s) => s.is_default).sub_index}` : 'none');
    const currentOpt = options.find((o) => o.key === selSub);
    const triggerText = selSub === 'none' || !currentOpt ? '关' : currentOpt.label;
    return { options, selSub, triggerText };
  }

  function renderBreadcrumb(d) {
    const crumbs = [`<button type="button" class="crumb" data-nav="#!/home">${icon('home', 'sm')} 首页</button>`];
    if (d.library) {
      crumbs.push(`<button type="button" class="crumb" data-nav="#!/library/${encodeURIComponent(d.library.id)}">${escapeHtml(d.library.name)}</button>`);
    }
    if (d.series && d.item.item_type !== 'Series') {
      crumbs.push(`<button type="button" class="crumb" data-nav="#!/item/${encodeURIComponent(d.series.id)}">${escapeHtml(d.series.title)}</button>`);
    }
    if (d.parent && d.item.item_type === 'Episode') {
      crumbs.push(`<button type="button" class="crumb" data-nav="#!/item/${encodeURIComponent(d.parent.id)}">${escapeHtml(d.parent.title)}</button>`);
    }
    crumbs.push(`<span class="crumb current">${escapeHtml(d.item.title)}</span>`);
    return `<nav class="preplay-crumbs">${crumbs.join(`<span class="crumb-sep">${icon('chevron-right', 'sm')}</span>`)}</nav>`;
  }

  function plexInitials(name) {
    const parts = String(name || '?').toUpperCase().trim().split(/\s+/).filter(Boolean);
    if (!parts.length) return '?';
    return parts.length > 1
      ? `${parts[0].charAt(0)}${parts[parts.length - 1].charAt(0)}`
      : parts[0].charAt(0);
  }

  function crewTypeLabel(t) {
    if (!t || t === 'Actor') return '';
    return dict.label('person_types', t, '');
  }

  // 复刻 Plex module 12063 + module 56642：按 Cast -> Crew(Director/Writer/Producer) 顺序整理并跨组去重合并角色
  function buildCastCrewGroups(people) {
    const list = people || [];
    const castRaw = [];
    const dirRaw = [];
    const wriRaw = [];
    const proRaw = [];
    for (const p of list) {
      const name = String(p?.name || '').trim();
      if (!name) continue;
      const pt = p.person_type || 'Actor';
      if (pt === 'Director') dirRaw.push({ name, role: crewTypeLabel(pt), thumb: p.thumb || null });
      else if (pt === 'Writer') wriRaw.push({ name, role: crewTypeLabel(pt), thumb: p.thumb || null });
      else if (pt === 'Producer') proRaw.push({ name, role: crewTypeLabel(pt), thumb: p.thumb || null });
      else castRaw.push({ name, role: String(p.role || '').trim(), thumb: p.thumb || null });
    }
    const crewRaw = [...dirRaw, ...wriRaw, ...proRaw];

    const mergeCredits = (orderedList) => {
      const out = [];
      const byName = new Map();
      for (const entry of orderedList) {
        const key = entry.name.toLowerCase();
        const existing = byName.get(key);
        if (existing) {
          if (entry.role && !existing.roles.includes(entry.role)) {
            existing.roles.push(entry.role);
          }
          if (!existing.thumb && entry.thumb) existing.thumb = entry.thumb;
        } else {
          const item = {
            name: entry.name,
            roles: entry.role ? [entry.role] : [],
            thumb: entry.thumb || null,
          };
          byName.set(key, item);
          out.push(item);
        }
      }
      return out.map((e) => ({
        name: e.name,
        roleText: e.roles.join(' / '),
        thumb: e.thumb,
      }));
    };

    return {
      combined: mergeCredits([...castRaw, ...crewRaw]),
      castOnly: mergeCredits(castRaw),
      crewOnly: mergeCredits(crewRaw),
    };
  }

  function personFilterHref(libraryId, name) {
    const base = libraryId ? `#!/library/${encodeURIComponent(libraryId)}` : '#!/library';
    return `${base}?person=${encodeURIComponent(name)}`;
  }

  // 复刻 Plex module 21686 + module 3493 圆形演职员卡片
  function renderPersonCard(p, libraryId) {
    const initials = plexInitials(p.name);
    const href = personFilterHref(libraryId, p.name);
    return `
      <div class="cast-card" role="button" tabindex="0" data-nav="${escapeHtml(href)}" title="查看 ${escapeHtml(p.name)} 参与的作品">
        <div class="cast-avatar">
          <span class="cast-initials">${escapeHtml(initials)}</span>
          ${p.thumb ? `<img src="${escapeHtml(p.thumb)}" alt="${escapeHtml(p.name)}" loading="lazy" onerror="this.remove()">` : ''}
          <span class="cast-avatar-overlay"></span>
        </div>
        <div class="cast-name" title="${escapeHtml(p.name)}">${escapeHtml(p.name)}</div>
        ${p.roleText ? `<div class="cast-role" title="${escapeHtml(p.roleText)}">${escapeHtml(p.roleText)}</div>` : ''}
      </div>`;
  }

  function renderCastRow(people, itemId, libraryId) {
    const { combined } = buildCastCrewGroups(people);
    if (!combined.length) return '';

    const castPageHash = `#!/item/${encodeURIComponent(itemId)}/cast`;
    const visible = combined.slice(0, 25);
    const hasMore = combined.length > 25;

    return `
      <div class="section-block">
        <div class="section-head-row">
          <button type="button" class="cast-title-link" data-nav="${escapeHtml(castPageHash)}">演职员 ${icon('chevron-right', 'sm')}</button>
          <div class="cast-nav-btns" id="pp-cast-nav">
            <button type="button" class="cast-nav-btn" data-cast-dir="-1" aria-label="向左滚动">${icon('chevron-left', 'sm')}</button>
            <button type="button" class="cast-nav-btn" data-cast-dir="1" aria-label="向右滚动">${icon('chevron-right', 'sm')}</button>
          </div>
        </div>
        <div class="cast-row" id="pp-cast-row">
          ${visible.map((p) => renderPersonCard(p, libraryId)).join('')}
          ${hasMore ? `
            <div class="cast-card cast-view-all-card" role="button" tabindex="0" data-nav="${escapeHtml(castPageHash)}" title="查看全部演职员">
              <div class="cast-avatar cast-view-all">
                ${icon('chevron-right', 'lg')}
                <span class="cast-view-all-label">查看全部</span>
                <span class="cast-avatar-overlay"></span>
              </div>
              <div class="cast-name">共 ${combined.length} 人</div>
            </div>` : ''}
        </div>
      </div>`;
  }

  function renderEpisodesGrid(episodes, itemMap, mode) {
    if (!episodes?.length) return '<div class="muted">暂无剧集文件</div>';
    if (mode === 'list') {
      return `
        <div class="ep-list">
          ${episodes.map((ep) => {
            itemMap.set(ep.id, ep);
            const ud = ep.user_data || {};
            const pct = ud.played_percentage || 0;
            const epVer = ep.updated_at ? `?v=${encodeURIComponent(ep.updated_at)}` : ''; const img = `/Items/${encodeURIComponent(ep.id)}/Images/Primary${epVer}`;
            return `
              <div class="ep-list-row" data-ep-card="${escapeHtml(ep.id)}">
                <div class="ep-thumb-wrap">
                  <div class="poster-fallback">${icon('tv', 'lg')}</div>
                  <img src="${img}" alt="" loading="lazy" onerror="this.remove()">
                  ${pct > 0 && !ud.played ? `<div class="poster-progress"><span style="width:${Math.min(100, pct)}%"></span></div>` : ''}
                  ${ud.played ? `<span class="ep-played-dot" title="已观看">${icon('check', 'sm')}</span>` : ''}
                </div>
                <div class="ep-list-info">
                  <div class="ep-list-title">
                    <span class="badge">E${String(ep.episode_number || 0).padStart(2, '0')}</span>
                    <strong>${escapeHtml(ep.title)}</strong>
                    ${ep.premiere_date ? `<span class="muted small">${escapeHtml(ep.premiere_date)}</span>` : ''}
                    ${ep.runtime_ticks ? `<span class="muted small">${formatDuration(ep.runtime_ticks / 10_000_000)}</span>` : ''}
                  </div>
                  ${ep.overview ? `<div class="muted small ep-overview">${escapeHtml(ep.overview)}</div>` : ''}
                </div>
                <div class="ep-list-actions">
                  <button type="button" class="btn primary small" data-ep-play="${escapeHtml(ep.id)}">${icon('play', 'sm')} 播放</button>
                  <button type="button" class="btn ghost small" data-ep-watched="${escapeHtml(ep.id)}" data-ep-played="${ud.played ? '1' : '0'}" title="${ud.played ? '标为未看' : '标为已看'}">${icon(ud.played ? 'check-circle' : 'eye', 'sm')}</button>
                  <button type="button" class="btn ghost small" data-ep-more="${escapeHtml(ep.id)}" title="更多操作">${icon('more-vertical', 'sm')}</button>
                </div>
              </div>`;
          }).join('')}
        </div>`;
    }
    return `
      <div class="ep-grid">
        ${episodes.map((ep) => {
          itemMap.set(ep.id, ep);
          const ud = ep.user_data || {};
          const pct = ud.played_percentage || 0;
          const epVer = ep.updated_at ? `?v=${encodeURIComponent(ep.updated_at)}` : ''; const img = `/Items/${encodeURIComponent(ep.id)}/Images/Primary${epVer}`;
          return `
            <div class="ep-card" data-ep-card="${escapeHtml(ep.id)}">
              <div class="ep-card-art">
                <div class="poster-fallback">${icon('tv', 'lg')}<span>E${String(ep.episode_number || 0).padStart(2, '0')}</span></div>
                <img src="${img}" alt="${escapeHtml(ep.title)}" loading="lazy" onerror="this.remove()">
                <button type="button" class="card-play-overlay" data-ep-play="${escapeHtml(ep.id)}" title="播放">${icon('play', 'lg')}</button>
                ${ud.played ? `<span class="card-watched-badge" title="已观看">${icon('check', 'sm')}</span>` : ''}
                <button type="button" class="card-more-btn" data-ep-more="${escapeHtml(ep.id)}" title="更多操作">${icon('more-vertical', 'sm')}</button>
                ${pct > 0 && !ud.played ? `<div class="poster-progress"><span style="width:${Math.min(100, pct)}%"></span></div>` : ''}
              </div>
              <div class="ep-card-meta">
                <div class="ep-card-title" title="${escapeHtml(ep.title)}">E${String(ep.episode_number || 0).padStart(2, '0')} · ${escapeHtml(ep.title)}</div>
                <div class="muted small">${[ep.premiere_date, ep.runtime_ticks ? formatDuration(ep.runtime_ticks / 10_000_000) : null].filter(Boolean).join(' · ') || (ud.played ? '已观看' : '未观看')}</div>
              </div>
            </div>`;
        }).join('')}
      </div>`;
  }

  async function renderDetail(root, itemId, { silent = false } = {}) {
    if (!silent) {
      lastDetailState = { itemId: null, snapshot: '', selectedFileIdx: 0 };
      root.innerHTML = '<div class="loading-box muted">加载详情中…</div>';
    }
    const d = await api(`/api/admin/media/${encodeURIComponent(itemId)}`);
    if (silent) {
      const h = String(window.location.hash || '');
      const enc = encodeURIComponent(itemId);
      if (h !== `#!/item/${enc}` && h !== `#!/item/${itemId}`) return;
    }
    const nextSnapshot = JSON.stringify(d);
    if (silent && lastDetailState.itemId === itemId && lastDetailState.snapshot === nextSnapshot && root.querySelector('.preplay-page')) {
      return;
    }
    const prevScrollTop = silent ? root.scrollTop : 0;
    const item = d.item;
    const files = d.files || [];
    const ud = d.user_data || {};
    const isAdmin = Boolean(state.user?.is_admin);
    const t = item.item_type || 'Movie';
    const isPlayable = t === 'Movie' || t === 'Episode';
    const isSeriesOrSeason = t === 'Series' || t === 'Season';
    const nextUp = isSeriesOrSeason ? d.next_up_episode : null;
    const nextUpCode = nextUp
      ? `S${String(nextUp.season_number || 1).padStart(2, '0')}E${String(nextUp.episode_number || 1).padStart(2, '0')}`
      : '';
    const nextUpUd = nextUp?.user_data || {};
    const nextUpHasProgress = Boolean(nextUp && nextUpUd.position_ticks > 0 && !nextUpUd.played);
    const nextUpPct = Math.min(100, Math.max(0, Number(nextUpUd.played_percentage || 0)));
    const nextUpMeta = nextUp
      ? [
          nextUp.premiere_date,
          nextUp.runtime_ticks ? formatDuration(nextUp.runtime_ticks / 10_000_000) : null,
        ].filter(Boolean).join(' · ')
      : '';
    const nextUpTooltip = nextUp
      ? `接下来看：${nextUpCode} · ${nextUp.title || ''}`
      : '';
    const cacheBust = encodeURIComponent(item.updated_at || '');
    const posterUrl = `/Items/${encodeURIComponent(item.id)}/Images/Primary?v=${cacheBust}`;
    const backdropUrl = `/Items/${encodeURIComponent(item.id)}/Images/Backdrop?v=${cacheBust}`;

    let selectedFileIdx = (silent && lastDetailState.itemId === itemId)
      ? Math.min(lastDetailState.selectedFileIdx || 0, Math.max(0, files.length - 1))
      : 0;
    lastDetailState = { itemId, snapshot: nextSnapshot, selectedFileIdx };
    const getSelectedFile = () => files[selectedFileIdx] || files[0];

    const startTicks = ud.position_ticks || 0;
    const hasProgress = startTicks > 0 && !ud.played;
    const people = item.people || [];
    const directors = people.filter((p) => p.person_type === 'Director').map((p) => p.name);
    const writers = people.filter((p) => p.person_type === 'Writer').map((p) => p.name);
    const metaLine = [
      item.original_title,
      item.year,
      item.content_rating,
      item.rating ? `★ ${item.rating.toFixed(1)}` : null,
      item.runtime_ticks ? formatDuration(item.runtime_ticks / 10_000_000) : null,
      item.premiere_date,
      isSeriesOrSeason && item.episode_count ? `共 ${item.episode_count} 集` : null,
      isSeriesOrSeason && item.unwatched_count > 0 ? `未看 ${item.unwatched_count} 集` : null,
    ].filter(Boolean);

    // Register refresh handler so modals/menus reload this detail page
    M().setChangeHandler(() => renderDetail(root, itemId, { silent: true }));
    window.QnapApp?.setLiveRefreshHandler?.({
      kind: 'detail',
      libraryId: item.library_id || '',
      itemId: item.id,
      refresh: async () => {
        try {
          await renderDetail(root, itemId, { silent: true });
        } catch (_) {
          if (item.library_id) window.QnapApp.navigate(`#!/library/${encodeURIComponent(item.library_id)}`);
          else window.QnapApp.navigate('#!/home');
        }
      },
    });

    const itemMap = new Map();
    itemMap.set(item.id, item);

    let streamSelectorHtml = '';
    if (isPlayable && files.length) {
      const f = getSelectedFile();
      const audioStreams = (f.streams || []).filter((s) => s.stream_type === 'Audio');
      const selAudio = f.selected_audio_stream_index ?? (audioStreams.find((s) => s.is_default)?.stream_index ?? audioStreams[0]?.stream_index ?? '');
      const subPicker = buildSubPickerData(f);
      streamSelectorHtml = `
        <div class="stream-panel" id="preplay-stream-panel">
          ${files.length > 1 ? `
            <div class="stream-row">
              <span class="stream-lbl">${icon('layers', 'sm')} 版本</span>
              <select id="pp-version-sel">${files.map((fv, i) => `<option value="${i}" ${i === selectedFileIdx ? 'selected' : ''}>${escapeHtml(fv.version_label || `${fv.height ? `${fv.height}p ` : ''}${String(fv.container).toUpperCase()}`)} (${formatBytes(fv.size)})</option>`).join('')}</select>
            </div>` : ''}
          <div class="stream-row">
            <span class="stream-lbl">${icon('film', 'sm')} 视频</span>
            <span class="stream-val">${escapeHtml(formatStreamVideo(f))}</span>
          </div>
          <div class="stream-row">
            <span class="stream-lbl">${icon('volume', 'sm')} 音频</span>
            ${audioStreams.length ? `
              <select id="pp-audio-sel">${audioStreams.map((a) => `<option value="${a.stream_index}" ${String(a.stream_index) === String(selAudio) ? 'selected' : ''}>${escapeHtml(formatAudioLabel(a))}</option>`).join('')}</select>`
              : `<span class="stream-val muted">${escapeHtml(f.audio_codec ? f.audio_codec.toUpperCase() : '未探测到音轨')}</span>`}
          </div>
          <div class="stream-row">
            <span class="stream-lbl">${icon('subtitles', 'sm')} 字幕</span>
            <div class="sub-picker" id="pp-sub-picker">
              <button type="button" class="sub-trigger" id="pp-sub-trigger" aria-expanded="false">
                <span class="sub-trigger-text" id="pp-sub-trigger-text">${escapeHtml(subPicker.triggerText)}</span>
                <span class="sub-caret">▾</span>
              </button>
              <div class="sub-dropdown hidden" id="pp-sub-menu" role="menu"></div>
            </div>
          </div>
          ${t === 'Episode' ? `
            <label class="checkbox-row small muted" style="margin-top:4px">
              <input type="checkbox" id="pp-apply-series"> 切换音轨/字幕时自动按同语言应用于整部剧集
            </label>` : ''}
        </div>`;
    }

    let seasonsHtml = '';
    if (t === 'Series' && (d.seasons || []).length) {
      seasonsHtml = `
        <div class="section-block">
          <h3>季 (${d.seasons.length})</h3>
          <div class="season-grid">
            ${d.seasons.map((sg) => {
              const s = sg.season;
              itemMap.set(s.id, s);
              return `
                <div class="season-card" data-season-card="${escapeHtml(s.id)}">
                  <div class="poster-art">
                    <div class="poster-fallback">${icon('tv', 'xl')}<span>${escapeHtml(s.title)}</span></div>
                    <img src="/Items/${encodeURIComponent(s.id)}/Images/Primary${(s.updated_at || item.updated_at) ? `?v=${encodeURIComponent(s.updated_at || item.updated_at)}` : ''}" loading="lazy" alt="" onerror="this.remove()">
                    ${sg.unwatched_count > 0 ? `<span class="unwatched-badge">${sg.unwatched_count}</span>` : `<span class="card-watched-badge" title="整季已看">${icon('check', 'sm')}</span>`}
                    ${isAdmin ? `<button type="button" class="card-mini-btn season-poster-btn" data-season-poster="${escapeHtml(s.id)}" title="调整封面">${icon('image', 'sm')}</button>` : ''}
                    <button type="button" class="card-more-btn" data-season-more="${escapeHtml(s.id)}" title="更多操作">${icon('more-vertical', 'sm')}</button>
                  </div>
                  <div class="poster-meta">
                    <div class="poster-title">${escapeHtml(s.title)}</div>
                    <div class="poster-sub">共 ${sg.episode_count} 集</div>
                  </div>
                </div>`;
            }).join('')}
          </div>
        </div>`;
    }

    let episodesHtml = '';
    if (t === 'Season' || (t === 'Episode' && (d.episodes || []).length)) {
      const heading = t === 'Season' ? `剧集 (${(d.episodes || []).length})` : '同季其他剧集';
      episodesHtml = `
        <div class="section-block">
          <div class="section-head-row">
            <h3>${heading}</h3>
            <div class="inline-controls">
              <button type="button" class="btn small ${epViewMode === 'grid' ? 'primary' : ''}" id="ep-mode-grid">${icon('grid', 'sm')} 剧照</button>
              <button type="button" class="btn small ${epViewMode === 'list' ? 'primary' : ''}" id="ep-mode-list">${icon('playlist', 'sm')} 列表</button>
            </div>
          </div>
          <div id="pp-episodes-container">${renderEpisodesGrid(d.episodes || [], itemMap, epViewMode)}</div>
        </div>`;
    }

    const chapters = getSelectedFile()?.chapters || [];
    const chaptersHtml = chapters.length ? `
      <div class="section-block">
        <h3>章节 (${chapters.length})</h3>
        <div class="chapter-row">
          ${chapters.map((ch) => `
            <button type="button" class="chapter-chip" data-ch-ms="${ch.start_ms}">
              <span class="chapter-time">${formatDuration(ch.start_ms / 1000)}</span>
              <span class="chapter-title">${escapeHtml(ch.title || `章节 ${ch.index + 1}`)}</span>
            </button>`).join('')}
        </div>
      </div>` : '';

    const relatedHtml = (d.related || []).length ? `
      <div class="section-block">
        <h3>相关推荐</h3>
        <div class="poster-row">${d.related.map((r) => {
          itemMap.set(r.id, r);
          return window.QnapMedia.renderPosterCard(r);
        }).join('')}</div>
      </div>` : '';

    const epNavHtml = t === 'Episode' ? `
      <div class="ep-prev-next">
        ${d.prev_episode ? `<button type="button" class="btn small" data-nav="#!/item/${encodeURIComponent(d.prev_episode.id)}">${icon('chevron-left', 'sm')} 上一集 · E${String(d.prev_episode.episode_number || 0).padStart(2, '0')} ${escapeHtml(d.prev_episode.title)}</button>` : '<span></span>'}
        ${d.next_episode ? `<button type="button" class="btn small" data-nav="#!/item/${encodeURIComponent(d.next_episode.id)}">下一集 · E${String(d.next_episode.episode_number || 0).padStart(2, '0')} ${escapeHtml(d.next_episode.title)} ${icon('chevron-right', 'sm')}</button>` : '<span></span>'}
      </div>` : '';

    root.innerHTML = `
      <div class="preplay-page">
        ${renderBreadcrumb(d)}
        <section class="preplay-hero">
          <div class="preplay-backdrop"></div>
          <div class="preplay-hero-inner">
            <div class="preplay-poster ${t === 'Episode' ? 'episode-ratio' : ''}">
              <div class="poster-fallback">${icon(t === 'Series' || t === 'Season' || t === 'Episode' ? 'tv' : 'movie', 'xl')}</div>
              <img src="${posterUrl}" alt="${escapeHtml(item.title)}" onerror="this.remove()">
            </div>
            <div class="preplay-meta">
              <div class="preplay-title-row">
                <h2>${escapeHtml(item.title)}</h2>
                ${item.metadata_locked ? `<span class="badge accent">${icon('lock', 'sm')} 已锁定</span>` : ''}
                ${item.file_count > 1 ? `<span class="badge">${item.file_count} 个版本</span>` : ''}
              </div>
              ${item.tagline ? `<div class="preplay-tagline">${escapeHtml(item.tagline)}</div>` : ''}
              <div class="preplay-subline">${metaLine.map(escapeHtml).join(' · ')}</div>
              ${isPlayable && files.length ? `<div class="tech-badges" id="pp-tech-badges">${buildTechBadges(getSelectedFile())}</div>` : ''}
              <div class="preplay-actions">
                ${isPlayable && files.length ? `<button type="button" class="btn primary" id="pp-play-btn">${icon('play', 'sm')} ${hasProgress ? `继续播放 (${formatDuration(startTicks / 10_000_000)})` : '直连播放'}</button>` : ''}
                ${isSeriesOrSeason ? `<button type="button" class="btn primary" id="pp-play-tree-btn">${icon('play', 'sm')} 播放下一待看集</button>` : ''}
                ${nextUp ? `
                  <div class="nextup-popover-wrap" id="pp-nextup-wrap">
                    <button type="button" class="btn nextup-icon-btn" id="pp-nextup-trigger" title="${escapeHtml(nextUpTooltip)}" aria-label="${escapeHtml(nextUpTooltip)}" aria-haspopup="dialog" aria-expanded="false">
                      ${icon('play-circle', 'sm')}
                    </button>
                    <div class="nextup-popover hidden" id="pp-nextup-popover" role="dialog" aria-label="接下来看">
                      <div class="nextup-popover-head">
                        <span class="nextup-popover-kicker">接下来看</span>
                        <span class="badge">${escapeHtml(nextUpCode)}</span>
                      </div>
                      <div class="nextup-popover-title">${escapeHtml(nextUp.title || '')}</div>
                      ${nextUpMeta ? `<div class="muted small nextup-popover-meta">${escapeHtml(nextUpMeta)}</div>` : ''}
                      ${nextUpHasProgress && nextUpPct > 0 ? `<div class="nextup-popover-progress"><span style="width:${nextUpPct}%"></span></div>` : ''}
                      <div class="nextup-popover-actions">
                        <button type="button" class="btn primary small" id="pp-nextup-play">${icon('play', 'sm')} ${nextUpHasProgress ? '继续播放' : '播放'}</button>
                        <button type="button" class="btn small" id="pp-nextup-detail">${icon('info', 'sm')} 查看详情</button>
                      </div>
                    </div>
                  </div>` : ''}
                <button type="button" class="btn" id="pp-watched-btn" title="${ud.played ? '标为未看' : '标为已看'}">${icon(ud.played ? 'check-circle' : 'eye', 'sm')} ${ud.played ? '已看' : (isSeriesOrSeason ? '全部已看' : '标为已看')}</button>
                <button type="button" class="btn" id="pp-fav-btn">${icon(ud.is_favorite ? 'heart-filled' : 'heart', 'sm')} ${ud.is_favorite ? '已收藏' : '收藏'}</button>
                ${isAdmin ? `<button type="button" class="btn" id="pp-edit-btn">${icon('edit', 'sm')} 编辑</button>` : ''}
                ${isAdmin && t === 'Season' ? `<button type="button" class="btn" id="pp-poster-btn">${icon('image', 'sm')} 调整封面</button>` : ''}
                ${isAdmin && isSeriesOrSeason ? `<button type="button" class="btn" id="pp-batch-sub-btn">${icon('subtitles', 'sm')} 批量字幕</button>` : ''}
                ${isAdmin && isSeriesOrSeason ? `<button type="button" class="btn" id="pp-pack-sub-btn">${icon('upload', 'sm')} 上传字幕包</button>` : ''}
                ${isAdmin && t === 'Movie' && files.length ? `<button type="button" class="btn" id="pp-batch-sub-btn">${icon('download', 'sm')} 下载中文字幕</button>` : ''}
                <button type="button" class="btn" id="pp-more-btn" aria-label="更多操作">${icon('more-vertical', 'sm')} 更多</button>
              </div>
              ${streamSelectorHtml}
            </div>
          </div>
        </section>

        ${epNavHtml}

        <div class="preplay-body">
          <div class="section-block">
            ${item.overview ? `<p class="preplay-overview">${escapeHtml(item.overview)}</p>` : '<p class="muted">暂无简介</p>'}
            <div class="preplay-kv">
              ${directors.length ? `<div><span class="muted">导演</span><span>${directors.map(escapeHtml).join(' / ')}</span></div>` : ''}
              ${writers.length ? `<div><span class="muted">编剧</span><span>${writers.map(escapeHtml).join(' / ')}</span></div>` : ''}
              ${item.studios?.length ? `<div><span class="muted">制片</span><span>${item.studios.map(escapeHtml).join(' / ')}</span></div>` : ''}
              ${item.genres?.length ? `<div><span class="muted">类型</span><span class="inline-tags">${item.genres.map((g) => `<button type="button" class="tag-link" data-filter-genre="${escapeHtml(g)}">${escapeHtml(g)}</button>`).join('')}</span></div>` : ''}
              ${item.labels?.length ? `<div><span class="muted">标签</span><span class="inline-tags">${item.labels.map((l) => `<span class="badge">${escapeHtml(l)}</span>`).join('')}</span></div>` : ''}
              ${d.collections?.length ? `<div><span class="muted">所属合集</span><span class="inline-tags">${d.collections.map((c) => `<button type="button" class="tag-link" data-nav="#!/collections/${encodeURIComponent(c.id)}">${escapeHtml(c.name)}</button>`).join('')}</span></div>` : ''}
            </div>
          </div>
          ${chaptersHtml}
          ${seasonsHtml}
          ${episodesHtml}
          ${renderCastRow(people, item.id, item.library_id)}
          ${relatedHtml}
        </div>
      </div>
    `;

    // Breadcrumb & inline nav
    root.querySelectorAll('[data-nav]').forEach((el) => {
      el.onclick = () => {
        window.QnapApp.navigate(el.dataset.nav);
      };
      if (el.getAttribute('role') === 'button') {
        el.onkeydown = (e) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            window.QnapApp.navigate(el.dataset.nav);
          }
        };
      }
    });
    root.querySelectorAll('[data-filter-genre]').forEach((el) => {
      el.onclick = () => {
        if (d.library) {
          window.QnapApp.navigate(`#!/library/${encodeURIComponent(d.library.id)}?genre=${encodeURIComponent(el.dataset.filterGenre)}`);
        }
      };
    });

    // Main hero actions
    if ($('#pp-play-btn', root)) {
      $('#pp-play-btn', root).onclick = () => {
        const f = getSelectedFile();
        window.QnapPlayer.open({
          item,
          file: f,
          startTicks: ud.played ? 0 : startTicks,
          selectedSubtitleKey: f.selected_subtitle_stream_key || null,
          token: state.token,
          onClose: () => renderDetail(root, itemId),
        });
      };
    }
    if ($('#pp-play-tree-btn', root)) {
      $('#pp-play-tree-btn', root).onclick = () => M().playNextInTree(item.id);
    }
    if (typeof window.__qiNextUpDocCleanup === 'function') {
      window.__qiNextUpDocCleanup();
      window.__qiNextUpDocCleanup = null;
    }
    const nextUpTrigger = $('#pp-nextup-trigger', root);
    const nextUpPopover = $('#pp-nextup-popover', root);
    if (nextUp && nextUpTrigger && nextUpPopover) {
      const closeNextUpPopover = () => {
        nextUpPopover.classList.add('hidden');
        nextUpTrigger.classList.remove('open');
        nextUpTrigger.setAttribute('aria-expanded', 'false');
      };
      nextUpTrigger.onclick = (e) => {
        e.stopPropagation();
        const isOpen = !nextUpPopover.classList.contains('hidden');
        if (isOpen) {
          closeNextUpPopover();
        } else {
          nextUpPopover.classList.remove('hidden');
          nextUpTrigger.classList.add('open');
          nextUpTrigger.setAttribute('aria-expanded', 'true');
        }
      };
      nextUpPopover.onclick = (e) => {
        e.stopPropagation();
      };
      const nextUpPlayBtn = $('#pp-nextup-play', root);
      if (nextUpPlayBtn) {
        nextUpPlayBtn.onclick = (e) => {
          e.stopPropagation();
          closeNextUpPopover();
          M().playItemById(nextUp.id);
        };
      }
      const nextUpDetailBtn = $('#pp-nextup-detail', root);
      if (nextUpDetailBtn) {
        nextUpDetailBtn.onclick = (e) => {
          e.stopPropagation();
          closeNextUpPopover();
          window.QnapApp.navigate(`#!/item/${encodeURIComponent(nextUp.id)}`);
        };
      }
      const onNextUpDocClick = (e) => {
        if (!e.target.closest('#pp-nextup-wrap')) closeNextUpPopover();
      };
      const onNextUpDocKey = (e) => {
        if (e.key === 'Escape') closeNextUpPopover();
      };
      if (window.__qiNextUpDocCleanup) {
        try { window.__qiNextUpDocCleanup(); } catch { /* ignore */ }
      }
      document.addEventListener('click', onNextUpDocClick);
      document.addEventListener('keydown', onNextUpDocKey);
      window.__qiNextUpDocCleanup = () => {
        document.removeEventListener('click', onNextUpDocClick);
        document.removeEventListener('keydown', onNextUpDocKey);
      };
      window.QnapApp?.registerRouteCleanup?.(window.__qiNextUpDocCleanup);
    }
    const backdropEl = $('.preplay-backdrop', root);
    if (backdropEl && backdropUrl) {
      backdropEl.style.backgroundImage = `url("${String(backdropUrl).replace(/["\\]/g, '')}")`;
    }
    $('#pp-watched-btn', root).onclick = () => M().toggleWatched(item.id, !ud.played, isSeriesOrSeason);
    $('#pp-fav-btn', root).onclick = () => M().toggleFavorite(item.id, !ud.is_favorite);
    if ($('#pp-edit-btn', root)) $('#pp-edit-btn', root).onclick = () => M().openEditMetadataModal(item.id);
    if ($('#pp-poster-btn', root)) $('#pp-poster-btn', root).onclick = () => M().openEditMetadataModal(item.id, { initialTab: 'poster' });
    if ($('#pp-batch-sub-btn', root)) $('#pp-batch-sub-btn', root).onclick = () => M().openBatchSubtitleModal(item.id);
    if ($('#pp-pack-sub-btn', root)) $('#pp-pack-sub-btn', root).onclick = () => M().openSubtitlePackModal(item.id);
    $('#pp-more-btn', root).onclick = (e) => {
      e.stopPropagation();
      const r = e.currentTarget.getBoundingClientRect();
      M().openContextMenuForItem({ ...item, file_count: files.length }, r.left, r.bottom + 6, { files, selectedFile: getSelectedFile() });
    };

    // Plex-style custom subtitle picker (关 / 轨道列表+勾选 / 搜索... / 上传...)
    const subTrigger = $('#pp-sub-trigger', root);
    const subMenu = $('#pp-sub-menu', root);
    const closeSubMenu = () => {
      if (!subMenu || !subTrigger) return;
      subMenu.classList.add('hidden');
      subTrigger.classList.remove('open');
      subTrigger.setAttribute('aria-expanded', 'false');
    };
    const refreshSubMenuUI = () => {
      const f = getSelectedFile();
      if (!f || !subMenu || !subTrigger) return;
      const { options, selSub, triggerText } = buildSubPickerData(f);
      $('#pp-sub-trigger-text', root).textContent = triggerText;
      subMenu.innerHTML = `
        <button type="button" class="sub-opt ${selSub === 'none' ? 'active' : ''}" data-sub-val="none">
          <div class="sub-opt-info"><span class="sub-opt-main">关</span></div>
          ${selSub === 'none' ? `<span class="sub-opt-check">${icon('check', 'sm')}</span>` : ''}
        </button>
        ${options.map((o) => `
          <div class="sub-opt ${selSub === o.key ? 'active' : ''}" data-sub-val="${escapeHtml(o.key)}">
            <div class="sub-opt-info">
              <span class="sub-opt-main">${escapeHtml(o.label)}</span>
              ${o.subLabel ? `<span class="sub-opt-sub">${escapeHtml(o.subLabel)}</span>` : ''}
            </div>
            ${o.isExt && isAdmin ? `<button type="button" class="sub-opt-del" data-quick-del-sub="${o.subIdx}" title="删除字幕">${icon('trash', 'sm')}</button>` : ''}
            ${selSub === o.key ? `<span class="sub-opt-check">${icon('check', 'sm')}</span>` : ''}
          </div>`).join('')}
        <div class="sub-opt-sep"></div>
        <button type="button" class="sub-opt" data-sub-act="search">
          <div class="sub-opt-info"><span class="sub-opt-main">搜索...</span></div>
        </button>
        <button type="button" class="sub-opt" data-sub-act="upload">
          <div class="sub-opt-info"><span class="sub-opt-main">上传...</span></div>
        </button>`;
      subMenu.querySelectorAll('[data-sub-val]').forEach((el) => {
        el.onclick = async (e) => {
          if (e.target.closest('[data-quick-del-sub]')) return;
          e.stopPropagation();
          const val = el.dataset.subVal;
          const applySeries = Boolean($('#pp-apply-series', root)?.checked);
          closeSubMenu();
          try {
            const r = await api(`/api/admin/media/${encodeURIComponent(item.id)}/files/${encodeURIComponent(f.id)}/streams`, {
              method: 'PUT',
              body: JSON.stringify({ subtitle_stream_key: val, apply_to_series: applySeries }),
            });
            f.selected_subtitle_stream_key = val;
            refreshSubMenuUI();
            toast(applySeries ? `已更新字幕偏好（应用 ${r.applied_count} 集）` : (val === 'none' ? '已关闭默认字幕' : '已保存默认字幕偏好'));
          } catch (err) { toast(err.message, false); }
        };
      });
      subMenu.querySelectorAll('[data-quick-del-sub]').forEach((btn) => {
        btn.onclick = async (e) => {
          e.stopPropagation();
          const idx = Number(btn.dataset.quickDelSub);
          if (!confirm('确认删除此外挂字幕（同时删除磁盘文件）？')) return;
          try {
            await api(`/api/admin/media/${encodeURIComponent(item.id)}/files/${encodeURIComponent(f.id)}/subtitles/${idx}?delete_file=true`, { method: 'DELETE' });
            toast('已删除字幕');
            closeSubMenu();
            renderDetail(root, itemId);
          } catch (err) { toast(err.message, false); }
        };
      });
      subMenu.querySelector('[data-sub-act="search"]').onclick = (e) => {
        e.stopPropagation();
        closeSubMenu();
        M().openSubtitleSearchModal(item.id, f.id);
      };
      subMenu.querySelector('[data-sub-act="upload"]').onclick = (e) => {
        e.stopPropagation();
        closeSubMenu();
        M().openSubtitleManagerModal(item.id, f.id);
      };
    };

    if (subTrigger && subMenu) {
      refreshSubMenuUI();
      subTrigger.onclick = (e) => {
        e.stopPropagation();
        const isOpen = !subMenu.classList.contains('hidden');
        if (isOpen) closeSubMenu();
        else {
          refreshSubMenuUI();
          subMenu.classList.remove('hidden');
          subTrigger.classList.add('open');
          subTrigger.setAttribute('aria-expanded', 'true');
        }
      };
      if (typeof window.__qiSubDocCleanup === 'function') window.__qiSubDocCleanup();
      const onDocClick = (e) => {
        if (!e.target.closest('#pp-sub-picker')) closeSubMenu();
      };
      const onDocKey = (e) => {
        if (e.key === 'Escape') closeSubMenu();
      };
      document.addEventListener('click', onDocClick);
      document.addEventListener('keydown', onDocKey);
      window.__qiSubDocCleanup = () => {
        document.removeEventListener('click', onDocClick);
        document.removeEventListener('keydown', onDocKey);
      };
      window.QnapApp?.registerRouteCleanup?.(window.__qiSubDocCleanup);
    }

    // Cast horizontal scroll controls (scrollbar hidden)
    const castRow = $('#pp-cast-row', root);
    const castNav = $('#pp-cast-nav', root);
    if (castRow && castNav) {
      const prevBtn = castNav.querySelector('[data-cast-dir="-1"]');
      const nextBtn = castNav.querySelector('[data-cast-dir="1"]');
      const updateCastNav = () => {
        const overflow = castRow.scrollWidth > castRow.clientWidth + 2;
        castNav.style.display = overflow ? 'inline-flex' : 'none';
        if (prevBtn) prevBtn.disabled = castRow.scrollLeft <= 1;
        if (nextBtn) nextBtn.disabled = castRow.scrollLeft + castRow.clientWidth >= castRow.scrollWidth - 2;
      };
      castNav.querySelectorAll('[data-cast-dir]').forEach((btn) => {
        btn.onclick = () => {
          const dir = Number(btn.dataset.castDir || 1);
          castRow.scrollBy({ left: dir * Math.max(240, castRow.clientWidth * 0.7), behavior: 'smooth' });
        };
      });
      castRow.addEventListener('scroll', updateCastNav, { passive: true });
      requestAnimationFrame(updateCastNav);
    }

    // Inline version / audio selectors
    const verSel = $('#pp-version-sel', root);
    if (verSel) {
      verSel.onchange = () => {
        selectedFileIdx = Number(verSel.value);
        lastDetailState.selectedFileIdx = selectedFileIdx;
        const f = getSelectedFile();
        $('#pp-tech-badges', root).innerHTML = buildTechBadges(f);
        const audioSel = $('#pp-audio-sel', root);
        if (audioSel) {
          const as = (f.streams || []).filter((s) => s.stream_type === 'Audio');
          const sa = f.selected_audio_stream_index ?? as[0]?.stream_index ?? '';
          audioSel.innerHTML = as.map((a) => `<option value="${a.stream_index}" ${String(a.stream_index) === String(sa) ? 'selected' : ''}>${escapeHtml(formatAudioLabel(a))}</option>`).join('');
        }
        refreshSubMenuUI();
      };
    }
    const audioSel = $('#pp-audio-sel', root);
    if (audioSel) {
      audioSel.onchange = async () => {
        const f = getSelectedFile();
        const applySeries = Boolean($('#pp-apply-series', root)?.checked);
        try {
          const r = await api(`/api/admin/media/${encodeURIComponent(item.id)}/files/${encodeURIComponent(f.id)}/streams`, {
            method: 'PUT',
            body: JSON.stringify({ audio_stream_index: Number(audioSel.value), apply_to_series: applySeries }),
          });
          f.selected_audio_stream_index = Number(audioSel.value);
          toast(applySeries ? `已更新音轨偏好（应用 ${r.applied_count} 集）` : '已保存默认音轨偏好');
        } catch (e) { toast(e.message, false); }
      };
    }

    // Chapters click-to-seek
    root.querySelectorAll('[data-ch-ms]').forEach((btn) => {
      btn.onclick = () => {
        const f = getSelectedFile();
        if (!f) return;
        window.QnapPlayer.open({
          item,
          file: f,
          startTicks: Number(btn.dataset.chMs) * 10_000,
          selectedSubtitleKey: f.selected_subtitle_stream_key || null,
          token: state.token,
          onClose: () => renderDetail(root, itemId),
        });
      };
    });

    // Seasons interactions
    root.querySelectorAll('[data-season-card]').forEach((el) => {
      const sid = el.dataset.seasonCard;
      const sobj = itemMap.get(sid);
      el.onclick = (e) => {
        if (e.target.closest('button')) return;
        window.QnapApp.navigate(`#!/item/${encodeURIComponent(sid)}`);
      };
      el.oncontextmenu = (e) => {
        e.preventDefault();
        M().openContextMenuForItem(sobj, e.clientX, e.clientY);
      };
    });
    root.querySelectorAll('[data-season-poster]').forEach((btn) => {
      btn.onclick = (e) => {
        e.stopPropagation();
        M().openEditMetadataModal(btn.dataset.seasonPoster, { initialTab: 'poster' });
      };
    });
    root.querySelectorAll('[data-season-more]').forEach((btn) => {
      btn.onclick = (e) => {
        e.stopPropagation();
        const r = btn.getBoundingClientRect();
        M().openContextMenuForItem(itemMap.get(btn.dataset.seasonMore), r.left, r.bottom + 4);
      };
    });

    // Episodes view toggle + interactions
    const wireEpisodes = () => {
      root.querySelectorAll('[data-ep-card]').forEach((el) => {
        const eid = el.dataset.epCard;
        const eobj = itemMap.get(eid);
        el.onclick = (e) => {
          if (e.target.closest('button')) return;
          window.QnapApp.navigate(`#!/item/${encodeURIComponent(eid)}`);
        };
        el.oncontextmenu = (e) => {
          e.preventDefault();
          M().openContextMenuForItem(eobj, e.clientX, e.clientY);
        };
      });
      root.querySelectorAll('[data-ep-play]').forEach((b) => {
        b.onclick = (e) => { e.stopPropagation(); M().playItemById(b.dataset.epPlay); };
      });
      root.querySelectorAll('[data-ep-watched]').forEach((b) => {
        b.onclick = (e) => { e.stopPropagation(); M().toggleWatched(b.dataset.epWatched, b.dataset.epPlayed !== '1', false); };
      });
      root.querySelectorAll('[data-ep-more]').forEach((b) => {
        b.onclick = (e) => {
          e.stopPropagation();
          const r = b.getBoundingClientRect();
          M().openContextMenuForItem(itemMap.get(b.dataset.epMore), r.left, r.bottom + 4);
        };
      });
    };
    wireEpisodes();

    if ($('#ep-mode-grid', root) && $('#ep-mode-list', root)) {
      const switchMode = (m) => {
        epViewMode = m;
        localStorage.setItem('qnap_ep_view_mode', m);
        $('#ep-mode-grid', root).classList.toggle('primary', m === 'grid');
        $('#ep-mode-list', root).classList.toggle('primary', m === 'list');
        $('#pp-episodes-container', root).innerHTML = renderEpisodesGrid(d.episodes || [], itemMap, m);
        wireEpisodes();
      };
      $('#ep-mode-grid', root).onclick = () => switchMode('grid');
      $('#ep-mode-list', root).onclick = () => switchMode('list');
    }

    // Related poster cards
    if ((d.related || []).length) {
      window.QnapMedia.bindPosterClicks(root, d.related);
    }
    if (silent) {
      root.scrollTop = prevScrollTop;
    }
  }

  // 复刻 Plex Cast & Crew 全量双分组网格页
  async function renderCastPage(root, itemId, { silent = false } = {}) {
    if (!silent) {
      if (lastCastState.itemId !== itemId) {
        lastCastState = { itemId: null, snapshot: '', activeTab: 'cast' };
      }
      root.innerHTML = '<div class="loading-box muted">加载演职员中…</div>';
    }
    const d = await api(`/api/admin/media/${encodeURIComponent(itemId)}`);
    if (silent) {
      const h = String(window.location.hash || '');
      const enc = encodeURIComponent(itemId);
      if (h !== `#!/item/${enc}/cast` && h !== `#!/item/${itemId}/cast`) return;
    }
    const item = d.item;
    const nextSnapshot = JSON.stringify({ title: item.title, library: d.library, people: item.people || [] });
    if (silent && lastCastState.itemId === itemId && lastCastState.snapshot === nextSnapshot && root.querySelector('.cast-full-page')) {
      return;
    }
    const prevScrollTop = silent ? root.scrollTop : 0;
    const groups = buildCastCrewGroups(item.people || []);
    const tabs = [];
    if (groups.castOnly.length) tabs.push({ id: 'cast', label: `演员 (${groups.castOnly.length})`, items: groups.castOnly });
    if (groups.crewOnly.length) tabs.push({ id: 'crew', label: `主创 (${groups.crewOnly.length})`, items: groups.crewOnly });

    let activeTab = (silent && lastCastState.itemId === itemId && tabs.some((t) => t.id === lastCastState.activeTab))
      ? lastCastState.activeTab
      : (tabs[0]?.id || 'cast');
    lastCastState = { itemId, snapshot: nextSnapshot, activeTab };

    window.QnapApp?.setLiveRefreshHandler?.({
      kind: 'detail',
      libraryId: item.library_id || '',
      itemId: item.id,
      refresh: async () => {
        try {
          await renderCastPage(root, itemId, { silent: true });
        } catch (_) {
          if (item.library_id) window.QnapApp.navigate(`#!/library/${encodeURIComponent(item.library_id)}`);
          else window.QnapApp.navigate('#!/home');
        }
      },
    });
    const renderBody = () => {
      const current = tabs.find((t) => t.id === activeTab) || tabs[0];
      const crumbs = [
        `<button type="button" class="crumb" data-nav="#!/home">${icon('home', 'sm')} 首页</button>`,
        d.library ? `<button type="button" class="crumb" data-nav="#!/library/${encodeURIComponent(d.library.id)}">${escapeHtml(d.library.name)}</button>` : '',
        `<button type="button" class="crumb" data-nav="#!/item/${encodeURIComponent(item.id)}">${escapeHtml(item.title)}</button>`,
        `<span class="crumb current">演职员</span>`,
      ].filter(Boolean);

      root.innerHTML = `
        <div class="preplay-page cast-full-page">
          <nav class="preplay-crumbs">${crumbs.join(`<span class="crumb-sep">${icon('chevron-right', 'sm')}</span>`)}</nav>
          <div class="cast-page-head">
            <h2><button type="button" class="cast-title-link" data-nav="#!/item/${encodeURIComponent(item.id)}">${escapeHtml(item.title)}</button> · 演职员</h2>
          </div>
          ${tabs.length ? `
            <div class="cast-tabs" role="tablist">
              ${tabs.map((t) => `<button type="button" class="cast-tab ${t.id === activeTab ? 'active' : ''}" role="tab" data-cast-tab="${t.id}">${escapeHtml(t.label)}</button>`).join('')}
            </div>
            <div class="cast-grid">
              ${current.items.map((p) => renderPersonCard(p, item.library_id)).join('')}
            </div>
          ` : '<div class="muted">暂无演职员信息</div>'}
        </div>`;

      root.querySelectorAll('[data-nav]').forEach((el) => {
        el.onclick = () => window.QnapApp.navigate(el.dataset.nav);
        if (el.getAttribute('role') === 'button') {
          el.onkeydown = (e) => {
            if (e.key === 'Enter' || e.key === ' ') {
              e.preventDefault();
              window.QnapApp.navigate(el.dataset.nav);
            }
          };
        }
      });
      root.querySelectorAll('[data-cast-tab]').forEach((btn) => {
        btn.onclick = () => {
          activeTab = btn.dataset.castTab;
          lastCastState.activeTab = activeTab;
          renderBody();
        };
      });
    };

    renderBody();
    if (silent) {
      root.scrollTop = prevScrollTop;
    }
  }

  window.QnapMediaDetail = { renderDetail, renderCastPage };
})();
