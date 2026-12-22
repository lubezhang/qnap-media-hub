(() => {
  const TICKS_PER_SEC = 10_000_000;
  let reportTimer = null;
  let activeItem = null;
  let activeToken = '';
  let activeVideo = null;

  const $ = (sel) => document.querySelector(sel);

  function directUrl(itemId, fileId, token) {
    const q = new URLSearchParams({ static: 'true', MediaSourceId: fileId, api_key: token });
    return `/Videos/${encodeURIComponent(itemId)}/stream?${q.toString()}`;
  }

  function subtitleVttUrl(itemId, fileId, subIndex, token) {
    const q = new URLSearchParams({ api_key: token });
    return `/api/stream/subtitles/${encodeURIComponent(itemId)}/${encodeURIComponent(fileId)}/${subIndex}.vtt?${q.toString()}`;
  }

  async function reportState(endpoint, positionTicks) {
    if (!activeItem || !activeToken) return;
    try {
      await fetch(endpoint, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          'X-Emby-Token': activeToken,
        },
        body: JSON.stringify({
          ItemId: activeItem.id,
          PositionTicks: Math.max(0, Math.round(positionTicks)),
        }),
      });
    } catch {
      // 忽略网络瞬断
    }
  }

  function stopReporting() {
    if (reportTimer) {
      clearInterval(reportTimer);
      reportTimer = null;
    }
  }

  function closePlayer() {
    stopReporting();
    if (activeVideo && activeItem) {
      const posTicks = (activeVideo.currentTime || 0) * TICKS_PER_SEC;
      reportState('/Sessions/Playing/Stopped', posTicks);
      activeVideo.pause();
      activeVideo.removeAttribute('src');
      activeVideo.load();
    }
    const modal = $('#player-modal');
    if (modal) modal.classList.add('hidden');
    activeItem = null;
    activeVideo = null;
    if (typeof window.__onPlayerClosed === 'function') {
      window.__onPlayerClosed();
    }
  }

  function openPlayer({ item, file, startTicks = 0, token, onClose }) {
    window.__onPlayerClosed = onClose;
    activeItem = item;
    activeToken = token;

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

    // 清理旧轨道
    video.querySelectorAll('track').forEach((t) => t.remove());
    subSelect.innerHTML = '<option value="-1">关闭字幕</option>';

    const subs = (file.subtitles || []).filter((s) => ['srt', 'vtt'].includes(String(s.format || '').toLowerCase()));
    subs.forEach((sub, idx) => {
      const track = document.createElement('track');
      track.kind = 'subtitles';
      track.label = sub.title || sub.language || `字幕 ${idx + 1}`;
      track.srclang = sub.language || 'zh';
      track.src = subtitleVttUrl(item.id, file.id, sub.sub_index, token);
      if (sub.is_default || idx === 0) track.default = false;
      track.dataset.subIdx = String(idx);
      video.appendChild(track);

      const opt = document.createElement('option');
      opt.value = String(idx);
      opt.textContent = track.label;
      subSelect.appendChild(opt);
    });

    subSelect.onchange = () => {
      const chosen = Number(subSelect.value);
      for (let i = 0; i < video.textTracks.length; i++) {
        video.textTracks[i].mode = i === chosen ? 'showing' : 'disabled';
      }
    };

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
      video.play().catch(() => {});
    };

    video.onerror = () => {
      errBox.textContent =
        '当前浏览器不支持直接解码此视频/音频封装（例如 MKV / HEVC / DTS / TrueHD）。本项目为纯 Direct Play 零转码架构，请点击右上角「复制直连地址」在 Infuse、IINA、VLC 或 Safari 中无损原画播放。';
      errBox.classList.remove('hidden');
    };

    video.onended = () => {
      const durTicks = (video.duration || 0) * TICKS_PER_SEC;
      reportState('/Sessions/Playing/Stopped', durTicks);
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
    if (closeBtn) closeBtn.onclick = closePlayer;
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && !$('#player-modal').classList.contains('hidden')) {
        closePlayer();
      }
    });
  });

  window.QnapPlayer = { open: openPlayer, close: closePlayer, directUrl };
})();
