// Unified Responsive Workbench Shell: Navigation Rail, Opaque HUD, 3-Stop GPU Sheet, Coalesced Morpher & Event Delegation.
import {
  esc,
  numFmt,
  compactFmt,
  clampVal,
  clipText,
} from '../catalog.js';
import { controlActions } from '../api.js';
import {
  store,
  subscribe,
  getOrg,
  getLanes,
  getLane,
  findMemberBySlug,
  findMemberByRid,
  canOperate,
  getGridMeta,
  getUnreadBossCount,
  ackBossMessages,
  fetchResidentDossier,
  fetchResidentInbox,
  fetchDmThread,
  fetchSystemConfig,
  syncTeamStateNow,
} from '../store.js';
import { deriveVillagerAppearance, getPortraitDataUrl } from '../map/sprites.js';
import {
  svgIcon,
  pxImg,
  patchContainer,
  recordFoldToggle,
  refreshRelativeTimestamps,
} from './dom.js';
import {
  showToast,
  dismissModal,
  isModalOpen,
  bindModalSystem,
  confirmDialog,
  promptDialog,
  chooseLaneDialog,
  openReceiptDialog,
  openOnboardingDialog,
} from './modal.js';
import { createCommandPalette } from './palette.js';
import { initPwaInstallController, triggerPwaInstall } from './pwa.js';
import { createOobeController, LLM_PRESETS } from './oobe.js';
import { renderFleetView } from './views/fleet.js';
import { renderCommandView } from './views/command.js';
import { renderBrainView } from './views/brain.js';
import { renderAssetsView } from './views/assets.js';
import { ensureMarketData, renderMarketView, mountOrUpdateKline } from './views/market.js';
import { renderTownView } from './views/town.js';
import { renderSettingsView } from './views/settings.js';

const VIEW_DEFS = [
  { id: 'fleet', icon: 'fleet', short: '舰队', title: (org) => `${org.shortName}舰队`, subtitle: '实时编制、算力配额与居民深度档案' },
  { id: 'command', icon: 'command', short: '指挥', title: () => '指挥协同', subtitle: '内线对话、事件唤醒矩阵、条件目标与全局授权' },
  { id: 'brain', icon: 'brain', short: '思维', title: () => '大脑思维流', subtitle: '实时推理轨迹、工具调用与工单核验回执' },
  { id: 'assets', icon: 'assets', short: '资产', title: () => '帝国资产', subtitle: '金库储备、群岛版图矩阵、仓库与全队账本' },
  { id: 'market', icon: 'market', short: '行情', title: () => '全镇行情', subtitle: '公开成交 K 线、24h 活跃榜与哨兵零延迟盘口' },
  { id: 'town', icon: 'town', short: '小镇', title: () => '群岛实况', subtitle: '区块检视、城镇纪事电报、小镇日报、论坛与十二天梯' },
  { id: 'settings', icon: 'settings', short: '设置', title: () => '中枢配置中心', subtitle: '全浏览器热设置、应用安装、Android 保活、凭证箱与跨端迁徙' },
];

const THEME_CYCLE = ['auto', 'dark', 'light'];
const THEME_NAMES = { auto: '跟随系统', dark: '曜石海港', light: '晴港纸本' };
const LIGHT_CYCLE = ['auto', 'day', 'night'];
const LIGHT_NAMES = { auto: '自动', day: '白昼', night: '星夜' };
const WORKSPACE_MODES = ['split', 'wide', 'board', 'map'];
const SHEET_STOPS = {
  peek: 'calc(100% - 82px)',
  half: '44%',
  full: '0%',
};

function renderLunarPhaseSvg() {
  const synodicMs = 29.53058867 * 86400 * 1000;
  const refNewMoon = Date.UTC(2000, 0, 6, 18, 14, 0);
  const phase = (((Date.now() - refNewMoon) % synodicMs) + synodicMs) % synodicMs / synodicMs;
  const illum = phase <= 0.5 ? phase * 2 : (1 - phase) * 2;
  const r = 9.5;
  const cx = 12;
  const cy = 12;
  const rx = Math.abs(1 - 2 * illum) * r;
  let litPath = '';
  if (illum >= 0.98) {
    litPath = `<circle cx="${cx}" cy="${cy}" r="${r}" fill="var(--gold)"/>`;
  } else if (illum > 0.02) {
    const sweep = illum < 0.5 ? 0 : 1;
    litPath = `<path d="M${cx} ${cy - r} A${r} ${r} 0 0 1 ${cx} ${cy + r} A${rx.toFixed(2)} ${r} 0 0 ${sweep} ${cx} ${cy - r}Z" fill="var(--gold)"/>`;
  }
  return `<svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="${cx}" cy="${cy}" r="${r}" fill="var(--bg-elevated)"/>${litPath}<circle cx="${cx}" cy="${cy}" r="${r}" fill="none" stroke="var(--gold-line)" stroke-width="1.2"/></svg>`;
}

export function initWorkbenchShell(engine) {
  bindModalSystem();

  const workspaceEl = document.getElementById('workspace');
  const scrollEl = document.getElementById('workspace-scroll');
  const wsTitleEl = document.getElementById('ws-title');
  const wsSubEl = document.getElementById('ws-subtitle');
  const railViewsEl = document.getElementById('rail-views');
  const mobileTabsEl = document.getElementById('mobile-tabs');
  const inspectorEl = document.getElementById('map-inspector');
  const locPillEl = document.getElementById('hud-location-pill');
  const tickerEl = document.getElementById('comms-ticker');

  const isCompactViewport = () => window.matchMedia('(max-width: 860px)').matches;

  const uiState = {
    view: 'fleet',
    workspaceMode: 'split',
    prevWorkspaceMode: 'split',
    sheetStop: 'half',
    theme: 'auto',

    // Fleet state
    fleetQuery: '',
    fleetStatus: '',
    editingLane: '',
    creatingAgent: false,
    expandPark: false,
    dossierSlug: null,
    openDmKey: null,

    // Command state
    cmdSection: 'chat',
    sayTarget: 'hub',
    showAllComms: false,

    // Brain state
    brainChannel: '',
    brainQuery: '',
    showWoSteps: false,
    unreadBrainAlerts: 0,

    // Assets state
    assetQuery: '',
    assetSort: 'coins',

    // Market state
    mktMode: 'official',
    mktSource: 'ALL',
    mktCategory: '',
    mktItem: 'ORE',
    mktQuality: 'ALL',
    mktInterval: '1h',
    mktQuery: '',
    mktSort: 'turnover',

    // Town state
    townSection: 'overview',
    selectedBlockId: null,
    selectedActorId: null,
    feedGroup: '',
    newsIssueIdx: 0,
    forumQuery: '',
    forumTag: '',
    forumHideClosed: false,
    openPostId: null,
    rankTab: 'all_time_wealth',
    rankQuery: '',
    rankOursOnly: false,
    unreadTownEvents: 0,

    // Settings Studio state
    settingsTab: 'general',
    settingsTownProbe: null,
    settingsLlmProbe: null,
    settingsModels: [],
    revealedMcpToken: '',
  };

  /* ------------------------------------------------------------ Preferences & Theme / Workspace / Sheet */
  try {
    const savedTheme = localStorage.getItem('mingyue.v4.theme');
    if (THEME_CYCLE.includes(savedTheme)) uiState.theme = savedTheme;
    const savedWs = localStorage.getItem('mingyue.v4.workspace');
    if (WORKSPACE_MODES.includes(savedWs)) uiState.workspaceMode = savedWs;
    const savedWidth = Number(localStorage.getItem('mingyue.v4.wsWidth'));
    if (savedWidth >= 380 && savedWidth <= 960) {
      document.documentElement.style.setProperty('--ws-w', `${savedWidth}px`);
    }
  } catch {}

  function syncThemeIcons() {
    const iconName = uiState.theme === 'dark' ? 'moon' : uiState.theme === 'light' ? 'sun' : 'auto';
    const svg = svgIcon(iconName, 17);
    const railIcon = document.getElementById('rail-theme-icon');
    const mobBtn = document.getElementById('mob-theme-btn');
    if (railIcon) railIcon.innerHTML = svg;
    if (mobBtn) mobBtn.innerHTML = svg;
    document.getElementById('rail-theme-btn')?.setAttribute('title', `界面主题：${THEME_NAMES[uiState.theme]}（点击切换）`);
  }

  function applyTheme(nextTheme, announce = false) {
    uiState.theme = THEME_CYCLE.includes(nextTheme) ? nextTheme : 'auto';
    document.documentElement.dataset.theme = uiState.theme;
    try { localStorage.setItem('mingyue.v4.theme', uiState.theme); } catch {}
    syncThemeIcons();
    if (announce) showToast(`已切换界面主题：${THEME_NAMES[uiState.theme]}`);
    if (uiState.view === 'market' && uiState.mktMode === 'official') {
      requestAnimationFrame(() => mountOrUpdateKline(uiState, { forceRedraw: true }));
    }
  }

  function syncLightControls() {
    const mode = engine.lightMode || 'auto';
    const iconName = mode === 'day' ? 'sun' : mode === 'night' ? 'moon' : 'auto';
    const svg = svgIcon(iconName, 17);
    const railIcon = document.getElementById('rail-light-icon');
    const mobBtn = document.getElementById('mob-light-btn');
    const modeSpan = document.getElementById('hud-clock-mode');
    if (railIcon) railIcon.innerHTML = svg;
    if (mobBtn) mobBtn.innerHTML = svg;
    if (modeSpan) modeSpan.textContent = LIGHT_NAMES[mode] || '自动';
  }

  function setLightMode(nextMode, announce = false) {
    engine.lightMode = LIGHT_CYCLE.includes(nextMode) ? nextMode : 'auto';
    engine.checkDaylightShift();
    engine.requestRedraw();
    syncLightControls();
    if (announce) showToast(`岛屿昼夜光照：${LIGHT_NAMES[engine.lightMode]}`);
  }

  function updateClockReadout() {
    if (document.hidden) return;
    const now = new Date();
    const el = document.getElementById('hud-clock-time');
    if (el) {
      el.textContent = `${String(now.getHours()).padStart(2, '0')}:${String(now.getMinutes()).padStart(2, '0')}`;
    }
    engine.checkDaylightShift();
  }

  function syncMapInsets() {
    if (isCompactViewport()) {
      const sheetH = workspaceEl?.offsetHeight || Math.round(window.innerHeight * 0.75);
      let coveredBottom = 64;
      if (uiState.sheetStop === 'peek') coveredBottom = 140;
      else if (uiState.sheetStop === 'half') coveredBottom = Math.round(sheetH * 0.56) + 58;
      else coveredBottom = Math.round(window.innerHeight * 0.65);
      engine.setViewportInsets({ left: 0, right: 0, top: 52, bottom: Math.min(window.innerHeight - 160, coveredBottom) });
      return;
    }

    const mode = uiState.workspaceMode;
    if (mode === 'board') {
      engine.setViewportInsets({ left: 56, right: 0, top: 58, bottom: 0 });
      return;
    }
    if (mode === 'map') {
      engine.setViewportInsets({ left: 56, right: 16, top: 58, bottom: 16 });
      return;
    }
    const wsRect = workspaceEl?.getBoundingClientRect();
    const rightW = wsRect ? Math.round(wsRect.width) : 488;
    engine.setViewportInsets({ left: 56, right: rightW, top: 58, bottom: 16 });
  }

  function applyWorkspaceMode(nextMode) {
    if (!WORKSPACE_MODES.includes(nextMode)) return;
    if (uiState.workspaceMode !== 'map' && uiState.workspaceMode !== 'board') {
      uiState.prevWorkspaceMode = uiState.workspaceMode;
    }
    uiState.workspaceMode = nextMode;
    document.body.dataset.workspace = nextMode;
    try { localStorage.setItem('mingyue.v4.workspace', nextMode); } catch {}

    document.querySelectorAll('[data-ws-mode]').forEach((btn) => {
      btn.classList.toggle('is-active', btn.dataset.wsMode === nextMode);
    });

    syncMapInsets();
    // Immediately arm or suspend canvas scheduler (0 FPS in 'board' mode!)
    engine.scheduleFrame();
    if (nextMode !== 'map') {
      flushWorkspaceRender(false);
      if (uiState.view === 'market' && uiState.mktMode === 'official') {
        window.setTimeout(() => mountOrUpdateKline(uiState, { forceRedraw: true }), 210);
      }
    }
  }

  function applySheetStop(stop) {
    if (!SHEET_STOPS[stop]) return;
    uiState.sheetStop = stop;
    document.body.dataset.sheet = stop;
    workspaceEl?.style.setProperty('--sheet-y', SHEET_STOPS[stop]);
    syncMapInsets();
    if (uiState.view === 'market' && uiState.mktMode === 'official') {
      window.setTimeout(() => mountOrUpdateKline(uiState, { forceRedraw: true }), 220);
    }
  }

  /* ------------------------------------------------------------ Navigation & HUD Rendering */
  function renderNavigationBars() {
    const org = getOrg();
    const unreadBoss = getUnreadBossCount();

    const makeBadge = (viewId) => {
      if (viewId === 'command' && unreadBoss > 0 && !(uiState.view === 'command' && uiState.cmdSection === 'chat')) {
        return `<span class="rail-badge gold">${unreadBoss > 9 ? '9+' : unreadBoss}</span>`;
      }
      if (viewId === 'brain' && uiState.unreadBrainAlerts > 0 && uiState.view !== 'brain') {
        return `<span class="rail-badge">${uiState.unreadBrainAlerts > 9 ? '9+' : uiState.unreadBrainAlerts}</span>`;
      }
      if (viewId === 'town' && uiState.unreadTownEvents > 0 && !(uiState.view === 'town' && uiState.townSection === 'feed')) {
        return '<span class="rail-badge gold dot-only"></span>';
      }
      return '';
    };

    if (railViewsEl) {
      railViewsEl.innerHTML = VIEW_DEFS.map((v, idx) => {
        const active = uiState.view === v.id;
        return `
          <button type="button" class="rail-btn ${active ? 'is-active' : ''}" role="tab" aria-selected="${active}" data-rail-view="${v.id}" title="${esc(v.title(org))} (快捷键 ${idx + 1})">
            ${svgIcon(v.icon, 19)}
            <span class="rail-lbl">${esc(v.id === 'fleet' ? clipText(org.shortName, 3) : v.short)}</span>
            ${makeBadge(v.id)}
          </button>
        `;
      }).join('');
    }

    if (mobileTabsEl) {
      mobileTabsEl.innerHTML = VIEW_DEFS.map((v) => {
        const active = uiState.view === v.id;
        return `
          <button type="button" class="mob-tab ${active ? 'is-active' : ''}" role="tab" aria-selected="${active}" data-mob-view="${v.id}">
            ${svgIcon(v.icon, 19)}
            <span>${esc(v.id === 'fleet' ? clipText(org.shortName, 3) : v.short)}</span>
            ${makeBadge(v.id)}
          </button>
        `;
      }).join('');
    }

    const activeDef = VIEW_DEFS.find((v) => v.id === uiState.view) || VIEW_DEFS[0];
    if (wsTitleEl) wsTitleEl.textContent = activeDef.title(org);
    if (wsSubEl) wsSubEl.textContent = activeDef.subtitle;
  }

  // Cache last rendered markup: store events fire per-topic and often carry unchanged data,
  // so skip re-assigning innerHTML when the derived HTML is identical (avoids tearing & redundant DOM writes).
  const hudMarkupCache = { kpis: null, controls: null, fogSig: null };

  // Opt-in diagnostics switch; off by default so production consoles stay quiet.
  function isDebugEnabled() {
    try {
      return globalThis.localStorage?.getItem('whaleDebug') === '1';
    } catch {
      return false;
    }
  }

  function renderHudTelemetry() {
    const org = getOrg();
    const team = store.team;
    const assetsTot = store.assets?.team;
    const residents = team?.residents || [];
    const ctl = canOperate();

    document.body.classList.toggle('is-readonly', !ctl);

    const expectedDocTitle = `${org.hubTitle} · 鲸鲸小镇全域指挥台`;
    if (document.title !== expectedDocTitle) document.title = expectedDocTitle;

    const titleEl = document.getElementById('hud-org-title');
    if (titleEl) titleEl.textContent = org.hubTitle;

    const ledEl = document.getElementById('hud-live-dot');
    if (ledEl) {
      ledEl.className = `status-led ${!store.online ? 'is-offline' : team?.paused ? 'is-warn' : 'is-online'}`;
    }

    const ageEl = document.getElementById('hud-town-age');
    if (ageEl) {
      if (team?.demo) {
        ageEl.hidden = false;
        ageEl.textContent = '演示沙盒';
      } else if (store.redacted) {
        ageEl.hidden = false;
        ageEl.textContent = '反外挂视野';
      } else if (store.overview?.town?.name) {
        ageEl.hidden = false;
        ageEl.textContent = store.overview.town.name;
      } else {
        ageEl.hidden = true;
      }
    }

    const awakeCnt = assetsTot?.awake ?? residents.filter((r) => r.status === 'awake').length;
    const sleepCnt = assetsTot?.sleeping ?? residents.filter((r) => r.status === 'sleeping').length;
    const starvedCnt = assetsTot?.starved ?? residents.filter((r) => r.status === 'starved').length;
    const totalCnt = residents.length || (awakeCnt + sleepCnt + starvedCnt);
    const thinkingCnt = team?.brain?.thinking_now || 0;

    const subEl = document.getElementById('hud-conn-sub');
    if (subEl) {
      if (!store.online) {
        subEl.textContent = '观战连接中断 · 正在展示离线地形与本地缓存';
      } else if (team) {
        subEl.textContent = `${team.paused ? '已急停 · ' : ''}${awakeCnt}/${totalCnt} 在岗${thinkingCnt ? ` · ${thinkingCnt} 线思考中` : ' · 实时流就绪'}`;
      } else {
        subEl.textContent = `全镇入籍 ${numFmt(store.overview?.summary?.resident_count ?? store.residents.size)} 人`;
      }
    }

    // Floating KPI Capsule
    const kpiRoot = document.getElementById('hud-kpis');
    if (kpiRoot) {
      let kpiHtml;
      if (team || assetsTot) {
        const totalCoins = assetsTot?.coins ?? residents.reduce((s, r) => s + (r.coins || 0), 0);
        const totalTc = assetsTot?.tc ?? residents.reduce((s, r) => s + (r.tc || 0), 0);
        const totalFood = assetsTot?.food ?? residents.reduce((s, r) => s + (r.food || 0), 0);
        kpiHtml = `
          <span class="hud-kpi gold">总鲸币 <b>${compactFmt(totalCoins)}</b></span>
          <span class="hud-sep"></span>
          <span class="hud-kpi cyan">路费券 <b>${numFmt(totalTc)}</b></span>
          <span class="hud-sep"></span>
          <span class="hud-kpi emerald">总储备粮 <b>${numFmt(totalFood)}</b></span>
          <span class="hud-sep"></span>
          <span class="hud-kpi">兵力 <b>${awakeCnt}醒·${sleepCnt}睡${starvedCnt ? `·<em style="font-style:normal;color:var(--coral)">${starvedCnt}晕</em>` : ''}</b></span>
        `;
      } else {
        const s = store.overview?.summary || {};
        kpiHtml = `
          <span class="hud-kpi emerald">居民 <b>${numFmt(s.resident_count ?? store.residents.size)}</b></span>
          <span class="hud-sep"></span>
          <span class="hud-kpi gold">流通币 <b>${compactFmt(s.total_coins)}</b></span>
          <span class="hud-sep"></span>
          <span class="hud-kpi cyan">总成交 <b>${compactFmt(s.total_trade_volume)}</b></span>
        `;
      }
      kpiRoot.hidden = false;
      if (kpiHtml !== hudMarkupCache.kpis) {
        kpiRoot.innerHTML = kpiHtml;
        hudMarkupCache.kpis = kpiHtml;
      }
    }

    // Tactical Controls Capsule (Live/Observe + Emergency Stop)
    const ctrlRoot = document.getElementById('hud-controls');
    if (ctrlRoot) {
      let ctrlHtml;
      if (team && ctl) {
        const isLive = team.mode === 'live';
        ctrlHtml = `
          ${!team.demo ? `
            <button type="button" class="hud-pill-btn ${isLive ? 'live' : 'obs'}" data-switch-mode="${isLive ? 'observe' : 'live'}" title="点击切换观察演练与实盘执行模式">
              ${isLive ? '● 实盘执行' : '◎ 观察演练'}
            </button>
          ` : '<span class="hud-pill-btn obs" style="pointer-events:none">◎ 演示沙盒</span>'}
          <button type="button" class="hud-pill-btn ${team.paused ? 'resume' : 'stop'}" data-hud-pause="1" title="${team.paused ? '恢复全部智能体与工单' : '紧急暂停全部智能体与工单'}">
            ${team.paused ? '▶ 恢复' : '⏸ 急停'}
          </button>
        `;
      } else {
        ctrlHtml = '';
      }
      ctrlRoot.hidden = !ctrlHtml;
      if (ctrlHtml !== hudMarkupCache.controls) {
        ctrlRoot.innerHTML = ctrlHtml;
        hudMarkupCache.controls = ctrlHtml;
      }
    }

    // Map Dock dynamic buttons
    const fogBtn = document.getElementById('dock-fog-btn');
    if (fogBtn) {
      const fogHidden = !store.redacted;
      const fogActive = Boolean(engine.fogEnabled);
      fogBtn.hidden = fogHidden;
      fogBtn.classList.toggle('is-active', fogActive);
      // Diagnostics: only on real value changes, opt-in via `localStorage.whaleDebug = '1'`.
      const fogSig = `${fogHidden}|${fogActive}`;
      if (fogSig !== hudMarkupCache.fogSig) {
        hudMarkupCache.fogSig = fogSig;
        if (isDebugEnabled()) {
          console.debug('[dock-fog]', {
            redacted: store.redacted,
            fogEnabled: engine.fogEnabled,
            hidden: fogBtn.hidden,
            active: fogBtn.classList.contains('is-active'),
          });
        }
      }
    }
    const teamBtn = document.getElementById('dock-team-btn');
    if (teamBtn) {
      teamBtn.title = `框住${org.shortName}全队 (T)`;
    }
  }

  /* ------------------------------------------------------------ Coalesced State-Preserving Workspace Render */
  const pendingTopics = new Set();
  let refreshTimer = 0;
  // Single source of truth for the coalesced render loop: a flush invalidates
  // the timer it supersedes, so stale timers must not clear/own its state.
  let flushSeq = 0;
  let dragActiveUntil = 0;

  function renderCurrentViewHtml() {
    switch (uiState.view) {
      case 'fleet':
        return renderFleetView(uiState);
      case 'command':
        return renderCommandView(uiState);
      case 'brain':
        return renderBrainView(uiState);
      case 'assets':
        return renderAssetsView(uiState);
      case 'market':
        return renderMarketView(uiState);
      case 'town':
        return renderTownView(uiState);
      case 'settings':
        return renderSettingsView(uiState);
      default:
        return renderFleetView(uiState);
    }
  }

  function flushWorkspaceRender(resetScroll = false) {
    flushSeq += 1;
    clearTimeout(refreshTimer);
    refreshTimer = 0;
    pendingTopics.clear();

    if (!scrollEl) return;
    if (!isCompactViewport() && uiState.workspaceMode === 'map') return;

    if (uiState.view === 'command' && uiState.cmdSection === 'chat') {
      ackBossMessages();
    }
    if (uiState.view === 'brain') {
      uiState.unreadBrainAlerts = 0;
    }
    if (uiState.view === 'town' && uiState.townSection === 'feed') {
      uiState.unreadTownEvents = 0;
    }

    renderNavigationBars();
    const html = renderCurrentViewHtml();
    patchContainer(scrollEl, html, { resetScroll });

    if (uiState.view === 'market' && uiState.mktMode === 'official') {
      requestAnimationFrame(() => mountOrUpdateKline(uiState));
    }
  }

  function queueSoftRefresh(...topics) {
    for (const t of topics) pendingTopics.add(t);
    if (document.hidden) return;
    if (!isCompactViewport() && uiState.workspaceMode === 'map') return;

    const relevant = pendingTopics.has('all') || pendingTopics.has(uiState.view);
    if (!relevant) return;

    const now = performance.now();
    const seq = flushSeq;
    if (dragActiveUntil > now) {
      if (!refreshTimer) {
        refreshTimer = window.setTimeout(() => {
          if (seq !== flushSeq) return; // superseded by a direct flush
          refreshTimer = 0;
          queueSoftRefresh();
        }, 240);
      }
      return;
    }

    if (refreshTimer) return;
    refreshTimer = window.setTimeout(() => {
      if (seq !== flushSeq) return; // superseded by a direct flush
      flushWorkspaceRender(false);
    }, 65);
  }

  /* ------------------------------------------------------------ Instant 0ms View Switching & Deep Actions */
  function switchView(nextViewId, { subSection = null, ensureVisible = true } = {}) {
    if (!VIEW_DEFS.some((v) => v.id === nextViewId)) return;
    const changed = uiState.view !== nextViewId;
    uiState.view = nextViewId;

    if (subSection) {
      if (nextViewId === 'command') uiState.cmdSection = subSection;
      if (nextViewId === 'town') uiState.townSection = subSection;
      if (nextViewId === 'settings') uiState.settingsTab = subSection;
    }

    if (nextViewId === 'market') {
      ensureMarketData(uiState);
    }
    if (nextViewId === 'settings' && canOperate()) {
      fetchSystemConfig({ includeMcpToken: false }).catch(() => {});
    }

    if (ensureVisible) {
      if (isCompactViewport() && uiState.sheetStop === 'peek') {
        applySheetStop('half');
      } else if (!isCompactViewport() && uiState.workspaceMode === 'map') {
        applyWorkspaceMode(uiState.prevWorkspaceMode || 'split');
        return;
      }
    }

    // 0ms synchronous render for keyboard & tab responsiveness
    flushWorkspaceRender(changed);
  }

  let openingDossier = false;
  function openResidentDossier(slug) {
    if (!slug || openingDossier) return;
    openingDossier = true;
    try {
      const alreadyOpen = uiState.view === 'fleet' && uiState.dossierSlug === slug;
      uiState.dossierSlug = slug;
      if (!alreadyOpen) {
        uiState.openDmKey = null;
        fetchResidentDossier(slug).catch(() => {});
        fetchResidentInbox(slug).catch(() => {});
      }
      switchView('fleet', { ensureVisible: true });
      if (uiState.workspaceMode !== 'board') {
        const v = engine.findTeamVillager(slug);
        if (v) engine.focusVillager(v.id, true, { notify: false });
      }
    } finally {
      openingDossier = false;
    }
  }

  function focusBlockAndInspect(blockId, openTownOverview = false) {
    if (!blockId) return;
    uiState.selectedBlockId = blockId;
    if (uiState.workspaceMode === 'board') {
      applyWorkspaceMode('split');
    }
    engine.focusBlock(blockId, true);
    if (openTownOverview) {
      switchView('town', { subSection: 'overview', ensureVisible: true });
    } else if (uiState.view === 'town') {
      flushWorkspaceRender(false);
    }
  }

  function fitTeamWithToast() {
    const org = getOrg();
    if (uiState.workspaceMode === 'board') applyWorkspaceMode('split');
    const count = engine.fitTeamFleet();
    showToast(count ? `已在群岛视野框住 ${count} 名${org.shortName}在场居民` : `当前地图上暂无在岗的${org.shortName}居民`);
  }

  async function runControl(promise, successMsg = '') {
    try {
      const res = await promise;
      if (res && res.ok === false) {
        showToast(`执行未通过：${res.error || '请检查参数或权限'}`);
        return res;
      }
      if (successMsg) showToast(successMsg);
      return res;
    } catch (err) {
      showToast(`指令请求失败：${err.message}`);
      return { ok: false, error: err.message };
    }
  }

  // 居民级快捷工单/单号快扫防重入：同一 slug+op 的并发点击只下发一次
  const resActionInFlight = new Set();
  // 全队快扫防重入：按钮连点 / 命令面板与按钮同时触发时只下发一次
  let sweepAllInFlight = false;
  async function runSweepAll(successMsg) {
    if (sweepAllInFlight) return undefined;
    sweepAllInFlight = true;
    try {
      return await runControl(controlActions.sweep(), successMsg);
    } finally {
      sweepAllInFlight = false;
    }
  }

  async function requestModeSwitch(targetMode) {
    if (!canOperate() || !store.team || store.team.demo) return;
    if (targetMode === 'observe') {
      await runControl(controlActions.setMode('observe'), '已切回观察演练模式（工单仅做 Dry-Run）');
      return;
    }
    const token = await promptDialog({
      title: '切换至实盘执行模式',
      message: '实盘模式下，各业务线智能体提交并核验通过的工单将在鲸鲸小镇真实成交、建造与扣费。',
      expectedValue: 'LIVE',
      placeholder: '输入 LIVE 确认开启实盘',
      confirmLabel: '开启实盘执行',
    });
    if (token === null) return;
    if (token.toUpperCase() !== 'LIVE') {
      showToast('确认口令未匹配，继续保持观察演练模式');
      return;
    }
    await runControl(controlActions.setMode('live', 'LIVE'), '已切换至实盘执行模式');
  }

  async function toggleEmergencyPause() {
    if (!canOperate() || !store.team) return;
    if (store.team.paused) {
      await runControl(controlActions.resumeAll(), '已恢复全部智能体与工单调度');
    } else {
      await runControl(controlActions.pauseAll(), '已紧急暂停全部智能体与工单');
    }
  }

  /* ------------------------------------------------------------ Pure translate3d Map Inspector & Ticker */
  let inspectorHideTimer = 0;

  function showMapInspector(tip, clientX = 0, clientY = 0, autoHideMs = 0) {
    if (!inspectorEl) return;
    clearTimeout(inspectorHideTimer);
    inspectorHideTimer = 0;

    if (!tip) {
      inspectorEl.hidden = true;
      return;
    }
    inspectorEl.innerHTML = `<strong>${esc(tip.title || '')}</strong>${tip.sub ? `<span>${esc(tip.sub)}</span>` : ''}`;
    inspectorEl.hidden = false;

    const w = inspectorEl.offsetWidth || 220;
    const h = inspectorEl.offsetHeight || 54;
    const x = clampVal(Math.round(clientX + 14), 10, Math.max(10, window.innerWidth - w - 12));
    const y = clampVal(Math.round(clientY - h - 10), 54, Math.max(54, window.innerHeight - h - 16));
    inspectorEl.style.transform = `translate3d(${x}px, ${y}px, 0)`;

    if (autoHideMs > 0) {
      inspectorHideTimer = window.setTimeout(() => {
        inspectorEl.hidden = true;
      }, autoHideMs);
    }
  }

  let tickerTimer = 0;
  let tickerAction = null;

  function showCommsTicker({ look, who, where, text, onClick }) {
    if (!tickerEl || document.hidden || uiState.workspaceMode === 'board') return;
    clearTimeout(tickerTimer);
    const avatarEl = document.getElementById('ticker-avatar');
    const whoEl = document.getElementById('ticker-who');
    const whereEl = document.getElementById('ticker-where');
    const textEl = document.getElementById('ticker-text');

    if (avatarEl) avatarEl.src = look ? getPortraitDataUrl(look) : '';
    if (whoEl) whoEl.textContent = who || '';
    if (whereEl) whereEl.textContent = where || '';
    if (textEl) textEl.textContent = clipText(text || '', 130);

    tickerAction = onClick || null;
    tickerEl.hidden = false;
    tickerTimer = window.setTimeout(() => {
      tickerEl.hidden = true;
      tickerAction = null;
    }, 6500);
  }

  tickerEl?.addEventListener('click', () => {
    const fn = tickerAction;
    tickerEl.hidden = true;
    tickerAction = null;
    fn?.();
  });

  function updateCenterLocationPill(blockId) {
    if (!locPillEl) return;
    if (!blockId || !store.overview) {
      locPillEl.hidden = true;
      return;
    }
    const blk = store.overview.blocks?.find((b) => b.block_id === blockId);
    if (!blk) {
      locPillEl.hidden = true;
      return;
    }
    locPillEl.hidden = false;
    locPillEl.innerHTML = `<span>${esc(blk.name)}</span><small>@${esc(blockId)}</small>`;
  }

  function downloadJsonFile(filename, dataObj) {
    const jsonStr = JSON.stringify(dataObj, null, 2);
    if (window.MingyueAndroid?.saveJsonDownload) {
      try {
        window.MingyueAndroid.saveJsonDownload(filename, jsonStr);
        showToast(`已导出保存 ${filename}`);
        return;
      } catch {}
    }
    const blob = new Blob([jsonStr], { type: 'application/json;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    window.setTimeout(() => URL.revokeObjectURL(url), 1500);
  }

  const oobe = createOobeController({
    onFinished: () => {
      renderHudTelemetry();
      flushWorkspaceRender(true);
    },
  });

  initPwaInstallController(() => {
    if (uiState.view === 'settings') flushWorkspaceRender(false);
  });

  /* ------------------------------------------------------------ 0ms Command Palette */
  const palette = createCommandPalette({
    onSwitchView: (viewId) => switchView(viewId),
    onFocusBlock: (blockId) => focusBlockAndInspect(blockId, false),
    onInspectResident: (slug) => openResidentDossier(slug),
    onQuickAction: (act, payload) => {
      if (act === 'fit-team') fitTeamWithToast();
      else if (act === 'fit-island') {
        if (uiState.workspaceMode === 'board') applyWorkspaceMode('split');
        engine.fitIsland();
      } else if (act === 'cycle-theme') applyTheme(THEME_CYCLE[(THEME_CYCLE.indexOf(uiState.theme) + 1) % THEME_CYCLE.length], true);
      else if (act === 'cycle-light') setLightMode(LIGHT_CYCLE[(LIGHT_CYCLE.indexOf(engine.lightMode) + 1) % LIGHT_CYCLE.length], true);
      else if (act === 'open-guide') openOnboardingDialog();
      else if (act === 'install-pwa') triggerPwaInstall();
      else if (act === 'open-oobe') oobe.open(1);
      else if (act === 'pause-all' || act === 'resume-all') toggleEmergencyPause();
      else if (act === 'sweep-all') runSweepAll('已下发全队状态快扫');
      else if (act === 'mode-observe') requestModeSwitch('observe');
      else if (act === 'mode-live') requestModeSwitch('live');
      else if (act === 'focus-lane') {
        const ln = getLane(payload);
        if (ln?.brain) {
          uiState.brainChannel = payload;
          switchView('brain');
        } else {
          uiState.expandPark = true;
          switchView('fleet');
        }
      }
    },
  });

  /* ------------------------------------------------------------ Desktop Width Resizer & Mobile 3-Stop GPU Sheet */
  const resizerEl = document.getElementById('workspace-resizer');
  resizerEl?.addEventListener('pointerdown', (e) => {
    if (isCompactViewport()) return;
    e.preventDefault();
    resizerEl.setPointerCapture(e.pointerId);

    const onMove = (ev) => {
      const nextW = clampVal(Math.round(window.innerWidth - ev.clientX), 380, Math.min(920, window.innerWidth - 320));
      document.documentElement.style.setProperty('--ws-w', `${nextW}px`);
    };
    const onUp = (ev) => {
      try { resizerEl.releasePointerCapture(ev.pointerId); } catch {}
      resizerEl.removeEventListener('pointermove', onMove);
      resizerEl.removeEventListener('pointerup', onUp);
      resizerEl.removeEventListener('pointercancel', onUp);
      const computedW = parseInt(getComputedStyle(document.documentElement).getPropertyValue('--ws-w'), 10);
      if (computedW >= 380) {
        try { localStorage.setItem('mingyue.v4.wsWidth', String(computedW)); } catch {}
      }
      syncMapInsets();
      if (uiState.view === 'market' && uiState.mktMode === 'official') {
        mountOrUpdateKline(uiState, { forceRedraw: true });
      }
    };
    resizerEl.addEventListener('pointermove', onMove);
    resizerEl.addEventListener('pointerup', onUp);
    resizerEl.addEventListener('pointercancel', onUp);
  });

  const grabberEl = document.getElementById('sheet-grabber');
  if (grabberEl && workspaceEl) {
    const getStopOffsetPx = (stop, sheetH) => {
      if (stop === 'full') return 0;
      if (stop === 'half') return Math.round(sheetH * 0.44);
      return Math.max(0, sheetH - 82);
    };

    let sheetGesture = null;
    grabberEl.addEventListener('pointerdown', (e) => {
      if (!isCompactViewport()) return;
      e.preventDefault();
      try { grabberEl.setPointerCapture(e.pointerId); } catch {}
      const sheetH = workspaceEl.offsetHeight || Math.round(window.innerHeight * 0.78);
      sheetGesture = {
        pointerId: e.pointerId,
        startY: e.clientY,
        lastY: e.clientY,
        lastTs: performance.now(),
        velocityY: 0,
        moved: false,
        sheetH,
        baseOffset: getStopOffsetPx(uiState.sheetStop, sheetH),
      };
      document.body.classList.add('sheet-dragging');
    });

    grabberEl.addEventListener('pointermove', (e) => {
      if (!sheetGesture || e.pointerId !== sheetGesture.pointerId) return;
      const now = performance.now();
      const dy = e.clientY - sheetGesture.startY;
      if (Math.abs(dy) > 5) sheetGesture.moved = true;
      const dt = Math.max(8, now - sheetGesture.lastTs);
      sheetGesture.velocityY = (e.clientY - sheetGesture.lastY) / dt;
      sheetGesture.lastY = e.clientY;
      sheetGesture.lastTs = now;

      const maxOffset = Math.max(0, sheetGesture.sheetH - 76);
      const nextPx = clampVal(Math.round(sheetGesture.baseOffset + dy), 0, maxOffset);
      workspaceEl.style.setProperty('--sheet-y', `${nextPx}px`);
    });

    const finishSheetGesture = (e) => {
      if (!sheetGesture || e.pointerId !== sheetGesture.pointerId) return;
      try { grabberEl.releasePointerCapture(e.pointerId); } catch {}
      document.body.classList.remove('sheet-dragging');

      if (!sheetGesture.moved) {
        const order = { peek: 'half', half: 'full', full: 'half' };
        applySheetStop(order[uiState.sheetStop] || 'half');
      } else {
        const projected = sheetGesture.baseOffset + (e.clientY - sheetGesture.startY) + sheetGesture.velocityY * 150;
        const candidates = ['full', 'half', 'peek'];
        let best = 'half';
        let bestDist = Infinity;
        for (const stop of candidates) {
          const dist = Math.abs(projected - getStopOffsetPx(stop, sheetGesture.sheetH));
          if (dist < bestDist) {
            best = stop;
            bestDist = dist;
          }
        }
        applySheetStop(best);
      }
      sheetGesture = null;
    };

    grabberEl.addEventListener('pointerup', finishSheetGesture);
    grabberEl.addEventListener('pointercancel', finishSheetGesture);
    grabberEl.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' || e.key === ' ') {
        e.preventDefault();
        const order = { peek: 'half', half: 'full', full: 'peek' };
        applySheetStop(order[uiState.sheetStop] || 'half');
      }
    });
  }

  /* ------------------------------------------------------------ Delegated Shell & Workspace Events */
  document.addEventListener('click', async (e) => {
    const target = e.target;
    if (!(target instanceof Element)) return;

    // 1. Global / Rail / HUD / Dock controls
    const railBtn = target.closest('[data-rail-view]');
    if (railBtn) {
      switchView(railBtn.dataset.railView);
      return;
    }
    const mobBtn = target.closest('[data-mob-view]');
    if (mobBtn) {
      const nextV = mobBtn.dataset.mobView;
      if (uiState.view === nextV && uiState.sheetStop === 'half') {
        applySheetStop('full');
      } else {
        switchView(nextV);
      }
      return;
    }
    const wsModeBtn = target.closest('[data-ws-mode]');
    if (wsModeBtn) {
      applyWorkspaceMode(wsModeBtn.dataset.wsMode);
      return;
    }
    const globalAct = target.closest('[data-action]');
    if (globalAct) {
      const act = globalAct.dataset.action;
      if (act === 'open-palette') palette.open('');
      else if (act === 'fit-island') {
        if (uiState.workspaceMode === 'board') applyWorkspaceMode('split');
        engine.fitIsland();
      } else if (act === 'cycle-theme') {
        applyTheme(THEME_CYCLE[(THEME_CYCLE.indexOf(uiState.theme) + 1) % THEME_CYCLE.length], true);
      } else if (act === 'cycle-light') {
        setLightMode(LIGHT_CYCLE[(LIGHT_CYCLE.indexOf(engine.lightMode) + 1) % LIGHT_CYCLE.length], true);
      } else if (act === 'open-guide') {
        openOnboardingDialog();
      } else if (act === 'install-pwa') {
        await triggerPwaInstall();
      }
      return;
    }
    const mapAct = target.closest('[data-map-act]');
    if (mapAct) {
      const act = mapAct.dataset.mapAct;
      if (act === 'zoom-in') engine.stepZoom(1);
      else if (act === 'zoom-out') engine.stepZoom(-1);
      else if (act === 'fit') engine.fitIsland();
      else if (act === 'team') fitTeamWithToast();
      else if (act === 'fog') {
        engine.fogEnabled = !engine.fogEnabled;
        engine.requestRedraw();
        renderHudTelemetry();
      }
      return;
    }
    if (target.closest('[data-hud-pause]')) {
      await toggleEmergencyPause();
      return;
    }
    const modeBtn = target.closest('[data-switch-mode]');
    if (modeBtn) {
      await requestModeSwitch(modeBtn.dataset.switchMode);
      return;
    }

    // 2. Shared Cross-View Jumps (Receipts, Blocks, Residents, Actors)
    const receiptBtn = target.closest('[data-open-receipt]');
    if (receiptBtn) {
      openReceiptDialog(receiptBtn.dataset.openReceipt);
      return;
    }
    const focusBlkBtn = target.closest('[data-focus-block]');
    if (focusBlkBtn) {
      focusBlockAndInspect(focusBlkBtn.dataset.focusBlock, uiState.view === 'town');
      return;
    }
    const locateSlugBtn = target.closest('[data-locate-slug]');
    if (locateSlugBtn) {
      e.stopPropagation();
      const slug = locateSlugBtn.dataset.locateSlug;
      const m = findMemberBySlug(slug);
      if (uiState.workspaceMode === 'board') applyWorkspaceMode('split');
      if (isCompactViewport() && uiState.sheetStop === 'full') applySheetStop('peek');
      const v = engine.findTeamVillager(slug);
      if (v) engine.focusVillager(v.id, true);
      else if (m?.block) engine.focusBlock(m.block, true);
      return;
    }
    const assignMenuBtn = target.closest('[data-assign-menu]');
    if (assignMenuBtn) {
      e.stopPropagation();
      const res = findMemberBySlug(assignMenuBtn.dataset.assignMenu);
      if (!res) return;
      const nextLane = await chooseLaneDialog(res);
      if (nextLane && nextLane !== res.lane) {
        await runControl(controlActions.assignResident(res.slug, nextLane), `已将 ${res.nickname || res.slug} 调配至「${getLane(nextLane).name}」`);
      }
      return;
    }
    const openSlugEl = target.closest('[data-open-slug]');
    if (openSlugEl) {
      openResidentDossier(openSlugEl.dataset.openSlug);
      return;
    }

    // 3. View 1: Fleet Actions
    if (target.closest('[data-close-dossier]')) {
      uiState.dossierSlug = null;
      uiState.openDmKey = null;
      flushWorkspaceRender(false);
      return;
    }
    if (target.closest('[data-fit-fleet]')) {
      fitTeamWithToast();
      return;
    }
    if (target.closest('[data-sweep-all]')) {
      await runSweepAll('已触发全队状态快扫');
      return;
    }
    const sweepSlugBtn = target.closest('[data-sweep-slug]');
    if (sweepSlugBtn) {
      if (!canOperate()) return;
      const slug = sweepSlugBtn.dataset.sweepSlug;
      const key = `sweep:${slug}`;
      if (resActionInFlight.has(key)) return;
      resActionInFlight.add(key);
      sweepSlugBtn.disabled = true;
      try {
        await runControl(controlActions.sweep(slug), `已快扫 @${slug}`);
        fetchResidentDossier(slug).catch(() => {});
      } finally {
        resActionInFlight.delete(key);
        sweepSlugBtn.disabled = false;
      }
      return;
    }
    const reviveBtn = target.closest('[data-revive-slug]');
    if (reviveBtn) {
      const slug = reviveBtn.dataset.reviveSlug;
      const plaza = reviveBtn.dataset.plaza || getGridMeta().plazaId;
      const ok = await confirmDialog({
        title: `复活居民 @${slug}`,
        message: `确认自动答题复活 @${slug} 吗？\n复活后随身未入仓物资将清空，并传送回 ${plaza} 中心广场。`,
        confirmLabel: '确认答题复活',
        danger: true,
      });
      if (ok) await runControl(controlActions.reviveResident(slug, '指挥台手动复活'), `已提交 @${slug} 复活任务`);
      return;
    }
    const wakeBtn = target.closest('[data-wake-lane]');
    if (wakeBtn) {
      const lid = wakeBtn.dataset.wakeLane;
      await runControl(controlActions.runLane(lid), `已唤醒「${getLane(lid).name}」立即思考`);
      return;
    }
    const toggleLaneBtn = target.closest('[data-toggle-lane]');
    if (toggleLaneBtn) {
      const lid = toggleLaneBtn.dataset.toggleLane;
      const wasPaused = toggleLaneBtn.dataset.paused === '1';
      await runControl(
        wasPaused ? controlActions.resumeLane(lid) : controlActions.pauseLane(lid),
        `${wasPaused ? '已恢复' : '已暂停'}「${getLane(lid).name}」`,
      );
      return;
    }
    const editLaneBtn = target.closest('[data-edit-lane]');
    if (editLaneBtn) {
      const lid = editLaneBtn.dataset.editLane;
      uiState.editingLane = uiState.editingLane === lid ? '' : lid;
      if (uiState.editingLane && !store.config) {
        fetchSystemConfig({ includeMcpToken: false }).catch(() => {});
      }
      flushWorkspaceRender(false);
      return;
    }
    const verbsPresetBtn = target.closest('[data-verbs-preset]');
    if (verbsPresetBtn) {
      const mode = verbsPresetBtn.dataset.verbsPreset;
      const coreSet = new Set(['wake', 'sleep', 'move', 'gather', 'eat', 'deposit', 'withdraw', 'farm_plant', 'farm_harvest', 'cook', 'craft', 'equip', 'list_create', 'list_accept', 'merchant_fulfill', 'repair', 'pay_tax']);
      const form = verbsPresetBtn.closest('form');
      form?.querySelectorAll('input[name="verb_item"]').forEach((cb) => {
        if (cb instanceof HTMLInputElement) {
          cb.checked = mode === 'all' ? true : coreSet.has(cb.value);
        }
      });
      return;
    }
    const quickWoBtn = target.closest('[data-quick-wo]');
    if (quickWoBtn) {
      if (!canOperate()) return;
      const op = quickWoBtn.dataset.quickWo;
      const slug = quickWoBtn.dataset.woSlug;
      if (op && slug) {
        const key = `quick-wo:${slug}:${op}`;
        if (resActionInFlight.has(key)) return;
        resActionInFlight.add(key);
        quickWoBtn.disabled = true;
        try {
          await runControl(controlActions.quickWo(slug, op), `已向 @${slug} 提交快捷工单 (${op})`);
          window.setTimeout(() => fetchResidentDossier(slug).catch(() => {}), 900);
        } finally {
          resActionInFlight.delete(key);
          quickWoBtn.disabled = false;
        }
      }
      return;
    }
    const delLaneBtn = target.closest('[data-delete-lane]');
    if (delLaneBtn) {
      const lid = delLaneBtn.dataset.deleteLane;
      const ok = await confirmDialog({
        title: `删除自定义智能体「${getLane(lid).name}」`,
        message: '删除后，原归属该业务线的居民将安全移入休眠停放池。确认删除吗？',
        confirmLabel: '确认删除',
        danger: true,
      });
      if (ok) {
        uiState.editingLane = '';
        await runControl(controlActions.deleteAgent(lid), '已删除自定义智能体业务线');
      }
      return;
    }
    if (target.closest('[data-toggle-park]')) {
      uiState.expandPark = !uiState.expandPark;
      flushWorkspaceRender(false);
      return;
    }
    const relLaneBtn = target.closest('[data-release-lane]');
    if (relLaneBtn) {
      const lid = relLaneBtn.dataset.releaseLane;
      await runControl(controlActions.releasePossession(lid), `已收回「${getLane(lid).name}」控制权`);
      return;
    }
    if (target.closest('[data-release-all]')) {
      const ok = await confirmDialog({
        title: '收回全部外部 MCP 夺舍控制权',
        message: '确认断开当前所有外部客户端对内部业务线的接管，并恢复自主思考吗？',
        confirmLabel: '全部收回',
      });
      if (ok) await runControl(controlActions.releaseAllPossessions(), '已收回全部外部夺舍控制权');
      return;
    }
    const clearMemBtn = target.closest('[data-clear-mem]');
    if (clearMemBtn) {
      const lid = clearMemBtn.dataset.clearMem;
      const ok = await confirmDialog({
        title: `清空「${getLane(lid).name}」滚动记忆`,
        message: '将清空该业务线的历史滚动结论与压缩摘要（已钉住的永久事实保留）。',
        confirmLabel: '确认清空',
        danger: true,
      });
      if (ok) await runControl(controlActions.clearMemory(lid), '已清空滚动记忆');
      return;
    }
    const unpinBtn = target.closest('[data-unpin-lane]');
    if (unpinBtn) {
      await runControl(
        controlActions.unpinMemory(unpinBtn.dataset.unpinLane, Number(unpinBtn.dataset.unpinIdx)),
        '已移除钉住记忆',
      );
      return;
    }
    const statusPill = target.closest('[data-fleet-status]');
    if (statusPill) {
      uiState.fleetStatus = statusPill.dataset.fleetStatus;
      flushWorkspaceRender(false);
      return;
    }
    const createAgBtn = target.closest('[data-create-agent]');
    if (createAgBtn) {
      uiState.creatingAgent = createAgBtn.dataset.createAgent === '1';
      flushWorkspaceRender(false);
      return;
    }
    const refreshInboxBtn = target.closest('[data-refresh-inbox]');
    if (refreshInboxBtn) {
      fetchResidentInbox(refreshInboxBtn.dataset.refreshInbox)
        .then(() => showToast('已刷新游戏内收件箱'))
        .catch(() => {});
      return;
    }
    const dmBtn = target.closest('[data-toggle-dm]');
    if (dmBtn) {
      const key = dmBtn.dataset.toggleDm;
      if (uiState.openDmKey === key) {
        uiState.openDmKey = null;
      } else {
        uiState.openDmKey = key;
        const [slug, peerId] = key.split('|');
        fetchDmThread(slug, peerId).catch(() => {});
      }
      flushWorkspaceRender(false);
      return;
    }

    // 4. View 2: Command Actions
    const cmdSecBtn = target.closest('[data-cmd-sec]');
    if (cmdSecBtn) {
      uiState.cmdSection = cmdSecBtn.dataset.cmdSec;
      flushWorkspaceRender(true);
      return;
    }
    const sayTargetBtn = target.closest('[data-say-target]');
    if (sayTargetBtn) {
      uiState.sayTarget = sayTargetBtn.dataset.sayTarget;
      flushWorkspaceRender(false);
      return;
    }
    const quickSayBtn = target.closest('[data-quick-say]');
    if (quickSayBtn) {
      await runControl(
        controlActions.say(uiState.sayTarget || 'hub', quickSayBtn.dataset.quickSay),
        `已向「${getLane(uiState.sayTarget || 'hub').name}」下发快捷指令`,
      );
      return;
    }
    if (target.closest('[data-toggle-all-comms]')) {
      uiState.showAllComms = !uiState.showAllComms;
      flushWorkspaceRender(false);
      return;
    }
    const trgBtn = target.closest('[data-trg-lane]');
    if (trgBtn) {
      await runControl(
        controlActions.toggleTrigger(trgBtn.dataset.trgLane, trgBtn.dataset.trgName, trgBtn.dataset.trgNext === '1'),
      );
      return;
    }
    const goalToggleBtn = target.closest('[data-goal-toggle]');
    if (goalToggleBtn) {
      await runControl(
        controlActions.updateGoal(goalToggleBtn.dataset.goalToggle, { enabled: goalToggleBtn.dataset.goalNext === '1' }),
      );
      return;
    }
    const goalDelBtn = target.closest('[data-goal-del]');
    if (goalDelBtn) {
      const ok = await confirmDialog({
        title: '删除条件监听目标',
        message: '确认移除该条 AST 条件唤醒规则吗？',
        confirmLabel: '删除',
        danger: true,
      });
      if (ok) await runControl(controlActions.deleteGoal(goalDelBtn.dataset.goalDel), '已移除监听目标');
      return;
    }
    const accDecideBtn = target.closest('[data-acc-decide]');
    if (accDecideBtn) {
      const approve = accDecideBtn.dataset.approve === '1';
      await runControl(
        controlActions.decideAccount(accDecideBtn.dataset.accDecide, approve),
        approve ? '已批准开号申请，进入三关准入考核队列' : '已驳回该开号申请',
      );
      return;
    }
    const accRetryBtn = target.closest('[data-acc-retry]');
    if (accRetryBtn) {
      await runControl(controlActions.retryAccount(accRetryBtn.dataset.accRetry), '已重新加入考核队列');
      return;
    }

    // 5. View 3: Brain Actions
    const brainChBtn = target.closest('[data-brain-ch]');
    if (brainChBtn) {
      uiState.brainChannel = brainChBtn.dataset.brainCh;
      flushWorkspaceRender(true);
      return;
    }
    if (target.closest('[data-toggle-steps]')) {
      uiState.showWoSteps = !uiState.showWoSteps;
      flushWorkspaceRender(false);
      return;
    }

    // 6. View 4: Assets Actions
    const assetSortBtn = target.closest('[data-asset-sort]');
    if (assetSortBtn) {
      uiState.assetSort = assetSortBtn.dataset.assetSort;
      flushWorkspaceRender(false);
      return;
    }

    // 7. View 5: Market Actions
    const mktModeBtn = target.closest('[data-mkt-mode]');
    if (mktModeBtn) {
      uiState.mktMode = mktModeBtn.dataset.mktMode;
      if (uiState.mktMode === 'official') ensureMarketData(uiState);
      flushWorkspaceRender(true);
      return;
    }
    if (target.closest('[data-mkt-refresh]')) {
      ensureMarketData(uiState, { force: true });
      showToast('正在刷新全镇行情与 K 线…');
      return;
    }
    const mktSrcBtn = target.closest('[data-mkt-src]');
    if (mktSrcBtn) {
      uiState.mktSource = mktSrcBtn.dataset.mktSrc;
      ensureMarketData(uiState);
      flushWorkspaceRender(false);
      return;
    }
    const mktCatBtn = target.closest('[data-mkt-cat]');
    if (mktCatBtn) {
      uiState.mktCategory = mktCatBtn.dataset.mktCat;
      ensureMarketData(uiState);
      flushWorkspaceRender(false);
      return;
    }
    const mktIvBtn = target.closest('[data-mkt-iv]');
    if (mktIvBtn) {
      uiState.mktInterval = mktIvBtn.dataset.mktIv;
      ensureMarketData(uiState);
      flushWorkspaceRender(false);
      return;
    }
    const mktQBtn = target.closest('[data-mkt-q]');
    if (mktQBtn) {
      uiState.mktQuality = mktQBtn.dataset.mktQ;
      ensureMarketData(uiState);
      flushWorkspaceRender(false);
      return;
    }
    const mktItemEl = target.closest('[data-mkt-item]');
    if (mktItemEl) {
      uiState.mktItem = mktItemEl.dataset.mktItem;
      ensureMarketData(uiState);
      flushWorkspaceRender(false);
      return;
    }
    const mktSortBtn = target.closest('[data-mkt-sort]');
    if (mktSortBtn) {
      uiState.mktSort = mktSortBtn.dataset.mktSort;
      flushWorkspaceRender(false);
      return;
    }

    // 8. View 6: Town Actions
    const townSecBtn = target.closest('[data-town-sec]');
    if (townSecBtn) {
      uiState.townSection = townSecBtn.dataset.townSec;
      flushWorkspaceRender(true);
      return;
    }
    if (target.closest('[data-clear-block]')) {
      uiState.selectedBlockId = null;
      engine.selectedBlock = null;
      engine.requestRedraw();
      flushWorkspaceRender(false);
      return;
    }
    const selActorBtn = target.closest('[data-select-actor]');
    if (selActorBtn) {
      uiState.selectedActorId = selActorBtn.dataset.selectActor;
      uiState.townSection = 'overview';
      engine.focusVillager(uiState.selectedActorId, false);
      flushWorkspaceRender(false);
      return;
    }
    const followActorBtn = target.closest('[data-follow-actor]');
    if (followActorBtn) {
      if (uiState.workspaceMode === 'board') applyWorkspaceMode('split');
      engine.focusVillager(followActorBtn.dataset.followActor, true);
      return;
    }
    if (target.closest('[data-unselect-actor]')) {
      uiState.selectedActorId = null;
      engine.selectedActor = null;
      engine.followActorId = null;
      engine.requestRedraw();
      flushWorkspaceRender(false);
      return;
    }
    const feedGrpBtn = target.closest('[data-feed-group]');
    if (feedGrpBtn) {
      uiState.feedGroup = feedGrpBtn.dataset.feedGroup;
      flushWorkspaceRender(false);
      return;
    }
    const newsIdxBtn = target.closest('[data-news-idx]');
    if (newsIdxBtn) {
      uiState.newsIssueIdx = Number(newsIdxBtn.dataset.newsIdx) || 0;
      flushWorkspaceRender(false);
      return;
    }
    if (target.closest('[data-forum-hide-closed]')) {
      uiState.forumHideClosed = !uiState.forumHideClosed;
      flushWorkspaceRender(false);
      return;
    }
    const forumTagBtn = target.closest('[data-forum-tag]');
    if (forumTagBtn) {
      uiState.forumTag = forumTagBtn.dataset.forumTag;
      flushWorkspaceRender(false);
      return;
    }
    const togglePostBtn = target.closest('[data-toggle-post]');
    if (togglePostBtn) {
      const pid = togglePostBtn.dataset.togglePost;
      uiState.openPostId = uiState.openPostId === pid ? null : pid;
      flushWorkspaceRender(false);
      return;
    }
    if (target.closest('[data-rank-ours]')) {
      uiState.rankOursOnly = !uiState.rankOursOnly;
      flushWorkspaceRender(false);
      return;
    }
    const rankTabBtn = target.closest('[data-rank-tab]');
    if (rankTabBtn) {
      uiState.rankTab = rankTabBtn.dataset.rankTab;
      flushWorkspaceRender(false);
      return;
    }

    // 9. View 7: Settings Studio, Vault, MCP & Android Native Bridge Actions
    const setTabBtn = target.closest('[data-set-tab]');
    if (setTabBtn) {
      uiState.settingsTab = setTabBtn.dataset.setTab;
      flushWorkspaceRender(true);
      return;
    }
    const copyBtn = target.closest('[data-copy-text]');
    if (copyBtn) {
      try {
        await navigator.clipboard.writeText(copyBtn.dataset.copyText || '');
        showToast('已复制到剪贴板');
      } catch {
        showToast('剪贴板受限，请手动复制');
      }
      return;
    }
    const setLlmPresetBtn = target.closest('[data-set-llm-preset]');
    if (setLlmPresetBtn) {
      const preset = LLM_PRESETS.find((p) => p.id === setLlmPresetBtn.dataset.setLlmPreset);
      if (preset) {
        const uEl = document.getElementById('set-llm-url');
        const mEl = document.getElementById('set-llm-model');
        if (uEl instanceof HTMLInputElement) uEl.value = preset.baseUrl;
        if (mEl instanceof HTMLInputElement) mEl.value = preset.model;
        showToast(`已填充「${preset.label}」预设参数，请点击底部保存`);
      }
      return;
    }
    const setActBtn = target.closest('[data-set-act]');
    if (setActBtn) {
      const act = setActBtn.dataset.setAct;
      if (act === 'open-oobe') {
        oobe.open(1);
      } else if (act === 'probe-town') {
        const url = document.getElementById('set-town-url')?.value?.trim();
        uiState.settingsTownProbe = await controlActions.townTest(url).catch((err) => ({ ok: false, error: err.message }));
        flushWorkspaceRender(false);
      } else if (act === 'probe-llm') {
        const baseUrl = document.getElementById('set-llm-url')?.value?.trim();
        const model = document.getElementById('set-llm-model')?.value?.trim();
        const apiKey = document.getElementById('set-llm-key')?.value?.trim();
        showToast('正在向大模型网关发起连通测试…');
        uiState.settingsLlmProbe = await controlActions.llmTest({ base_url: baseUrl, model, api_key: apiKey }).catch((err) => ({ ok: false, error: err.message }));
        flushWorkspaceRender(false);
      } else if (act === 'fetch-models') {
        const baseUrl = document.getElementById('set-llm-url')?.value?.trim();
        const apiKey = document.getElementById('set-llm-key')?.value?.trim();
        const out = await controlActions.llmModels({ base_url: baseUrl, api_key: apiKey }).catch((err) => ({ ok: false, error: err.message }));
        if (out?.ok && Array.isArray(out.models)) {
          uiState.settingsModels = out.models;
          showToast(`已拉取 ${out.models.length} 个模型供选择`);
          flushWorkspaceRender(false);
        } else {
          showToast(out?.error || '未能拉取模型列表');
        }
      } else if (act === 'clear-llm-key') {
        const ok = await confirmDialog({
          title: '清除已保存的 API Key',
          message: '清除后内置智能体将停止发起大模型请求（零 Token 例行程序与外部 MCP 夺舍不受影响）。确认清除吗？',
          confirmLabel: '确认清除',
          danger: true,
        });
        if (ok) {
          await runControl(controlActions.configUpdate({ llm: { clear_api_key: true } }), '已清除 API Key');
          await fetchSystemConfig({ includeMcpToken: false }).catch(() => {});
          await syncTeamStateNow().catch(() => {});
        }
      } else if (act === 'reveal-mcp-token') {
        const res = await fetchSystemConfig({ includeMcpToken: true });
        if (res?.mcp?.token) {
          uiState.revealedMcpToken = res.mcp.token;
          try {
            await navigator.clipboard.writeText(res.mcp.token);
            showToast('已读取并复制 MCP Bearer Token');
          } catch {
            showToast('已展示 MCP Bearer Token');
          }
          flushWorkspaceRender(false);
        }
      } else if (act === 'rotate-mcp-token') {
        const ok = await confirmDialog({
          title: '重新生成 MCP Bearer Token',
          message: '重置后已写入新的 ~/.config/mingyue/mcp.json，旧的远程 HTTP Bearer Token 将立即失效。确认重置吗？',
          confirmLabel: '确认重置',
          danger: true,
        });
        if (ok) {
          const out = await runControl(controlActions.mcpRotateToken(), '已重新生成 MCP Token');
          if (out?.token) uiState.revealedMcpToken = out.token;
          await fetchSystemConfig({ includeMcpToken: false }).catch(() => {});
          flushWorkspaceRender(false);
        }
      } else if (act === 'shutdown-server') {
        const ok = await confirmDialog({
          title: '平滑关闭溟月中枢服务',
          message: '确认安全刷盘并停止当前后台中枢进程吗？关闭后需重新启动服务才可继续访问看板。',
          confirmLabel: '确认关闭服务',
          danger: true,
        });
        if (ok) {
          await runControl(controlActions.serverShutdown(), '正在平滑关闭溟月中枢服务…');
        }
      }
      return;
    }

    const credRetireBtn = target.closest('[data-cred-retire]');
    if (credRetireBtn) {
      const slug = credRetireBtn.dataset.credRetire;
      const ok = await confirmDialog({
        title: `归档退役居民 @${slug}`,
        message: `确认将 @${slug} 移入 credentials/retired/${slug}.json 退役保险箱吗？（永久 Token 完整保留，随时可一键恢复）`,
        confirmLabel: '确认归档',
      });
      if (ok) {
        await runControl(controlActions.credRetire(slug), `已将 @${slug} 移入退役保险箱`);
        await Promise.all([fetchSystemConfig().catch(() => {}), syncTeamStateNow().catch(() => {})]);
      }
      return;
    }

    const credRestoreBtn = target.closest('[data-cred-restore]');
    if (credRestoreBtn) {
      const slug = credRestoreBtn.dataset.credRestore;
      await runControl(controlActions.credRestore(slug, 'park'), `已恢复 @${slug} 至待命停放池`);
      await Promise.all([fetchSystemConfig().catch(() => {}), syncTeamStateNow().catch(() => {})]);
      return;
    }

    const whUnbindBtn = target.closest('[data-wh-unbind]');
    if (whUnbindBtn) {
      const gid = whUnbindBtn.dataset.whUnbind;
      const nextMap = { ...(store.team?.policy?.warehouse_products || {}) };
      delete nextMap[gid];
      await runControl(controlActions.setPolicy({ warehouse_products: nextMap }), `已解除 ${gid} 专仓限制`);
      await fetchSystemConfig().catch(() => {});
      return;
    }

    const backupExpBtn = target.closest('[data-backup-export]');
    if (backupExpBtn) {
      const kind = backupExpBtn.dataset.backupExport;
      if (kind === 'full') {
        const ok = await confirmDialog({
          title: '导出含密钥与永久凭证的完整迁徙包',
          message: '导出的 JSON 文件内含 API Key 与全部居民 permanent_token 明文，请勿公开分享或提交到公开仓库。确认下载吗？',
          confirmLabel: '确认导出',
        });
        if (!ok) return;
      }
      const res = await runControl(controlActions.backupExport(kind));
      if (res?.ok && res.bundle) {
        const dateTag = new Date().toISOString().slice(0, 10);
        downloadJsonFile(`mingyue-${kind}-${dateTag}.json`, res.bundle);
        showToast(kind === 'full' ? '已下载完整跨端迁徙包' : '已下载脱敏配置模板');
      }
      return;
    }

    const androidActBtn = target.closest('[data-android-act]');
    if (androidActBtn && window.MingyueAndroid) {
      const act = androidActBtn.dataset.androidAct;
      try {
        if (act === 'battery') window.MingyueAndroid.requestIgnoreBatteryOptimizations?.();
        else if (act === 'autostart-settings') window.MingyueAndroid.openAutoStartSettings?.();
        else if (act === 'restart-engine') {
          window.MingyueAndroid.restartEngine?.();
          showToast('正在重启内置 Rust 引擎…');
        } else if (act === 'stop-exit') {
          const ok = await confirmDialog({
            title: '彻底退出保活与后台引擎',
            message: '确认停止前台常驻通知并退出溟月中枢 Android 客户端吗？',
            confirmLabel: '确认退出',
            danger: true,
          });
          if (ok) window.MingyueAndroid.stopServiceAndExit?.();
        }
      } catch {}
      window.setTimeout(() => flushWorkspaceRender(false), 600);
      return;
    }
  });

  // Search Inputs & Select Changes inside Workspace
  scrollEl?.addEventListener('input', (e) => {
    const el = e.target;
    if (!(el instanceof HTMLInputElement)) return;
    if (el.hasAttribute('data-fleet-search')) {
      uiState.fleetQuery = el.value;
      flushWorkspaceRender(false);
    } else if (el.hasAttribute('data-brain-search')) {
      uiState.brainQuery = el.value;
      flushWorkspaceRender(false);
    } else if (el.hasAttribute('data-asset-search')) {
      uiState.assetQuery = el.value;
      flushWorkspaceRender(false);
    } else if (el.hasAttribute('data-mkt-search')) {
      uiState.mktQuery = el.value;
      flushWorkspaceRender(false);
    } else if (el.hasAttribute('data-forum-search')) {
      uiState.forumQuery = el.value;
      flushWorkspaceRender(false);
    } else if (el.hasAttribute('data-rank-search')) {
      uiState.rankQuery = el.value;
      flushWorkspaceRender(false);
    }
  });

  scrollEl?.addEventListener('change', async (e) => {
    const el = e.target;
    if (el instanceof HTMLSelectElement && el.hasAttribute('data-assign-select')) {
      const slug = el.dataset.assignSelect;
      const nextLane = el.value;
      await runControl(
        controlActions.assignResident(slug, nextLane),
        `已将 @${slug} 调配至「${getLane(nextLane).name}」`,
      );
      return;
    }
    if (el instanceof HTMLInputElement && el.dataset.androidToggle && window.MingyueAndroid) {
      const k = el.dataset.androidToggle;
      const on = el.checked;
      try {
        if (k === 'wakeLock') window.MingyueAndroid.setWakeLock?.(on);
        else if (k === 'wifiLock') window.MingyueAndroid.setWifiLock?.(on);
        else if (k === 'silentAudio') window.MingyueAndroid.setSilentAudio?.(on);
        else if (k === 'bootAutoStart') window.MingyueAndroid.setBootAutoStart?.(on);
        showToast('已更新 Android 原生保活设置');
      } catch {}
      flushWorkspaceRender(false);
      return;
    }
    if (el instanceof HTMLInputElement && el.id === 'set-cred-files' && el.files?.length) {
      const laneSel = document.getElementById('set-cred-lane')?.value || 'park';
      const items = [];
      for (const f of el.files) {
        try {
          const parsed = JSON.parse(await f.text());
          const slugHint = f.name.replace(/\.json$/i, '');
          if (Array.isArray(parsed)) items.push(...parsed);
          else items.push({ slug: parsed.slug || slugHint, ...parsed });
        } catch {
          showToast(`文件 ${f.name} 解析失败`);
        }
      }
      el.value = '';
      if (items.length) {
        const res = await runControl(controlActions.credImport({ lane: laneSel, items }));
        if (res?.imported?.length) {
          showToast(`成功导入并激活 ${res.imported.length} 名居民凭证`);
          await Promise.all([fetchSystemConfig().catch(() => {}), syncTeamStateNow().catch(() => {})]);
        }
      }
      return;
    }
    if (el instanceof HTMLInputElement && el.id === 'set-backup-file' && el.files?.[0]) {
      try {
        const raw = JSON.parse(await el.files[0].text());
        const bundle = raw.bundle || raw;
        const ok = await confirmDialog({
          title: '导入备份 / 迁徙包',
          message: '导入将合并覆盖当前商会配置、授权策略，并恢复包内的居民凭证。确认继续吗？',
          confirmLabel: '确认恢复',
        });
        el.value = '';
        if (!ok) return;
        const res = await runControl(controlActions.backupImport(bundle), '已成功导入并热加载备份包');
        if (res?.ok) {
          await Promise.all([fetchSystemConfig().catch(() => {}), syncTeamStateNow().catch(() => {})]);
        }
      } catch (err) {
        showToast(`读取备份文件失败：${err.message}`);
      }
    }
  });

  // Preserve <details data-fold> state
  scrollEl?.addEventListener('toggle', (e) => {
    if (e.target instanceof HTMLDetailsElement) recordFoldToggle(e.target);
  }, true);

  // Ctrl+Enter / Cmd+Enter to submit internal comms textarea
  scrollEl?.addEventListener('keydown', (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key === 'Enter' && e.target instanceof HTMLTextAreaElement) {
      const form = e.target.closest('form[data-ctl-form="say"]');
      if (form) {
        e.preventDefault();
        form.requestSubmit();
      }
    }
  });

  // Control Form Submissions
  scrollEl?.addEventListener('submit', async (e) => {
    const form = e.target;
    if (!(form instanceof HTMLFormElement) || !form.dataset.ctlForm) return;
    e.preventDefault();
    if (!canOperate()) return;

    const kind = form.dataset.ctlForm;
    const fd = new FormData(form);
    const str = (k) => String(fd.get(k) ?? '').trim();
    const num = (k, fallback = 0) => {
      const raw = str(k);
      return raw === '' ? fallback : Number(raw);
    };

    if (kind === 'say') {
      const text = str('text');
      if (!text) return;
      const res = await runControl(
        controlActions.say(uiState.sayTarget || 'hub', text),
        `已发送并唤醒「${getLane(uiState.sayTarget || 'hub').name}」`,
      );
      if (res?.ok !== false) form.reset();
      return;
    }

    if (kind === 'memory_pin') {
      const text = str('text');
      const lane = form.dataset.lane;
      if (!text || !lane) return;
      const res = await runControl(controlActions.pinMemory(lane, text), '已添加钉住记忆');
      if (res?.ok !== false) form.reset();
      return;
    }

    if (kind === 'brain_set') {
      await runControl(
        controlActions.setBrainLimits(num('parallel_thinkers', 0), num('max_cycles_per_hour', 120)),
        '已更新全局思考并发与配额',
      );
      return;
    }

    if (kind === 'agent_update') {
      const lane = form.dataset.lane;
      const roundsRaw = str('max_tool_rounds');
      const payload = {
        name: str('name'),
        color: str('color'),
        persona: str('persona'),
        duty: str('duty'),
        model: str('model'),
        reasoning_effort: str('reasoning_effort'),
        max_tool_rounds: roundsRaw === '' ? 0 : Number(roundsRaw),
        cadence_min: num('cadence_min', 20),
        daily_coins: num('daily_coins', 0),
      };
      if (fd.has('has_verbs_matrix')) {
        const checkedVerbs = fd.getAll('verb_item').map((v) => String(v).trim()).filter(Boolean);
        if (checkedVerbs.length) payload.verbs = checkedVerbs;
      } else if (str('verbs_csv')) {
        payload.verbs = str('verbs_csv').split(/[,\s]+/).map((s) => s.trim()).filter(Boolean);
      }
      const res = await runControl(
        controlActions.updateAgent(lane, payload),
        '已保存智能体配置',
      );
      if (res?.ok !== false) {
        uiState.editingLane = '';
        flushWorkspaceRender(false);
      }
      return;
    }

    if (kind === 'agent_create') {
      const res = await runControl(
        controlActions.createAgent({
          name: str('name'),
          color: str('color'),
          template: str('template') || 'farm',
          persona: str('persona'),
          duty: str('duty'),
          model: str('model'),
        }),
        '已创建专职智能体业务线',
      );
      if (res?.ok !== false) {
        uiState.creatingAgent = false;
        flushWorkspaceRender(false);
      }
      return;
    }

    if (kind === 'goal_add') {
      const expr = str('expr');
      if (!expr) return;
      const res = await runControl(
        controlActions.addGoal({
          name: str('name') || expr,
          expr,
          lane: str('lane') || 'hub',
          once: fd.has('once'),
          message: str('message'),
        }),
        '已添加条件监听目标',
      );
      if (res?.ok !== false) form.reset();
      return;
    }

    if (kind === 'policy_set') {
      const wantLandSales = fd.has('land_sales');
      if (wantLandSales && !store.team?.policy?.land_sales) {
        const ok = await confirmDialog({
          title: '开启对外地产出售权限',
          message: '开启后，智能体可在满足“先收款或挂单亭原子成交”的前提下出售非核心保留地块。确认开启吗？',
          confirmLabel: '确认开启',
          danger: true,
        });
        if (!ok) return;
      }
      const reserved = str('reserved_grids').split(/\s+/).filter(Boolean);
      await runControl(
        controlActions.setPolicy({
          auto_accounts: fd.has('auto_accounts'),
          accounts_per_day: num('accounts_per_day', 0),
          account_gap_min: num('account_gap_min', 15),
          hub_agents: fd.has('hub_agents'),
          max_agents: num('max_agents', 0),
          auto_sleep: fd.has('auto_sleep'),
          idle_sleep_min: num('idle_sleep_min', 25),
          land_sales: wantLandSales,
          reserved_grids: reserved,
          autarky: fd.has('autarky'),
          min_reserve_coins: num('min_reserve_coins', 250),
          rubber_sell_only_when_full: fd.has('rubber_sell_only_when_full'),
          mcp_possess: fd.has('mcp_possess'),
        }),
        '已保存全局授权策略',
      );
      return;
    }

    if (kind === 'account_propose') {
      const res = await runControl(
        controlActions.proposeAccount(str('nickname'), str('lane') || 'farm', str('reason')),
        '已提交新居民入镇申请',
      );
      if (res?.ok !== false) form.reset();
      return;
    }

    if (kind === 'settings_general') {
      const splitCsv = (s) => s.split(/[,，\s]+/).map((x) => x.trim()).filter(Boolean);
      const patch = {
        town: { base_url: str('town_base_url') || 'https://whaletown.gerdor.top' },
        org: {
          name: str('org_name') || '星港商会',
          hub_title: str('org_hub_title'),
          short_name: str('org_short_name'),
          slug_prefix: str('org_slug_prefix') || 'wt',
          slug_start: Math.max(1, num('org_slug_start', 1)),
          base_block: str('org_base_block') || '3,3',
          spawn_block: str('org_spawn_block') || '3,3',
          arena_aliases: splitCsv(str('org_aliases')),
        },
        dashboard: {
          extra_hosts: splitCsv(str('dash_extra_hosts')),
          admins: splitCsv(str('dash_admins')),
          open_browser: fd.has('dash_open_browser'),
        },
      };
      const res = await runControl(controlActions.configUpdate(patch), '已保存连接与商会设置（立即热生效）');
      if (res?.ok !== false) {
        await Promise.all([fetchSystemConfig().catch(() => {}), syncTeamStateNow().catch(() => {})]);
      }
      return;
    }

    if (kind === 'settings_llm') {
      const patch = {
        llm: {
          base_url: str('llm_base_url') || 'https://api.deepseek.com',
          model: str('llm_model') || 'deepseek-chat',
          api_key_env: str('llm_api_key_env') || 'DEEPSEEK_API_KEY',
          temperature: Number(str('llm_temperature') || 0.2),
          max_tokens: Math.max(256, num('llm_max_tokens', 8000)),
          timeout_sec: Math.max(15, num('llm_timeout_sec', 180)),
          max_tool_rounds: Math.max(1, num('llm_max_tool_rounds', 8)),
        },
        routines: {
          feed_enabled: fd.has('rt_feed_enabled'),
          feed_hunger_below: num('rt_feed_hunger_below', 320),
          feed_every_sec: num('rt_feed_every_sec', 90),
          equip_enabled: fd.has('rt_equip_enabled'),
          propagate_enabled: fd.has('rt_propagate_enabled'),
          farm_enabled: fd.has('rt_farm_enabled'),
          farm_replant: fd.has('rt_farm_replant'),
          farm_every_sec: num('rt_farm_every_sec', 75),
          road_enabled: fd.has('rt_road_enabled'),
          road_min_coins: num('rt_road_min_coins', 80),
          sweep_awake_sec: num('rt_sweep_awake_sec', 75),
          sweep_sleep_sec: num('rt_sweep_sleep_sec', 900),
        },
      };
      const rawKey = str('llm_api_key');
      if (rawKey && !rawKey.includes('••••')) {
        patch.llm.api_key = rawKey;
      }
      const res = await runControl(controlActions.configUpdate(patch), '已热重载大模型网关与例行引擎配置');
      if (res?.ok !== false) {
        const keyInput = document.getElementById('set-llm-key');
        if (keyInput instanceof HTMLInputElement) keyInput.value = '';
        await Promise.all([fetchSystemConfig().catch(() => {}), syncTeamStateNow().catch(() => {})]);
      }
      return;
    }

    if (kind === 'cred_import') {
      const txt = str('raw_tokens');
      if (!txt) {
        showToast('请粘贴 permanent_token 或点击上方选择 JSON 文件');
        return;
      }
      let items = [];
      try {
        const parsed = JSON.parse(txt);
        items = Array.isArray(parsed) ? parsed : [parsed];
      } catch {
        items = txt.split(/\r?\n/).map((s) => s.trim()).filter(Boolean).map((tok) => ({ permanent_token: tok }));
      }
      const res = await runControl(
        controlActions.credImport({
          lane: str('lane') || 'park',
          skip_verify: fd.has('skip_verify'),
          items,
        }),
      );
      if (res?.imported?.length) {
        showToast(`成功导入并激活 ${res.imported.length} 名居民凭证`);
        form.reset();
        await Promise.all([fetchSystemConfig().catch(() => {}), syncTeamStateNow().catch(() => {})]);
      } else if (res?.errors?.length) {
        showToast(`导入未通过：${res.errors[0]}`);
      }
      return;
    }

    if (kind === 'wh_bind') {
      const gid = str('grid_id');
      const code = str('product_code').toUpperCase();
      if (!gid || !code) return;
      const nextMap = { ...(store.team?.policy?.warehouse_products || {}), [gid]: code };
      const res = await runControl(
        controlActions.setPolicy({ warehouse_products: nextMap }),
        `已绑定专仓 ${gid} → ${code}`,
      );
      if (res?.ok !== false) {
        form.reset();
        await fetchSystemConfig().catch(() => {});
      }
    }
  });

  /* ------------------------------------------------------------ Desktop Drag-and-Drop Lane Assignment (with Deadlock Guard) */
  let draggingSlug = null;
  const clearDragGuard = () => {
    draggingSlug = null;
    dragActiveUntil = 0;
    scrollEl?.querySelectorAll('.is-dragging, .is-drop-target').forEach((el) => {
      el.classList.remove('is-dragging', 'is-drop-target');
    });
  };

  scrollEl?.addEventListener('dragstart', (e) => {
    const row = e.target instanceof Element ? e.target.closest('[data-drag-slug]') : null;
    if (!row || !canOperate()) return;
    draggingSlug = row.dataset.dragSlug;
    dragActiveUntil = performance.now() + 5000;
    row.classList.add('is-dragging');
    e.dataTransfer?.setData('text/plain', draggingSlug);
  });

  scrollEl?.addEventListener('dragover', (e) => {
    if (!draggingSlug) return;
    const laneBox = e.target instanceof Element ? e.target.closest('[data-drop-lane]') : null;
    if (!laneBox) return;
    e.preventDefault();
    scrollEl.querySelectorAll('.lane-box.is-drop-target').forEach((el) => {
      if (el !== laneBox) el.classList.remove('is-drop-target');
    });
    laneBox.classList.add('is-drop-target');
  });

  scrollEl?.addEventListener('drop', async (e) => {
    const laneBox = e.target instanceof Element ? e.target.closest('[data-drop-lane]') : null;
    const slug = draggingSlug || e.dataTransfer?.getData('text/plain');
    clearDragGuard();
    if (!laneBox || !slug) return;
    e.preventDefault();
    const targetLane = laneBox.dataset.dropLane;
    const res = findMemberBySlug(slug);
    if (res && res.lane !== targetLane) {
      await runControl(
        controlActions.assignResident(slug, targetLane),
        `已将 ${res.nickname || slug} 调配至「${getLane(targetLane).name}」`,
      );
    }
  });

  scrollEl?.addEventListener('dragend', clearDragGuard);
  window.addEventListener('pointerup', () => { if (dragActiveUntil) clearDragGuard(); });
  window.addEventListener('touchend', () => { if (dragActiveUntil) clearDragGuard(); });
  window.addEventListener('blur', clearDragGuard);

  /* ------------------------------------------------------------ Instant 0ms Keyboard Shortcuts */
  window.addEventListener('keydown', (e) => {
    // Ignore IME composition (e.g. pinyin) and held-key repeats
    if (e.isComposing || e.repeat) return;

    // Ctrl+K / ⌘K -> 0ms Command Palette toggle
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
      e.preventDefault();
      palette.toggle();
      return;
    }

    // Ctrl+, / ⌘, -> Instant jump to Settings Studio
    if ((e.ctrlKey || e.metaKey) && e.key === ',') {
      e.preventDefault();
      switchView('settings');
      return;
    }

    if (e.key === 'Escape') {
      if (oobe.isOpen()) {
        e.preventDefault();
        oobe.close();
        return;
      }
      if (palette.isOpen()) {
        e.preventDefault();
        palette.close();
        return;
      }
      if (isModalOpen()) {
        e.preventDefault();
        dismissModal(null);
        return;
      }
      if (document.activeElement instanceof HTMLSelectElement) {
        document.activeElement.blur();
        return;
      }
      if (uiState.dossierSlug && uiState.view === 'fleet') {
        e.preventDefault();
        uiState.dossierSlug = null;
        flushWorkspaceRender(false);
        return;
      }
      if (uiState.workspaceMode === 'board') {
        e.preventDefault();
        applyWorkspaceMode(uiState.prevWorkspaceMode || 'split');
        return;
      }
    }

    const activeEl = document.activeElement;
    if (
      e.ctrlKey
      || e.metaKey
      || e.altKey
      || palette.isOpen()
      || oobe.isOpen()
      || isModalOpen()
      || (activeEl instanceof Element && activeEl.matches('input,textarea,select,[contenteditable="true"]'))
    ) {
      return;
    }

    // 1-7 -> 0ms Instant View Switch
    if (e.key >= '1' && e.key <= '7') {
      const def = VIEW_DEFS[Number(e.key) - 1];
      if (def) {
        e.preventDefault();
        switchView(def.id);
      }
      return;
    }

    if (e.key === '[') {
      e.preventDefault();
      applyWorkspaceMode(uiState.workspaceMode === 'map' ? (uiState.prevWorkspaceMode || 'split') : 'map');
    } else if (e.key.toLowerCase() === 't') {
      e.preventDefault();
      fitTeamWithToast();
    }
  });

  /* ------------------------------------------------------------ Store Subscriptions & Timers */
  subscribe('online', () => renderHudTelemetry());
  subscribe('team', () => {
    renderHudTelemetry();
    renderNavigationBars();
    oobe.checkAutoOpen();
    queueSoftRefresh('fleet', 'command', 'brain', 'market', 'town', 'settings');
  });
  subscribe('config', () => {
    queueSoftRefresh('settings', 'fleet');
  });
  subscribe('assets', () => {
    renderHudTelemetry();
    queueSoftRefresh('assets');
  });
  subscribe('teamBlocks', () => {
    queueSoftRefresh('assets', 'town');
  });
  subscribe('comms', (fresh) => {
    renderNavigationBars();
    queueSoftRefresh('command');
    const latestReply = (fresh || []).filter((m) => m.from !== 'boss' && m.to === 'boss').slice(-1)[0];
    if (latestReply && !(uiState.view === 'command' && uiState.cmdSection === 'chat')) {
      const ln = getLane(latestReply.from);
      showCommsTicker({
        look: deriveVillagerAppearance(latestReply.from, '', false, ln.color),
        who: `${ln.name} 汇报`,
        where: '内线通讯',
        text: latestReply.text,
        onClick: () => {
          uiState.sayTarget = latestReply.from;
          switchView('command', { subSection: 'chat' });
        },
      });
    }
  });
  subscribe('unreadBoss', () => renderNavigationBars());
  subscribe('agentEvent', (ev) => {
    if (ev.kind === 'alert' || ev.kind === 'llm_error' || ev.kind === 'wo.rejected') {
      if (uiState.view !== 'brain') {
        uiState.unreadBrainAlerts += 1;
        renderNavigationBars();
      }
    }
    queueSoftRefresh('brain');
    if (uiState.dossierSlug && ev.slug === uiState.dossierSlug) {
      queueSoftRefresh('fleet');
    }
  });
  subscribe('residentDetail', ({ slug }) => {
    if (uiState.dossierSlug === slug) queueSoftRefresh('fleet');
  });
  subscribe('overview', () => {
    renderHudTelemetry();
    queueSoftRefresh('town', 'assets', 'market');
  });
  subscribe('townEvents', ({ fresh, initial }) => {
    if (!initial && fresh?.length) {
      if (!(uiState.view === 'town' && uiState.townSection === 'feed')) {
        uiState.unreadTownEvents += fresh.length;
        renderNavigationBars();
      }
      const bcast = fresh.find((e) => e.event_type === 'broadcast');
      if (bcast?.payload) {
        showCommsTicker({
          look: deriveVillagerAppearance(bcast.payload.resident_id || bcast.payload.nickname, ''),
          who: bcast.payload.nickname || '镇上广播',
          where: `@${bcast.block_id}`,
          text: bcast.payload.message,
          onClick: () => focusBlockAndInspect(bcast.block_id, true),
        });
      }
    }
    queueSoftRefresh('town');
  });
  subscribe('leaderboards', () => queueSoftRefresh('town'));
  subscribe('newspaper', () => queueSoftRefresh('town'));
  subscribe('forum', () => queueSoftRefresh('town'));
  subscribe('market', () => queueSoftRefresh('market'));

  window.addEventListener('resize', () => {
    syncMapInsets();
    if (uiState.view === 'market' && uiState.mktMode === 'official') {
      requestAnimationFrame(() => mountOrUpdateKline(uiState, { forceRedraw: true }));
    }
  });

  document.addEventListener('visibilitychange', () => {
    if (!document.hidden) {
      updateClockReadout();
      refreshRelativeTimestamps(scrollEl);
      if (pendingTopics.size) flushWorkspaceRender(false);
    }
  });

  window.setInterval(() => {
    if (document.hidden) return;
    updateClockReadout();
    refreshRelativeTimestamps(scrollEl);
  }, 15000);

  /* ------------------------------------------------------------ Initial Paint */
  const moonEl = document.getElementById('rail-moon');
  if (moonEl) moonEl.innerHTML = renderLunarPhaseSvg();

  applyTheme(uiState.theme, false);
  syncLightControls();
  updateClockReadout();
  applySheetStop('half');
  applyWorkspaceMode(uiState.workspaceMode);
  renderHudTelemetry();
  flushWorkspaceRender(true);

  return {
    uiState,
    switchView,
    applyWorkspaceMode,
    setLightMode,
    openResidentDossier,
    focusBlockAndInspect,
    showMapInspector,
    updateCenterLocationPill,
    renderHudTelemetry,
    openOobe: (step = 1) => oobe.open(step),
  };
}
