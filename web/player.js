(() => {
  const TICKS_PER_SEC = 10_000_000;
  let reportTimer = null;
  let activeItem = null;
  let activeToken = '';
  let activeVideo = null;
  let stoppedReported = false;

  const $ = (sel) => document.querySelector(sel);

  function getWebPrefs() {
    try {
      return JSON.parse(localStorage.getItem('qnap_media_hub_web_prefs') || '{}') || {};
    } catch {
      return {};
    }
  }

  function applySubtitleStyle() {
    const wp = getWebPrefs();
    const root = document.documentElement.style;
    const sizeMap = { small: '16px', medium: '20px', large: '26px' };
    const dictSize = window.QnapDict?.item('web_sub_sizes', wp.sub_size)?.extra;
    root.setProperty('--sub-size', dictSize || sizeMap[wp.sub_size] || '20px');
    root.setProperty('--sub-color', wp.sub_color || '#ffffff');
    const alpha = typeof wp.sub_bg_opacity === 'number' ? wp.sub_bg_opacity : 0.65;
    root.setProperty('--sub-bg', `rgba(0,0,0,${Math.max(0, Math.min(1, alpha))})`);
  }

  function directUrl(itemId, fileId, token) {
    const q = new URLSearchParams({ static: 'true', MediaSourceId: fileId, api_key: token });
    return `/Videos/${encodeURIComponent(itemId)}/stream?${q.toString()}`;
  }

  function subtitleVttUrl(itemId, fileId, subIndex, token) {
    const q = new URLSearchParams({ api_key: token });
    return `/api/stream/subtitles/${encodeURIComponent(itemId)}/${encodeURIComponent(fileId)}/${subIndex}.vtt?${q.toString()}`;
  }

  function reportState(endpoint, positionTicks, { keepalive = false, isPaused = false } = {}) {
    if (!activeItem || !activeToken) return;
    try {
      fetch(endpoint, {
        method: 'POST',
        keepalive,
        headers: {
          'Content-Type': 'application/json',
          'X-Emby-Token': activeToken,
        },
        body: JSON.stringify({
          ItemId: activeItem.id,
          PositionTicks: Math.max(0, Math.round(positionTicks)),
          IsPaused: Boolean(isPaused),
        }),
      }).then((res) => {
        if (res.status === 401) window.QnapApp?.logout?.();
      }).catch(() => {});
    } catch {
      // 忽略网络瞬断
    }
  }

  let activeTrackEls = [];

  function stopReporting() {
    if (reportTimer) {
      clearInterval(reportTimer);
      reportTimer = null;
    }
  }

  function closePlayer({ skipCallback = false } = {}) {
    const modal = $('#player-modal');
    const wasOpen = Boolean(activeItem || activeVideo || (modal && !modal.classList.contains('hidden')));
    stopReporting();
    if (activeVideo) {
      const prevItem = activeItem;
      const posTicks = (activeVideo.currentTime || 0) * TICKS_PER_SEC;
      // 先解绑事件再移除 src/track，避免关闭瞬间误触发 onerror
      activeVideo.onerror = null;
      activeVideo.onloadedmetadata = null;
      activeVideo.onended = null;
      activeVideo.onpause = null;
      activeVideo.onplay = null;
      activeVideo.onseeked = null;
      if (prevItem && !stoppedReported) {
        stoppedReported = true;
        reportState('/Sessions/Playing/Stopped', posTicks, { keepalive: true });
      }
      activeVideo.pause();
      activeVideo.querySelectorAll('track').forEach((t) => t.remove());
      activeVideo.removeAttribute('src');
      activeVideo.load();
    }
    activeTrackEls = [];
    if (modal) modal.classList.add('hidden');
    activeItem = null;
    activeVideo = null;
    stoppedReported = false;
    const cb = window.__onPlayerClosed;
    window.__onPlayerClosed = null;
    if (wasOpen && !skipCallback && typeof cb === 'function') {
      cb();
    }
  }

  function openPlayer({ item, file, startTicks = 0, selectedSubtitleKey = null, token, onClose }) {
    if (activeItem && activeVideo && !stoppedReported) {
      stoppedReported = true;
      reportState('/Sessions/Playing/Stopped', (activeVideo.currentTime || 0) * TICKS_PER_SEC, { keepalive: true });
      stopReporting();
    }
    applySubtitleStyle();
    window.__onPlayerClosed = onClose;
    activeItem = item;
    activeToken = token;
    stoppedReported = false;

    const wp = getWebPrefs();
    const modal = $('#player-modal');
    const video = $('#player-video');
    const titleEl = $('#player-title');
    const subSelect = $('#player-sub-select');
    const errBox = $('#player-error');
    const copyBtn = $('#player-copy-url');
    const fullUrl = window.location.origin + directUrl(item.id, file.id, token);

    activeVideo = video;
    titleEl.textContent = item.title || '播放';
    errBox.classList.add('hidden');
    errBox.textContent = '';

    video.querySelectorAll('track').forEach((t) => t.remove());
    activeTrackEls = [];
    subSelect.innerHTML = '<option value="-1">关闭字幕</option>';

    const subs = (file.subtitles || []).filter((s) => ['srt', 'vtt', 'ass', 'ssa'].includes(String(s.format || '').toLowerCase()));
    let defaultSubIdx = -1;
    const explicitExtIdx = selectedSubtitleKey && String(selectedSubtitleKey).startsWith('ext:')
      ? Number(String(selectedSubtitleKey).slice(4))
      : null;
    subs.forEach((sub, idx) => {
      const track = document.createElement('track');
      track.kind = 'subtitles';
      track.label = sub.title || sub.language || `字幕 ${idx + 1}`;
      track.srclang = sub.language || 'zh';
      track.src = subtitleVttUrl(item.id, file.id, sub.sub_index, token);
      track.default = false;
      track.dataset.subIdx = String(idx);
      track.onerror = () => {
        window.QI?.toast?.(`字幕「${track.label}」加载失败`, false);
      };
      video.appendChild(track);
      activeTrackEls.push(track);

      const opt = document.createElement('option');
      opt.value = String(idx);
      opt.textContent = `${track.label} (${String(sub.format || '').toUpperCase()})`;
      subSelect.appendChild(opt);
      if (explicitExtIdx !== null && sub.sub_index === explicitExtIdx) {
        defaultSubIdx = idx;
      } else if (explicitExtIdx === null && selectedSubtitleKey !== 'none' && defaultSubIdx === -1 && sub.is_default && wp.auto_select_sub !== false) {
        defaultSubIdx = idx;
      }
    });

    const applySubSelection = (chosen) => {
      for (let i = 0; i < video.textTracks.length; i++) {
        video.textTracks[i].mode = 'disabled';
      }
      if (chosen >= 0 && activeTrackEls[chosen]?.track) {
        activeTrackEls[chosen].track.mode = 'showing';
      }
    };

    subSelect.onchange = () => applySubSelection(Number(subSelect.value));

    if (defaultSubIdx >= 0) {
      subSelect.value = String(defaultSubIdx);
    }

    copyBtn.onclick = async () => {
      try {
        await navigator.clipboard.writeText(fullUrl);
        copyBtn.textContent = '已复制直连地址';
        setTimeout(() => (copyBtn.textContent = '复制直连地址'), 1800);
      } catch {
        prompt('请手动复制直连播放 URL（可用于 Infuse / IINA / VLC）：', fullUrl);
      }
    };

    video.src = directUrl(item.id, file.id, token);
    const startSec = startTicks > 0 ? startTicks / TICKS_PER_SEC : 0;

    video.onloadedmetadata = () => {
      if (startSec > 2 && (!video.duration || startSec < video.duration - 5)) {
        try { video.currentTime = startSec; } catch { /* ignore */ }
      }
      if (defaultSubIdx >= 0) applySubSelection(defaultSubIdx);
      video.play().catch(() => {});
    };

    video.onpause = () => {
      if (activeItem && !video.ended && !stoppedReported) {
        reportState('/Sessions/Playing/Progress', (video.currentTime || 0) * TICKS_PER_SEC, { isPaused: true });
      }
    };

    video.onplay = () => {
      if (activeItem && !stoppedReported) {
        reportState('/Sessions/Playing/Progress', (video.currentTime || 0) * TICKS_PER_SEC, { isPaused: false });
      }
    };

    video.onseeked = () => {
      if (activeItem && !stoppedReported) {
        reportState('/Sessions/Playing/Progress', (video.currentTime || 0) * TICKS_PER_SEC, { isPaused: Boolean(video.paused) });
      }
    };

    video.onerror = () => {
      errBox.textContent =
        '当前浏览器不支持直接解码此视频/音频封装（例如 MKV / HEVC / DTS / TrueHD）。本项目为纯 Direct Play 零转码架构，请点击右上角「复制直连地址」在 Infuse、IINA、VLC 或 Safari 中无损原画播放。';
      errBox.classList.remove('hidden');
    };

    video.onended = () => {
      if (!stoppedReported) {
        stoppedReported = true;
        const durTicks = (video.duration || 0) * TICKS_PER_SEC;
        reportState('/Sessions/Playing/Stopped', durTicks);
      }
      stopReporting();
    };

    modal.classList.remove('hidden');
    reportState('/Sessions/Playing', startTicks);
    stopReporting();
    reportTimer = setInterval(() => {
      if (activeVideo && !activeVideo.paused) {
        reportState('/Sessions/Playing/Progress', activeVideo.currentTime * TICKS_PER_SEC);
      }
    }, 10_000);
  }

  document.addEventListener('DOMContentLoaded', () => {
    const closeBtn = $('#player-close');
    if (closeBtn) closeBtn.onclick = () => closePlayer();
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && !$('#player-modal').classList.contains('hidden')) {
        closePlayer();
      }
    });
    window.addEventListener('pagehide', () => {
      if (activeItem && activeVideo && !stoppedReported) {
        stoppedReported = true;
        reportState('/Sessions/Playing/Stopped', (activeVideo.currentTime || 0) * TICKS_PER_SEC, { keepalive: true });
      }
    });
  });

  window.QnapPlayer = { open: openPlayer, close: closePlayer, directUrl, applySubtitleStyle };
})();
