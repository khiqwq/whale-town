// View 1: Agent Fleet, Possession Reclaim, Concurrency Limits, Lane Bento Cards, Memory Pins & Resident Dossier.
import { esc, numFmt, clipText, labelOf, labelWithQuality, RESOURCE_KEYS, hhmm } from '../../catalog.js';
import { store, getOrg, getLanes, getLane, findMemberBySlug, canOperate, getGridMeta } from '../../store.js';
import { svgIcon, pxImg, timeAgoEl, timeUntilEl, isFinePointer } from '../dom.js';
import { renderBrainEventItems } from './brain.js';

const RES_STATE_META = {
  awake: ['醒着', 'awake'],
  sleeping: ['休眠', 'sleeping'],
  starved: ['饿晕', 'starved'],
  error: ['异常', 'error'],
  unknown: ['未知', 'unknown'],
};

const BRAIN_STATUS_TEXT = {
  idle: '待命',
  thinking: '思考中',
  acting: '执行中',
  error: '异常',
  off: '无大脑',
  no_llm: '未接模型',
  possessed: '外部夺舍中',
};

const AGENT_TEMPLATES = [
  ['farm', '农务（种地 / 烹饪 / 仓库）'],
  ['shop', '商贸（挂单 / 行商 / 货运）'],
  ['dip', '外交（私聊 / 论坛 / 贸易）'],
  ['all', '全能（开放全部可用动词）'],
];

const LANE_SWATCHES = ['#c58be8', '#e86f8b', '#4fc3b8', '#8fbf3a', '#e8a04a', '#6f9be8', '#d9c34a'];

function verdictBadgeClass(verdict = '') {
  if (verdict === 'OK') return 'emerald';
  if (verdict.startsWith('DRY_OK')) return 'cyan';
  if (verdict === 'CANCELLED' || verdict === 'LOCKED' || verdict === 'ALREADY_DONE') return '';
  return verdict.startsWith('DRY') ? 'amber' : 'coral';
}

function renderWorkLine(r) {
  if (r.current_op) {
    const op = r.current_op;
    return `<span style="color:var(--gold);font-weight:550">⚡ ${op.dry ? '演练' : '实盘'} · ${esc(clipText(op.summary, 30))}${op.step ? ` · ${esc(op.step)}` : ''}</span>`;
  }
  if (r.queued) {
    return `<span class="fg-2">⏳ 队列待执行 ${r.queued} 单</span>`;
  }
  if (r.last_op) {
    const op = r.last_op;
    return `<span class="muted"><span class="badge ${verdictBadgeClass(op.verdict)}" style="padding:0 5px;font-size:10.5px">${esc(op.verdict)}</span> ${esc(clipText(op.summary, 24))} · ${timeAgoEl(op.at)}</span>`;
  }
  return '<span class="muted">暂无工单记录</span>';
}

function filterResident(r, statusFilter, query) {
  if (statusFilter === 'awake' && r.status !== 'awake') return false;
  if (statusFilter === 'busy' && !r.current_op && !r.queued) return false;
  if (statusFilter === 'hungry' && (r.hunger == null || r.hunger >= 200 || r.status === 'sleeping')) return false;
  if (statusFilter === 'starved' && r.status !== 'starved') return false;
  if (query) {
    const hay = `${r.nickname || ''} ${r.slug || ''} ${r.block || ''} ${r.intent?.text || ''}`.toLowerCase();
    if (!hay.includes(query)) return false;
  }
  return true;
}

function renderResidentRow(r) {
  const [stLabel, stDot] = RES_STATE_META[r.status] || RES_STATE_META.unknown;
  const ctl = canOperate();
  const draggable = ctl && isFinePointer();
  const hVal = r.hunger == null ? null : Math.round(r.hunger);
  const hPct = hVal == null ? 0 : Math.max(0, Math.min(100, (hVal / 500) * 100));
  const hCls = hVal != null && hVal < 150 ? 'coral' : hVal != null && hVal < 280 ? 'amber' : '';
  const intentHtml = r.intent?.text
    ? `<div class="ell" style="color:var(--cyan);margin-top:1px">→ ${esc(clipText(r.intent.text, 44))}</div>`
    : '';

  return `
    <div class="res-row" data-key="res:${esc(r.slug)}" draggable="${draggable ? 'true' : 'false'}" data-drag-slug="${esc(r.slug)}" data-open-slug="${esc(r.slug)}">
      <span class="res-dot ${stDot}" title="${esc(stLabel)}${r.error ? `：${esc(r.error)}` : ''}"></span>
      <div class="ell">
        <b style="font-weight:600">${esc(r.nickname || r.slug)}</b>
        <div class="muted ell" style="font-size:11px">@${esc(r.slug)}${r.block ? ` · ${esc(r.block)}` : ''} · ${esc(stLabel)}${r.food ? ` · 粮${r.food}` : ''}</div>
      </div>
      <div class="hunger-cell ${hVal != null && hVal < 150 ? 'low' : ''}" title="饱食度 ${hVal ?? '—'} / 500">
        <span>${hVal ?? '—'}</span>
        <div class="meter ${hCls}" style="height:4px"><i style="width:${hPct}%"></i></div>
      </div>
      <div class="coins-cell">
        ${numFmt(r.coins)}
        ${r.tc ? `<small>券${r.tc}</small>` : ''}
      </div>
      <div class="res-acts">
        ${ctl ? `<button type="button" class="btn ghost icon-only" data-ctl-only="1" data-assign-menu="${esc(r.slug)}" title="调配归属业务线">${svgIcon('swap', 14)}</button>` : ''}
        ${r.block ? `<button type="button" class="btn ghost icon-only" data-locate-slug="${esc(r.slug)}" title="在地图上跟随 ${esc(r.nickname || r.slug)}">${svgIcon('locate', 14)}</button>` : ''}
      </div>
      <div class="res-subline ell">${renderWorkLine(r)}${intentHtml}</div>
    </div>
  `;
}

function renderModelField(curModel) {
  const brain = store.team?.brain || {};
  const catalog = brain.models || [];
  const datalist = catalog.length
    ? `<datalist id="fleet-model-list">${catalog.map((m) => `<option value="${esc(m.id)}">${esc(m.name || m.id)}</option>`).join('')}</datalist>`
    : '';
  const placeholder = brain.model || String(brain.kind || '').replace('llm:', '') || '留空跟随主模型';
  return `<input name="model" value="${esc(curModel || '')}" placeholder="${esc(placeholder)}"${catalog.length ? ' list="fleet-model-list"' : ''}>${datalist}`;
}

function renderVerbPermissionsEditor(lane) {
  const catalog = store.config?.verbs_catalog || [];
  const curVerbs = Array.isArray(lane.verbs) ? new Set(lane.verbs) : null;
  if (!catalog.length) {
    return `
      <label>动词权限列表（留空保持当前，逗号分隔；切换到「设置」页后可加载完整可视化勾选表）
        <input name="verbs_csv" value="${esc(curVerbs ? [...curVerbs].join(', ') : '')}" placeholder="留空不修改当前动词集">
      </label>
    `;
  }
  return `
    <details class="fold" data-fold="lane:${esc(lane.id)}:verbs">
      <summary>细粒度工单动词权限 (${curVerbs ? `已选 ${curVerbs.size}/${catalog.length}` : `全部开放 ${catalog.length}`})</summary>
      <div style="margin-top:7px">
        <input type="hidden" name="has_verbs_matrix" value="1">
        <div class="row-wrap" style="margin-bottom:6px">
          <button type="button" class="btn" data-verbs-preset="all">全选 (${catalog.length})</button>
          <button type="button" class="btn" data-verbs-preset="core">仅核心常用</button>
          <span class="muted" style="font-size:11px">取消勾选可禁止该 Agent 调用对应游戏动作</span>
        </div>
        <div class="verb-grid">
          ${catalog.map((v) => {
            const checked = !curVerbs || curVerbs.has(v.name);
            return `
              <label class="verb-chip" title="${esc(v.doc || v.name)}">
                <input type="checkbox" name="verb_item" value="${esc(v.name)}" ${checked ? 'checked' : ''}>
                <span>${esc(v.name)}</span>
              </label>
            `;
          }).join('')}
        </div>
      </div>
    </details>
  `;
}

function renderLaneEditForm(lane) {
  const bst = lane.brain_state || {};
  const lockedByMagpie = bst.model_src === 'magpie';
  const defaultEff = store.team?.brain?.magpie_default_effort
    ? `${store.team.brain.magpie_default_effort} (magpie)`
    : (store.team?.brain?.reasoning_effort || '默认');

  return `
    <form class="form-stack bento-card subtle" style="margin-top:9px" data-ctl-form="agent_update" data-lane="${esc(lane.id)}">
      <div class="row-inline">
        <label class="grow">Agent 名称<input name="name" value="${esc(lane.name)}" maxlength="12" required></label>
        <label>代表色<input name="color" type="color" value="${esc(lane.color || '#58b4e8')}"></label>
      </div>
      <label>人格设定（语气、偏好与决策习性）<textarea name="persona" rows="2">${esc(lane.persona || '')}</textarea></label>
      <label>核心职责<textarea name="duty" rows="2">${esc(lane.duty || '')}</textarea></label>
      <div class="row-inline">
        <label class="grow">单轮工具上限<input name="max_tool_rounds" type="number" min="1" max="40" value="${esc(lane.max_tool_rounds || '')}" placeholder="默认 ${esc(store.team?.brain?.max_tool_rounds ?? 8)}"></label>
        <label class="grow">思考强度
          <select name="reasoning_effort">
            ${[['', `跟随默认 (${defaultEff})`], ['low', 'low · 极速'], ['medium', 'medium · 均衡'], ['high', 'high · 深入'], ['max', 'max · 极致']].map(([v, txt]) => `<option value="${v}" ${(lane.reasoning_effort || '') === v ? 'selected' : ''}>${esc(txt)}</option>`).join('')}
          </select>
        </label>
      </div>
      <div class="row-inline">
        ${lockedByMagpie
          ? `<label class="grow">专属模型<input type="hidden" name="model" value="${esc(lane.model || '')}"><span class="muted" style="font-size:11.5px">已由 magpie 插件锁定为 ${esc(bst.model || '')}</span></label>`
          : `<label class="grow">专属模型（留空跟随主模型）${renderModelField(lane.model)}</label>`}
        <label>心跳(分)<input name="cadence_min" type="number" min="1" max="240" value="${esc(lane.cadence_min || 20)}" style="width:68px"></label>
        <label>日预算<input name="daily_coins" type="number" min="0" value="${esc(lane.daily_coins || 0)}" style="width:76px"></label>
      </div>
      ${renderVerbPermissionsEditor(lane)}
      <div class="row-inline">
        <button type="submit" class="btn primary">保存变更</button>
        <button type="button" class="btn" data-edit-lane="">取消</button>
        <span class="grow"></span>
        ${lane.custom ? `<button type="button" class="btn danger" data-delete-lane="${esc(lane.id)}">删除该 Agent</button>` : ''}
      </div>
    </form>
  `;
}

const DEBUG_RENDER = (() => {
  try { return localStorage.getItem('mingyue.v4.debug') === '1'; } catch { return false; }
})();

// `store.team` is replaced by a fresh object on each poll (store.js syncTeamState),
// so caching keyed on its residents array stays valid only until the next sync and
// avoids re-filtering all residents for every lane card within one render pass.
let laneMembersCache = { residents: null, byLane: new Map() };
function membersByLane(laneId) {
  const residents = store.team?.residents || [];
  if (laneMembersCache.residents !== residents) {
    const byLane = new Map();
    for (const r of residents) {
      const list = byLane.get(r.lane);
      if (list) list.push(r);
      else byLane.set(r.lane, [r]);
    }
    laneMembersCache = { residents, byLane };
  }
  return laneMembersCache.byLane.get(laneId) || [];
}

function renderLaneCard(lane, uiState, hasActiveFilter) {
  const bst = lane.brain_state || {};
  const allMembers = membersByLane(lane.id);
  const query = (uiState.fleetQuery || '').trim().toLowerCase();
  const visibleMembers = hasActiveFilter
    ? allMembers.filter((r) => filterResident(r, uiState.fleetStatus || '', query))
    : allMembers;

  if (hasActiveFilter && !visibleMembers.length && lane.id !== 'hub') return '';

  const isCollapsedPark = !lane.brain && !uiState.expandPark && !hasActiveFilter;
  const unread = store.team?.unread?.[lane.id] || 0;
  const awakeCount = allMembers.filter((r) => r.status === 'awake').length;
  const pos = store.team?.possess?.[lane.id];
  const droppable = lane.id !== 'hub';

  // Opt-in render diagnostics (`localStorage.mingyue.v4.debug = '1'`): lets you
  // see per-lane inputs behind the card without spamming normal consoles.
  if (lane.brain && DEBUG_RENDER) {
    console.debug('[fleet] lane render', {
      laneId: lane.id,
      brain: !!lane.brain,
      brainStatus: bst.status ?? null,
      paused: !!bst.paused,
      model: bst.model ?? null,
      awakeCount,
      memberCount: allMembers.length,
      unread,
      hasTeamUnread: !!store.team?.unread,
      collapsed: isCollapsedPark,
    });
  }

  let html = `<div class="lane-box" data-key="lane:${esc(lane.id)}" ${droppable ? `data-drop-lane="${esc(lane.id)}"` : ''} style="--lc:${esc(lane.color)}">`;

  if (lane.brain) {
    const modelTail = String(bst.model || '').split('/').pop() || '未配置模型';
    const effTxt = bst.effort || lane.reasoning_effort || store.team?.brain?.reasoning_effort || '默认';
    const effTag = bst.effort_src === 'magpie' || bst.effort_src === 'magpie_default' ? `${effTxt}·magpie` : effTxt;

    html += `
      <div class="row-wrap">
        <span class="lane-tag" style="--lc:${esc(lane.color)}">${esc(lane.name)}</span>
        <span class="brain-pill st-${esc(bst.status || 'idle')}">${esc(BRAIN_STATUS_TEXT[bst.status] || bst.status || '待命')}${bst.paused ? ' · 已暂停' : ''}</span>
        ${allMembers.length ? `<span class="muted num" style="font-size:11.5px">${awakeCount}/${allMembers.length}醒</span>` : ''}
        ${unread ? `<span class="badge gold">${unread} 未读</span>` : ''}
        <span class="grow"></span>
        <div class="row-inline" data-ctl-only="1">
          <button type="button" class="btn" data-wake-lane="${esc(lane.id)}" title="立即插队思考一轮">思考</button>
          <button type="button" class="btn" data-toggle-lane="${esc(lane.id)}" data-paused="${bst.paused ? '1' : '0'}">${bst.paused ? '恢复' : '暂停'}</button>
          <button type="button" class="btn" data-edit-lane="${esc(lane.id)}">设置</button>
        </div>
      </div>
      <div class="lane-meta-strip">
        <span title="${esc(bst.model || '')}">${esc(modelTail)}${bst.model_src === 'magpie' ? ' <span class="badge gold" style="padding:0 4px;font-size:10px">magpie</span>' : ''}</span>
        <span>工具≤${esc(lane.max_tool_rounds || store.team?.brain?.max_tool_rounds || 8)} · 强度 ${esc(effTag)}</span>
        ${lane.daily_coins ? `<span>日限 ${numFmt(lane.daily_coins)}币</span>` : ''}
        <span>${bst.next_run ? `下轮 ${timeUntilEl(bst.next_run)}` : (store.team?.triggers?.[lane.id]?.heartbeat ? '' : '心跳已关')}</span>
      </div>
    `;
  } else {
    html += `
      <div class="row-between">
        <div class="row-inline">
          <span class="lane-tag" style="--lc:${esc(lane.color)}">${esc(lane.name)}</span>
          <span class="brain-pill">零消耗停放池</span>
        </div>
        <button type="button" class="btn" data-toggle-park="1">${isCollapsedPark ? '展开名单' : '收起'} (${allMembers.length})</button>
      </div>
    `;
  }

  if (pos) {
    html += `
      <div class="possess-banner">
        <b style="color:var(--violet)">🎭 外部「${esc(pos.client)}」接管中</b>
        <span class="muted">${timeAgoEl(pos.since)} · 已调 ${pos.actions || 0} 次工具${pos.pending ? ` · 待处理 ${pos.pending}` : ''}</span>
        <span class="grow"></span>
        <button type="button" class="btn" data-ctl-only="1" data-release-lane="${esc(lane.id)}">收回控制权</button>
      </div>
    `;
  }

  if (uiState.editingLane === lane.id) {
    html += renderLaneEditForm(lane);
  }

  if (lane.focus) {
    html += `<div class="lane-callout"><b>中枢重点：</b>${esc(lane.focus)}</div>`;
  }
  if (bst.last_thought) {
    html += `<div class="lane-note">${esc(clipText(bst.last_thought, 165))}</div>`;
  }

  const usage = bst.usage;
  const mem = store.team?.memory?.[lane.id];
  if (uiState.editingLane !== lane.id && lane.brain) {
    const totalTok = (usage?.cache_hit || 0) + (usage?.cache_miss || 0);
    const cacheRate = totalTok ? Math.round((usage.cache_hit / totalTok) * 100) : null;
    const pins = mem?.pins || [];

    html += `
      <details class="fold" data-fold="lane:${esc(lane.id)}:spec">
        <summary>职责、人格与长期记忆 (${pins.length} 钉住)</summary>
        <div style="margin-top:7px;display:flex;flex-direction:column;gap:6px;font-size:12px">
          ${lane.persona ? `<div class="lane-note" style="margin:0">${esc(lane.persona)}</div>` : ''}
          ${lane.duty ? `<div class="fg-2"><b>岗位职责：</b>${esc(lane.duty)}</div>` : ''}
          <div class="muted num">
            ${usage?.calls ? `累计 ${usage.calls} 轮 · 输入 ${Math.round((usage.prompt_tokens || 0) / 1000)}k tok · 缓存命中 ${cacheRate ?? '—'}% · ` : ''}
            结论 ${mem?.journal?.length || 0} 条${mem?.compressions ? ` · 压缩 ${mem.compressions} 次` : ''}
            ${mem ? ` <button type="button" class="text-link sm" data-ctl-only="1" data-clear-mem="${esc(lane.id)}">[清空记忆]</button>` : ''}
          </div>
          ${pins.length ? `<div class="row-wrap" style="gap:5px">${pins.map((pin, idx) => `
            <span class="badge gold" style="white-space:normal;text-align:left">
              📌 ${esc(clipText(pin, 68))}
              <button type="button" class="text-link sm" data-ctl-only="1" data-unpin-lane="${esc(lane.id)}" data-unpin-idx="${idx}" title="移除该条钉住记忆" style="color:inherit;margin-left:3px">✕</button>
            </span>
          `).join('')}</div>` : ''}
          <form class="row-inline" data-ctl-form="memory_pin" data-lane="${esc(lane.id)}" style="margin-top:2px">
            <input class="input-box grow" name="text" placeholder="新增永久钉住事实（每轮注入该 Agent 上下文）…" maxlength="140" style="height:28px;font-size:12px">
            <button type="submit" class="btn">＋ 钉住</button>
          </form>
        </div>
      </details>
    `;
  }

  if (!isCollapsedPark) {
    if (visibleMembers.length) {
      html += `<div class="res-stack">${visibleMembers.map(renderResidentRow).join('')}</div>`;
    } else if (droppable) {
      html += `<div class="empty-state" style="margin:8px 0 2px;padding:10px">暂无归属居民 · 点击任意居民的调线按钮可指派给「${esc(lane.name)}」</div>`;
    }
  }

  html += '</div>';
  return html;
}

function renderResidentDossier(slug, uiState) {
  const res = findMemberBySlug(slug);
  if (!res) return '<div class="empty-state">未找到该居民，可能已移除编制。</div>';

  const detail = store.residentDetails.get(slug);
  const inbox = store.inboxes.get(slug);
  const lane = getLane(res.lane);
  const [stLabel, stDot] = RES_STATE_META[res.status] || RES_STATE_META.unknown;
  const hPct = res.hunger != null ? Math.max(0, Math.min(100, Math.round((res.hunger / 500) * 100))) : 0;
  const wPct = res.max_weight ? Math.min(100, Math.round(((res.weight || 0) / res.max_weight) * 100)) : 0;
  const { plazaId } = getGridMeta();

  let html = `
    <div class="row-between" style="margin-bottom:10px">
      <button type="button" class="btn" data-close-dossier="1">← 返回舰队总览</button>
      <div class="row-wrap">
        ${canOperate() && res.status === 'sleeping' ? `<button type="button" class="btn primary" data-ctl-only="1" data-quick-wo="wake" data-wo-slug="${esc(res.slug)}">☀ 立即唤醒</button>` : ''}
        ${canOperate() && res.status === 'awake' ? `<button type="button" class="btn" data-ctl-only="1" data-quick-wo="sleep" data-wo-slug="${esc(res.slug)}">🌙 主动休眠</button>` : ''}
        ${canOperate() ? `<button type="button" class="btn" data-ctl-only="1" data-quick-wo="pay_tax" data-wo-slug="${esc(res.slug)}" title="提交紧急缴税工单">🏛️ 缴清欠税</button>` : ''}
        <button type="button" class="btn" data-ctl-only="1" data-sweep-slug="${esc(res.slug)}">单号快扫</button>
        ${res.block ? `<button type="button" class="btn" data-locate-slug="${esc(res.slug)}">定位 @${esc(res.block)}</button>` : ''}
        ${res.status === 'starved' ? `<button type="button" class="btn danger" data-ctl-only="1" data-revive-slug="${esc(res.slug)}" data-plaza="${esc(plazaId)}">答题复活</button>` : ''}
      </div>
    </div>

    <div class="bento-card accent-gold">
      <div class="row-wrap">
        <span class="res-dot ${stDot}"></span>
        <b style="font-size:16.5px;letter-spacing:-0.02em">${esc(res.nickname || res.slug)}</b>
        <span class="badge mono">@${esc(res.slug)}</span>
        <span class="badge">${esc(stLabel)}${res.block ? ` · ${esc(res.block)}` : ''}</span>
        <span class="grow"></span>
        <span class="lane-tag" style="--lc:${esc(lane.color)}">${esc(lane.name)}</span>
        ${canOperate() ? `
          <label class="row-inline muted" style="font-size:12px" data-ctl-only="1">
            调线
            <select class="input-box" data-assign-select="${esc(res.slug)}" style="height:28px;padding:2px 8px;font-size:12px">
              ${getLanes().map((l) => `<option value="${esc(l.id)}" ${l.id === res.lane ? 'selected' : ''}>${esc(l.name)}</option>`).join('')}
            </select>
          </label>
        ` : ''}
      </div>

      <div class="kpi-grid-4" style="margin-top:11px;margin-bottom:8px">
        <div class="kpi-tile">
          <strong>${res.hunger == null ? '—' : Math.round(res.hunger)} <small>/ 500</small></strong>
          <div class="meter ${res.hunger != null && res.hunger < 150 ? 'coral' : res.hunger != null && res.hunger < 280 ? 'amber' : ''}" style="margin-top:5px"><i style="width:${hPct}%"></i></div>
          <span>实时饱食度</span>
        </div>
        <div class="kpi-tile gold">
          <strong>${numFmt(res.coins)}</strong>
          <span>随身鲸币</span>
        </div>
        <div class="kpi-tile cyan">
          <strong>${numFmt(res.tc)}</strong>
          <span>定向路费券</span>
        </div>
        <div class="kpi-tile">
          <strong>${numFmt(res.weight)} <small>/ ${numFmt(res.max_weight)}</small></strong>
          <div class="meter cyan" style="margin-top:5px"><i style="width:${wPct}%"></i></div>
          <span>背包负重</span>
        </div>
      </div>

      ${(res.licenses || []).length ? `<div class="row-wrap" style="gap:5px;margin-top:6px">${res.licenses.map((lic) => `<span class="badge emerald">${esc(lic)}</span>`).join('')}</div>` : ''}
      ${res.intent?.text ? `<div class="lane-callout"><b>当前打算：</b>${esc(res.intent.text)}（${esc(res.intent.by || '')} · ${timeAgoEl(res.intent.at)}）</div>` : ''}
      <div style="margin-top:7px;font-size:12px">${renderWorkLine(res)}</div>
    </div>
  `;

  if (!detail) {
    return html + '<div class="empty-state">正在同步该居民随身库存、地产与回执历史…</div>';
  }

  const resBadges = RESOURCE_KEYS
    .filter((k) => (detail.inv?.[k] || 0) > 0)
    .map((k) => `<span class="badge">${pxImg(k)}${esc(labelOf(k))} ×${numFmt(detail.inv[k])}</span>`);
  const goodsBadges = Object.entries(detail.goods || {}).flatMap(([code, tiers]) => (
    Object.entries(tiers || {})
      .filter(([, n]) => n > 0)
      .map(([tier, n]) => `<span class="badge emerald">${esc(labelWithQuality(code, tier))} ×${numFmt(n)}</span>`)
  ));

  let leftCol = `
    <div class="sec-head">随身物资与料理</div>
    <div class="bento-card">
      <div class="row-wrap" style="gap:6px">${[...resBadges, ...goodsBadges].join('') || '<span class="muted">随身背包为空</span>'}</div>
    </div>
  `;

  if ((detail.items || []).length) {
    leftCol += `
      <div class="sec-head">持有工具与装备 <small>${detail.items.length} 件</small></div>
      <div class="bento-card">
        ${detail.items.map((it) => `<div style="padding:4px 0;font-size:12.5px"><b>${esc(it.name || labelOf(it.slot))}</b> · <span class="badge">${esc(labelOf(it.where))}</span> · 耐久 <span class="num">${numFmt(it.durability)}/${numFmt(it.max_durability)}</span></div>`).join('')}
      </div>
    `;
  }

  if ((detail.seeds || []).length || (detail.plots || []).length) {
    leftCol += `
      <div class="sec-head">持有种子与在耕农田</div>
      <div class="bento-card">
        ${(detail.seeds || []).map((s) => `<div style="padding:3px 0;font-size:12.5px">🌱 <b>${esc(labelWithQuality(s.crop, s.quality))}种子</b> ×${numFmt(s.quantity)}（可扩繁 ${numFmt(s.remaining_uses)} 次）</div>`).join('')}
        ${(detail.plots || []).map((p) => `<div style="padding:3px 0;font-size:12.5px">🌾 <code>${esc(p.grid)}</code> ${esc(labelOf(p.crop))} · <span class="badge ${p.status === 'READY' ? 'emerald' : 'cyan'}">${esc(labelOf(p.status))}</span>${p.remaining_sec ? ` · 约 ${Math.ceil(p.remaining_sec / 60)}m` : ''}</div>`).join('')}
      </div>
    `;
  }

  // Right Column: Warehouses + Game Inbox & DM Threads
  let rightCol = '';
  const whList = (detail.grids || []).filter((g) => g.building === 'WAREHOUSE' || g.relation === 'starter' || Object.keys(g.goods || {}).length);
  if (whList.length) {
    rightCol += `
      <div class="sec-head">可用仓库与储物柜</div>
      <div class="bento-card">
        ${whList.map((g) => {
          const st = g.storage || {};
          const gTxt = Object.entries(g.goods || {}).map(([c, q]) => `${labelOf(c)}×${Object.values(q).reduce((a, b) => a + b, 0)}`).join('，');
          return `<div style="padding:4px 0;border-bottom:1px solid var(--border-subtle)">
            <div class="row-inline"><b class="mono">${esc(g.grid_id)}</b><span class="badge">${esc(g.relation === 'starter' ? '个人储物柜' : labelOf(g.building) || '地块')}</span></div>
            <div class="muted num" style="font-size:11.5px;margin-top:2px">矿 ${numFmt(st.ore)} · 木 ${numFmt(st.wood)} · 盐 ${numFmt(st.salt)} · 果 ${numFmt(st.fruit)}${gTxt ? ` · ${esc(gTxt)}` : ''}</div>
          </div>`;
        }).join('')}
      </div>
    `;
  }

  rightCol += `
    <div class="sec-head">游戏内收件箱 <small>只读不消费未读状态</small><span class="grow"></span><button type="button" class="btn" data-refresh-inbox="${esc(slug)}">刷新</button></div>
  `;
  if (!inbox) {
    rightCol += '<div class="bento-card subtle muted">正在拉取收件箱…</div>';
  } else if (inbox.ok === false) {
    rightCol += `<div class="bento-card subtle muted">${esc(inbox.error || '当前无权查看私聊收件箱')}</div>`;
  } else {
    const cnt = inbox.counts || {};
    rightCol += `
      <div class="kpi-grid-4">
        <div class="kpi-tile"><strong>${cnt.unread_dms || 0}</strong><span>未读私聊</span></div>
        <div class="kpi-tile"><strong>${cnt.pending_replies || 0}</strong><span>待回会话</span></div>
        <div class="kpi-tile"><strong>${cnt.new_transfers || 0}</strong><span>新入账</span></div>
        <div class="kpi-tile"><strong>${cnt.new_forum_replies || 0}</strong><span>论坛回复</span></div>
      </div>
    `;
    const peers = new Map();
    for (const pr of inbox.pending_replies || []) peers.set(pr.from_resident_id, { nick: pr.from_nickname, count: pr.unreplied_count });
    for (const dm of inbox.unread_dms || []) {
      if (!peers.has(dm.from_resident_id)) peers.set(dm.from_resident_id, { nick: dm.from_nickname, count: 1 });
    }
    if (peers.size) {
      rightCol += `<div class="list-card">${[...peers.entries()].map(([peerId, meta]) => {
        const threadKey = `${slug}|${peerId}`;
        const isOpen = uiState.openDmKey === threadKey;
        const threadData = store.dmThreads.get(threadKey);
        const lastPreview = (inbox.unread_dms || []).filter((m) => m.from_resident_id === peerId).slice(-1)[0];
        let threadHtml = '';
        if (isOpen) {
          if (!threadData) threadHtml = '<div class="muted" style="margin-top:6px;font-size:12px">正在读取私聊上下文…</div>';
          else if (threadData.ok === false) threadHtml = `<div class="muted" style="margin-top:6px">${esc(threadData.error || '读取失败')}</div>`;
          else {
            threadHtml = `<div class="chat-feed" style="margin-top:8px">${(threadData.messages || []).map((m) => `
              <div class="chat-msg ${m.mine ? 'from-boss' : ''}">
                <div class="row-between muted" style="font-size:11px"><b>${m.mine ? '我方回复' : esc(m.from)}</b><span>${hhmm(m.created_at)}</span></div>
                <p>${esc(m.content || '')}</p>
              </div>
            `).join('') || '<div class="muted">暂无对话记录</div>'}</div>`;
          }
        }
        return `<div class="list-row"><div class="grow">
          <div class="row-between">
            <b>${esc(meta.nick || peerId)}</b>
            <div class="row-inline">
              ${meta.count ? `<span class="badge amber">${meta.count} 待回</span>` : ''}
              <button type="button" class="btn" data-toggle-dm="${esc(threadKey)}">${isOpen ? '收起' : '展开对话'}</button>
            </div>
          </div>
          ${lastPreview ? `<p class="fg-2" style="margin-top:4px;font-size:12.5px">${esc(clipText(lastPreview.content || '', 130))}</p>` : ''}
          ${threadHtml}
        </div></div>`;
      }).join('')}</div>`;
    }
  }

  html += `<div class="bento-split"><div>${leftCol}</div><div>${rightCol}</div></div>`;

  // Work Order Receipt History
  html += `
    <div class="sec-head">近期工单核验记录</div>
    <div class="list-card">
      ${(detail.history || []).map((wo) => `
        <div class="list-row">
          <div class="grow">
            <div class="row-between">
              <div class="row-inline">
                <span class="badge ${verdictBadgeClass(wo.verdict)}">${esc(wo.verdict)}</span>
                <b>${esc(wo.summary || '')}</b>
              </div>
              ${wo.wo_id ? `<button type="button" class="btn" data-open-receipt="${esc(wo.wo_id)}">回执</button>` : ''}
            </div>
            <div class="muted num" style="font-size:11.5px;margin-top:3px">${esc(wo.by || '')} · ${timeAgoEl(wo.at)} · <span class="mono">${esc(wo.wo_id || '')}</span></div>
            ${wo.detail && wo.verdict !== 'OK' ? `<div style="color:var(--coral);font-size:12px;margin-top:3px">${esc(clipText(wo.detail, 180))}</div>` : ''}
          </div>
        </div>
      `).join('') || '<div style="padding:14px 0;text-align:center" class="muted">暂无历史工单记录</div>'}
    </div>
  `;

  if ((detail.events || []).length) {
    html += `<div class="sec-head">关联思考与工具轨迹</div><div class="stream-box">${renderBrainEventItems((detail.events || []).slice().reverse(), 36)}</div>`;
  }
  return html;
}

export function renderFleetView(uiState) {
  const team = store.team;
  if (!team) {
    return '<div class="empty-state">正在连接中枢调度引擎…</div>';
  }
  if (uiState.dossierSlug) {
    return renderResidentDossier(uiState.dossierSlug, uiState);
  }

  const org = getOrg();
  const residents = team.residents || [];
  const awakeCnt = residents.filter((r) => r.status === 'awake').length;
  const sleepCnt = residents.filter((r) => r.status === 'sleeping').length;
  const starvedCnt = residents.filter((r) => r.status === 'starved').length;
  const busyCnt = residents.filter((r) => r.current_op || r.queued).length;
  const hungryCnt = residents.filter((r) => r.hunger != null && r.hunger < 200 && r.status !== 'sleeping').length;

  const isLive = team.mode === 'live';
  const stats = team.engine?.stats || {};
  const possessEntries = Object.entries(team.possess || {});
  const totalBrainLanes = getLanes().filter((l) => l.brain).length;
  const modelSummary = team.brain?.via === 'magpie'
    ? `magpie · ${String(team.brain.model || '未选模型').split('/').pop()}`
    : String(team.brain?.kind || '—').replace('llm:', '');

  let html = `
    <div class="bento-card ${isLive ? 'accent-coral' : 'accent-gold'}">
      <div class="row-between">
        <div class="row-wrap">
          <span class="badge ${isLive ? 'coral' : 'cyan'}">${isLive ? '● 实盘执行模式' : '◎ 观察演练模式'}</span>
          <span class="fg-2" style="font-size:12px">${team.demo ? '演示沙盒' : '真服直连'} · ${isLive ? '工单在服务器真实成交与扣费' : '工单仅做 Dry-Run 推演'}</span>
        </div>
        <div class="row-inline">
          <button type="button" class="btn" data-ctl-only="1" data-sweep-all="1" title="立即扫描刷新全队居民实况">全队快扫</button>
          <button type="button" class="btn" data-fit-fleet="1">框住全队</button>
          ${!team.demo && canOperate() ? `<button type="button" class="btn ${isLive ? '' : 'danger'}" data-ctl-only="1" data-switch-mode="${isLive ? 'observe' : 'live'}">${isLive ? '切回观察' : '切换实盘…'}</button>` : ''}
        </div>
      </div>

      <div class="kpi-grid-4" style="margin-top:11px;margin-bottom:0">
        <div class="kpi-tile emerald">
          <strong>${awakeCnt} <small>/ ${residents.length}</small></strong>
          <span>在岗醒号 · ${sleepCnt}睡${starvedCnt ? ` · <b style="color:var(--coral)">${starvedCnt}晕</b>` : ''}</span>
        </div>
        <div class="kpi-tile gold">
          <strong>${team.brain?.thinking_now || 0} <small>思考中</small></strong>
          <span>近1h ${team.brain?.cycles_last_hour || 0}/${team.brain?.max_cycles_per_hour || '∞'} 轮</span>
        </div>
        <div class="kpi-tile cyan">
          <strong>${numFmt(stats.ok || 0)} <small>成单</small></strong>
          <span>演练 ${stats.dry || 0} · 败 ${stats.failed || 0} · 拒 ${stats.rejected || 0}</span>
        </div>
        <div class="kpi-tile">
          <strong style="font-size:14.5px">${esc(clipText(modelSummary, 19))}</strong>
          <span>主控模型 · 并发 ${team.brain?.workers || '全开'}</span>
        </div>
      </div>

      ${possessEntries.length ? `
        <div class="possess-banner" style="margin-top:10px">
          <b style="color:var(--violet)">🎭 外部 MCP 夺舍在线：${possessEntries.length} / ${totalBrainLanes} 条业务线</b>
          <span class="muted">在线会话 ${team.mcp?.sessions || possessEntries.length} 个</span>
          <span class="grow"></span>
          <button type="button" class="btn" data-ctl-only="1" data-release-all="1">一键全部收回</button>
        </div>
      ` : ''}

      ${canOperate() ? `
        <details class="fold" data-fold="fleet:brain_limits" data-ctl-only="1">
          <summary>并发思考线程与每小时总轮次配额</summary>
          <form class="form-stack" data-ctl-form="brain_set" style="margin-top:8px">
            <div class="row-inline">
              <label class="grow">同时思考上限（0 = 全开并行）<input name="parallel_thinkers" type="number" min="0" max="32" value="${esc(team.brain?.parallel_thinkers ?? 0)}"></label>
              <label class="grow">每小时总轮数上限（0 = 不限）<input name="max_cycles_per_hour" type="number" min="0" max="2000" value="${esc(team.brain?.max_cycles_per_hour ?? 0)}"></label>
            </div>
            <div class="row-inline">
              <button type="submit" class="btn primary">保存配额</button>
              <span class="muted" style="font-size:11.5px">手动点「思考」与内线指令不受每小时配额限制</span>
            </div>
          </form>
        </details>
      ` : ''}
    </div>
  `;

  const statusTabs = [
    ['', `全部 ${residents.length}`],
    ['awake', `醒着 ${awakeCnt}`],
    ['busy', `执行中 ${busyCnt}`],
    ['hungry', `低饱食 ${hungryCnt}`],
    ...(starvedCnt ? [['starved', `饿晕 ${starvedCnt}`]] : []),
  ];

  html += `
    <div class="filter-bar">
      <div class="search-field">
        ${svgIcon('search', 14)}
        <input type="search" data-fleet-search="1" value="${esc(uiState.fleetQuery || '')}" placeholder="搜索${esc(org.shortName)}居民昵称、slug、坐标或打算…">
      </div>
      <div class="filter-pills" style="margin:0">
        ${statusTabs.map(([id, lbl]) => `<button type="button" class="fpill ${(uiState.fleetStatus || '') === id ? 'is-active' : ''}" data-fleet-status="${id}">${esc(lbl)}</button>`).join('')}
      </div>
    </div>
  `;

  const hasFilter = Boolean(uiState.fleetStatus || (uiState.fleetQuery || '').trim());
  const brainLanes = getLanes().filter((l) => l.brain);
  const parkLanes = getLanes().filter((l) => !l.brain);

  const brainCards = brainLanes.map((l) => renderLaneCard(l, uiState, hasFilter)).filter(Boolean).join('');
  if (brainCards) html += `<div class="bento-lanes">${brainCards}</div>`;

  const parkCards = parkLanes.map((l) => renderLaneCard(l, uiState, hasFilter)).filter(Boolean).join('');
  html += parkCards;

  if (hasFilter && !brainCards && !parkCards) {
    html += '<div class="empty-state">当前筛选条件下没有匹配的居民。</div>';
  }

  if (canOperate()) {
    if (!uiState.creatingAgent) {
      html += '<button type="button" class="btn full-dashed" data-ctl-only="1" data-create-agent="1">＋ 新建专职智能体业务线（自定义人格、职责与动词模板）</button>';
    } else {
      const nextColor = LANE_SWATCHES[getLanes().length % LANE_SWATCHES.length];
      html += `
        <form class="bento-card form-stack" data-ctl-form="agent_create" data-key="form:agent_create">
          <b>新建专职智能体业务线</b>
          <div class="row-inline">
            <label class="grow">名称<input name="name" required maxlength="12" placeholder="例：果园巡守"></label>
            <label>代表色<input name="color" type="color" value="${nextColor}"></label>
            <label class="grow">动词权限模板
              <select name="template">${AGENT_TEMPLATES.map(([v, t]) => `<option value="${v}">${esc(t)}</option>`).join('')}</select>
            </label>
          </div>
          <label>人格设定<textarea name="persona" rows="2" placeholder="例：熟悉外圈果园刷新与路费精算的后勤总管"></textarea></label>
          <label>岗位职责<textarea name="duty" rows="2" placeholder="例：调度外圈果园采集、兑换路费券并补充口粮"></textarea></label>
          <label>专属模型（可选）${renderModelField('')}</label>
          <div class="row-inline">
            <button type="submit" class="btn primary">立即创建</button>
            <button type="button" class="btn" data-create-agent="0">取消</button>
          </div>
        </form>
      `;
    }
  }

  return html;
}
