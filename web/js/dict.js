(() => {
  const { escapeHtml } = window.QI || { escapeHtml: (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])) };

  const FALLBACK_CATALOG = {
    defaults: {
      scrape_language: 'zh-CN',
      media_language: 'zh',
      subtitle_search_language: 'zh-CN',
      country: 'CN',
      agent: 'auto',
      ratings_source: 'auto',
      show_ordering: 'tmdbAiring',
      subtitle_mode: 1,
      web_density: 'normal',
      web_sub_size: 'medium',
    },
    scrape_languages: [
      { value: 'zh-CN', label: '简体中文 (zh-CN)', short_label: '简体中文' },
      { value: 'zh-TW', label: '繁体中文 (zh-TW)', short_label: '繁体中文' },
      { value: 'zh-HK', label: '香港繁体 (zh-HK)', short_label: '香港繁体' },
      { value: 'en-US', label: '英语（美国） (en-US)', short_label: '英语(美)' },
      { value: 'en-GB', label: '英语（英国） (en-GB)', short_label: '英语(英)' },
      { value: 'ja-JP', label: '日语 (ja-JP)', short_label: '日语' },
      { value: 'ko-KR', label: '韩语 (ko-KR)', short_label: '韩语' },
    ],
    media_languages: [
      { value: 'zh', label: '中文（通用） (zh)', short_label: '中文' },
      { value: 'zh-CN', label: '简体中文 (zh-CN)', short_label: '简体中文' },
      { value: 'zh-TW', label: '繁体中文 (zh-TW)', short_label: '繁体中文' },
      { value: 'zh-HK', label: '香港繁体 / 粤语 (zh-HK)', short_label: '粤语/繁体' },
      { value: 'en', label: '英语 (en)', short_label: '英语' },
      { value: 'ja', label: '日语 (ja)', short_label: '日语' },
      { value: 'ko', label: '韩语 (ko)', short_label: '韩语' },
    ],
    subtitle_search_languages: [
      { value: 'zh-CN', label: '简体中文' },
      { value: 'zh-TW', label: '繁体中文' },
      { value: 'en', label: '英语' },
      { value: 'ja', label: '日语' },
      { value: 'ko', label: '韩语' },
      { value: 'all', label: '全部语言' },
    ],
    countries: [
      { value: 'CN', label: '中国大陆 (CN)' },
      { value: 'HK', label: '中国香港 (HK)' },
      { value: 'TW', label: '中国台湾 (TW)' },
      { value: 'US', label: '美国 (US)' },
      { value: 'GB', label: '英国 (GB)' },
      { value: 'JP', label: '日本 (JP)' },
      { value: 'KR', label: '韩国 (KR)' },
    ],
    library_types: [
      { value: 'movies', label: '电影 (Movies)', short_label: '电影', icon: 'movie', extra: 'tv.plex.agents.movie' },
      { value: 'tvshows', label: '剧集 (TV Shows)', short_label: '剧集', icon: 'tv', extra: 'tv.plex.agents.series' },
      { value: 'other', label: '其他视频 (Other Videos)', short_label: '其他视频', icon: 'video', extra: 'tv.plex.agents.none' },
    ],
    metadata_agents: [
      { value: 'tv.plex.agents.movie', label: 'Plex Movie (默认)', short_label: 'Plex Movie', scopes: ['movies'] },
      { value: 'tv.plex.agents.series', label: 'Plex Series (默认)', short_label: 'Plex Series', scopes: ['tvshows'] },
      { value: 'tmdb', label: 'TMDB v3', short_label: 'TMDB', scopes: ['movies', 'tvshows'] },
      { value: 'public', label: '公开源', short_label: '公开源', scopes: ['movies', 'tvshows'] },
      { value: 'tv.plex.agents.localmedia', label: '仅本地资源 (Local Media)', short_label: '本地媒体', scopes: ['movies', 'tvshows', 'other'] },
      { value: 'tv.plex.agents.none', label: '仅文件名 (Personal Media)', short_label: '个人媒体', scopes: ['movies', 'tvshows', 'other'] },
    ],
    rematch_agents: [
      { value: 'auto', label: '自动' },
      { value: 'plex', label: 'Plex' },
      { value: 'tmdb', label: 'TMDB' },
      { value: 'public', label: '公开源' },
    ],
    rematch_media_types: [
      { value: 'movie', label: '电影' },
      { value: 'tv', label: '剧集' },
    ],
    ratings_sources: [
      { value: 'auto', label: '自动 (auto)' },
      { value: 'imdb', label: 'IMDb' },
      { value: 'rottentomatoes', label: '烂番茄 (Rotten Tomatoes)', short_label: '烂番茄' },
      { value: 'tmdb', label: 'TMDB' },
    ],
    show_orderings: [
      { value: 'tmdbAiring', label: 'TMDB 播出顺序' },
      { value: 'tvdbAiring', label: 'TVDB 播出顺序' },
      { value: 'tvdbDvd', label: 'TVDB DVD 顺序' },
      { value: 'tvdbAbsolute', label: 'TVDB 绝对集号' },
    ],
    tri_state_bool: [
      { value: 'true', label: '开启' },
      { value: 'false', label: '关闭' },
    ],
    subtitle_modes: [
      { value: '0', label: '手动选择 (Manual)', short_label: '手动' },
      { value: '1', label: '外语音频时显示 (Foreign Audio)', short_label: '外语音频时自动显示' },
      { value: '2', label: '始终开启 (Always On)', short_label: '始终显示' },
    ],
    episode_sortings: [
      { value: 'oldest', label: '最旧优先（正序 E01→E10）' },
      { value: 'newest', label: '最新优先（倒序 E10→E01）' },
    ],
    season_displays: [
      { value: 'default', label: '显示季海报' },
      { value: 'flat', label: '默认展开单集列表' },
    ],
    media_item_types: [
      { value: 'Movie', label: '电影' },
      { value: 'Series', label: '剧集' },
      { value: 'Season', label: '季' },
      { value: 'Episode', label: '单集' },
    ],
    media_browse_types: [
      { value: 'Movie,Series', label: '全部条目' },
      { value: 'Movie', label: '仅电影/视频' },
      { value: 'Series', label: '仅剧集' },
    ],
    media_browse_filters: [
      { value: '', label: '全部状态' },
      { value: 'unplayed', label: '未看' },
      { value: 'played', label: '已看' },
      { value: 'favorite', label: '收藏' },
    ],
    media_browse_sorts: [
      { value: 'DateCreated:desc', label: '最近添加' },
      { value: 'SortName:asc', label: '标题 A-Z' },
      { value: 'ProductionYear:desc', label: '年份倒序' },
      { value: 'CommunityRating:desc', label: '评分倒序' },
    ],
    person_types: [
      { value: 'Director', label: '导演' },
      { value: 'Writer', label: '编剧' },
      { value: 'Producer', label: '制片' },
      { value: 'Actor', label: '演员' },
    ],
    stream_types: [
      { value: 'Video', label: '视频' },
      { value: 'Audio', label: '音频' },
      { value: 'Subtitle', label: '内封字幕' },
    ],
    probe_statuses: [
      { value: 'probed', label: 'ffprobe 精确', badge: 'ok' },
      { value: 'lightweight', label: '轻量解析' },
      { value: 'pending', label: '待探测' },
      { value: 'failed', label: '探测失败', badge: 'err' },
    ],
    webhook_events: [
      { value: 'media.play', label: '开始播放' },
      { value: 'media.pause', label: '暂停播放' },
      { value: 'media.stop', label: '停止播放' },
      { value: 'media.scrobble', label: '自动已看' },
      { value: 'library.new', label: '媒体库更新' },
    ],
    log_levels: [
      { value: 'TRACE', label: '全部 (TRACE+)', rank: 0 },
      { value: 'DEBUG', label: 'DEBUG+', rank: 1 },
      { value: 'INFO', label: 'INFO+', rank: 2 },
      { value: 'WARN', label: 'WARN+', rank: 3 },
      { value: 'ERROR', label: 'ERROR', rank: 4 },
    ],
    alert_levels: [
      { value: 'all', label: '全部级别' },
      { value: 'error', label: '错误 (Error)', badge: 'err' },
      { value: 'warn', label: '警告 (Warn)', badge: 'warn' },
      { value: 'info', label: '信息 (Info)', badge: 'info' },
    ],
    job_statuses: [
      { value: 'running', label: '运行中', badge: 'accent' },
      { value: 'paused', label: '已暂停', badge: 'info' },
      { value: 'completed', label: '已完成', badge: 'ok' },
      { value: 'stopped', label: '已停止', badge: '' },
      { value: 'failed', label: '失败', badge: 'err' },
    ],
    protocols: [
      { value: 'plex', label: 'Plex', badge: 'accent' },
      { value: 'jellyfin', label: 'Jellyfin', badge: 'info' },
      { value: 'emby', label: 'Emby', badge: 'info' },
      { value: 'web', label: 'Web', badge: 'info' },
      { value: 'direct', label: 'Direct', badge: 'info' },
    ],
    playback_states: [
      { value: 'playing', label: '播放中' },
      { value: 'paused', label: '已暂停' },
      { value: 'stopped', label: '已停止' },
      { value: 'buffering', label: '缓冲中' },
    ],
    web_densities: [
      { value: 'compact', label: '紧凑' },
      { value: 'normal', label: '标准' },
      { value: 'large', label: '宽松大图' },
    ],
    web_sub_sizes: [
      { value: 'small', label: '小 (16px)', extra: '16px' },
      { value: 'medium', label: '中 (20px)', extra: '20px' },
      { value: 'large', label: '大 (26px)', extra: '26px' },
    ],
    languages: [
      { code: 'zh', iso639_2: 'zho', main: '中文', detail: '中文', native: '中文' },
      { code: 'zh-CN', iso639_2: 'zho', main: '中文', detail: '中文（简体）', native: '简体中文' },
      { code: 'zh-TW', iso639_2: 'zho', main: '中文', detail: '中文（繁体）', native: '繁體中文' },
      { code: 'zh-HK', iso639_2: 'zho', main: '中文', detail: '中文（香港繁体）', native: '香港繁體' },
      { code: 'en', iso639_2: 'eng', main: '英语', detail: 'English', native: 'English' },
      { code: 'ja', iso639_2: 'jpn', main: '日语', detail: '日本語', native: '日本語' },
      { code: 'ko', iso639_2: 'kor', main: '韩语', detail: '한국어', native: '한국어' },
    ],
    language_aliases: {
      zh: 'zh', chi: 'zh', zho: 'zh',
      'zh-cn': 'zh-CN', 'zh-hans': 'zh-CN', chs: 'zh-CN', sc: 'zh-CN',
      'zh-tw': 'zh-TW', 'zh-hant': 'zh-TW', cht: 'zh-TW', tc: 'zh-TW',
      'zh-hk': 'zh-HK',
      en: 'en', eng: 'en',
      ja: 'ja', jp: 'ja', jpn: 'ja',
      ko: 'ko', kr: 'ko', kor: 'ko',
    },
  };

  let catalog = FALLBACK_CATALOG;
  let loadPromise = null;
  let loadedFromServer = false;

  function load({ force = false } = {}) {
    if (loadedFromServer && !force) return Promise.resolve(catalog);
    if (loadPromise && !force) return loadPromise;
    if (!window.QI?.api) return Promise.resolve(catalog);
    loadPromise = window.QI.api('/api/admin/dictionaries')
      .then((data) => {
        if (data && typeof data === 'object') {
          catalog = Object.assign({}, FALLBACK_CATALOG, data);
          loadedFromServer = true;
        }
        return catalog;
      })
      .catch(() => catalog)
      .finally(() => {
        loadPromise = null;
      });
    return loadPromise;
  }

  function reset() {
    loadedFromServer = false;
    loadPromise = null;
  }

  function raw() {
    return catalog;
  }

  function defaults() {
    return catalog.defaults || FALLBACK_CATALOG.defaults;
  }

  function list(key, { scope } = {}) {
    const arr = Array.isArray(catalog[key]) ? catalog[key] : (FALLBACK_CATALOG[key] || []);
    if (!scope) return arr.slice();
    const filtered = arr.filter((it) => !it.scopes || it.scopes.includes(scope));
    if (key === 'metadata_agents' && scope === 'other') {
      const idx = filtered.findIndex((it) => it.value === 'tv.plex.agents.none');
      if (idx > 0) {
        const [def] = filtered.splice(idx, 1);
        filtered.unshift(def);
      }
    }
    return filtered;
  }

  function item(key, value) {
    const target = String(value ?? '');
    const arr = Array.isArray(catalog[key]) ? catalog[key] : (FALLBACK_CATALOG[key] || []);
    let found = arr.find((it) => String(it.value) === target);
    if (!found && target) {
      const lower = target.toLowerCase();
      found = arr.find((it) => String(it.value).toLowerCase() === lower);
    }
    return found || null;
  }

  function label(key, value, fallback = '') {
    const found = item(key, value);
    return found ? found.label : (fallback !== '' ? fallback : String(value ?? ''));
  }

  function shortLabel(key, value, fallback = '') {
    const found = item(key, value);
    return found ? (found.short_label || found.label) : (fallback !== '' ? fallback : String(value ?? ''));
  }

  function optionsHtml(key, selectedValue = '', opts = {}) {
    const {
      scope,
      emptyLabel = null,
      emptyValue = '',
      includeMissing = true,
      labelField = 'label',
    } = opts;
    const selStr = selectedValue == null ? '' : String(selectedValue);
    const items = list(key, { scope });
    const parts = [];
    if (emptyLabel !== null && emptyLabel !== undefined) {
      const isSel = selStr === String(emptyValue) ? ' selected' : '';
      parts.push(`<option value="${escapeHtml(emptyValue)}"${isSel}>${escapeHtml(emptyLabel)}</option>`);
    }
    let matched = selStr === '' || (emptyLabel !== null && selStr === String(emptyValue));
    for (const it of items) {
      const v = String(it.value);
      const isSel = v === selStr;
      if (isSel) matched = true;
      const text = (labelField === 'short_label' && it.short_label) ? it.short_label : it.label;
      parts.push(`<option value="${escapeHtml(v)}"${isSel ? ' selected' : ''}>${escapeHtml(text)}</option>`);
    }
    if (includeMissing && selStr && !matched) {
      parts.push(`<option value="${escapeHtml(selStr)}" selected>${escapeHtml(`自定义 (${selStr})`)}</option>`);
    }
    return parts.join('');
  }

  function fillSelect(el, key, selectedValue = '', opts = {}) {
    if (!el) return;
    el.innerHTML = optionsHtml(key, selectedValue, opts);
    if (selectedValue !== null && selectedValue !== undefined) {
      const target = String(selectedValue);
      if (Array.from(el.options).some((o) => o.value === target)) {
        el.value = target;
      }
    }
  }

  function formatLanguage(code) {
    const rawCode = String(code ?? '').trim();
    if (!rawCode) {
      return { code: '', main: '未知语言', detail: '', native: '' };
    }
    const key = rawCode.toLowerCase().replace(/_/g, '-');
    const aliases = catalog.language_aliases || FALLBACK_CATALOG.language_aliases;
    const langs = Array.isArray(catalog.languages) ? catalog.languages : FALLBACK_CATALOG.languages;
    let canonical = aliases[key];
    if (!canonical && key.includes('-')) {
      canonical = aliases[key.split('-')[0]];
    }
    if (canonical) {
      const info = langs.find((l) => l.code === canonical);
      if (info) return info;
    }
    const exact = langs.find((l) => l.code.toLowerCase() === key || l.iso639_2.toLowerCase() === key);
    if (exact) return exact;
    return { code: rawCode, main: rawCode, detail: rawCode, native: rawCode };
  }

  function defaultAgentFor(collectionType) {
    return item('library_types', collectionType)?.extra || 'tv.plex.agents.movie';
  }

  const dictApi = {
    load,
    reset,
    raw,
    defaults,
    list,
    item,
    label,
    shortLabel,
    optionsHtml,
    fillSelect,
    formatLanguage,
    defaultAgentFor,
  };

  window.QnapDict = dictApi;
  if (window.QI) window.QI.dict = dictApi;
})();
