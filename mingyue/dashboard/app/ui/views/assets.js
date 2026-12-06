// View 4: Empire Treasury, Dual-Layer Resource Bars, Dynamic NxN Territory Matrix, Warehouses & Resident Inventory Ledger.
import {
  esc,
  numFmt,
  compactFmt,
  labelOf,
  labelWithQuality,
  BUILDING_SHORT,
  RESOURCE_KEYS,
} from '../../catalog.js';
import { store, getOrg, getLane, getGridMeta } from '../../store.js';
import { svgIcon, pxImg, timeAgoEl } from '../dom.js';

export function renderAssetsView(uiState) {
  const snapshot = store.assets;
  if (!snapshot || !snapshot.team) {
    return '<div class="empty-state">正在同步帝国资产、地产契约与仓库明细…</div>';
  }

  const org = getOrg();
  const { dim, plazaId } = getGridMeta();
  const totals = snapshot.team;
  const warehouses = snapshot.warehouses || [];
  const licenses = snapshot.licenses || {};
  const equipment = snapshot.equipment || [];
  const people = snapshot.people || [];

  // 1. Six Macro Treasury KPI Tiles
  const bldSummary = Object.entries(totals.buildings || {})
    .filter(([, cnt]) => cnt > 0)
    .map(([code, cnt]) => `${BUILDING_SHORT[code] || labelOf(code)}${cnt}`)
    .join(' · ') || '暂无已落成建筑';

  let html = `
    <div class="kpi-grid-6" data-key="assets:kpis">
      <div class="kpi-tile gold">
        <strong>${numFmt(totals.coins)}</strong>
        <span>${pxImg('coin')}全队总鲸币</span>
      </div>
      <div class="kpi-tile cyan">
        <strong>${numFmt(totals.tc)}</strong>
        <span>${pxImg('road')}总定向路费券</span>
      </div>
      <div class="kpi-tile emerald">
        <strong>${numFmt(totals.food)}</strong>
        <span>${pxImg('pot')}总储备口粮</span>
      </div>
      <div class="kpi-tile">
        <strong>${totals.awake || 0} <small>/ ${(totals.awake || 0) + (totals.sleeping || 0) + (totals.starved || 0)}</small></strong>
        <span>在岗醒 · ${totals.sleeping || 0}睡${totals.starved ? ` · <b style="color:var(--coral)">${totals.starved}晕</b>` : ''}</span>
      </div>
      <div class="kpi-tile">
        <strong>${numFmt(totals.land)}</strong>
        <span title="${esc(bldSummary)}">${pxImg('hammer')}自有地块 · ${esc(bldSummary)}</span>
      </div>
      <div class="kpi-tile">
        <strong>${numFmt(totals.plots)}</strong>
        <span>${pxImg('sprout')}在耕农田 · ${totals.crop_species_count || 0} 种源</span>
      </div>
    </div>
  `;

  // 2. Left Split: Stacked Resource Bars + Goods & Seeds; Right Split: Dynamic NxN Territory Matrix
  const resTotals = RESOURCE_KEYS.map((key) => {
    const stored = Number(totals.stored?.[key] || 0);
    const carried = Number(totals.carried?.[key] || 0);
    return { key, stored, carried, sum: stored + carried };
  });
  const maxResSum = Math.max(1, ...resTotals.map((r) => r.sum));

  const allGoodsKeys = [...new Set([
    ...Object.keys(totals.goods || {}),
    ...Object.keys(totals.goods_stored || {}),
  ])];
  const mergedGoods = allGoodsKeys
    .map((code) => ({
      code,
      carried: Number(totals.goods?.[code] || 0),
      stored: Number(totals.goods_stored?.[code] || 0),
      total: Number(totals.goods?.[code] || 0) + Number(totals.goods_stored?.[code] || 0),
    }))
    .filter((g) => g.total > 0)
    .sort((a, b) => (a.code === 'RUBBER' ? -1 : b.code === 'RUBBER' ? 1 : b.total - a.total));

  const seedEntries = Object.entries(totals.seeds || {})
    .filter(([, qty]) => qty > 0)
    .sort((a, b) => b[1] - a[1]);

  const resourcesCard = `
    <div class="sec-head">四大基础资源与战略物资 <small>青色=入仓 · 金色=随身</small></div>
    <div class="bento-card" data-key="assets:res-bars">
      <div class="res-stack-bars">
        ${resTotals.map((r) => {
          const stPct = Math.round((r.stored / maxResSum) * 100);
          const caPct = Math.round((r.carried / maxResSum) * 100);
          return `
            <div class="res-bar-item">
              <span class="row-inline" style="gap:5px">${pxImg(r.key)}<b>${esc(labelOf(r.key))}</b></span>
              <div class="res-track-dual" title="仓库 ${numFmt(r.stored)} + 随身 ${numFmt(r.carried)}">
                <span class="seg-store" style="width:${stPct}%"></span>
                <span class="seg-carry" style="width:${caPct}%"></span>
              </div>
              <span class="num" style="text-align:right"><b>${numFmt(r.sum)}</b> <small class="muted">(${numFmt(r.stored)}仓)</small></span>
            </div>
          `;
        }).join('')}
      </div>

      <div style="margin-top:12px;padding-top:10px;border-top:1px solid var(--border-subtle)">
        <div class="muted" style="font-size:11.5px;margin-bottom:6px">成品作物、风味料理与工业橡胶</div>
        <div class="row-wrap" style="gap:5px">
          ${mergedGoods.map((g) => {
            const cls = g.code === 'RUBBER' ? 'violet' : 'emerald';
            return `<span class="badge ${cls}" title="随身 ${numFmt(g.carried)} · 仓库 ${numFmt(g.stored)}">${esc(labelOf(g.code))} ×${numFmt(g.total)}</span>`;
          }).join('') || '<span class="muted" style="font-size:12px">暂无作物或料理库存</span>'}
        </div>
      </div>

      ${seedEntries.length ? `
        <div style="margin-top:10px;padding-top:9px;border-top:1px solid var(--border-subtle)">
          <div class="muted" style="font-size:11.5px;margin-bottom:6px">种质资源储备（共 ${seedEntries.length} 种）</div>
          <div class="row-wrap" style="gap:5px">
            ${seedEntries.map(([crop, qty]) => `<span class="badge cyan">🌱 ${esc(labelOf(crop))} ×${numFmt(qty)}</span>`).join('')}
          </div>
        </div>
      ` : ''}
    </div>
  `;

  // Dynamic NxN Territory Matrix
  const awakePerBlock = new Map();
  for (const r of store.team?.residents || []) {
    if (r.status === 'awake' && r.block) {
      awakePerBlock.set(r.block, (awakePerBlock.get(r.block) || 0) + 1);
    }
  }

  const matrixCells = [];
  for (let y = 0; y < dim; y++) {
    for (let x = 0; x < dim; x++) {
      const bid = `${x},${y}`;
      const tb = store.teamBlocks?.[bid];
      const oursCnt = Object.values(tb?.ours || {}).reduce((s, n) => s + (n || 0), 0);
      const authCnt = Object.values(tb?.authorized || {}).reduce((s, n) => s + (n || 0), 0);
      const awakeCnt = awakePerBlock.get(bid) || 0;
      const isPlaza = bid === plazaId;
      const rawBlk = store.overview?.blocks?.find((b) => b.block_id === bid);
      const cellLabel = oursCnt
        ? `产${oursCnt}`
        : authCnt
          ? `借${authCnt}`
          : awakeCnt
            ? `${awakeCnt}醒`
            : '·';
      const cls = [
        'matrix-cell',
        oursCnt ? 'is-ours' : awakeCnt ? 'is-awake' : '',
        isPlaza ? 'is-plaza' : '',
      ].filter(Boolean).join(' ');
      const tip = `${rawBlk?.name || '区块'} (${bid})${oursCnt ? ` · 我方地产 ${oursCnt}` : ''}${authCnt ? ` · 授权 ${authCnt}` : ''}${awakeCnt ? ` · 在岗 ${awakeCnt} 人` : ''}`;
      matrixCells.push(`
        <button type="button" class="${cls}" data-focus-block="${bid}" title="${esc(tip)}">
          <span class="mc-xy">${x},${y}</span>
          <span class="mc-val">${esc(cellLabel)}</span>
        </button>
      `);
    }
  }

  const territoryCard = `
    <div class="sec-head">${esc(org.shortName)}势力版图矩阵 <small>${dim}×${dim} 群岛 · 点击聚焦地图</small></div>
    <div class="bento-card" data-key="assets:matrix">
      <div class="territory-matrix" style="--grid-dim:${dim}">
        ${matrixCells.join('')}
      </div>
      <div class="row-wrap muted" style="font-size:11px;margin-top:9px;justify-content:space-between">
        <span><b style="color:var(--gold)">■</b> 我方地产</span>
        <span><b style="color:var(--emerald)">■</b> 醒号驻守</span>
        <span><b style="color:var(--cyan)">□</b> ${esc(plazaId)} 中心广场</span>
      </div>
    </div>
  `;

  html += `<div class="bento-split"><div>${resourcesCard}</div><div>${territoryCard}</div></div>`;

  // 3. Licenses / Skills & Equipped Gear Durability
  const licEntries = Object.entries(licenses);
  if (licEntries.length || equipment.length) {
    const licCol = `
      <div class="sec-head">已解锁技能与通行许可 <small>${licEntries.length} 项</small></div>
      <div class="bento-card">
        ${licEntries.length ? licEntries.map(([skillName, slugs]) => `
          <div style="padding:5px 0;border-bottom:1px solid var(--border-subtle)">
            <div class="row-between">
              <b>${esc(skillName)}</b>
              <span class="badge emerald">${slugs.length} 人持有</span>
            </div>
            <div class="row-wrap" style="gap:4px;margin-top:4px">
              ${slugs.map((slug) => `<button type="button" class="text-link sm mono" data-open-slug="${esc(slug)}">@${esc(slug)}</button>`).join(' · ')}
            </div>
          </div>
        `).join('') : '<div class="muted" style="font-size:12px">暂无已解锁技能或临时证照</div>'}
      </div>
    `;

    const eqCol = `
      <div class="sec-head">在役穿戴装备与载具 <small>大包 ${totals.large_backpacks_equipped || 0} 在身 / ${totals.large_backpacks_usable || 0} 可用</small></div>
      <div class="bento-card">
        ${equipment.length ? equipment.slice(0, 28).map((eq) => {
          const dur = Number(eq.durability ?? 0);
          const maxDur = Math.max(1, Number(eq.max_durability ?? 100));
          const pct = Math.max(0, Math.min(100, Math.round((dur / maxDur) * 100)));
          const mCls = pct < 25 ? 'coral' : pct < 55 ? 'amber' : 'emerald';
          return `
            <div style="padding:5px 0;border-bottom:1px solid var(--border-subtle)">
              <div class="row-between" style="font-size:12px">
                <span><b>${esc(eq.name || labelOf(eq.recipe || eq.slot))}</b> · <button type="button" class="text-link sm mono" data-open-slug="${esc(eq.slug)}">@${esc(eq.slug)}</button></span>
                <span class="num muted">${numFmt(dur)}/${numFmt(maxDur)}</span>
              </div>
              <div class="meter ${mCls}" style="margin-top:4px;height:4px"><i style="width:${pct}%"></i></div>
            </div>
          `;
        }).join('') : '<div class="muted" style="font-size:12px">当前暂无穿戴中的工具或载具</div>'}
      </div>
    `;

    html += `<div class="bento-split"><div>${licCol}</div><div>${eqCol}</div></div>`;
  }

  // 4. Warehouses, Private Estates & Starter Lockers
  const realEstates = warehouses.filter((w) => w.relation !== 'starter');
  const starterLockers = warehouses.filter((w) => w.relation === 'starter');

  const renderWarehouseCard = (w) => {
    const isStarter = w.relation === 'starter';
    const st = w.storage || {};
    const resParts = RESOURCE_KEYS
      .filter((k) => (st[k] || 0) > 0)
      .map((k) => `${labelOf(k)}×${numFmt(st[k])}`);
    const goodsParts = Object.entries(w.goods || {}).flatMap(([code, tiers]) => (
      Object.entries(tiers || {})
        .filter(([, n]) => n > 0)
        .map(([tier, n]) => `${labelWithQuality(code, tier)}×${numFmt(n)}`)
    ));
    const itemParts = (w.items || []).map((it) => `${it.name || labelOf(it.slot)}(${it.durability}/${it.max_durability})`);
    const cap = Number(w.capacity || 0);
    const used = Number(w.used ?? RESOURCE_KEYS.reduce((s, k) => s + Number(st[k] || 0), 0));
    const capPct = cap > 0 ? Math.min(100, Math.round((used / cap) * 100)) : 0;
    const titleLabel = isStarter
      ? `个人储物柜 (${w.block || plazaId})`
      : (labelOf(w.building) || '私有地块');
    const taxCls = w.tax_status === 'DELINQUENT' ? 'coral' : w.tax_status === 'DUE' ? 'amber' : '';

    return `
      <div class="bento-card ${w.relation === 'owned' ? '' : 'subtle'}" data-key="wh:${esc(w.grid_id)}">
        <div class="row-between">
          <div class="row-inline">
            <b class="mono">${esc(w.grid_id)}</b>
            <span class="badge ${w.building === 'WAREHOUSE' ? 'cyan' : w.building === 'LANDMARK' ? 'violet' : ''}">${esc(titleLabel)}</span>
          </div>
          ${w.block ? `<button type="button" class="text-link sm mono" data-focus-block="${esc(w.block)}">@${esc(w.block)}</button>` : ''}
        </div>
        <div class="row-wrap muted" style="font-size:11.5px;margin-top:4px">
          <span>${esc(labelOf(w.relation || 'owned'))}${w.owner_slug ? ` · @${esc(w.owner_slug)}` : ''}</span>
          ${w.tax_status ? `<span class="badge ${taxCls}" style="padding:0 5px;font-size:10.5px">${esc(labelOf(w.tax_status))}</span>` : ''}
          <span class="grow"></span>
          ${w.as_of ? `<span>${timeAgoEl(w.as_of)}</span>` : ''}
        </div>
        ${cap > 0 ? `
          <div class="row-inline num" style="margin-top:6px;font-size:11.5px">
            <div class="meter cyan grow"><i style="width:${capPct}%"></i></div>
            <span class="muted">${numFmt(used)}/${numFmt(cap)}</span>
          </div>
        ` : ''}
        <div class="fg-2 num" style="font-size:12px;margin-top:6px;line-height:1.55">
          ${[...resParts, ...goodsParts, ...itemParts].map(esc).join(' · ') || '<span class="muted">空仓</span>'}
        </div>
      </div>
    `;
  };

  if (realEstates.length) {
    html += `
      <div class="sec-head">核心地产与扩建仓库 <small>${realEstates.length} 处</small></div>
      <div class="bento-cards">${realEstates.map(renderWarehouseCard).join('')}</div>
    `;
  }

  if (starterLockers.length) {
    const nonEmptyLockers = starterLockers.filter((w) => {
      const st = w.storage || {};
      return RESOURCE_KEYS.some((k) => (st[k] || 0) > 0)
        || Object.keys(w.goods || {}).length > 0
        || (w.items || []).length > 0;
    });
    html += `
      <details class="fold" data-fold="assets:starter-lockers">
        <summary>展开初始个人储物柜明细（共 ${starterLockers.length} 个，有货 ${nonEmptyLockers.length} 个）</summary>
        <div class="bento-cards" style="margin-top:8px">${(nonEmptyLockers.length ? nonEmptyLockers : starterLockers).map(renderWarehouseCard).join('')}</div>
      </details>
    `;
  }

  // 5. Searchable & Sortable Resident Ledger Table
  const q = (uiState.assetQuery || '').trim().toLowerCase();
  const sortMode = uiState.assetSort || 'coins';
  const sumInv = (p) => RESOURCE_KEYS.reduce((s, k) => s + Number(p.inv?.[k] || 0), 0)
    + Object.values(p.goods || {}).reduce((s, n) => s + Number(n || 0), 0);

  const filteredPeople = people
    .filter((p) => !q || `${p.nickname || ''} ${p.slug || ''} ${p.block || ''} ${p.lane || ''}`.toLowerCase().includes(q))
    .slice()
    .sort((a, b) => {
      if (sortMode === 'tc') return (b.tc || 0) - (a.tc || 0);
      if (sortMode === 'res') return sumInv(b) - sumInv(a);
      return (b.coins || 0) - (a.coins || 0);
    });

  html += `
    <div class="sec-head">全队居民随身账本 <small>${filteredPeople.length} 名居民 · 点击行打开深度档案</small></div>
    <div class="filter-bar">
      <div class="search-field">
        ${svgIcon('search', 14)}
        <input type="search" data-asset-search="1" value="${esc(uiState.assetQuery || '')}" placeholder="筛选居民昵称、slug、坐标或业务线…">
      </div>
      <div class="seg-tabs" style="margin:0">
        <button type="button" class="seg-tab ${sortMode === 'coins' ? 'is-active' : ''}" data-asset-sort="coins">按鲸币</button>
        <button type="button" class="seg-tab ${sortMode === 'tc' ? 'is-active' : ''}" data-asset-sort="tc">按路费券</button>
        <button type="button" class="seg-tab ${sortMode === 'res' ? 'is-active' : ''}" data-asset-sort="res">按物资量</button>
      </div>
    </div>

    <div class="bento-card" style="padding:6px 12px" data-key="assets:ledger">
      <div class="table-scroll">
        <table class="data-table">
          <thead>
            <tr>
              <th>居民 / 归属线</th>
              <th>坐标</th>
              <th class="num-r">鲸币</th>
              <th class="num-r">路费券</th>
              <th>随身资源与成品</th>
            </tr>
          </thead>
          <tbody>
            ${filteredPeople.map((p) => {
              const ln = getLane(p.lane);
              const invChips = [
                ...RESOURCE_KEYS.filter((k) => (p.inv?.[k] || 0) > 0).map((k) => `${labelOf(k)}×${p.inv[k]}`),
                ...Object.entries(p.goods || {}).filter(([, n]) => n > 0).map(([c, n]) => `${labelOf(c)}×${n}`),
              ].join(' · ');
              return `
                <tr class="is-row-link" data-open-slug="${esc(p.slug)}" data-key="row:${esc(p.slug)}">
                  <td>
                    <div class="row-inline" style="gap:6px">
                      <span class="res-dot ${esc(p.status || 'unknown')}"></span>
                      <b>${esc(p.nickname || p.slug)}</b>
                      <span class="lane-tag sm" style="--lc:${esc(ln.color)}">${esc(ln.name)}</span>
                    </div>
                  </td>
                  <td class="mono muted">${esc(p.block || '—')}</td>
                  <td class="num-r"><b style="color:var(--gold)">${numFmt(p.coins)}</b></td>
                  <td class="num-r">${numFmt(p.tc)}</td>
                  <td class="muted" style="max-width:260px" title="${esc(invChips)}">${esc(invChips || '—')}</td>
                </tr>
              `;
            }).join('') || '<tr><td colspan="5" class="muted" style="text-align:center;padding:18px">没有匹配的居民记录</td></tr>'}
          </tbody>
        </table>
      </div>
    </div>
  `;

  return html;
}
