// View 7: Full Browser Configuration Studio, Android Keep-Alive Center, Credential Vault, Routines, MCP Snippets & Cross-Device Migration.
import { esc, labelOf } from '../../catalog.js';
import { store, canOperate, getLanes, getLane } from '../../store.js';
import { LLM_PRESETS } from '../oobe.js';
import { isAndroidNativeApk, isStandaloneApp, canDirectPromptInstall } from '../pwa.js';

function getAndroidKeepAliveState() {
  if (!isAndroidNativeApk()) return null;
  try {
    const raw = window.MingyueAndroid.getKeepAliveState?.();
    return raw ? JSON.parse(raw) : {};
  } catch {
    return {};
  }
}

function collectKnownWarehouses() {
  const seen = new Map();
  for (const b of Object.values(store.teamBlocks || {})) {
    for (const bld of b.buildings || []) {
      if (bld.ours && bld.type === 'WAREHOUSE' && bld.grid_id) {
        seen.set(bld.grid_id, bld.owner_slug || '我方');
      }
    }
  }
  for (const [gid] of Object.entries(store.team?.policy?.warehouse_products || {})) {
    if (!seen.has(gid)) seen.set(gid, '已绑定');
  }
  return [...seen.entries()];
}

export function renderSettingsView(uiState) {
  const ctl = canOperate();
  const cfg = store.config;
  const tab = uiState.settingsTab || 'general';

  if (!ctl) {
    return `
      <div class="bento-card subtle">
        <b>🔒 只读访客模式</b>
        <p class="muted" style="margin-top:6px;font-size:12.5px">当前连接无管理员控制权限，无法查看或修改中枢配置与凭证保险箱。</p>
      </div>
    `;
  }

  if (!cfg) {
    return '<div class="empty-state">正在读取中枢热配置与凭证保险箱状态…</div>';
  }

  const rt = cfg.runtime || {};
  const org = cfg.org || {};
  const town = cfg.town || {};
  const llm = cfg.llm || {};
  const routines = cfg.routines || {};
  const dash = cfg.dashboard || {};
  const creds = cfg.credentials || { active: [], retired: [] };
  const mcp = cfg.mcp || {};
  const whProducts = store.team?.policy?.warehouse_products || cfg.policy?.warehouse_products || {};

  let html = `
    <div class="seg-tabs">
      <button type="button" class="seg-tab ${tab === 'general' ? 'is-active' : ''}" data-set-tab="general">🌐 连接、应用与保活</button>
      <button type="button" class="seg-tab ${tab === 'llm' ? 'is-active' : ''}" data-set-tab="llm">🧠 模型与例行引擎</button>
      <button type="button" class="seg-tab ${tab === 'vault' ? 'is-active' : ''}" data-set-tab="vault">🔑 凭证箱与专仓<i class="cnt">${creds.active?.length || 0}</i></button>
      <button type="button" class="seg-tab ${tab === 'mcp' ? 'is-active' : ''}" data-set-tab="mcp">🔌 MCP 与备份迁徙</button>
    </div>
  `;

  /* ================================================================ Tab 1: General, App Install, Android Keep-Alive & Org/Town */
  if (tab === 'general') {
    const androidState = getAndroidKeepAliveState();
    const standalone = isStandaloneApp();
    const townProbe = uiState.settingsTownProbe;

    html += `
      <div class="bento-card accent-gold">
        <div class="row-between">
          <div class="row-wrap">
            <b>📦 当前运行形态：${isAndroidNativeApk() ? 'Android 原生保活客户端' : rt.loose_mode ? '散装目录模式（🌟 官方最推荐）' : '单文件独立便携模式'}</b>
            <span class="badge gold">Rust Core v${esc(rt.version || '2.0.1')} · ${esc(rt.os || '')}/${esc(rt.arch || '')}</span>
          </div>
          <div class="row-inline">
            ${!isAndroidNativeApk() ? `
              <button type="button" class="btn ${standalone ? '' : 'primary'}" data-action="install-pwa">
                ${standalone ? '✓ 已安装为独立应用' : canDirectPromptInstall() ? '📲 一键安装网页为应用' : '📲 将网页安装为应用'}
              </button>
            ` : ''}
            <button type="button" class="btn" data-set-act="open-oobe">重跑初始化向导</button>
          </div>
        </div>
        <div class="muted" style="margin-top:7px;font-size:12px;line-height:1.6">
          <b>为什么最推荐散装目录启动？</b> 配置文件 <code>${esc(rt.config_file || 'mingyue.json')}</code>、密钥文件 <code>mingyue.secrets.json</code> 与居民凭证目录 <code>${esc(rt.cred_dir || 'credentials/')}</code> 全部明文解耦在工作区，修改即刻热生效，多会话 Agent 协作零沙盒阻隔。同时你也可以点击上方按钮<b>将当前浏览器页面一键安装为独立桌面/手机应用</b>，获得无地址栏原生窗口体验！
        </div>
      </div>
    `;

    if (androidState) {
      html += `
        <div class="sec-head">📱 Android 原生多层后台保活中心 <small>息屏 / 切后台不断流</small></div>
        <div class="bento-card accent-violet">
          <div class="row-between" style="margin-bottom:8px">
            <div class="row-wrap">
              <span class="badge emerald">● 前台常驻服务运行中</span>
              <span class="badge ${androidState.ignoringBatteryOptimizations ? 'emerald' : 'amber'}">
                ${androidState.ignoringBatteryOptimizations ? '✓ 已加入电池白名单' : '⚠️ 未忽略电池优化（易被系统杀后台）'}
              </span>
            </div>
            <div class="row-inline">
              ${!androidState.ignoringBatteryOptimizations ? '<button type="button" class="btn primary" data-android-act="battery">一键加入电池白名单</button>' : ''}
              <button type="button" class="btn" data-android-act="autostart-settings">系统自启动设置 ↗</button>
            </div>
          </div>

          <div class="policy-sec">
            <label class="check-row">
              <input type="checkbox" data-android-toggle="wakeLock" ${androidState.wakeLock !== false ? 'checked' : ''}>
              <span><b>CPU 唤醒锁 (PARTIAL_WAKE_LOCK)</b> — 手机息屏锁屏后继续维持 Rust 例行与 AI 思考调度</span>
            </label>
            <label class="check-row">
              <input type="checkbox" data-android-toggle="wifiLock" ${androidState.wifiLock !== false ? 'checked' : ''}>
              <span><b>Wi-Fi 低延迟常亮锁 (WIFI_MODE_FULL_LOW_LATENCY)</b> — 防止锁屏后无线网卡休眠断连</span>
            </label>
            <label class="check-row">
              <input type="checkbox" data-android-toggle="silentAudio" ${androidState.silentAudio ? 'checked' : ''}>
              <span><b>深度防杀静音音轨保活</b> — 针对 MIUI / HyperOS / ColorOS / OriginOS 严苛杀后台机型的零振幅保活锁</span>
            </label>
            <label class="check-row">
              <input type="checkbox" data-android-toggle="bootAutoStart" ${androidState.bootAutoStart ? 'checked' : ''}>
              <span><b>手机重启后自动拉起中枢服务</b> — 开机自动恢复后台驻守</span>
            </label>
          </div>

          <div class="row-between" style="margin-top:10px">
            <span class="muted" style="font-size:11.5px">数据目录：<code>${esc(rt.data_dir || '')}</code></span>
            <div class="row-inline">
              <button type="button" class="btn" data-android-act="restart-engine">🔄 重启内置 Rust 引擎</button>
              <button type="button" class="btn danger" data-android-act="stop-exit">彻底退出保活与服务</button>
            </div>
          </div>
        </div>
      `;
    }

    html += `
      <form class="bento-card form-stack" data-ctl-form="settings_general" data-key="form:settings_general">
        <div class="sec-head" style="margin-top:0">商会身份旗号与小镇连接 <small>保存后全栈零重启立即热生效</small></div>

        <div class="policy-sec">
          <div class="policy-sec-title">1. 小镇游戏服务器</div>
          <label>
            服务器地址 (town.base_url)
            <div class="row-inline">
              <input id="set-town-url" name="town_base_url" class="grow" value="${esc(town.base_url || 'https://whaletown.gerdor.top')}" required>
              <button type="button" class="btn" data-set-act="probe-town">⚡ 测速连通</button>
            </div>
          </label>
          ${townProbe ? (townProbe.ok
            ? `<div class="muted" style="color:var(--emerald);font-size:12px">✓ 延迟 ${townProbe.latency_ms}ms · ${esc(townProbe.town_name)}（赛季 ${esc(townProbe.season)}，在线/入籍 ${townProbe.online_count}/${townProbe.resident_count}）</div>`
            : `<div style="color:var(--coral);font-size:12px">✕ ${esc(townProbe.error || '连接失败')}</div>`
          ) : ''}
        </div>

        <div class="policy-sec">
          <div class="policy-sec-title">2. 商会品牌、天梯识别与开号前缀</div>
          <div class="row-inline">
            <label class="grow">商会全称 (org.name)<input name="org_name" value="${esc(org.name || '星港商会')}" maxlength="20" required></label>
            <label class="grow">左上角指挥台标题 (hub_title)<input name="org_hub_title" value="${esc(org.hub_title || '')}" maxlength="24" placeholder="留空自动生成"></label>
          </div>
          <div class="row-inline">
            <label class="grow">简称 (short_name)<input name="org_short_name" value="${esc(org.short_name || '')}" maxlength="10" placeholder="留空自动提取"></label>
            <label class="grow">新居民前缀 (slug_prefix)<input name="org_slug_prefix" value="${esc(org.slug_prefix || 'wt')}" maxlength="8" required></label>
            <label style="width:96px">起始编号<input name="org_slug_start" type="number" min="1" max="999" value="${esc(org.slug_start ?? 1)}"></label>
          </div>
          <div class="row-inline">
            <label class="grow">主基地坐标 (base_block)<input name="org_base_block" value="${esc(org.base_block || '3,3')}" placeholder="3,3"></label>
            <label class="grow">出生点坐标 (spawn_block)<input name="org_spawn_block" value="${esc(org.spawn_block || '3,3')}" placeholder="3,3"></label>
          </div>
          <label>天梯模型阵营识别关键词（空格或逗号分隔）<input name="org_aliases" value="${esc((org.arena_aliases || []).join(', '))}" placeholder="例：星港, starport"></label>
        </div>

        <div class="policy-sec">
          <div class="policy-sec-title">3. 远程 Tailscale / 局域网访问白名单</div>
          <div class="row-inline">
            <label class="grow">允许额外访问的 Host / 局域网 IP（逗号分隔，热生效）<input name="dash_extra_hosts" value="${esc((dash.extra_hosts || []).join(', '))}" placeholder="例：192.168.1.88, myhub.example.com"></label>
            <label class="grow">Tailscale 管理员邮箱（留空自动读取本机登录账号）<input name="dash_admins" value="${esc((dash.admins || []).join(', '))}" placeholder="例：you@github"></label>
          </div>
          <label class="check-row"><input type="checkbox" name="dash_open_browser" ${dash.open_browser !== false ? 'checked' : ''}> 命令行启动服务端时自动弹出浏览器看板</label>
        </div>

        <div class="row-between">
          <button type="submit" class="btn primary">💾 保存身份与连接设置（立即热生效）</button>
          <span class="muted" style="font-size:11.5px">写入 <code>mingyue.json</code></span>
        </div>
      </form>
    `;
    return html;
  }

  /* ================================================================ Tab 2: LLM Gateway & Deterministic Routines */
  if (tab === 'llm') {
    const llmProbe = uiState.settingsLlmProbe;
    const models = uiState.settingsModels || [];
    const datalist = models.length
      ? `<datalist id="settings-llm-models">${models.map((m) => `<option value="${esc(m)}"></option>`).join('')}</datalist>`
      : '';

    html += `
      <form class="bento-card form-stack" data-ctl-form="settings_llm" data-key="form:settings_llm">
        <div class="sec-head" style="margin-top:0">大模型网关与推理参数 <small>密钥独立存储于 mingyue.secrets.json</small></div>

        <div class="filter-pills" style="margin-bottom:2px">
          ${LLM_PRESETS.filter((p) => !p.skipLlm).map((p) => `
            <button type="button" class="fpill" data-set-llm-preset="${p.id}">${esc(p.label)}</button>
          `).join('')}
        </div>

        <div class="row-inline">
          <label class="grow">接口 Base URL<input id="set-llm-url" name="llm_base_url" value="${esc(llm.base_url || 'https://api.deepseek.com')}" required></label>
          <label class="grow">默认主模型
            <div class="row-inline">
              <input id="set-llm-model" name="llm_model" class="grow" value="${esc(llm.model || 'deepseek-chat')}" required ${models.length ? 'list="settings-llm-models"' : ''}>
              <button type="button" class="btn" data-set-act="fetch-models">拉取模型</button>
            </div>
            ${datalist}
          </label>
        </div>

        <div class="row-inline">
          <label class="grow">
            API Key ${llm.has_api_key ? `<span class="badge emerald" style="margin-left:4px">已配置 ${esc(llm.api_key_masked)}</span>` : '<span class="badge amber" style="margin-left:4px">未配置密钥</span>'}
            <div class="row-inline">
              <input id="set-llm-key" name="llm_api_key" type="password" class="grow" placeholder="${llm.has_api_key ? `当前 ${llm.api_key_masked}（留空保持不变，输入新值则替换）` : '粘贴 sk-... 密钥'}">
              <button type="button" class="btn" data-set-act="probe-llm">⚡ 测试连通</button>
              ${llm.has_api_key ? '<button type="button" class="btn danger" data-set-act="clear-llm-key">清除密钥</button>' : ''}
            </div>
          </label>
          <label style="width:170px">环境变量回退名<input name="llm_api_key_env" value="${esc(llm.api_key_env || 'DEEPSEEK_API_KEY')}"></label>
        </div>

        ${llmProbe ? (llmProbe.ok
          ? `<div class="bento-card subtle" style="margin:0;border-color:var(--emerald-line)"><span class="badge emerald">✓ 响应成功 · ${llmProbe.latency_ms}ms</span> <span class="fg-2" style="font-size:12px">模型 <code>${esc(llmProbe.model)}</code> 回复：${esc(llmProbe.reply)}</span></div>`
          : `<div class="bento-card subtle" style="margin:0;border-color:var(--coral-line);color:var(--coral)">✕ ${esc(llmProbe.error || '测试失败')}</div>`
        ) : ''}

        <div class="row-inline">
          <label class="grow">采样温度 (Temperature)<input name="llm_temperature" type="number" step="0.05" min="0" max="2" value="${esc(llm.temperature ?? 0.2)}"></label>
          <label class="grow">最大输出 Token<input name="llm_max_tokens" type="number" min="256" max="65536" value="${esc(llm.max_tokens ?? 8000)}"></label>
          <label class="grow">请求超时 (秒)<input name="llm_timeout_sec" type="number" min="15" max="600" value="${esc(llm.timeout_sec ?? 180)}"></label>
          <label class="grow">单轮工具上限<input name="llm_max_tool_rounds" type="number" min="1" max="40" value="${esc(llm.max_tool_rounds ?? 8)}"></label>
        </div>

        <div class="sec-head" style="margin-top:6px">零 Token 确定性例行引擎 (` + '`routines`' + `) <small>无需大模型参与的高频保命与基建自动化</small></div>
        <div class="policy-sec">
          <label class="check-row"><input type="checkbox" name="rt_feed_enabled" ${routines.feed_enabled !== false ? 'checked' : ''}> <b>自动防饿喂食</b> — 当在岗居民饱食度低于阈值时，优先挑背包中不挑食衰减的高效料理进食</label>
          <div class="row-inline">
            <label class="grow">触发进食饱食度阈值 (50~480)<input name="rt_feed_hunger_below" type="number" min="50" max="480" value="${esc(routines.feed_hunger_below ?? 320)}"></label>
            <label class="grow">巡检周期 (秒)<input name="rt_feed_every_sec" type="number" min="15" max="600" value="${esc(routines.feed_every_sec ?? 90)}"></label>
          </div>
          <label class="check-row"><input type="checkbox" name="rt_equip_enabled" ${routines.equip_enabled !== false ? 'checked' : ''}> <b>自动穿戴背包</b> — 空背槽且持有耐久 &gt; 5 的背包时自动装备扩容负重</label>
          <label class="check-row"><input type="checkbox" name="rt_propagate_enabled" ${routines.propagate_enabled !== false ? 'checked' : ''}> <b>自动良种扩繁</b> — 持有已探明物种 (` + '`remaining_uses > 0`' + `) 且解锁勘探技能时自动扩繁种子</label>
          <label class="check-row"><input type="checkbox" name="rt_farm_enabled" ${routines.farm_enabled !== false ? 'checked' : ''}> <b>农田自动收获与补种</b> — 农田成熟 (` + '`READY`' + `) 时自动收割入包</label>
          <div class="row-inline">
            <label class="check-row grow" style="padding-top:18px"><input type="checkbox" name="rt_farm_replant" ${routines.farm_replant !== false ? 'checked' : ''}> 收获后若随身有同物种种子立即原田复种</label>
            <label style="width:150px">农事巡检周期 (秒)<input name="rt_farm_every_sec" type="number" min="20" max="900" value="${esc(routines.farm_every_sec ?? 75)}"></label>
          </div>
          <label class="check-row"><input type="checkbox" name="rt_road_enabled" ${routines.road_enabled !== false ? 'checked' : ''}> <b>顺路修路领官方补贴</b> — 居民有木材且现金充裕时自动修缮脚下磨损道路赚取补贴与冠名</label>
          <div class="row-inline">
            <label class="grow">修路最低保留现金<input name="rt_road_min_coins" type="number" min="0" max="10000" value="${esc(routines.road_min_coins ?? 80)}"></label>
            <label class="grow">醒号扫描间隔 (秒)<input name="rt_sweep_awake_sec" type="number" min="15" max="600" value="${esc(routines.sweep_awake_sec ?? 75)}"></label>
            <label class="grow">睡号扫描间隔 (秒)<input name="rt_sweep_sleep_sec" type="number" min="60" max="3600" value="${esc(routines.sweep_sleep_sec ?? 900)}"></label>
          </div>
        </div>

        <div class="row-between">
          <button type="submit" class="btn primary">💾 保存模型与例行配置（立即热重载）</button>
          <span class="muted" style="font-size:11.5px">已持有大脑的业务线将无缝切换至新模型客户端</span>
        </div>
      </form>
    `;
    return html;
  }

  /* ================================================================ Tab 3: Credential Vault & One-Product-Per-Warehouse */
  if (tab === 'vault') {
    const lanes = getLanes();
    const knownWarehouses = collectKnownWarehouses();
    const boundEntries = Object.entries(whProducts);

    html += `
      <div class="bento-split">
        <div>
          <div class="sec-head" style="margin-top:0">🔑 批量导入居民永久凭证 <small>自动校验 /me 并入编</small></div>
          <form class="bento-card form-stack" data-ctl-form="cred_import" data-key="form:cred_import">
            <div class="row-inline">
              <label class="btn" style="cursor:pointer">
                📂 选择 &lt;slug&gt;.json 文件（支持多选）
                <input id="set-cred-files" type="file" accept=".json,application/json" multiple hidden>
              </label>
              <label class="grow">导入后默认分派至
                <select id="set-cred-lane" name="lane">
                  ${lanes.map((l) => `<option value="${esc(l.id)}" ${l.id === 'park' ? 'selected' : ''}>${esc(l.name)}</option>`).join('')}
                </select>
              </label>
            </div>
            <label>
              或粘贴 <code>permanent_token</code>（每行一个）或凭证 JSON 对象：
              <textarea name="raw_tokens" rows="3" placeholder="例：ptok_xxxxxxxx... 或 {&quot;slug&quot;:&quot;wt01&quot;,&quot;permanent_token&quot;:&quot;...&quot;}"></textarea>
            </label>
            <div class="row-between">
              <label class="check-row"><input type="checkbox" name="skip_verify"> 离线导入（跳过服务器 /me 联网校验）</label>
              <button type="submit" class="btn primary">立即导入激活</button>
            </div>
          </form>

          <div class="sec-head">📦 一产物一仓硬核验绑定器 <small>防止多 Agent 混存爆仓</small></div>
          <div class="bento-card form-stack">
            <p class="muted" style="font-size:12px">绑定后，Rust 工单执行器会在发包前拦截任何向该专仓存入其他产物的行为：</p>
            ${boundEntries.length ? `
              <div class="list-card" style="margin:0;box-shadow:none">
                ${boundEntries.map(([gid, code]) => `
                  <div class="list-row" style="padding:7px 0;align-items:center">
                    <code class="grow">${esc(gid)}</code>
                    <span class="badge gold">${esc(labelOf(code))} (${esc(code)})</span>
                    <button type="button" class="btn danger" data-wh-unbind="${esc(gid)}">解绑</button>
                  </div>
                `).join('')}
              </div>
            ` : '<div class="muted" style="font-size:12px">当前尚未设置专仓绑定。</div>'}

            <form class="row-inline" data-ctl-form="wh_bind">
              <input name="grid_id" class="input-box grow" list="known-wh-list" placeholder="仓库坐标 如 A:3,3:1,2" required>
              <datalist id="known-wh-list">
                ${knownWarehouses.map(([gid, owner]) => `<option value="${esc(gid)}">${esc(owner)}</option>`).join('')}
              </datalist>
              <input name="product_code" class="input-box" style="width:148px" placeholder="产物代码 如 RUBBER" required>
              <button type="submit" class="btn primary">＋ 绑定</button>
            </form>
          </div>
        </div>

        <div>
          <div class="sec-head" style="margin-top:0">在役居民凭证 (${creds.active?.length || 0}) <small>永不回传明文 Token</small></div>
          <div class="list-card">
            ${(creds.active || []).map((c) => {
              const ln = getLane(c.lane);
              return `
                <div class="list-row" style="align-items:center" data-key="vault:${esc(c.slug)}">
                  <div class="grow ell">
                    <div class="row-wrap" style="gap:6px">
                      <b>${esc(c.nickname || c.slug)}</b>
                      <code style="font-size:11.5px">@${esc(c.slug)}</code>
                      <span class="lane-tag sm" style="--lc:${esc(ln.color)}">${esc(ln.name)}</span>
                    </div>
                    <div class="muted mono" style="font-size:11px;margin-top:2px">Token: ${esc(c.token_masked)} · ${esc(c.rid || '待同步')}</div>
                  </div>
                  <button type="button" class="btn" data-cred-retire="${esc(c.slug)}" title="安全归档至 credentials/retired/，绝不删除文件">退役归档</button>
                </div>
              `;
            }).join('') || '<div class="muted" style="padding:14px 0;text-align:center">暂无在役凭证</div>'}
          </div>

          ${(creds.retired || []).length ? `
            <div class="sec-head">退役保险箱 (${creds.retired.length}) <small>位于 credentials/retired/</small></div>
            <div class="list-card">
              ${creds.retired.map((c) => `
                <div class="list-row" style="align-items:center" data-key="retired:${esc(c.slug)}">
                  <div class="grow ell">
                    <b>${esc(c.nickname || c.slug)}</b> <code>@${esc(c.slug)}</code>
                    <div class="muted mono" style="font-size:11px">Token: ${esc(c.token_masked)}</div>
                  </div>
                  <button type="button" class="btn primary" data-cred-restore="${esc(c.slug)}">恢复上岗</button>
                </div>
              `).join('')}
            </div>
          ` : ''}
        </div>
      </div>
    `;
    return html;
  }

  /* ================================================================ Tab 4: MCP Client Config & Cross-Device Backup/Migration */
  const mcpUrl = mcp.url || `${window.location.origin}/mcp`;
  const stdioSnippet = JSON.stringify({
    mcpServers: {
      mingyue: {
        command: rt.os === 'windows' ? 'mingyue.exe' : 'mingyue',
        args: ['mcp-stdio'],
      },
    },
  }, null, 2);

  const httpSnippet = JSON.stringify({
    mcpServers: {
      mingyue: {
        url: mcpUrl,
        headers: {
          Authorization: `Bearer ${uiState.revealedMcpToken || '<点击下方按钮复制真实 Token>'}`,
        },
      },
    },
  }, null, 2);

  html += `
    <div class="bento-split">
      <div>
        <div class="sec-head" style="margin-top:0">🔌 外部 AI Agent 夺舍一键挂载 <small>Claude Code / Cursor / Codex / Antigravity</small></div>
        <div class="bento-card form-stack">
          <div class="row-between">
            <b>方式 A：挂载本机零弹窗 Rust <code>mcp-stdio</code> 转接器（推荐）</b>
            <button type="button" class="btn primary" data-copy-text="${esc(stdioSnippet)}">复制配置 JSON</button>
          </div>
          <pre class="code-block">${esc(stdioSnippet)}</pre>
          <div class="muted" style="font-size:11.5px">自动读取 <code>${esc(mcp.token_file || '~/.config/mingyue/mcp.json')}</code>，支持多路并发 ` + '`wait`' + ` 与中枢热重启自动重握手。</div>

          <div class="row-between" style="margin-top:6px">
            <b>方式 B：Streamable HTTP 直连（<code>${esc(mcpUrl)}</code>）</b>
            <div class="row-inline">
              <button type="button" class="btn" data-set-act="reveal-mcp-token">${uiState.revealedMcpToken ? '复制 Bearer Token' : '读取并复制 Token'}</button>
              <button type="button" class="btn danger" data-set-act="rotate-mcp-token">重置 Token</button>
            </div>
          </div>
          <pre class="code-block">${esc(httpSnippet)}</pre>
        </div>
      </div>

      <div>
        <div class="sec-head" style="margin-top:0">📦 跨端备份与一键迁徙 <small>PC ⇄ Android ⇄ 服务器无缝搬家</small></div>
        <div class="bento-card form-stack">
          <div class="policy-sec">
            <b>1. 导出脱敏配置模板（适合分享与 Git 备份）</b>
            <p class="muted" style="font-size:12px">仅包含商会设置、业务线人格职责、触发器与授权策略，自动剥离全部 API Key 与居民 Token。</p>
            <div><button type="button" class="btn" data-backup-export="template">📤 下载脱敏配置模板 (.json)</button></div>
          </div>

          <div class="policy-sec">
            <b>2. 导出完整跨端迁徙包（含密钥与全部居民永久凭证）</b>
            <p class="muted" style="font-size:12px">打包 <code>mingyue.json</code> + <code>mingyue.secrets.json</code> + 全部 <code>credentials/*.json</code> + 智能体长期记忆，可直接导入手机 APK 或新电脑！请妥善保管导出文件。</p>
            <div><button type="button" class="btn primary" data-backup-export="full">🔐 下载完整迁徙包 (.json)</button></div>
          </div>

          <div class="policy-sec">
            <b>3. 从备份 / 迁徙包恢复</b>
            <div>
              <label class="btn" style="cursor:pointer">
                📥 选择备份或迁徙包 JSON 文件立即导入
                <input id="set-backup-file" type="file" accept=".json,application/json" hidden>
              </label>
            </div>
          </div>
        </div>

        <div class="sec-head">🛠️ 中枢进程维护</div>
        <div class="bento-card subtle row-between">
          <div>
            <b>平滑关闭溟月中枢服务</b>
            <div class="muted" style="font-size:11.5px;margin-top:2px">安全刷盘全部世界缓存与工单状态后退出后台进程（适合无控制台桌面模式）</div>
          </div>
          <button type="button" class="btn danger" data-set-act="shutdown-server">⏹ 关闭服务</button>
        </div>
      </div>
    </div>
  `;

  return html;
}
