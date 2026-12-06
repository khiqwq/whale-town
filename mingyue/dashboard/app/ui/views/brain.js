// View 3: Real-Time Cognition, Tool Calls & Work-Order Receipt Stream (with preserved collapsible folds).
import { esc, clipText, hhmmss } from '../../catalog.js';
import { store, getLanes, getLane } from '../../store.js';
import { svgIcon } from '../dom.js';

const STREAM_KIND_META = {
  thought: ['思考', 'k-think'],
  reasoning: ['推理', 'k-think'],
  conclusion: ['结论', 'k-conc'],
  tool_call: ['调工具', 'k-think'],
  tool_result: ['工具返回', ''],
  'wo.proposed': ['提单', 'k-wo'],
  'wo.rejected': ['拒单', 'k-bad'],
  'wo.start': ['开工', 'k-wo'],
  'wo.step.start': ['单步', ''],
  'wo.step.done': ['步完', ''],
  'wo.done': ['回执', 'k-wo'],
  routine: ['例行', 'k-rt'],
  sweep: ['快扫', 'k-rt'],
  alert: ['告警', 'k-bad'],
  control: ['指令', ''],
  system: ['系统', ''],
  llm_error: ['模型异常', 'k-bad'],
  msg: ['内线', 'k-conc'],
  trigger: ['唤醒', ''],
  intent: ['打算', 'k-rt'],
  forum: ['论坛', 'k-rt'],
};

function verdictBadge(verdict = '') {
  if (verdict === 'OK') return 'emerald';
  if (verdict.startsWith('DRY_OK')) return 'cyan';
  if (verdict.startsWith('DRY')) return 'amber';
  return 'coral';
}

function formatEventBody(ev) {
  const data = ev.data || {};
  const seqKey = ev.seq ?? `${ev.ts}-${ev.kind}`;

  if (ev.kind === 'wo.done') {
    const cleaned = String(ev.text || '').replace(/^\S+\s*·\s*/, '');
    return `
      <span class="badge ${verdictBadge(data.verdict)}">${esc(data.verdict || '')}</span>
      <span>${esc(cleaned)}</span>
      ${data.wo_id ? `<button type="button" class="text-link sm" data-open-receipt="${esc(data.wo_id)}">[核验回执]</button>` : ''}
    `;
  }

  if (ev.kind === 'wo.rejected') {
    const errs = (data.errors || []).map((x) => `<li>${esc(x)}</li>`).join('');
    return `${esc(ev.text || '')}${errs ? `<ul style="margin:4px 0 0 18px;color:var(--coral)">${errs}</ul>` : ''}`;
  }

  if (ev.kind === 'tool_call') {
    const compactJson = JSON.stringify(data.args || {});
    if (compactJson.length > 170) {
      return `
        <code>${esc(data.name || '')}</code>
        <span class="mono muted">${esc(clipText(compactJson, 150))}</span>
        <details class="fold" data-fold="ev:${seqKey}:args">
          <summary>展开完整调用参数</summary>
          <pre class="code-block">${esc(JSON.stringify(data.args || {}, null, 2))}</pre>
        </details>
      `;
    }
    return `<code>${esc(data.name || '')}</code> <span class="mono muted">${esc(compactJson)}</span>`;
  }

  if (ev.kind === 'tool_result') {
    const raw = String(ev.text || '');
    if (raw.length > 210) {
      return `
        <span class="mono muted">${esc(clipText(raw, 190))}</span>
        <details class="fold" data-fold="ev:${seqKey}:res">
          <summary>展开返回载荷 (${raw.length} 字符)</summary>
          <pre class="code-block">${esc(raw)}</pre>
        </details>
      `;
    }
    return `<span class="mono muted">${esc(raw)}</span>`;
  }

  if (ev.kind === 'reasoning') {
    const txt = String(ev.text || '');
    return `
      <details class="fold" data-fold="ev:${seqKey}:reason">
        <summary>展开深度推理链 (${txt.length} 字)</summary>
        <div class="lane-note" style="white-space:pre-wrap;margin-top:6px">${esc(txt)}</div>
      </details>
    `;
  }

  if (ev.kind === 'thought' || ev.kind === 'conclusion' || ev.kind === 'msg') {
    return `<div style="white-space:pre-wrap;color:var(--fg-primary)">${esc(ev.text || '')}</div>`;
  }

  return esc(ev.text || '');
}

export function renderBrainEventItems(events, maxItems = 180) {
  if (!events.length) {
    return '<div class="empty-state">当前筛选条件下暂无思维或工单流记录。</div>';
  }
  return events.slice(0, maxItems).map((ev) => {
    const [kindLbl, cls] = STREAM_KIND_META[ev.kind] || [ev.kind, ''];
    const lane = ev.lane ? getLane(ev.lane) : null;
    const isExternal = String(ev.actor || '').startsWith('外部·');
    return `
      <div class="stream-item ${cls}" data-key="ev:${ev.seq ?? `${ev.ts}-${ev.kind}`}">
        <div class="row-wrap muted" style="font-size:11.5px">
          <span class="mono">${hhmmss(ev.ts)}</span>
          ${lane ? `<span class="lane-tag sm" style="--lc:${esc(lane.color)}">${esc(lane.name)}</span>` : ''}
          <span class="badge" style="padding:0 6px;font-size:10.5px">${esc(kindLbl)}</span>
          ${isExternal ? `<span class="badge violet">${esc(ev.actor)}</span>` : ''}
          ${ev.slug ? `<button type="button" class="text-link sm mono" data-open-slug="${esc(ev.slug)}">@${esc(ev.slug)}</button>` : ''}
        </div>
        <div class="stream-body">${formatEventBody(ev)}</div>
      </div>
    `;
  }).join('');
}

export function renderBrainView(uiState) {
  const brainLanes = getLanes().filter((l) => l.brain);
  const channels = [
    { id: '', name: '全部轨迹' },
    ...brainLanes,
    { id: '_wo', name: '工单与回执' },
    { id: '_mcp', name: '外部夺舍' },
    { id: '_msg', name: '内线与唤醒' },
    { id: '_alert', name: '异常告警' },
  ];

  const curFilter = uiState.brainChannel || '';
  let html = `
    <div class="filter-pills">
      ${channels.map((ch) => `
        <button type="button" class="fpill ${curFilter === ch.id ? 'is-active' : ''}" data-brain-ch="${esc(ch.id)}">
          ${ch.color ? `<span class="swatch" style="background:${esc(ch.color)}"></span>` : ''}
          ${esc(ch.name)}
        </button>
      `).join('')}
    </div>

    <div class="filter-bar">
      <div class="search-field">
        ${svgIcon('search', 14)}
        <input type="search" data-brain-search="1" value="${esc(uiState.brainQuery || '')}" placeholder="搜索工具名、居民 slug、错误码或推理关键词…">
      </div>
      <button type="button" class="btn ${uiState.showWoSteps ? 'primary' : ''}" data-toggle-steps="1">
        ${uiState.showWoSteps ? '隐藏单步细节' : '显示工单单步'}
      </button>
    </div>
  `;

  let stream = store.agentStream.slice().reverse();
  if (curFilter === '_wo') {
    stream = stream.filter((e) => e.kind.startsWith('wo.') && (uiState.showWoSteps || e.kind !== 'wo.step.start'));
  } else if (curFilter === '_mcp') {
    stream = stream.filter((e) => e.data?.mcp || e.data?.possess !== undefined || String(e.actor || '').startsWith('外部·'));
  } else if (curFilter === '_alert') {
    stream = stream.filter((e) => e.kind === 'alert' || e.kind === 'llm_error' || e.kind === 'wo.rejected');
  } else if (curFilter === '_msg') {
    stream = stream.filter((e) => e.kind === 'msg' || e.kind === 'trigger');
  } else if (curFilter) {
    stream = stream.filter((e) => e.lane === curFilter);
  }

  if (!uiState.showWoSteps) {
    stream = stream.filter((e) => e.kind !== 'wo.step.start');
  }

  const q = (uiState.brainQuery || '').trim().toLowerCase();
  if (q) {
    stream = stream.filter((e) => `${e.text || ''} ${e.slug || ''} ${e.actor || ''} ${e.data?.name || ''}`.toLowerCase().includes(q));
  }

  html += `<div class="stream-box">${renderBrainEventItems(stream, 180)}</div>`;
  return html;
}
