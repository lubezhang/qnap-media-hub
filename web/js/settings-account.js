(() => {
  const { $, escapeHtml, toast, formatTime, getWebPrefs, setWebPrefs, api, openModal, closeModal, state } = window.QI;

  async function renderAccount(root) {
    const data = await api('/api/admin/account');
    const prefs = data.preferences || {};
    root.innerHTML = `
      <div class="page-head">
        <div>
          <h2>账户设置</h2>
          <div class="page-subtitle">当前账号资料、个人语言偏好与密码安全</div>
        </div>
      </div>
      <div class="card">
        <h3>个人音轨与字幕偏好</h3>
        <form id="acc-prefs-form">
          <div class="setting-row">
            <div class="setting-info"><strong>首选音轨语言</strong></div>
            <div class="setting-control narrow"><input id="ap-aud" value="${escapeHtml(prefs.preferred_audio_language || 'zh')}"></div>
          </div>
          <div class="setting-row">
            <div class="setting-info"><strong>首选字幕语言</strong></div>
            <div class="setting-control narrow"><input id="ap-sub" value="${escapeHtml(prefs.preferred_subtitle_language || 'zh')}"></div>
          </div>
          <div class="setting-row">
            <div class="setting-info"><strong>字幕显示模式</strong></div>
            <div class="setting-control">
              <select id="ap-mode">
                <option value="0" ${prefs.subtitle_mode === 0 ? 'selected' : ''}>手动</option>
                <option value="1" ${prefs.subtitle_mode === 1 ? 'selected' : ''}>外语音频时自动显示</option>
                <option value="2" ${prefs.subtitle_mode === 2 ? 'selected' : ''}>始终显示</option>
              </select>
            </div>
          </div>
          <div class="setting-row">
            <div class="setting-info"><strong>自动选择音轨</strong></div>
            <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="ap-auto" ${prefs.auto_select_audio !== false ? 'checked' : ''}> 开启</label></div>
          </div>
          <div class="actions end"><button type="submit" class="btn primary">保存偏好</button></div>
        </form>
      </div>
      <div class="card">
        <h3>修改当前账号密码</h3>
        <form id="acc-pwd-form" class="form-grid">
          <label>当前密码 <input type="password" id="pwd-old" required></label>
          <label>新密码（至少 6 位） <input type="password" id="pwd-new" minlength="6" required></label>
          <div class="form-actions"><button type="submit" class="btn primary">更新密码</button></div>
        </form>
      </div>`;
    $('#acc-prefs-form', root).onsubmit = async (e) => {
      e.preventDefault();
      await api('/api/admin/account/preferences', {
        method: 'PUT',
        body: JSON.stringify({
          preferred_audio_language: $('#ap-aud', root).value.trim() || 'zh',
          preferred_subtitle_language: $('#ap-sub', root).value.trim() || 'zh',
          subtitle_mode: Number($('#ap-mode', root).value),
          auto_select_audio: $('#ap-auto', root).checked,
        }),
      });
      toast('已保存个人偏好');
    };
    $('#acc-pwd-form', root).onsubmit = async (e) => {
      e.preventDefault();
      try {
        await api('/api/admin/password', {
          method: 'PUT',
          body: JSON.stringify({ old_password: $('#pwd-old', root).value, new_password: $('#pwd-new', root).value }),
        });
        toast('密码已更新');
        $('#acc-pwd-form', root).reset();
      } catch (err) { toast(err.message, false); }
    };
  }

  async function renderDevices(root) {
    const scope = state.user?.is_admin ? 'all' : 'self';
    const devices = await api(`/api/admin/devices?scope=${scope}`);
    root.innerHTML = `
      <div class="page-head">
        <div>
          <h2>已授权设备</h2>
          <div class="page-subtitle">管理已登录的 Web / Infuse / Plex 客户端凭证（Token 已脱敏展示）</div>
        </div>
        <button class="btn" id="dev-refresh">刷新</button>
      </div>
      <div class="card">
        ${devices.length ? `
          <table class="data-table">
            <thead><tr><th>用户</th><th>协议</th><th>客户端 / 设备</th><th>凭证预览</th><th>最近活跃</th><th>操作</th></tr></thead>
            <tbody>
              ${devices.map((d) => `
                <tr>
                  <td>${escapeHtml(d.username || d.user_id)}</td>
                  <td><span class="badge ${d.protocol === 'plex' ? 'accent' : 'info'}">${escapeHtml(d.protocol)}</span></td>
                  <td>${escapeHtml([d.client_name, d.device_name].filter(Boolean).join(' · ') || '浏览器/API')}</td>
                  <td><code>${escapeHtml(d.token_preview)}</code></td>
                  <td class="muted small">${formatTime(d.last_used_at)}</td>
                  <td><button class="btn danger small" data-rev-id="${escapeHtml(d.token_id)}">撤销</button></td>
                </tr>`).join('')}
            </tbody>
          </table>` : '<div class="muted">暂无已授权设备</div>'}
      </div>`;
    $('#dev-refresh', root).onclick = () => renderDevices(root);
    root.querySelectorAll('[data-rev-id]').forEach((b) => {
      b.onclick = async () => {
        if (!confirm('确认撤销此设备凭证？撤销后该设备需重新登录。')) return;
        await api(`/api/admin/devices/${encodeURIComponent(b.dataset.revId)}`, { method: 'DELETE' });
        toast('已撤销授权'); renderDevices(root);
      };
    });
  }

  const WH_EVENTS = [
    ['media.play', '开始播放'],
    ['media.pause', '暂停播放'],
    ['media.stop', '停止播放'],
    ['media.scrobble', '自动已看'],
    ['library.new', '媒体库更新'],
  ];

  async function renderWebhooks(root) {
    const hooks = await api('/api/admin/webhooks');
    const openHookModal = (existing = null) => {
      const sel = new Set(existing?.events || WH_EVENTS.map((x) => x[0]));
      const body = openModal(existing ? '编辑 Webhook' : '添加 Webhook', `
        <form id="wh-form">
          <label>名称 <input id="wh-name" value="${escapeHtml(existing?.name || '')}" placeholder="例如：飞书播放通知" required></label>
          <label>目标 URL <input type="url" id="wh-url" value="${escapeHtml(existing?.url || '')}" placeholder="https://..." required></label>
          <div class="field-block">
            <span class="small muted">订阅事件</span>
            <div class="actions" style="margin-top:0">
              ${WH_EVENTS.map(([k, lbl]) => `<label class="checkbox-row small"><input type="checkbox" class="wh-ev" value="${k}" ${sel.has(k) ? 'checked' : ''}> ${lbl}</label>`).join('')}
            </div>
          </div>
          <label class="checkbox-row"><input type="checkbox" id="wh-en" ${existing ? (existing.enabled ? 'checked' : '') : 'checked'}> 启用此 Webhook</label>
          <div class="actions end">
            <button type="button" class="btn" id="wh-cancel">取消</button>
            <button type="submit" class="btn primary">保存</button>
          </div>
        </form>`, { size: 'small-modal' });
      $('#wh-cancel', body).onclick = closeModal;
      $('#wh-form', body).onsubmit = async (e) => {
        e.preventDefault();
        const payload = {
          name: $('#wh-name', body).value.trim(),
          url: $('#wh-url', body).value.trim(),
          events: Array.from(body.querySelectorAll('.wh-ev:checked')).map((x) => x.value),
          enabled: $('#wh-en', body).checked,
        };
        if (existing) await api(`/api/admin/webhooks/${encodeURIComponent(existing.id)}`, { method: 'PUT', body: JSON.stringify(payload) });
        else await api('/api/admin/webhooks', { method: 'POST', body: JSON.stringify(payload) });
        closeModal(); toast('已保存 Webhook'); renderWebhooks(root);
      };
    };

    root.innerHTML = `
      <div class="page-head">
        <div>
          <h2>Webhooks</h2>
          <div class="page-subtitle">在播放状态变更与媒体库更新时向外部 URL 推送 Plex 兼容 JSON 事件</div>
        </div>
        <button class="btn primary" id="wh-add-btn">+ 添加 Webhook</button>
      </div>
      <div class="card-list">
        ${hooks.length ? hooks.map((h) => `
          <div class="row-card">
            <div class="row-meta">
              <div><strong>${escapeHtml(h.name)}</strong><span class="badge ${h.enabled ? 'ok' : ''}">${h.enabled ? '启用' : '停用'}</span>${h.last_status ? `<span class="badge ${h.last_status < 400 ? 'ok' : 'err'}">HTTP ${h.last_status}</span>` : ''}</div>
              <div class="muted small"><code>${escapeHtml(h.url)}</code></div>
              <div class="muted small">事件：${(h.events || []).map(escapeHtml).join(', ')}${h.last_error ? ` · 最近错误：${escapeHtml(h.last_error)}` : ''}</div>
            </div>
            <div class="actions">
              <button class="btn small" data-test-wh="${escapeHtml(h.id)}">发送测试</button>
              <button class="btn small" data-edit-wh="${escapeHtml(h.id)}">编辑</button>
              <button class="btn danger small" data-del-wh="${escapeHtml(h.id)}">删除</button>
            </div>
          </div>`).join('') : '<div class="card muted">暂无 Webhook，点击右上角「+ 添加 Webhook」。</div>'}
      </div>`;
    $('#wh-add-btn', root).onclick = () => openHookModal(null);
    root.querySelectorAll('[data-edit-wh]').forEach((b) => {
      b.onclick = () => openHookModal(hooks.find((x) => x.id === b.dataset.editWh));
    });
    root.querySelectorAll('[data-test-wh]').forEach((b) => {
      b.onclick = async () => {
        try {
          const r = await api(`/api/admin/webhooks/${encodeURIComponent(b.dataset.testWh)}/test`, { method: 'POST' });
          toast(`测试成功（HTTP ${r.status}）`); renderWebhooks(root);
        } catch (e) { toast(`测试失败：${e.message}`, false); renderWebhooks(root); }
      };
    });
    root.querySelectorAll('[data-del-wh]').forEach((b) => {
      b.onclick = async () => {
        if (!confirm('删除此 Webhook？')) return;
        await api(`/api/admin/webhooks/${encodeURIComponent(b.dataset.delWh)}`, { method: 'DELETE' });
        toast('已删除'); renderWebhooks(root);
      };
    });
  }

  async function renderUsersAccess(root) {
    const [users, libs] = await Promise.all([api('/api/admin/users'), api('/api/admin/libraries')]);
    state.libraries = libs;
    root.innerHTML = `
      <div class="page-head">
        <div>
          <h2>管理媒体库访问</h2>
          <div class="page-subtitle">多用户账号、角色、可见媒体库白名单与 X-Plex-Token 签发</div>
        </div>
        <button class="btn primary" id="ua-add-btn">+ 新建用户</button>
      </div>
      <div class="card-list">
        ${users.map((u) => {
          const checks = u.is_admin
            ? '<span class="muted small">管理员默认可见全部媒体库</span>'
            : libs.map((l) => `<label class="checkbox-row small"><input type="checkbox" data-perm-u="${escapeHtml(u.id)}" value="${escapeHtml(l.id)}" ${(u.library_ids || []).includes(l.id) ? 'checked' : ''}> ${escapeHtml(l.name)}</label>`).join(' ');
          return `
            <div class="row-card">
              <div class="row-meta">
                <div><strong>${escapeHtml(u.username)}</strong><span class="badge ${u.is_admin ? 'accent' : ''}">${u.is_admin ? '管理员' : '普通用户'}</span></div>
                <div class="actions" style="margin-top:6px">${checks}</div>
              </div>
              <div class="actions">
                ${!u.is_admin ? `<button class="btn primary small" data-save-p="${escapeHtml(u.id)}">保存权限</button>` : ''}
                <button class="btn small" data-plex-t="${escapeHtml(u.id)}">生成 Plex Token</button>
                <button class="btn small" data-reset-u="${escapeHtml(u.id)}">重置密码</button>
                ${u.id !== state.user?.id ? `<button class="btn danger small" data-del-u="${escapeHtml(u.id)}">删除</button>` : ''}
              </div>
            </div>`;
        }).join('')}
      </div>`;

    $('#ua-add-btn', root).onclick = () => {
      const body = openModal('新建用户', `
        <form id="nu-form">
          <label>用户名 <input id="nu-name" required></label>
          <label>密码（至少 6 位） <input type="password" id="nu-pass" minlength="6" required></label>
          <label class="checkbox-row"><input type="checkbox" id="nu-admin"> 管理员权限</label>
          <div class="field-block"><span class="small muted">可见媒体库</span>
            <div class="actions" style="margin-top:0">${libs.map((l) => `<label class="checkbox-row small"><input type="checkbox" class="nu-lib" value="${escapeHtml(l.id)}"> ${escapeHtml(l.name)}</label>`).join('')}</div>
          </div>
          <div class="actions end"><button type="submit" class="btn primary">创建用户</button></div>
        </form>`, { size: 'small-modal' });
      $('#nu-form', body).onsubmit = async (e) => {
        e.preventDefault();
        try {
          await api('/api/admin/users', {
            method: 'POST',
            body: JSON.stringify({
              username: $('#nu-name', body).value.trim(),
              password: $('#nu-pass', body).value,
              is_admin: $('#nu-admin', body).checked,
              library_ids: Array.from(body.querySelectorAll('.nu-lib:checked')).map((x) => x.value),
            }),
          });
          closeModal(); toast('已创建用户'); renderUsersAccess(root);
        } catch (err) { toast(err.message, false); }
      };
    };

    root.querySelectorAll('[data-save-p]').forEach((b) => {
      b.onclick = async () => {
        const uid = b.dataset.saveP;
        const ids = Array.from(root.querySelectorAll(`input[data-perm-u="${uid}"]:checked`)).map((x) => x.value);
        await api(`/api/admin/users/${encodeURIComponent(uid)}/permissions`, { method: 'PUT', body: JSON.stringify({ library_ids: ids }) });
        toast('已更新权限');
      };
    });
    root.querySelectorAll('[data-plex-t]').forEach((b) => {
      b.onclick = async () => {
        const r = await api(`/api/admin/users/${encodeURIComponent(b.dataset.plexT)}/plex-token`, { method: 'POST' });
        prompt('已生成 X-Plex-Token（请妥善保存，仅显示一次）：', r.token);
      };
    });
    root.querySelectorAll('[data-reset-u]').forEach((b) => {
      b.onclick = async () => {
        const np = prompt('输入新密码（至少 6 位）：');
        if (!np || np.length < 6) return toast('密码至少 6 位', false);
        await api(`/api/admin/users/${encodeURIComponent(b.dataset.resetU)}`, { method: 'PUT', body: JSON.stringify({ password: np }) });
        toast('已重置密码');
      };
    });
    root.querySelectorAll('[data-del-u]').forEach((b) => {
      b.onclick = async () => {
        if (!confirm('确认删除此用户？')) return;
        await api(`/api/admin/users/${encodeURIComponent(b.dataset.delU)}`, { method: 'DELETE' });
        toast('已删除用户'); renderUsersAccess(root);
      };
    });
  }

  function renderWebSettings(root, section) {
    const wp = getWebPrefs();
    if (section === 'general') {
      root.innerHTML = `
        <div class="page-head"><div><h2>Web 端 · 常规</h2><div class="page-subtitle">当前浏览器本地界面偏好</div></div></div>
        <div class="card">
          <div class="setting-row">
            <div class="setting-info"><strong>海报墙卡片密度</strong></div>
            <div class="setting-control narrow">
              <select id="wp-density">
                <option value="compact" ${wp.density === 'compact' ? 'selected' : ''}>紧凑</option>
                <option value="normal" ${(wp.density || 'normal') === 'normal' ? 'selected' : ''}>标准</option>
                <option value="large" ${wp.density === 'large' ? 'selected' : ''}>宽松大图</option>
              </select>
            </div>
          </div>
          <div class="actions end"><button class="btn primary" id="wp-save">保存</button></div>
        </div>`;
      $('#wp-save', root).onclick = () => { setWebPrefs({ density: $('#wp-density', root).value }); toast('已保存界面偏好'); };
    } else if (section === 'quality') {
      root.innerHTML = `
        <div class="page-head"><div><h2>Web 端 · 画质与直连</h2></div></div>
        <div class="card">
          <div class="notice ok">当前采用 <strong>100% 原画直连 (Direct Play)</strong>，不压缩分辨率、不降码率、不触发服务端转码。</div>
          <p class="muted small">如需在 iPhone / Apple TV / Mac 上硬解 4K 杜比视界与 TrueHD，请在详情页点击「复制直连 URL」或在 Infuse 中直接添加本服务器。</p>
        </div>`;
    } else if (section === 'player') {
      root.innerHTML = `
        <div class="page-head"><div><h2>Web 端 · 播放器</h2><div class="page-subtitle">HTML5 直连播放器字幕外观与默认行为（即时生效）</div></div></div>
        <div class="card">
          <div class="setting-row">
            <div class="setting-info"><strong>字幕字号</strong></div>
            <div class="setting-control narrow">
              <select id="wp-sub-size">
                <option value="small" ${wp.sub_size === 'small' ? 'selected' : ''}>小 (16px)</option>
                <option value="medium" ${(wp.sub_size || 'medium') === 'medium' ? 'selected' : ''}>中 (20px)</option>
                <option value="large" ${wp.sub_size === 'large' ? 'selected' : ''}>大 (26px)</option>
              </select>
            </div>
          </div>
          <div class="setting-row">
            <div class="setting-info"><strong>字幕颜色</strong></div>
            <div class="setting-control narrow"><input type="color" id="wp-sub-color" value="${escapeHtml(wp.sub_color || '#ffffff')}"></div>
          </div>
          <div class="setting-row">
            <div class="setting-info"><strong>字幕背景透明度 (0–1)</strong></div>
            <div class="setting-control narrow"><input type="number" step="0.05" min="0" max="1" id="wp-sub-bg" value="${wp.sub_bg_opacity ?? 0.65}"></div>
          </div>
          <div class="setting-row">
            <div class="setting-info"><strong>自动开启默认外挂字幕</strong></div>
            <div class="setting-control narrow"><label class="checkbox-row"><input type="checkbox" id="wp-auto-sub" ${wp.auto_select_sub !== false ? 'checked' : ''}> 开启</label></div>
          </div>
          <div class="actions end"><button class="btn primary" id="wp-save-p">保存播放器偏好</button></div>
        </div>`;
      $('#wp-save-p', root).onclick = () => {
        setWebPrefs({
          sub_size: $('#wp-sub-size', root).value,
          sub_color: $('#wp-sub-color', root).value,
          sub_bg_opacity: Number($('#wp-sub-bg', root).value),
          auto_select_sub: $('#wp-auto-sub', root).checked,
        });
        toast('已应用播放器偏好');
      };
    } else {
      const v = document.createElement('video');
      const codecs = [
        ['H.264 (MP4)', 'video/mp4; codecs="avc1.42E01E, mp4a.40.2"'],
        ['HEVC / H.265', 'video/mp4; codecs="hvc1.1.6.L93.B0"'],
        ['VP9 (WebM)', 'video/webm; codecs="vp9, opus"'],
        ['AV1', 'video/mp4; codecs="av01.0.05M.08"'],
        ['AC3 (Dolby)', 'audio/mp4; codecs="ac-3"'],
      ];
      root.innerHTML = `
        <div class="page-head"><div><h2>Web 端 · 调试</h2><div class="page-subtitle">当前浏览器直连解码能力矩阵与连接诊断</div></div></div>
        <div class="card">
          <h3>浏览器解码支持</h3>
          <table class="data-table">
            <thead><tr><th>格式</th><th>canPlayType 结果</th></tr></thead>
            <tbody>
              ${codecs.map(([n, t]) => {
                const r = v.canPlayType(t) || '不支持';
                return `<tr><td>${n}</td><td><span class="badge ${r === 'probably' ? 'ok' : r === 'maybe' ? 'warn' : ''}">${escapeHtml(r)}</span></td></tr>`;
              }).join('')}
            </tbody>
          </table>
        </div>
        <div class="card">
          <h3>连接状态</h3>
          <div class="kv-grid small">
            <div><span class="muted">WebSocket 实时通道</span><span>${state.ws && state.ws.readyState === 1 ? '已连接' : '未连接/仅管理员'}</span></div>
            <div><span class="muted">User Agent</span><code style="word-break:break-all">${escapeHtml(navigator.userAgent)}</code></div>
          </div>
        </div>`;
    }
  }

  window.QnapAccount = { renderAccount, renderDevices, renderWebhooks, renderUsersAccess, renderWebSettings };
})();
