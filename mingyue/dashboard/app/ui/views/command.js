// View 2: Command & Coordination — Internal Comms, Event Trigger Matrix, AST Goals, Corporate Policy & Account Queue.
import { esc, hhmm, labelOf } from '../../catalog.js';
import { store, getOrg, getLanes, getLane, canOperate, getGridMeta } from '../../store.js';

export function renderCommandView(uiState) {
  const team = store.team;
  if (!team) {
    return '<div class="empty-state">正在同步指挥与策略配置…</div>';
  }

  const org = getOrg();
  const { plazaId } = getGridMeta();
  const sub = uiState.cmdSection || 'chat';
  const pendingAccCnt = (team.accounts || []).filter((a) => a.status === 'pending').length;
  const goalsCnt = (team.goals || []).length;

  let html = `
    <div class="seg-tabs">
      <button type="button" class="seg-tab ${sub === 'chat' ? 'is-active' : ''}" data-cmd-sec="chat">内线指令对话</button>
      <button type="button" class="seg-tab ${sub === 'triggers' ? 'is-active' : ''}" data-cmd-sec="triggers">触发器与目标${goalsCnt ? `<i class="cnt">${goalsCnt}</i>` : ''}</button>
      <button type="button" class="seg-tab ${sub === 'policy' ? 'is-active' : ''}" data-cmd-sec="policy">集团授权与开号${pendingAccCnt ? `<i class="cnt">${pendingAccCnt}</i>` : ''}</button>
    </div>
  `;

  const brainLanes = getLanes().filter((l) => l.brain);

  /* ------------------------------------------------ 1. Internal Comms */
  if (sub === 'chat') {
    const targets = [{ id: 'all', name: '全线广播', color: '#9fb0c5' }, ...brainLanes];
    const targetId = uiState.sayTarget || 'hub';
    const targetMeta = getLane(targetId);

    if (canOperate()) {
      html += `
        <div class="bento-card" data-key="cmd:say-box">
          <div class="filter-pills" style="margin-bottom:8px">
            ${targets.map((t) => {
              const unread = team.unread?.[t.id] || 0;
              return `
                <button type="button" class="fpill ${targetId === t.id ? 'is-active' : ''}" data-say-target="${esc(t.id)}">
                  <span class="swatch" style="background:${esc(t.color)}"></span>
                  ${esc(t.name)}
                  ${unread ? `<i class="cnt">${unread}</i>` : ''}
                </button>
              `;
            }).join('')}
          </div>
          <form class="form-stack" data-ctl-form="say">
            <textarea name="text" rows="3" placeholder="向「${esc(targetMeta.name)}」下达指令（支持 Ctrl+Enter 快捷发送）…"></textarea>
            <div class="row-wrap">
              <button type="submit" class="btn primary">发送并插队唤醒</button>
              <button type="button" class="btn" data-quick-say="汇报本线当前实况：所属居民位置、正在执行的工单、物资缺口与下一步计划。">要实况汇报</button>
              <button type="button" class="btn" data-quick-say="与其他业务线对齐口粮、仓库与路费缺口，协同支援。">跨线对齐</button>
              <button type="button" class="btn" data-quick-say="立即巡检在岗醒号的饱食度与装备耐久，低于安全线的优先处置。">安全巡检</button>
              <span class="grow"></span>
              <span class="muted" style="font-size:11.5px">发送后立即唤醒目标大脑</span>
            </div>
          </form>
        </div>
      `;
    } else {
      html += '<div class="bento-card subtle muted">当前为只读访客视图：可查阅全部内线通讯记录，不可下发控制指令。</div>';
    }

    const allComms = (store.comms || []).slice().reverse();
    const visibleComms = uiState.showAllComms
      ? allComms
      : allComms.filter((m) => targetId === 'all' || m.from === targetId || m.to === targetId || m.to === 'all');

    html += `
      <div class="sec-head">
        内线通讯流
        <span class="grow"></span>
        <button type="button" class="text-link sm" data-toggle-all-comms="1">${uiState.showAllComms ? '仅看当前选中业务线' : '显示全部内线记录'}</button>
      </div>
      <div class="chat-feed">
        ${visibleComms.slice(0, 96).map((m) => {
          const fromMeta = getLane(m.from);
          const toMeta = getLane(m.to);
          return `
            <div class="chat-msg ${m.from === 'boss' ? 'from-boss' : ''}" data-key="msg:${m.id}">
              <div class="row-wrap muted" style="font-size:11.5px">
                <span class="lane-tag sm" style="--lc:${esc(fromMeta.color)}">${esc(fromMeta.name)}</span>
                <span>→</span>
                <span class="lane-tag sm" style="--lc:${esc(toMeta.color)}">${esc(toMeta.name)}</span>
                <span class="grow"></span>
                <span class="num">${hhmm(m.at)}${m.kind === 'reply' ? ' · 回复' : ''}</span>
              </div>
              <p>${esc(m.text || '')}</p>
            </div>
          `;
        }).join('') || '<div class="empty-state">暂无内线通讯消息。</div>'}
      </div>
    `;
    return html;
  }

  /* ------------------------------------------------ 2. Triggers & AST Goals */
  if (sub === 'triggers') {
    const triggerDefs = team.trigger_names || [];
    const leftCol = `
      <div class="sec-head">事件自动唤醒矩阵 <small>点亮后对应信号将自动唤醒该线</small></div>
      <div class="bento-cards">
        ${brainLanes.map((ln) => {
          const states = team.triggers?.[ln.id] || {};
          return `
            <div class="bento-card" data-key="trg:${esc(ln.id)}">
              <span class="lane-tag" style="--lc:${esc(ln.color)}">${esc(ln.name)}</span>
              <div class="row-wrap" style="gap:6px;margin-top:8px">
                ${triggerDefs.map((td) => {
                  const isOn = Boolean(states[td.id]);
                  return `<button type="button" class="trg-chip ${isOn ? 'is-on' : ''}" data-trg-lane="${esc(ln.id)}" data-trg-name="${esc(td.id)}" data-trg-next="${isOn ? '0' : '1'}">${esc(td.label)}</button>`;
                }).join('')}
              </div>
            </div>
          `;
        }).join('')}
      </div>
      <div class="muted" style="font-size:12px">公共论坛轮询状态：${esc(team.forum || '—')}</div>
    `;

    const goals = team.goals || [];
    const rightCol = `
      <div class="sec-head">AST 条件达成唤醒目标</div>
      <div class="list-card">
        ${goals.map((g) => {
          const ln = getLane(g.lane);
          return `
            <div class="list-row" data-key="goal:${esc(g.id)}">
              <div class="grow">
                <div class="row-wrap">
                  <b>${esc(g.name)}</b>
                  <span class="lane-tag sm" style="--lc:${esc(ln.color)}">${esc(ln.name)}</span>
                  <span class="grow"></span>
                  <span class="badge ${g.last ? 'emerald' : ''}">${g.last ? '当前满足' : '监听中'}</span>
                  <button type="button" class="btn" data-ctl-only="1" data-goal-toggle="${esc(g.id)}" data-goal-next="${g.enabled ? '0' : '1'}">${g.enabled ? '启用中' : '已停用'}</button>
                  <button type="button" class="btn danger" data-ctl-only="1" data-goal-del="${esc(g.id)}">删除</button>
                </div>
                <div class="muted num" style="font-size:11.5px;margin-top:4px"><code>${esc(g.expr)}</code> · 已触发 ${g.fired || 0} 次 · ${g.once ? '单次' : '持续'}</div>
                ${g.message ? `<div class="fg-2" style="font-size:12px;margin-top:3px">${esc(g.message)}</div>` : ''}
              </div>
            </div>
          `;
        }).join('') || '<div style="padding:16px 0;text-align:center" class="muted">尚未配置条件目标</div>'}
      </div>

      ${canOperate() ? `
        <form class="bento-card form-stack" data-ctl-form="goal_add" data-key="form:goal_add">
          <b>新增条件监听目标</b>
          <label>目标标题<input name="name" placeholder="例：掌柜现金满 400 鲸币"></label>
          <label>布尔表达式<input name="expr" required placeholder='例：res["${esc((team.residents?.[0]?.slug) || 'wt01')}"].coins >= 400 或 team.food < 12'></label>
          <div class="row-inline">
            <label class="grow">满足时唤醒业务线
              <select name="lane">${brainLanes.map((l) => `<option value="${esc(l.id)}">${esc(l.name)}</option>`).join('')}</select>
            </label>
            <label class="check-row" style="padding-top:18px"><input type="checkbox" name="once" checked> 仅触发一次</label>
          </div>
          <label>唤醒附言<input name="message" placeholder="例：预算到位，请评估补货方案"></label>
          <button type="submit" class="btn primary">添加监听目标</button>
          <div class="muted" style="font-size:11px">可用上下文：<code>team.coins / food / wood / goods.POTATO</code> · <code>res["slug"].coins / hunger</code> · <code>wh["A:${esc(plazaId)}:0,0"].salt</code></div>
        </form>
      ` : ''}
    `;

    return html + `<div class="bento-split"><div>${leftCol}</div><div>${rightCol}</div></div>`;
  }

  /* ------------------------------------------------ 3. Corporate Policy & Account Registration */
  const pol = team.policy || {};
  const accounts = (team.accounts || []).slice().reverse();
  const whBindings = Object.entries(pol.warehouse_products || {})
    .map(([gid, code]) => `${gid} → ${labelOf(code)}(${code})`)
    .join(' · ');

  const policyCol = `
    <div class="sec-head">${esc(org.hubTitle)}全局授权策略 <small>每轮思考自动注入安全边界</small></div>
    <form class="bento-card form-stack" data-ctl-form="policy_set" data-key="form:policy_set">
      <div class="policy-sec">
        <div class="policy-sec-title">编制扩充与开号权限</div>
        <label class="check-row"><input type="checkbox" name="auto_accounts" ${pol.auto_accounts ? 'checked' : ''}> 允许中枢自主答题注册新居民（免人工逐单审批）</label>
        <div class="row-inline">
          <label class="grow">每日新号上限 (0=不限)<input name="accounts_per_day" type="number" min="0" max="500" value="${esc(pol.accounts_per_day ?? 0)}"></label>
          <label class="grow">注册最小间隔 (分钟)<input name="account_gap_min" type="number" min="5" max="720" value="${esc(pol.account_gap_min ?? 15)}"></label>
        </div>
        <label class="check-row"><input type="checkbox" name="hub_agents" ${pol.hub_agents ? 'checked' : ''}> 允许中枢自主创建专职智能体业务线</label>
        <label>有大脑的业务线总数上限 (0=不限)<input name="max_agents" type="number" min="0" max="200" value="${esc(pol.max_agents ?? 0)}"></label>
      </div>

      <div class="policy-sec">
        <div class="policy-sec-title">节能休眠与核心地产红线</div>
        <label class="check-row"><input type="checkbox" name="auto_sleep" ${pol.auto_sleep !== false ? 'checked' : ''}> 闲置醒号自动休眠（冻结饱食度消耗）</label>
        <label>判定闲置时长 (分钟)<input name="idle_sleep_min" type="number" min="10" max="600" value="${esc(pol.idle_sleep_min ?? 25)}"></label>
        <label class="check-row"><input type="checkbox" name="land_sales" ${pol.land_sales ? 'checked' : ''}> 允许对外出售地产（执行器硬核验先收款或原子挂单）</label>
        <label>核心保留地块（严禁外售，空格分隔）<input name="reserved_grids" value="${esc((pol.reserved_grids || []).join(' '))}" placeholder="例：A:${esc(plazaId)}:0,0"></label>
      </div>

      <div class="policy-sec">
        <div class="policy-sec-title">经济纪律与外部 MCP 夺舍</div>
        <label class="check-row"><input type="checkbox" name="autarky" ${pol.autarky ? 'checked' : ''}> 纯自给自足模式（禁挂单亭商业买卖，仅自产、行商与补贴修路）</label>
        <label>全队现金保底红线 (鲸币)<input name="min_reserve_coins" type="number" min="0" max="50000" value="${esc(pol.min_reserve_coins ?? 250)}"></label>
        <label class="check-row"><input type="checkbox" name="rubber_sell_only_when_full" ${pol.rubber_sell_only_when_full !== false ? 'checked' : ''}> 橡胶专仓满仓 (200/200) 前禁止对外售出 RUBBER</label>
        ${whBindings ? `<div class="muted" style="font-size:11.5px">专仓绑定：${esc(whBindings)}</div>` : ''}
        <label class="check-row"><input type="checkbox" name="mcp_possess" ${pol.mcp_possess !== false ? 'checked' : ''}> 允许外部客户端经 MCP 夺舍内部业务线（关闭时立即收回全部控制权）</label>
      </div>

      <div class="row-between">
        <button type="submit" class="btn primary">保存全局授权</button>
        <span class="muted num" style="font-size:11.5px">今日已注册 ${team.accounts_today || 0} 个新号</span>
      </div>
    </form>
  `;

  const statusText = {
    pending: ['待审批', 'amber'],
    queued: ['排队中', 'cyan'],
    running: ['过三关考核中', 'cyan'],
    done: ['已入籍 (@' + plazaId + ')', 'emerald'],
    failed: ['考核失败', 'coral'],
    rejected: ['已驳回', ''],
  };

  const accountsCol = `
    <div class="sec-head">新居民准入申请队列 <small>自动过三关准入考核</small></div>
    <div class="list-card">
      ${accounts.map((acc) => {
        const ln = getLane(acc.lane);
        const [lbl, cls] = statusText[acc.status] || [acc.status, ''];
        const lastLog = (acc.log || []).slice(-1)[0];
        return `
          <div class="list-row" data-key="acc:${esc(acc.id)}">
            <div class="grow">
              <div class="row-wrap">
                <b>${esc(acc.nickname)}</b>
                <span class="lane-tag sm" style="--lc:${esc(ln.color)}">${esc(ln.name)}</span>
                <span class="badge ${cls}">${esc(lbl)}</span>
                <span class="grow"></span>
                ${acc.status === 'pending' ? `
                  <button type="button" class="btn primary" data-ctl-only="1" data-acc-decide="${esc(acc.id)}" data-approve="1">批准</button>
                  <button type="button" class="btn danger" data-ctl-only="1" data-acc-decide="${esc(acc.id)}" data-approve="0">驳回</button>
                ` : ''}
                ${acc.status === 'failed' ? `<button type="button" class="btn" data-ctl-only="1" data-acc-retry="${esc(acc.id)}">重试</button>` : ''}
              </div>
              <div class="muted" style="font-size:11.5px;margin-top:3px">${esc(acc.by || 'boss')} 提议 · ${esc(acc.reason || '补充运力')}${acc.slug ? ` · 账号 <code>${esc(acc.slug)}</code>` : ''}</div>
              ${lastLog ? `<div class="fg-2" style="font-size:12px;margin-top:3px">${esc(lastLog)}</div>` : ''}
            </div>
          </div>
        `;
      }).join('') || '<div style="padding:16px 0;text-align:center" class="muted">当前无开号申请记录</div>'}
    </div>

    ${canOperate() ? `
      <form class="bento-card form-stack" data-ctl-form="account_propose" data-key="form:account_propose">
        <b>手动发起新居民入镇申请</b>
        <div class="row-inline">
          <label class="grow">新居民昵称<input name="nickname" maxlength="12" placeholder="例：${esc(org.shortName)}·拾陆"></label>
          <label>归属业务线
            <select name="lane">${getLanes().map((l) => `<option value="${esc(l.id)}">${esc(l.name)}</option>`).join('')}</select>
          </label>
        </div>
        <label>用途备注<input name="reason" placeholder="例：补充外圈采集与跨区运粮"></label>
        <button type="submit" class="btn primary">提交申请</button>
      </form>
    ` : ''}
  `;

  return html + `<div class="bento-split"><div>${policyCol}</div><div>${accountsCol}</div></div>`;
}
