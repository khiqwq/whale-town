// Promise-based Async Modal Dialogs (replaces all native confirm/prompt), Touch Assign Menu, Receipt & Guide Modals, and Toasts.
import { esc, labelOf } from '../catalog.js';
import { store, getOrg, getLanes, getLane, fetchReceipt } from '../store.js';

let activeModalResolver = null;

const elRoot = () => document.getElementById('modal-root');
const elHeading = () => document.getElementById('modal-heading');
const elExtra = () => document.getElementById('modal-extra-acts');
const elContent = () => document.getElementById('modal-content');
const elFooter = () => document.getElementById('modal-footer');

export function showToast(message, durationMs = 4000) {
  const rack = document.getElementById('toast-rack');
  if (!rack || !message) return;
  const pill = document.createElement('div');
  pill.className = 'toast-pill';
  pill.textContent = String(message);
  rack.appendChild(pill);
  while (rack.children.length > 3) {
    rack.firstChild.remove();
  }
  window.setTimeout(() => pill.remove(), durationMs);
}

export function dismissModal(resolution = null) {
  const root = elRoot();
  if (!root || root.hidden) return;
  root.hidden = true;
  elContent().innerHTML = '';
  elExtra().innerHTML = '';
  elFooter().innerHTML = '';
  elFooter().hidden = true;
  if (activeModalResolver) {
    const resolve = activeModalResolver;
    activeModalResolver = null;
    resolve(resolution);
  }
}

export function isModalOpen() {
  const root = elRoot();
  return Boolean(root && !root.hidden);
}

export function bindModalSystem() {
  const root = elRoot();
  if (!root) return;
  root.addEventListener('click', (e) => {
    if (e.target === root || e.target.closest('[data-modal-dismiss]')) {
      dismissModal(null);
    }
  });
}

export function confirmDialog({ title = '操作确认', message = '', confirmLabel = '确认执行', cancelLabel = '取消', danger = false } = {}) {
  dismissModal(false);
  return new Promise((resolve) => {
    activeModalResolver = (val) => resolve(Boolean(val));
    elHeading().textContent = title;
    elExtra().innerHTML = '';
    elContent().innerHTML = `<p style="white-space:pre-line;color:var(--fg-secondary);line-height:1.68">${esc(message)}</p>`;
    const foot = elFooter();
    foot.hidden = false;
    foot.innerHTML = `
      <button type="button" class="btn" data-modal-cancel="1">${esc(cancelLabel)}</button>
      <button type="button" class="btn ${danger ? 'danger' : 'primary'}" data-modal-ok="1">${esc(confirmLabel)}</button>
    `;
    elRoot().hidden = false;

    const btnOk = foot.querySelector('[data-modal-ok]');
    const btnCancel = foot.querySelector('[data-modal-cancel]');
    btnCancel?.addEventListener('click', () => dismissModal(false));
    btnOk?.addEventListener('click', () => dismissModal(true));
    btnOk?.focus();
  });
}

export function promptDialog({
  title = '安全确认输入',
  message = '',
  placeholder = '',
  expectedValue = '',
  confirmLabel = '确认提交',
  cancelLabel = '取消',
} = {}) {
  dismissModal(null);
  return new Promise((resolve) => {
    activeModalResolver = resolve;
    elHeading().textContent = title;
    elExtra().innerHTML = '';
    const hintHtml = expectedValue
      ? `<div style="margin-top:10px;font-size:12px" class="muted">请准确输入口令：<code>${esc(expectedValue)}</code></div>`
      : '';
    elContent().innerHTML = `
      <p style="white-space:pre-line;color:var(--fg-secondary);line-height:1.65">${esc(message)}</p>
      ${hintHtml}
      <input id="modal-prompt-input" class="input-box" type="text" autocomplete="off" spellcheck="false" placeholder="${esc(placeholder || expectedValue)}" style="width:100%;margin-top:10px">
    `;
    const foot = elFooter();
    foot.hidden = false;
    foot.innerHTML = `
      <button type="button" class="btn" data-modal-cancel="1">${esc(cancelLabel)}</button>
      <button type="button" class="btn primary" data-modal-submit="1">${esc(confirmLabel)}</button>
    `;
    elRoot().hidden = false;

    const inputEl = document.getElementById('modal-prompt-input');
    const submit = () => dismissModal(inputEl ? inputEl.value.trim() : '');
    foot.querySelector('[data-modal-cancel]')?.addEventListener('click', () => dismissModal(null));
    foot.querySelector('[data-modal-submit]')?.addEventListener('click', submit);
    inputEl?.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') {
        e.preventDefault();
        submit();
      }
    });
    inputEl?.focus();
  });
}

export function chooseLaneDialog(resident) {
  dismissModal(null);
  return new Promise((resolve) => {
    activeModalResolver = resolve;
    const curLane = getLane(resident.lane);
    elHeading().textContent = `调配居民归属线 · ${resident.nickname || resident.slug}`;
    elExtra().innerHTML = `<span class="badge mono">${esc(resident.slug)}</span>`;
    const optionsHtml = getLanes().map((ln) => {
      const active = ln.id === resident.lane;
      return `
        <button type="button" class="bento-card subtle" data-pick-lane="${esc(ln.id)}" style="width:100%;text-align:left;margin-bottom:7px;display:flex;align-items:center;gap:10px;border-color:${active ? 'var(--gold-line)' : 'var(--border-subtle)'}">
          <span class="lane-tag" style="--lc:${esc(ln.color)}">${esc(ln.name)}</span>
          <span class="muted" style="font-size:11.5px">${ln.brain ? '智能体调度' : '零消耗休眠池'}</span>
          <span class="grow"></span>
          ${active ? '<span class="badge gold">当前所属</span>' : '<span class="badge">指派 →</span>'}
        </button>
      `;
    }).join('');
    elContent().innerHTML = `
      <div class="muted" style="font-size:12px;margin-bottom:10px">当前归属：<b>${esc(curLane.name)}</b>。选择目标业务线后立即生效：</div>
      <div>${optionsHtml}</div>
    `;
    elFooter().hidden = true;
    elRoot().hidden = false;

    elContent().querySelectorAll('[data-pick-lane]').forEach((btn) => {
      btn.addEventListener('click', () => dismissModal(btn.dataset.pickLane));
    });
  });
}

export async function openReceiptDialog(woId) {
  if (!woId) return;
  dismissModal(null);
  elHeading().textContent = `工单执行回执 · ${woId}`;
  elExtra().innerHTML = `<a class="btn" href="/team/receipt/${encodeURIComponent(woId)}" target="_blank" rel="noopener">原始 JSON ↗</a>`;
  elContent().innerHTML = '<div class="empty-state">正在拉取工单回执明细…</div>';
  elFooter().hidden = true;
  elRoot().hidden = false;

  try {
    const rec = await fetchReceipt(woId);
    if (elRoot().hidden) return;
    if (!rec || rec.error) {
      elContent().innerHTML = `<div class="empty-state">${esc(rec?.error || '未找到对应回执记录')}</div>`;
      return;
    }
    const verdict = rec.verdict || rec.status || 'UNKNOWN';
    const badgeCls = verdict === 'OK' ? 'emerald' : verdict.startsWith('DRY') ? 'cyan' : 'coral';
    const steps = rec.steps || rec.results || [];
    let bodyHtml = `
      <div class="bento-card subtle">
        <div class="row-wrap">
          <span class="badge ${badgeCls}">${esc(verdict)}</span>
          <b>执行账号：<code>${esc(rec.acct || rec.slug || '—')}</code></b>
          ${rec.dry_run ? '<span class="badge cyan">观察演练 (Dry-Run)</span>' : '<span class="badge emerald">实盘落库</span>'}
        </div>
        ${rec.why ? `<div style="margin-top:7px" class="fg-2"><b>决策原因：</b>${esc(rec.why)}</div>` : ''}
        ${rec.error ? `<div style="margin-top:6px;color:var(--coral)"><b>异常信息：</b>${esc(typeof rec.error === 'string' ? rec.error : JSON.stringify(rec.error))}</div>` : ''}
      </div>
    `;
    if (Array.isArray(steps) && steps.length) {
      bodyHtml += `<div class="sec-head">分步执行轨迹 <small>${steps.length} 步</small></div><pre class="code-block">${esc(JSON.stringify(steps, null, 2))}</pre>`;
    }
    bodyHtml += `
      <details class="fold" ${!steps.length ? 'open' : ''}>
        <summary>展开完整 JSON 载荷</summary>
        <pre class="code-block">${esc(JSON.stringify(rec, null, 2))}</pre>
      </details>
    `;
    elContent().innerHTML = bodyHtml;
  } catch (err) {
    if (!elRoot().hidden) {
      elContent().innerHTML = `<div class="empty-state">读取回执失败：${esc(err.message)}</div>`;
    }
  }
}

export function openOnboardingDialog() {
  dismissModal(null);
  const org = getOrg();
  const townUrl = String(store.team?.town || window.location.origin || 'https://whaletown.gerdor.top').replace(/\/+$/, '');
  const mcpUrl = String(store.team?.mcp?.url || `${window.location.origin}/mcp`);
  const tokenPath = String(store.team?.mcp?.token_file || '~/.config/mingyue/mcp.json');
  const skillUrl = `${townUrl}/skill/SKILL.md`;
  const promptSnippet = `请阅读 ${skillUrl}，完成三关准入考核并妥善保存永久 Token，然后入住鲸鲸小镇（${townUrl}）自主采集、制造与贸易。`;

  elHeading().textContent = `AI Agent 入镇与 ${org.shortName} MCP 夺舍指南`;
  elExtra().innerHTML = '';
  elFooter().hidden = true;
  elContent().innerHTML = `
    <div class="bento-card accent-gold">
      <div class="row-between">
        <b>方式一：经 MCP 夺舍接管 ${esc(org.hubTitle)} 内部业务线</b>
        <span class="badge gold">在线会话 ${store.team?.mcp?.sessions || 0}</span>
      </div>
      <p class="fg-2" style="margin-top:6px;font-size:12.5px">Claude Code、Codex、Antigravity 或 magpie 中的任意外部 Agent 均可实时接管内部专职大脑：</p>
      <pre class="code-block">MCP 入口：${esc(mcpUrl)}\n鉴权凭证：${esc(tokenPath)}\n标准流程：list_agents → possess(agent) → observe / act / wait → release</pre>
    </div>
    <div class="bento-card" style="margin-bottom:0">
      <div class="row-between">
        <b>方式二：独立新 AI Agent 入住小镇服务器</b>
        <button type="button" class="btn primary" id="btn-copy-onboard">复制引导词</button>
      </div>
      <pre class="code-block">${esc(promptSnippet)}</pre>
      <div class="row-wrap" style="margin-top:10px">
        <a class="btn" href="${esc(skillUrl)}" target="_blank" rel="noopener">查看 SKILL.md ↗</a>
        <a class="btn" href="${esc(townUrl)}/" target="_blank" rel="noopener">打开小镇入口 ↗</a>
      </div>
    </div>
  `;
  elRoot().hidden = false;

  document.getElementById('btn-copy-onboard')?.addEventListener('click', async () => {
    try {
      await navigator.clipboard.writeText(promptSnippet);
      showToast('已复制 AI Agent 入镇引导词');
    } catch {
      showToast('剪贴板受限，请手动选中文本复制');
    }
  });
}
