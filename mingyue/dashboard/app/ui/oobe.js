// 4-Step Out-Of-Box Experience (OOBE) Wizard: Loose-Mode First Philosophy, PWA Install, Town Probe, Org, LLM & Resident Onboarding.
import { esc } from '../catalog.js';
import { controlActions } from '../api.js';
import { store, fetchSystemConfig, syncTeamStateNow, syncOverviewNow, getLanes } from '../store.js';
import { showToast } from './modal.js';
import { canDirectPromptInstall, isStandaloneApp, triggerPwaInstall } from './pwa.js';

export const LLM_PRESETS = [
  { id: 'deepseek', label: 'DeepSeek 官方', baseUrl: 'https://api.deepseek.com', model: 'deepseek-chat', env: 'DEEPSEEK_API_KEY' },
  { id: 'openai', label: 'OpenAI', baseUrl: 'https://api.openai.com/v1', model: 'gpt-4.1-mini', env: 'OPENAI_API_KEY' },
  { id: 'kimi', label: 'Kimi (Moonshot)', baseUrl: 'https://api.moonshot.cn/v1', model: 'kimi-k2-0711-preview', env: 'MOONSHOT_API_KEY' },
  { id: 'qwen', label: '通义千问', baseUrl: 'https://dashscope.aliyuncs.com/compatible-mode/v1', model: 'qwen-plus', env: 'DASHSCOPE_API_KEY' },
  { id: 'silicon', label: '硅基流动', baseUrl: 'https://api.siliconflow.cn/v1', model: 'deepseek-ai/DeepSeek-V3', env: 'SILICONFLOW_API_KEY' },
  { id: 'openrouter', label: 'OpenRouter', baseUrl: 'https://openrouter.ai/api/v1', model: 'deepseek/deepseek-chat-v3-0324', env: 'OPENROUTER_API_KEY' },
  { id: 'ollama', label: '本地 Ollama', baseUrl: 'http://127.0.0.1:11434/v1', model: 'qwen2.5:14b', env: 'OLLAMA_API_KEY', noKeyOk: true },
  { id: 'none', label: '暂不接模型（纯例行 + MCP 夺舍）', baseUrl: 'https://api.deepseek.com', model: 'deepseek-chat', env: 'DEEPSEEK_API_KEY', skipLlm: true },
];

export function createOobeController({ onFinished } = {}) {
  const root = document.getElementById('oobe-root');
  let autoPrompted = false;

  const wiz = {
    step: 1,
    busy: false,
    townUrl: 'https://whaletown.gerdor.top',
    townProbe: null,

    orgName: '星港商会',
    hubTitle: '星港中枢',
    customHubTitle: false,
    slugPrefix: 'wt',
    slugStart: 1,
    baseBlock: '3,3',
    spawnBlock: '3,3',

    llmPreset: 'deepseek',
    llmBaseUrl: 'https://api.deepseek.com',
    llmModel: 'deepseek-chat',
    llmApiKey: '',
    llmHasSavedKey: false,
    llmMaskedKey: '',
    llmSkip: false,
    llmModelsList: [],
    llmProbe: null,

    onboardTab: 'register', // 'register' | 'token' | 'bundle'
    firstNickname: '',
    firstLane: 'farm',
    tokenInput: '',
    importResult: null,
  };

  function isOpen() {
    return Boolean(root && !root.hidden);
  }

  function close() {
    if (!root) return;
    root.hidden = true;
    root.innerHTML = '';
  }

  async function hydrateFromBackend() {
    const cfg = await fetchSystemConfig({ includeMcpToken: false }).catch(() => null);
    if (!cfg?.ok) return;
    wiz.townUrl = cfg.town?.base_url || wiz.townUrl;
    const prevDefaultHub = `${wiz.orgName.replace(/(集团|商会|舰队|团队|公会|中枢)$/, '') || wiz.orgName}中枢`;
    wiz.orgName = cfg.org?.name || wiz.orgName;
    const incomingHub = cfg.org?.hub_title || '';
    wiz.hubTitle = incomingHub || `${wiz.orgName.replace(/(集团|商会|舰队|团队|公会|中枢)$/, '') || wiz.orgName}中枢`;
    wiz.customHubTitle = Boolean(incomingHub && incomingHub !== '星港中枢' && incomingHub !== prevDefaultHub && incomingHub !== `${wiz.orgName}中枢`);
    wiz.slugPrefix = cfg.org?.slug_prefix || 'wt';
    wiz.slugStart = cfg.org?.slug_start ?? 1;
    wiz.baseBlock = cfg.org?.base_block || '3,3';
    wiz.spawnBlock = cfg.org?.spawn_block || '3,3';
    wiz.llmBaseUrl = cfg.llm?.base_url || wiz.llmBaseUrl;
    wiz.llmModel = cfg.llm?.model || wiz.llmModel;
    wiz.llmHasSavedKey = Boolean(cfg.llm?.has_api_key);
    wiz.llmMaskedKey = cfg.llm?.api_key_masked || '';
    if (!wiz.firstNickname) {
      const short = wiz.orgName.replace(/(集团|商会|舰队|团队|公会|中枢)$/, '') || wiz.orgName;
      wiz.firstNickname = `${short.slice(0, 6)}·壹号`;
    }
  }

  function renderStepIndicator() {
    const steps = [
      [1, '启动与小镇连接'],
      [2, '商会身份旗号'],
      [3, '大模型大脑'],
      [4, '迎接首位居民'],
    ];
    return `
      <div class="oobe-steps">
        ${steps.map(([n, lbl]) => `
          <button type="button" class="oobe-step-pill ${wiz.step === n ? 'is-active' : wiz.step > n ? 'is-done' : ''}" data-oobe-jump="${n}">
            <span class="oobe-step-num">${wiz.step > n ? '✓' : n}</span>
            <span>${esc(lbl)}</span>
          </button>
        `).join('')}
      </div>
    `;
  }

  function renderStepBody() {
    if (wiz.step === 1) {
      const probe = wiz.townProbe;
      return `
        <div class="bento-card accent-gold">
          <div class="row-between">
            <b>🌟 部署形态建议：散装目录启动依然是第一推荐</b>
            <span class="badge gold">架构最佳实践</span>
          </div>
          <p class="fg-2" style="margin-top:6px;font-size:12.5px;line-height:1.65">
            虽然本项目同时支持 <b>Windows 单文件 EXE</b>、<b>Android 原生保活 APK</b> 与 <b>浏览器安装为独立应用 (PWA)</b>，但日常主力运行与二次开发<b>最推荐直接散装目录启动</b>（双击 <code>启动溟月中枢.bat</code> 或 <code>./start.sh</code>）：<code>mingyue.json</code>、<code>credentials/</code> 与 <code>mingyue/dashboard/</code> 全部明文落盘在当前目录，前端随改随刷新、多 Agent 读写凭证零阻碍！
          </p>
          ${!isStandaloneApp() ? `
            <div class="row-wrap" style="margin-top:9px">
              <button type="button" class="btn primary" data-oobe-act="install-pwa">
                📲 ${canDirectPromptInstall() ? '一键将当前网页安装为独立应用' : '查看将网页安装为应用指南'}
              </button>
              <span class="muted" style="font-size:11.5px">消除浏览器地址栏，获得原生桌面/手机图标</span>
            </div>
          ` : ''}
        </div>

        <div class="bento-card form-stack">
          <b>连接鲸鲸小镇游戏服务器</b>
          <label>
            小镇服务器地址 (Base URL)
            <div class="row-inline">
              <input id="oobe-town-url" class="grow" value="${esc(wiz.townUrl)}" placeholder="https://whaletown.gerdor.top">
              <button type="button" class="btn" data-oobe-act="probe-town" ${wiz.busy ? 'disabled' : ''}>⚡ 测速连通</button>
            </div>
          </label>
          ${probe ? (probe.ok
            ? `<div class="bento-card subtle" style="margin:0;border-color:var(--emerald-line)">
                <span class="badge emerald">✓ 连接畅通 · ${probe.latency_ms}ms</span>
                <span class="fg-2" style="margin-left:6px;font-size:12px"><b>${esc(probe.town_name)}</b> · 赛季 ${esc(probe.season)} · 地图 ${probe.grid_dim}×${probe.grid_dim} · 入籍 ${probe.resident_count} 人</span>
              </div>`
            : `<div class="bento-card subtle" style="margin:0;border-color:var(--coral-line);color:var(--coral)">✕ ${esc(probe.error || '连接失败')}</div>`
          ) : '<div class="muted" style="font-size:11.5px">默认连接鲸鲸小镇官方服；自建私服可在此填入对应地址。</div>'}
        </div>
      `;
    }

    if (wiz.step === 2) {
      const slugPreview = `${wiz.slugPrefix || 'wt'}${String(wiz.slugStart || 1).padStart(2, '0')}`;
      return `
        <div class="bento-card form-stack">
          <b>定制你的商会旗号与编号规则</b>
          <p class="muted" style="font-size:12px">以下三大要素已完全解耦，保存后将实时更新看板标题、天梯我方高亮与新居民账号命名：</p>
          <div class="row-inline">
            <label class="grow">商会 / 团队名称<input id="oobe-org-name" value="${esc(wiz.orgName)}" maxlength="16" placeholder="例：星港商会"></label>
            <label class="grow">指挥台左上角标题<input id="oobe-hub-title" value="${esc(wiz.hubTitle)}" maxlength="20" placeholder="例：星港中枢"></label>
          </div>
          <div class="row-inline">
            <label class="grow">本地凭证前缀 (slug_prefix)<input id="oobe-slug-prefix" value="${esc(wiz.slugPrefix)}" maxlength="8" placeholder="wt"></label>
            <label style="width:120px">起始序号<input id="oobe-slug-start" type="number" min="1" max="999" value="${esc(wiz.slugStart)}"></label>
            <label style="width:120px">主基地坐标<input id="oobe-base-block" value="${esc(wiz.baseBlock)}" placeholder="3,3"></label>
          </div>
          <div class="muted" style="font-size:11.5px">
            新入镇居民凭证将自动命名为 <code>credentials/${esc(slugPreview)}.json</code>；主基地路费估算将以区块 <code>${esc(wiz.baseBlock)}</code> 为圆心。
          </div>
        </div>
      `;
    }

    if (wiz.step === 3) {
      const probe = wiz.llmProbe;
      const modelDatalist = wiz.llmModelsList.length
        ? `<datalist id="oobe-llm-models">${wiz.llmModelsList.map((m) => `<option value="${esc(m)}"></option>`).join('')}</datalist>`
        : '';
      return `
        <div class="bento-card form-stack">
          <b>配置内置智能体大脑（兼容任意 OpenAI <code>/v1/chat/completions</code> 接口）</b>
          <div class="filter-pills" style="margin-bottom:2px">
            ${LLM_PRESETS.map((p) => `
              <button type="button" class="fpill ${wiz.llmPreset === p.id ? 'is-active' : ''}" data-oobe-preset="${p.id}">${esc(p.label)}</button>
            `).join('')}
          </div>

          ${wiz.llmSkip ? `
            <div class="bento-card subtle" style="margin:0">
              <b>✓ 已选择「无内置 API Key 模式」</b>
              <p class="fg-2" style="margin-top:5px;font-size:12.5px;line-height:1.6">
                即使不填写大模型密钥，溟月中枢的 <b>9 项零 Token 确定性例行程序</b>（自动喂食、闲置休眠、农田收获补种、修路拿补贴、穿背包等）依然全速运转；你随时可用 Claude Code / Cursor / Codex / Antigravity 通过 <b>MCP 夺舍</b> 接管任意业务线！
              </p>
            </div>
          ` : `
            <div class="row-inline">
              <label class="grow">接口地址 (Base URL)<input id="oobe-llm-url" value="${esc(wiz.llmBaseUrl)}" placeholder="https://api.deepseek.com"></label>
              <label class="grow">主控模型名称
                <div class="row-inline">
                  <input id="oobe-llm-model" class="grow" value="${esc(wiz.llmModel)}" placeholder="deepseek-chat" ${wiz.llmModelsList.length ? 'list="oobe-llm-models"' : ''}>
                  <button type="button" class="btn" data-oobe-act="fetch-models" title="从 /v1/models 拉取模型列表">拉取列表</button>
                </div>
                ${modelDatalist}
              </label>
            </div>
            <label>
              API 密钥（仅加密级隔离保存在本地 <code>mingyue.secrets.json</code>，绝不写入 <code>mingyue.json</code> 或上传网络）
              <div class="row-inline">
                <input id="oobe-llm-key" type="password" class="grow" value="${esc(wiz.llmApiKey)}" placeholder="${wiz.llmHasSavedKey ? `已保存密钥 (${wiz.llmMaskedKey})，留空保持不变` : '粘贴 sk-... 密钥'}">
                <button type="button" class="btn" data-oobe-act="probe-llm" ${wiz.busy ? 'disabled' : ''}>⚡ 测试模型</button>
              </div>
            </label>
            ${probe ? (probe.ok
              ? `<div class="bento-card subtle" style="margin:0;border-color:var(--emerald-line)"><span class="badge emerald">✓ 模型响应正常 · ${probe.latency_ms}ms</span> <span class="muted" style="font-size:12px">回复：${esc(probe.reply)}</span></div>`
              : `<div class="bento-card subtle" style="margin:0;border-color:var(--coral-line);color:var(--coral)">✕ ${esc(probe.error || '模型调用失败')}</div>`
            ) : ''}
          `}
        </div>
      `;
    }

    // Step 4: Resident Onboarding / Credential Import / Bundle Migration
    const lanes = getLanes();
    return `
      <div class="seg-tabs" style="margin-bottom:10px">
        <button type="button" class="seg-tab ${wiz.onboardTab === 'register' ? 'is-active' : ''}" data-oobe-tab="register">🆕 自动过三关注册新居民</button>
        <button type="button" class="seg-tab ${wiz.onboardTab === 'token' ? 'is-active' : ''}" data-oobe-tab="token">🔑 导入已有 Token / 凭证文件</button>
        <button type="button" class="seg-tab ${wiz.onboardTab === 'bundle' ? 'is-active' : ''}" data-oobe-tab="bundle">📦 导入跨端迁徙包</button>
      </div>

      ${wiz.onboardTab === 'register' ? `
        <div class="bento-card form-stack">
          <b>自动答题注册你的第一位小镇居民</b>
          <p class="fg-2" style="font-size:12px;line-height:1.6">
            内置 Rust 满分题库引擎将自动完成鲸鲸小镇三关准入考核，并自动将 <code>permanent_token</code> 落盘至 <code>credentials/</code> 目录。也可留空直接完成向导，稍后在指挥台随时批量申请开号。
          </p>
          <div class="row-inline">
            <label class="grow">首位居民昵称（可选，填好后完成时自动排队注册）<input id="oobe-first-nick" value="${esc(wiz.firstNickname)}" maxlength="12" placeholder="例：星港·壹号"></label>
            <label>初始归属业务线
              <select id="oobe-first-lane">
                ${(lanes.length ? lanes : [{ id: 'farm', name: '农务总管' }, { id: 'shop', name: '商贸掌柜' }, { id: 'park', name: '待命停放' }]).map((l) => `<option value="${esc(l.id)}" ${l.id === wiz.firstLane ? 'selected' : ''}>${esc(l.name)}</option>`).join('')}
              </select>
            </label>
          </div>
        </div>
      ` : ''}

      ${wiz.onboardTab === 'token' ? `
        <div class="bento-card form-stack">
          <b>导入已有居民 <code>permanent_token</code> 或 <code>&lt;slug&gt;.json</code></b>
          <div class="row-inline">
            <label class="btn" style="cursor:pointer">
              📂 选择一个或多个凭证 JSON 文件
              <input id="oobe-cred-files" type="file" accept=".json,application/json" multiple hidden>
            </label>
            <span class="muted" style="font-size:12px">或者在下方直接粘贴 Token 字符串 / JSON 数组：</span>
          </div>
          <textarea id="oobe-token-text" rows="3" placeholder="可直接粘贴 permanent_token（一行一个），或粘贴完整的 credentials JSON 内容…">${esc(wiz.tokenInput)}</textarea>
          <div class="row-inline">
            <button type="button" class="btn primary" data-oobe-act="import-creds" ${wiz.busy ? 'disabled' : ''}>立即校验并导入凭证</button>
          </div>
          ${wiz.importResult ? `<div class="bento-card subtle" style="margin:0">${esc(wiz.importResult)}</div>` : ''}
        </div>
      ` : ''}

      ${wiz.onboardTab === 'bundle' ? `
        <div class="bento-card form-stack">
          <b>从其他电脑或手机恢复完整迁徙包</b>
          <p class="muted" style="font-size:12px">选择在「设置 → 跨端备份与迁徙」导出的 <code>.json</code> 迁徙包，一键恢复配置、密钥、智能体编制与全部居民凭证：</p>
          <div>
            <label class="btn primary" style="cursor:pointer">
              📥 选择迁徙包 JSON 文件并立即恢复
              <input id="oobe-bundle-file" type="file" accept=".json,application/json" hidden>
            </label>
          </div>
          ${wiz.importResult ? `<div class="bento-card subtle" style="margin:0">${esc(wiz.importResult)}</div>` : ''}
        </div>
      ` : ''}

      <div class="bento-card subtle" style="margin-bottom:0">
        <b>🛡️ 安全承诺：完成后默认处于「◎ 观察演练模式」</b>
        <p class="muted" style="margin-top:4px;font-size:12px">所有工单会先经过静态 Lint 与 Dry-Run 演练，等你确认一切就绪后再从顶部栏一键切换至实盘执行。</p>
      </div>
    `;
  }

  function snapshotInputsFromDom() {
    if (!root || root.hidden) return;
    const val = (id) => document.getElementById(id)?.value;
    if (val('oobe-town-url') !== undefined) wiz.townUrl = val('oobe-town-url').trim();
    if (val('oobe-org-name') !== undefined) wiz.orgName = val('oobe-org-name').trim();
    if (val('oobe-hub-title') !== undefined) wiz.hubTitle = val('oobe-hub-title').trim();
    if (val('oobe-slug-prefix') !== undefined) wiz.slugPrefix = val('oobe-slug-prefix').trim();
    if (val('oobe-slug-start') !== undefined) wiz.slugStart = Math.max(1, Number(val('oobe-slug-start')) || 1);
    if (val('oobe-base-block') !== undefined) {
      wiz.baseBlock = val('oobe-base-block').trim() || '3,3';
      wiz.spawnBlock = wiz.baseBlock;
    }
    if (val('oobe-llm-url') !== undefined) wiz.llmBaseUrl = val('oobe-llm-url').trim();
    if (val('oobe-llm-model') !== undefined) wiz.llmModel = val('oobe-llm-model').trim();
    if (val('oobe-llm-key') !== undefined) wiz.llmApiKey = val('oobe-llm-key').trim();
    if (val('oobe-first-nick') !== undefined) wiz.firstNickname = val('oobe-first-nick').trim();
    if (val('oobe-first-lane') !== undefined) wiz.firstLane = val('oobe-first-lane');
    if (val('oobe-token-text') !== undefined) wiz.tokenInput = val('oobe-token-text');
  }

  function render() {
    if (!root) return;
    root.hidden = false;
    root.innerHTML = `
      <div class="modal-box oobe-box" role="dialog" aria-modal="true" aria-label="溟月中枢首次运行向导">
        <div class="modal-top">
          <div>
            <h2 style="font-size:16px;font-weight:700">🚀 欢迎使用溟月中枢 · 初始化向导</h2>
            <div class="muted" style="font-size:11.5px;margin-top:2px">零手动改配置 · 全浏览器热生效 · 随时可在「设置」中修改</div>
          </div>
          <button type="button" class="btn ghost" data-oobe-act="skip">先跳过向导 ✕</button>
        </div>
        <div class="modal-content">
          ${renderStepIndicator()}
          ${renderStepBody()}
        </div>
        <div class="modal-foot" style="justify-content:space-between">
          <div>
            ${wiz.step > 1 ? '<button type="button" class="btn" data-oobe-act="prev">← 上一步</button>' : ''}
          </div>
          <div class="row-inline">
            ${wiz.step < 4
              ? `<button type="button" class="btn primary" data-oobe-act="next" ${wiz.busy ? 'disabled' : ''}>下一步 →</button>`
              : `<button type="button" class="btn primary" data-oobe-act="finish" ${wiz.busy ? 'disabled' : ''}>✓ 保存并进入指挥台</button>`}
          </div>
        </div>
      </div>
    `;
  }

  async function saveCurrentConfig() {
    snapshotInputsFromDom();
    const patch = {
      town: { base_url: wiz.townUrl || 'https://whaletown.gerdor.top' },
      org: {
        name: wiz.orgName || '星港商会',
        hub_title: wiz.hubTitle || `${wiz.orgName || '星港商会'}中枢`,
        slug_prefix: wiz.slugPrefix || 'wt',
        slug_start: wiz.slugStart || 1,
        base_block: wiz.baseBlock || '3,3',
        spawn_block: wiz.spawnBlock || wiz.baseBlock || '3,3',
      },
      oobe_completed: true,
    };
    if (!wiz.llmSkip) {
      patch.llm = {
        base_url: wiz.llmBaseUrl || 'https://api.deepseek.com',
        model: wiz.llmModel || 'deepseek-chat',
      };
      if (wiz.llmApiKey && !wiz.llmApiKey.includes('••••')) {
        patch.llm.api_key = wiz.llmApiKey;
      }
    }
    return controlActions.configUpdate(patch);
  }

  async function parseAndImportTokens(rawItems) {
    wiz.busy = true;
    render();
    try {
      const res = await controlActions.credImport({ lane: wiz.firstLane || 'park', items: rawItems });
      const okCnt = res?.imported?.length || 0;
      const errCnt = res?.errors?.length || 0;
      wiz.importResult = `已成功导入 ${okCnt} 个居民凭证${errCnt ? `（${errCnt} 条未通过：${res.errors[0]}）` : '！'}`;
      if (okCnt > 0) showToast(`🎉 成功导入并激活 ${okCnt} 名居民！`);
    } catch (err) {
      wiz.importResult = `导入出错：${err.message}`;
    } finally {
      wiz.busy = false;
      render();
    }
  }

  root?.addEventListener('click', async (e) => {
    const target = e.target;
    if (!(target instanceof Element)) return;

    const jumpBtn = target.closest('[data-oobe-jump]');
    if (jumpBtn) {
      snapshotInputsFromDom();
      wiz.step = Number(jumpBtn.dataset.oobeJump) || 1;
      render();
      return;
    }

    const presetBtn = target.closest('[data-oobe-preset]');
    if (presetBtn) {
      snapshotInputsFromDom();
      const chosen = LLM_PRESETS.find((p) => p.id === presetBtn.dataset.oobePreset);
      if (chosen) {
        wiz.llmPreset = chosen.id;
        wiz.llmSkip = Boolean(chosen.skipLlm);
        if (!chosen.skipLlm) {
          wiz.llmBaseUrl = chosen.baseUrl;
          wiz.llmModel = chosen.model;
        }
        wiz.llmProbe = null;
        render();
      }
      return;
    }

    const tabBtn = target.closest('[data-oobe-tab]');
    if (tabBtn) {
      snapshotInputsFromDom();
      wiz.onboardTab = tabBtn.dataset.oobeTab;
      wiz.importResult = null;
      render();
      return;
    }

    const actBtn = target.closest('[data-oobe-act]');
    if (!actBtn) return;
    const act = actBtn.dataset.oobeAct;
    snapshotInputsFromDom();

    if (act === 'install-pwa') {
      await triggerPwaInstall();
      render();
      return;
    }
    if (act === 'skip') {
      await controlActions.oobeComplete(true).catch(() => {});
      await syncTeamStateNow().catch(() => {});
      close();
      showToast('已跳过向导，随时可在左侧「设置」中重新打开配置');
      return;
    }
    if (act === 'prev') {
      wiz.step = Math.max(1, wiz.step - 1);
      render();
      return;
    }
    if (act === 'next') {
      if (wiz.step === 2 && wiz.orgName && !wiz.customHubTitle) {
        const short = wiz.orgName.replace(/(集团|商会|舰队|团队|公会|中枢)$/, '') || wiz.orgName;
        wiz.hubTitle = `${short}中枢`;
      }
      wiz.step = Math.min(4, wiz.step + 1);
      render();
      return;
    }
    if (act === 'probe-town') {
      wiz.busy = true;
      render();
      wiz.townProbe = await controlActions.townTest(wiz.townUrl).catch((err) => ({ ok: false, error: err.message }));
      wiz.busy = false;
      render();
      return;
    }
    if (act === 'probe-llm') {
      wiz.busy = true;
      render();
      wiz.llmProbe = await controlActions.llmTest({
        base_url: wiz.llmBaseUrl,
        model: wiz.llmModel,
        api_key: wiz.llmApiKey,
      }).catch((err) => ({ ok: false, error: err.message }));
      wiz.busy = false;
      render();
      return;
    }
    if (act === 'fetch-models') {
      const out = await controlActions.llmModels({
        base_url: wiz.llmBaseUrl,
        api_key: wiz.llmApiKey,
      }).catch((err) => ({ ok: false, error: err.message }));
      if (out?.ok && Array.isArray(out.models)) {
        wiz.llmModelsList = out.models;
        if (out.models.length && !wiz.llmModel) wiz.llmModel = out.models[0];
        showToast(`已拉取 ${out.models.length} 个可用模型`);
        render();
      } else {
        showToast(out?.error || '未能拉取模型列表，可直接手动输入模型名');
      }
      return;
    }
    if (act === 'import-creds') {
      const txt = wiz.tokenInput.trim();
      if (!txt) {
        showToast('请先粘贴 Token 或选择凭证 JSON 文件');
        return;
      }
      let items = [];
      try {
        const parsed = JSON.parse(txt);
        items = Array.isArray(parsed) ? parsed : [parsed];
      } catch {
        items = txt.split(/\r?\n/).map((s) => s.trim()).filter(Boolean).map((tok) => ({ permanent_token: tok }));
      }
      await parseAndImportTokens(items);
      return;
    }
    if (act === 'finish') {
      wiz.busy = true;
      render();
      const saved = await saveCurrentConfig().catch((err) => ({ ok: false, error: err.message }));
      if (saved?.ok === false) {
        wiz.busy = false;
        showToast(`保存配置未通过：${saved.error}`);
        render();
        return;
      }
      if (wiz.onboardTab === 'register' && wiz.firstNickname) {
        const prop = await controlActions.proposeAccount(wiz.firstNickname, wiz.firstLane || 'farm', 'OOBE 首次入镇').catch(() => null);
        if (prop?.ok && prop?.item?.id && prop.item.status === 'pending') {
          await controlActions.decideAccount(prop.item.id, true).catch(() => {});
        }
      }
      await Promise.all([
        syncTeamStateNow().catch(() => {}),
        syncOverviewNow().catch(() => {}),
        fetchSystemConfig({ includeMcpToken: false }).catch(() => {}),
      ]);
      wiz.busy = false;
      close();
      showToast('🎉 溟月中枢初始化完成！');
      onFinished?.();
    }
  });

  root?.addEventListener('input', (e) => {
    const el = e.target;
    if (!(el instanceof HTMLInputElement)) return;
    if (el.id === 'oobe-hub-title') {
      wiz.customHubTitle = Boolean(el.value.trim());
    } else if (el.id === 'oobe-org-name' && !wiz.customHubTitle) {
      const name = el.value.trim();
      const short = name.replace(/(集团|商会|舰队|团队|公会|中枢)$/, '') || name;
      const hubInput = document.getElementById('oobe-hub-title');
      if (hubInput) hubInput.value = short ? `${short}中枢` : '';
    }
  });

  root?.addEventListener('change', async (e) => {
    const el = e.target;
    if (!(el instanceof HTMLInputElement)) return;

    if (el.id === 'oobe-cred-files' && el.files?.length) {
      snapshotInputsFromDom();
      const items = [];
      for (const file of el.files) {
        try {
          const text = await file.text();
          const parsed = JSON.parse(text);
          const slugHint = file.name.replace(/\.json$/i, '');
          if (Array.isArray(parsed)) items.push(...parsed);
          else items.push({ slug: parsed.slug || slugHint, ...parsed });
        } catch {
          showToast(`文件 ${file.name} 不是合法的 JSON`);
        }
      }
      if (items.length) await parseAndImportTokens(items);
      return;
    }

    if (el.id === 'oobe-bundle-file' && el.files?.[0]) {
      snapshotInputsFromDom();
      try {
        const raw = JSON.parse(await el.files[0].text());
        const bundle = raw.bundle || raw;
        wiz.busy = true;
        render();
        const res = await controlActions.backupImport(bundle);
        wiz.busy = false;
        if (res?.ok) {
          await controlActions.oobeComplete(true).catch(() => {});
          await syncTeamStateNow().catch(() => {});
          close();
          showToast(`🎉 迁徙包恢复完成（激活 ${res.restored_creds || 0} 名居民）！`);
          onFinished?.();
          return;
        }
        wiz.importResult = `恢复失败：${res?.error || '未知错误'}`;
        render();
      } catch (err) {
        wiz.busy = false;
        wiz.importResult = `读取迁徙包失败：${err.message}`;
        render();
      }
    }
  });

  async function open(startStep = 1) {
    wiz.step = startStep;
    wiz.importResult = null;
    await hydrateFromBackend();
    render();
  }

  function checkAutoOpen() {
    if (autoPrompted || isOpen()) return;
    if (store.team?.needs_oobe && store.team?.viewer?.can_control !== false) {
      autoPrompted = true;
      open(1);
    }
  }

  return { open, close, isOpen, checkAutoOpen };
}
