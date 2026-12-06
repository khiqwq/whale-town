// 0ms Instant Raycast-Grade Global Command Palette (Ctrl+K / ⌘K).
import { esc } from '../catalog.js';
import { store, getOrg, getLanes, getGridMeta, canOperate } from '../store.js';

export function createCommandPalette({ onSwitchView, onFocusBlock, onInspectResident, onQuickAction }) {
  const root = document.getElementById('cmd-palette-root');
  const input = document.getElementById('palette-input');
  const resultsEl = document.getElementById('palette-results');

  let items = [];
  let selectedIdx = 0;

  function isOpen() {
    return Boolean(root && !root.hidden);
  }

  function close() {
    if (!root || root.hidden) return;
    root.hidden = true;
    input.value = '';
    items = [];
    selectedIdx = 0;
  }

  function buildCatalog(query) {
    const q = query.trim().toLowerCase();
    const org = getOrg();
    const { plazaId } = getGridMeta();
    const list = [];

    // 1. Tactical Quick Commands
    const cmds = [
      { group: '快捷操作', title: `聚焦 ${plazaId} 中心广场`, sub: `跳转区块 ${plazaId}`, keywords: `plaza 广场 ${plazaId}`, run: () => onFocusBlock(plazaId) },
      { group: '快捷操作', title: `在地图框住${org.shortName}全队`, sub: '快捷键 T', keywords: 'team fit 全队 视野', run: () => onQuickAction('fit-team') },
      { group: '快捷操作', title: '地图缩放到全岛总览', sub: '快捷键 F', keywords: 'fit island 全岛', run: () => onQuickAction('fit-island') },
      { group: '快捷操作', title: '切换深浅色界面主题', sub: '自动 / 曜石海港 / 晴港纸本', keywords: 'theme dark light 主题 深色 浅色', run: () => onQuickAction('cycle-theme') },
      { group: '快捷操作', title: '切换岛屿昼夜光照', sub: '自动 / 白昼 / 星夜', keywords: 'light day night 光照 白天 夜晚', run: () => onQuickAction('cycle-light') },
      { group: '快捷操作', title: '📲 将当前网页安装为独立桌面 / 手机应用', sub: 'PWA 无地址栏原生窗口', keywords: 'pwa install app 安装 应用 桌面 手机 快捷方式', run: () => onQuickAction('install-pwa') },
      { group: '快捷操作', title: '🚀 打开首次运行向导 (OOBE)', sub: '一步步引导配置商会、模型与居民', keywords: 'oobe wizard setup 向导 初始化 新手', run: () => onQuickAction('open-oobe') },
      { group: '快捷操作', title: '打开 AI Agent 入镇与 MCP 夺舍指南', sub: '文档与凭证', keywords: 'mcp guide skill 接入 夺舍', run: () => onQuickAction('open-guide') },
    ];

    if (canOperate() && store.team) {
      cmds.unshift(
        {
          group: '战术指令',
          title: store.team.paused ? '▶ 恢复全部智能体与工单执行' : '⏸ 紧急暂停全部智能体与工单',
          sub: store.team.paused ? '当前已急停' : '队列保留不丢失',
          keywords: 'pause resume stop 急停 暂停 恢复',
          run: () => onQuickAction(store.team.paused ? 'resume-all' : 'pause-all'),
        },
        {
          group: '战术指令',
          title: '触发全队状态快扫 (Sweep All)',
          sub: '立即同步全体账号库存与位置',
          keywords: 'sweep refresh 快扫 刷新 同步',
          run: () => onQuickAction('sweep-all'),
        },
      );
      if (!store.team.demo) {
        const isLive = store.team.mode === 'live';
        cmds.push({
          group: '战术指令',
          title: isLive ? '切回观察演练模式 (Observe)' : '切换至实盘执行模式 (Live)…',
          sub: isLive ? '当前实盘' : '需输入安全口令',
          keywords: 'mode live observe 实盘 观察 演练',
          run: () => onQuickAction(isLive ? 'mode-observe' : 'mode-live'),
        });
      }
    }

    // 2. Views
    const views = [
      { id: 'fleet', title: `打开「${org.shortName}舰队」工作台`, sub: '快捷键 1', keywords: 'fleet team 舰队 溟月 居民' },
      { id: 'command', title: '打开「指挥协同」工作台', sub: '快捷键 2 · 内线 / 触发器 / 授权', keywords: 'command chat policy 指挥 内线 授权 开号' },
      { id: 'brain', title: '打开「大脑思维」实时流', sub: '快捷键 3 · 推理 / 工具 / 回执', keywords: 'brain thought wo 大脑 思考 回执' },
      { id: 'assets', title: '打开「帝国资产」与势力版图', sub: '快捷键 4 · 金库 / 仓库 / 版图', keywords: 'assets warehouse 资产 仓库 金库 版图' },
      { id: 'market', title: '打开「全镇行情」K 线与实况盘口', sub: '快捷键 5 · K线 / 行商', keywords: 'market kline 行情 k线 盘口 行商' },
      { id: 'town', title: '打开「小镇实况」电报、论坛与天梯', sub: '快捷键 6 · 区块 / 天梯 / 日报', keywords: 'town rank forum news 小镇 天梯 论坛 电报 日报' },
      { id: 'settings', title: '打开「中枢配置中心」热设置与凭证箱', sub: '快捷键 7 / Ctrl+, · 模型 / 保活 / 迁徙', keywords: 'settings config llm token backup 设置 配置 密钥 凭证 保活 备份 迁徙' },
    ];
    for (const v of views) {
      list.push({ group: '导航视图', title: v.title, sub: v.sub, keywords: v.keywords, run: () => onSwitchView(v.id) });
    }
    list.push(...cmds);

    // 3. Agent Lanes
    for (const ln of getLanes()) {
      list.push({
        group: '智能体业务线',
        title: `${ln.name} (${ln.id})`,
        sub: ln.brain ? `${ln.residents?.length || 0} 名居民 · 点击跳转思维流` : '休眠停放池',
        keywords: `${ln.name} ${ln.id} agent lane`,
        color: ln.color,
        run: () => onQuickAction('focus-lane', ln.id),
      });
    }

    // 4. Our Team Residents
    for (const r of store.team?.residents || []) {
      list.push({
        group: `${org.shortName}居民`,
        title: `${r.nickname || r.slug} (@${r.slug})`,
        sub: `${r.status === 'awake' ? '醒着' : r.status === 'sleeping' ? '休眠' : r.status} · ${r.block || '—'} · ${r.coins ?? 0}币`,
        keywords: `${r.nickname || ''} ${r.slug} ${r.block || ''} ${r.lane}`,
        run: () => onInspectResident(r.slug),
      });
    }

    // 5. Archipelago Blocks
    for (const b of store.overview?.blocks || []) {
      list.push({
        group: '群岛区块',
        title: `${b.name} (${b.block_id})`,
        sub: b.specialty ? `特产 ${b.specialty}` : '公共街区',
        keywords: `${b.name} ${b.block_id} ${b.specialty || ''}`,
        run: () => onFocusBlock(b.block_id),
      });
    }

    if (!q) return list.slice(0, 26);

    const matched = [];
    for (const entry of list) {
      const hay = `${entry.title} ${entry.sub || ''} ${entry.keywords || ''}`.toLowerCase();
      if (hay.includes(q)) matched.push(entry);
    }
    return matched.slice(0, 36);
  }

  function renderList() {
    items = buildCatalog(input.value);
    if (selectedIdx >= items.length) selectedIdx = Math.max(0, items.length - 1);

    if (!items.length) {
      resultsEl.innerHTML = '<div class="empty-state" style="margin:8px">未找到匹配的居民、区块或指令</div>';
      return;
    }

    let curGroup = '';
    const html = [];
    items.forEach((it, idx) => {
      if (it.group !== curGroup) {
        curGroup = it.group;
        html.push(`<div class="palette-group-lbl">${esc(curGroup)}</div>`);
      }
      const dot = it.color
        ? `<span style="width:8px;height:8px;border-radius:50%;background:${esc(it.color)};flex:none"></span>`
        : '';
      html.push(`
        <button type="button" class="palette-item ${idx === selectedIdx ? 'is-selected' : ''}" role="option" aria-selected="${idx === selectedIdx}" data-pal-idx="${idx}">
          ${dot}
          <strong class="ell">${esc(it.title)}</strong>
          <span class="p-sub">${esc(it.sub || '')}</span>
        </button>
      `);
    });
    resultsEl.innerHTML = html.join('');
    resultsEl.querySelector('.palette-item.is-selected')?.scrollIntoView({ block: 'nearest' });
  }

  function executeIndex(idx) {
    const chosen = items[idx];
    if (!chosen) return;
    close();
    chosen.run();
  }

  function open(prefill = '') {
    if (!root) return;
    root.hidden = false;
    input.value = prefill;
    selectedIdx = 0;
    renderList();
    input.focus();
  }

  function toggle() {
    if (isOpen()) close();
    else open('');
  }

  input?.addEventListener('input', () => {
    selectedIdx = 0;
    renderList();
  });

  input?.addEventListener('keydown', (e) => {
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      if (items.length) {
        selectedIdx = (selectedIdx + 1) % items.length;
        renderList();
      }
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      if (items.length) {
        selectedIdx = (selectedIdx - 1 + items.length) % items.length;
        renderList();
      }
    } else if (e.key === 'Enter') {
      e.preventDefault();
      executeIndex(selectedIdx);
    } else if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      close();
    }
  });

  resultsEl?.addEventListener('click', (e) => {
    const btn = e.target.closest('[data-pal-idx]');
    if (btn) executeIndex(Number(btn.dataset.palIdx));
  });

  root?.addEventListener('click', (e) => {
    if (e.target === root || e.target.closest('[data-palette-close]')) close();
  });

  return { open, close, toggle, isOpen };
}
