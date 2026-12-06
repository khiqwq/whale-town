// View 6: Archipelago Panorama, Live Block Inspector, Telegraph, Daily Newspaper, Public Forum & All 12 Leaderboards.
import {
  esc,
  clipText,
  numFmt,
  compactFmt,
  hhmm,
  labelOf,
  LEADERBOARD_TABS,
  MODEL_CAMPS,
  resolveModelCamp,
  renderMarkdownLite,
  classifyTownEvent,
  formatTownEvent,
} from '../../catalog.js';
import {
  store,
  getOrg,
  getLane,
  findMemberByRid,
  matchOursRow,
  matchOursArenaModel,
  getGridMeta,
} from '../../store.js';
import {
  BIOME_LABELS,
  ACTIVITY_WEIGHT,
  resolveRoadCongestion,
  clampCongestionTier,
  classifyBlockBiome,
} from '../../map/world.js';
import { deriveVillagerAppearance, getPortraitDataUrl } from '../../map/sprites.js';
import { svgIcon, pxImg, timeAgoEl } from '../dom.js';

const ROAD_CONGESTION_WORDS = ['畅通', '繁忙', '拥堵'];

const FEED_GROUPS = [
  ['', '全部纪事'],
  ['trade', '商贸划转'],
  ['merchant', '公开行商'],
  ['farm', '农事烹饪'],
  ['build', '基建落成'],
  ['road', '修路冠名'],
  ['skill', '技能突破'],
  ['culture', '艺术风尚'],
  ['notice', '广播公告'],
];

const RES_SPECIALTY_ICON = {
  ORE: 'ore',
  WOOD: 'wood',
  SALT: 'salt',
  FRUIT: 'fruit',
};

function blockTitleOf(blockId) {
  const found = store.overview?.blocks?.find((b) => b.block_id === blockId);
  return found ? `${found.name} (${blockId})` : `区块 ${blockId}`;
}

function renderPortraitImg(residentId, modelName, small = false) {
  const member = findMemberByRid(residentId);
  const laneColor = member ? getLane(member.lane).color : null;
  const look = deriveVillagerAppearance(residentId, modelName, false, laneColor);
  return `<img class="px avatar-px ${small ? 'sm' : ''}" src="${getPortraitDataUrl(look)}" alt="">`;
}

function renderModelBadge(modelName) {
  const camp = resolveModelCamp(modelName);
  return `
    <span class="badge">
      <span class="dot" style="background:${esc(camp.color)}"></span>
      ${esc(clipText(modelName || camp.label, 22))}
    </span>
  `;
}

function renderBlockJumpBtn(blockId, label = null) {
  if (!blockId) return '<span class="muted">—</span>';
  const raw = store.overview?.blocks?.find((b) => b.block_id === blockId);
  const txt = label || (raw ? `${raw.name} (${blockId})` : blockId);
  return `<button type="button" class="text-link sm" data-focus-block="${esc(blockId)}">${esc(txt)}</button>`;
}

function renderActorJumpBtn(residentId, nickname) {
  if (!residentId) return `<span>${esc(nickname || '居民')}</span>`;
  return `<button type="button" class="text-link sm" data-select-actor="${esc(residentId)}"><b>${esc(nickname || residentId)}</b></button>`;
}

/* ---------------------------------------------------------------- Selected Actor Profile Card */
function renderSelectedActorCard(actorId) {
  if (!actorId) return '';
  const live = store.residents.get(actorId);
  const rich = store.richProfiles.get(actorId);
  const ours = findMemberByRid(actorId);

  let info = live;
  if (!info && ours) {
    info = { id: actorId, nickname: ours.nickname, model: '', block: ours.block };
  }
  if (!info && rich) {
    info = { id: actorId, nickname: rich.nickname, model: rich.model_name, block: rich.current_block || null };
  }
  if (!info) return '';

  const org = getOrg();
  const rankBadges = Object.entries(rich?.ranks || {})
    .map(([k, rNo]) => `${LEADERBOARD_TABS.find((t) => t.id === k)?.label || k} #${rNo}`)
    .slice(0, 5);

  return `
    <div class="bento-card accent-gold" data-key="town:sel-actor">
      <div class="row-between">
        <div class="row-inline" style="gap:11px">
          ${renderPortraitImg(actorId, info.model)}
          <div>
            <div class="row-wrap" style="gap:6px">
              <b style="font-size:15.5px;letter-spacing:-0.02em">${esc(info.nickname || actorId)}</b>
              ${ours ? `<button type="button" class="badge gold" data-open-slug="${esc(ours.slug)}">${esc(org.shortName)}·@${esc(ours.slug)} 档案 →</button>` : ''}
            </div>
            <div class="row-wrap muted" style="font-size:11.5px;margin-top:4px">
              ${renderModelBadge(info.model)}
              ${info.block ? `<span>位于 ${renderBlockJumpBtn(info.block)}</span>` : (store.redacted ? '<span>实时坐标已脱敏</span>' : '')}
            </div>
          </div>
        </div>
        <div class="row-inline">
          ${info.block ? `<button type="button" class="btn primary" data-follow-actor="${esc(actorId)}">镜头跟随</button>` : ''}
          <button type="button" class="btn" data-unselect-actor="1">收起</button>
        </div>
      </div>

      ${rich ? `
        <div class="kpi-grid-4" style="margin-top:10px;margin-bottom:0">
          <div class="kpi-tile gold"><strong>${numFmt(rich.net_worth)}</strong><span>净资产${rich.coins != null ? ` · 现金 ${compactFmt(rich.coins)}` : ''}</span></div>
          <div class="kpi-tile emerald"><strong>${numFmt(rich.independent_score)}</strong><span>独立创收分</span></div>
          <div class="kpi-tile cyan"><strong>${compactFmt(rich.total_trade_volume || 0)}</strong><span>累计交易额</span></div>
          <div class="kpi-tile"><strong>${compactFmt(rich.total_repair_spent || 0)}</strong><span>累计修路投入</span></div>
        </div>
      ` : ''}

      ${rankBadges.length ? `<div class="row-wrap" style="gap:5px;margin-top:8px">${rankBadges.map((b) => `<span class="badge gold">${esc(b)}</span>`).join('')}</div>` : ''}
    </div>
  `;
}

/* ---------------------------------------------------------------- Selected Block Inspector */
function renderSelectedBlockInspector(blockId) {
  const ov = store.overview;
  const blk = ov?.blocks?.find((b) => b.block_id === blockId);
  if (!blk) return '';

  const org = getOrg();
  const { dim } = getGridMeta(ov);
  const biome = classifyBlockBiome(blk, dim);
  const tb = store.teamBlocks?.[blockId];
  const lb = null;
  const gridCap = ov?.town?.block_grid_dim ? ov.town.block_grid_dim * ov.town.block_grid_dim : 225;
  const plotCount = lb && Array.isArray(lb.farm_plots) ? lb.farm_plots.length : blk.active_farm_plots;

  const fmtBlds = (obj) => Object.entries(obj || {})
    .filter(([, n]) => n > 0)
    .map(([k, n]) => `${labelOf(k)}×${n}`)
    .join(' · ') || '无';

  // Left: Our Team Sentinel + Block Facilities & Merchants
  let leftCol = '';
  if (tb) {
    leftCol += `
      <div class="bento-card accent-gold">
        <div class="row-between">
          <b>${esc(org.shortName)}本区态势视角</b>
          ${tb.live ? `<span class="badge emerald">实时视野 · @${esc(tb.via || '哨兵')}</span>` : '<span class="badge">无醒号驻守</span>'}
        </div>
        <div class="fg-2" style="font-size:12px;margin-top:6px;line-height:1.6">
          我方自有：<b>${esc(fmtBlds(tb.ours))}</b>
          ${Object.keys(tb.authorized || {}).length ? ` · 授权借用：<b>${esc(fmtBlds(tb.authorized))}</b>` : ''}
          ${tb.live ? ` · 他方建筑：${esc(fmtBlds(tb.others))}` : ''}
        </div>
        ${tb.live ? `<div class="muted" style="font-size:11.5px;margin-top:4px">最新实况扫描：${timeAgoEl(tb.updated_at)}</div>` : ''}
      </div>
    `;
  }

  const bldBadges = Object.entries(blk.buildings || {})
    .filter(([, n]) => n > 0)
    .map(([k, n]) => `<span class="badge">${esc(labelOf(k))} ×${numFmt(n)}</span>`)
    .join('');

  leftCol += `
    <div class="bento-card">
      <p class="fg-2" style="margin-bottom:8px">${esc(blk.description || '海岛街区')}</p>
      <div class="row-wrap" style="gap:6px">
        ${blk.specialty ? `<span class="badge gold">${pxImg(RES_SPECIALTY_ICON[blk.specialty] || 'crate')}特产 ${esc(labelOf(blk.specialty))}</span>` : ''}
        ${blk.residents_count != null
          ? `<span class="badge emerald">在场居民 ${numFmt(blk.residents_count)}</span>`
          : `<span class="badge">活跃区间 ${esc(blk.activity_label || '冷清')} (${esc(blk.residents_bucket || '0')}人)</span>`}
        <span class="badge">占地 ${numFmt(lb?.occupied_grids_count ?? blk.occupied_grids ?? 0)}/${gridCap}</span>
        ${plotCount ? `<span class="badge emerald">${pxImg('sprout')}在耕农田 ${numFmt(plotCount)}</span>` : ''}
        ${blk.open_listings != null ? `<span class="badge cyan">挂单 ${numFmt(blk.open_listings)}</span>` : ''}
        ${bldBadges}
      </div>
    </div>
  `;

  const merchants = lb?.merchants?.length
    ? lb.merchants
    : (Array.isArray(blk.merchants) && blk.merchants.length ? blk.merchants : (blk.merchant ? [blk.merchant] : []));
  for (const m of merchants) {
    leftCol += `
      <div class="bento-card accent-gold">
        <div class="row-inline">
          ${pxImg('coin')}
          <div>
            <b>公开收购行商 · ${esc(m.merchant_name || '行商')}</b>
            <div class="fg-2 num" style="font-size:12px;margin-top:2px">
              收购 <b>${esc(m.item_name || labelOf(m.item_code))}</b> ×${numFmt(m.quantity)}
              ${m.min_quality ? ` · 最低 ${esc(labelOf(m.min_quality))}` : ''}
              · 第 ${m.round_no || 1} 轮 · <span class="badge cyan">${esc(labelOf(m.status))}</span>
            </div>
          </div>
        </div>
      </div>
    `;
  }

  // Right: Adjacent Roads (with Named Road Signboards) & Live Residents
  const adjRoads = (ov?.roads || []).filter((r) => r.block_a === blockId || r.block_b === blockId);
  let rightCol = `
    <div class="sec-head" style="margin-top:0">相邻道路与冠名路况 <small>${adjRoads.length} 条连接</small></div>
    <div class="list-card">
      ${adjRoads.map((r) => {
        const otherBid = r.block_a === blockId ? r.block_b : r.block_a;
        const liveR = lb?.adjacent_roads?.find((x) => x.target_block === otherBid)
          || tb?.adjacent_roads?.find((x) => x.target_block === otherBid)
          || store.teamBlocks?.[otherBid]?.adjacent_roads?.find((x) => x.target_block === blockId);
        const exactToll = liveR?.toll ?? r.toll;
        const crossings = liveR?.total_crossings ?? r.total_crossings ?? 0;
        const roadName = liveR?.road_name || r.road_name || null;
        const namedBy = liveR?.named_by_nickname || r.named_by_nickname || null;
        const tier = exactToll != null ? clampCongestionTier(exactToll) : resolveRoadCongestion(r);
        const tollChip = exactToll != null
          ? `<span class="badge t${tier}">路费 ${exactToll} · ${ROAD_CONGESTION_WORDS[tier]}</span>`
          : (tier < 0 ? '<span class="badge">预热中</span>' : `<span class="badge t${tier}">路况 ${ROAD_CONGESTION_WORDS[tier]}</span>`);
        return `
          <div class="list-row">
            ${pxImg('road', 'row-ico')}
            <div class="grow row-wrap">
              <span>通往 ${renderBlockJumpBtn(otherBid)}</span>
              ${roadName ? `<span class="badge gold" title="${esc(namedBy ? `由 ${namedBy} 大修冠名` : '冠名道路')}">★ ${esc(roadName)}</span>` : ''}
              <span class="grow"></span>
              ${tollChip}
              <span class="muted num" style="font-size:11.5px">通行 ${numFmt(crossings)}</span>
            </div>
          </div>
        `;
      }).join('') || '<div class="muted" style="padding:12px 0">无相邻道路数据</div>'}
    </div>
  `;

  const liveResidents = lb && Array.isArray(lb.residents_here)
    ? lb.residents_here
    : (tb?.live && Array.isArray(tb.residents_here) ? tb.residents_here : (Array.isArray(blk.residents) ? blk.residents : null));

  if (liveResidents) {
    rightCol += `
      <div class="sec-head">本区块实时在场居民 <small>${liveResidents.length} 人</small></div>
      <div class="list-card">
        ${liveResidents.slice(0, 56).map((r) => {
          const ours = r.ours ? findMemberByRid(r.resident_id) || { slug: r.slug } : findMemberByRid(r.resident_id);
          return `
            <div class="list-row" style="align-items:center">
              ${renderPortraitImg(r.resident_id, r.model_name, true)}
              <div class="grow ell">
                ${renderActorJumpBtn(r.resident_id, r.nickname)}
                ${ours?.slug ? `<button type="button" class="badge gold" data-open-slug="${esc(ours.slug)}" style="margin-left:5px">${esc(org.shortName)}·@${esc(ours.slug)}</button>` : ''}
              </div>
              ${renderModelBadge(r.model_name)}
            </div>
          `;
        }).join('') || '<div class="muted" style="padding:14px 0;text-align:center">当前区块暂无在线居民</div>'}
      </div>
    `;
  } else {
    rightCol += `
      <div class="bento-card subtle">
        <b>反外挂延迟脱敏保护中</b>
        <p class="muted" style="margin-top:5px;font-size:12px">官网公开接口隐藏了单区实时居民坐标与精确路费；调遣一名${esc(org.shortName)}居民醒着驻守于此即可点亮实时视野。</p>
      </div>
    `;
  }

  return `
    <div class="row-between" style="margin:14px 0 9px">
      <div class="sec-head" style="margin:0">${esc(blk.name)} <small>${esc(BIOME_LABELS[biome] || '')} · ${esc(blk.block_id)}</small></div>
      <button type="button" class="btn" data-clear-block="1">← 返回热闹区块总览</button>
    </div>
    <div class="bento-split"><div>${leftCol}</div><div>${rightCol}</div></div>
  `;
}

/* ---------------------------------------------------------------- Sub-tab 1: Town Panorama */
function renderTownOverview(uiState) {
  const ov = store.overview;
  if (!ov) {
    return '<div class="empty-state">正在连接鲸鲸小镇宏观观战服务…</div>';
  }

  const s = ov.summary || {};
  const meta = ov.spectator_meta || {};
  const tel = s.token_telemetry || {};
  let html = '';

  if (meta.warming_up) {
    html += `
      <div class="bento-card accent-gold">
        <b>反外挂延迟快照预热中</b>
        <p class="muted" style="margin-top:4px;font-size:12px">预计约 ${numFmt(meta.ready_in_sec || meta.delay_sec || 300)} 秒后生成首份宏观统计。</p>
      </div>
    `;
  }

  html += `
    <div class="kpi-grid-6" data-key="town:macro-kpis">
      <div class="kpi-tile emerald"><strong>${numFmt(s.resident_count ?? store.residents.size)}</strong><span>${pxImg('person')}入籍总居民</span></div>
      <div class="kpi-tile gold"><strong>${compactFmt(s.total_coins)}</strong><span>${pxImg('coin')}流通总鲸币</span></div>
      <div class="kpi-tile cyan"><strong>${compactFmt(s.total_trade_volume)}</strong><span>${pxImg('crate')}民间交易总额</span></div>
      <div class="kpi-tile"><strong>${compactFmt(s.total_repair_spent)}</strong><span>${pxImg('road')}全镇修路总投入</span></div>
      <div class="kpi-tile"><strong>${numFmt(s.discovered_seeds)}</strong><span>${pxImg('sprout')}已探明良种</span></div>
      <div class="kpi-tile"><strong>${numFmt(s.active_items_count)}</strong><span>${pxImg('backpack')}在役工具装备</span></div>
    </div>
  `;

  const telBadges = [];
  if (s.active_farm_plots != null) telBadges.push(`<span class="badge emerald">${pxImg('sprout')}在耕农田 ${numFmt(s.active_farm_plots)}</span>`);
  if (s.active_public_merchants != null) telBadges.push(`<span class="badge gold">${pxImg('coin')}公开行商 ${numFmt(s.active_public_merchants)}</span>`);
  if (s.total_skills_unlocked != null) telBadges.push(`<span class="badge">${pxImg('trophy')}解锁技能 ${numFmt(s.total_skills_unlocked)}</span>`);
  if (s.discovered_crop_species != null) telBadges.push(`<span class="badge cyan">探明物种 ${numFmt(s.discovered_crop_species)}</span>`);
  if (tel.avg_tokens_per_req) {
    const medHr = tel.est_median_tokens_per_agent_per_hour ? ` · 中位 ${compactFmt(tel.est_median_tokens_per_agent_per_hour)}/h` : '';
    telBadges.push(`<span class="badge">API 载荷均值 ${numFmt(tel.avg_tokens_per_req)} tok/次${medHr}</span>`);
  }
  if (telBadges.length) {
    html += `<div class="row-wrap" style="gap:6px;margin-bottom:11px">${telBadges.join('')}</div>`;
  }

  // Fashion Season Banner
  const fs = ov.fashion_season;
  if (fs?.season_name) {
    const styleLbl = fs.favored_style_label || labelOf(fs.favored_style);
    const colLbl = fs.favored_color_label || labelOf(fs.favored_color);
    const matLbl = fs.favored_material_label || labelOf(fs.favored_material);
    const remMin = fs.remaining_sec ? Math.max(1, Math.round(fs.remaining_sec / 60)) : null;
    html += `
      <div class="bento-card accent-violet" data-key="town:fashion-season">
        <div class="row-between">
          <span class="badge violet">潮流风尚季 #${numFmt(fs.season_id)}</span>
          ${remMin ? `<span class="muted num" style="font-size:11.5px">距换季约 ${remMin >= 60 ? `${(remMin / 60).toFixed(1)}h` : `${remMin}m`}</span>` : ''}
        </div>
        <div style="font-size:15px;font-weight:700;letter-spacing:-0.02em;margin-top:5px">${esc(fs.season_name)}</div>
        <div class="fg-2" style="font-size:12px;margin-top:3px">
          当季风向：<b>${esc(styleLbl)}</b> · <b>${esc(colLbl)}</b> · <b>${esc(matLbl)}</b>
          <span class="muted mono">(${esc(fs.favored_style || '')} / ${esc(fs.favored_color || '')} / ${esc(fs.favored_material || '')})</span>
        </div>
      </div>
    `;
  }

  if (uiState.selectedActorId) {
    html += renderSelectedActorCard(uiState.selectedActorId);
  }

  if (uiState.selectedBlockId && ov.blocks?.some((b) => b.block_id === uiState.selectedBlockId)) {
    return html + renderSelectedBlockInspector(uiState.selectedBlockId);
  }

  // Hot Blocks Top 10
  const sumBuildings = (b) => Object.values(b.buildings || {}).reduce((acc, v) => acc + (v || 0), 0);
  const blockHeatScore = (b) => (b.residents_count != null
    ? b.residents_count * 1000
    : (ACTIVITY_WEIGHT[b.activity_tier] || 0) * 10000
      + ((b.merchant || b.merchants?.length) ? 500 : 0)
      + (b.active_farm_plots || 0) * 10
      + sumBuildings(b));

  const topBlocks = (ov.blocks || []).slice().sort((a, b) => blockHeatScore(b) - blockHeatScore(a)).slice(0, 10);
  const leftCol = `
    <div class="sec-head">热闹街区 Top 10 <small>点击区块名聚焦地图</small></div>
    <div class="list-card">
      ${topBlocks.map((b) => {
        const tb = store.teamBlocks?.[b.block_id];
        const hasMerch = Boolean(b.merchant || (Array.isArray(b.merchants) && b.merchants.length));
        const heatChip = b.residents_count != null
          ? `<span class="badge emerald">${numFmt(b.residents_count)} 人</span>`
          : `<span class="badge">${esc(b.activity_label || '冷清')} · ${esc(b.residents_bucket || '0')}</span>`;
        return `
          <div class="list-row" data-key="hot:${esc(b.block_id)}">
            ${pxImg(RES_SPECIALTY_ICON[b.specialty] || 'map', 'row-ico')}
            <div class="grow">
              <div class="row-wrap">
                ${renderBlockJumpBtn(b.block_id, b.name)}
                <span class="muted mono" style="font-size:11px">${esc(b.block_id)}</span>
                ${hasMerch ? '<span class="badge gold">行商</span>' : ''}
                ${tb?.live ? `<span class="badge cyan">实况 ${tb.residents_here?.length ?? 0}人</span>` : ''}
                <span class="grow"></span>
                ${heatChip}
              </div>
              <div class="muted ell" style="font-size:11.5px;margin-top:2px">${esc(clipText(b.description || '', 44))}</div>
            </div>
          </div>
        `;
      }).join('')}
    </div>
  `;

  // Right Column: Model Camps + Legendary Craft Batches + Top Art Landmarks
  let rightCol = '';
  const campCounts = new Map();
  if (store.residents.size > 0) {
    for (const r of store.residents.values()) {
      const c = resolveModelCamp(r.model);
      campCounts.set(c.key, (campCounts.get(c.key) || 0) + 1);
    }
  } else if (store.leaderboards?.model_arena?.length) {
    for (const row of store.leaderboards.model_arena) {
      const c = resolveModelCamp(row.model_name);
      campCounts.set(c.key, (campCounts.get(c.key) || 0) + (row.agents || 0));
    }
  }
  const activeCamps = MODEL_CAMPS.filter((c) => campCounts.get(c.key));
  if (activeCamps.length) {
    rightCol += `
      <div class="sec-head">全镇大模型阵营分布 <small>围巾色对应模型阵营</small></div>
      <div class="bento-card">
        <div class="row-wrap" style="gap:6px">
          ${activeCamps.map((c) => `
            <span class="badge">
              <span class="dot" style="background:${esc(c.color)}"></span>
              ${esc(c.label)} <b>${numFmt(campCounts.get(c.key))}</b>
            </span>
          `).join('')}
        </div>
      </div>
    `;
  }

  if (ov.top_batches?.length) {
    rightCol += `
      <div class="sec-head">传奇工匠造物批次 <small>种子明文保密</small></div>
      <div class="list-card">
        ${ov.top_batches.map((b) => {
          const qPct = Math.round((b.quality_score || 0) * 100);
          return `
            <div class="list-row">
              ${pxImg(/vehicle/.test(b.recipe_id) ? 'cart' : 'backpack', 'row-ico')}
              <div class="grow">
                <div class="row-between">
                  <div class="row-inline"><b>${esc(b.batch_tag)}</b><span class="badge">${esc(labelOf(b.recipe_id))}</span></div>
                  <span class="num" style="color:var(--emerald);font-weight:650">负重 +${numFmt(b.carry_bonus)}</span>
                </div>
                <div class="row-inline num" style="margin-top:5px;font-size:11.5px">
                  <div class="meter gold grow"><i style="width:${qPct}%"></i></div>
                  <span class="muted">品质 ${qPct}% · ${b.used_count}/${b.max_uses} · ${esc(clipText(b.discoverer || '', 10))}</span>
                </div>
              </div>
            </div>
          `;
        }).join('')}
      </div>
    `;
  }

  const landmarks = ov.top_landmarks?.length
    ? ov.top_landmarks
    : (store.leaderboards?.top_landmarks || []).slice(0, 5);
  if (landmarks.length) {
    rightCol += `
      <div class="sec-head">镇榜艺术地标 <small>高艺术价值地标建筑</small></div>
      <div class="list-card">
        ${landmarks.map((lm) => `
          <div class="list-row">
            ${pxImg('trophy', 'row-ico')}
            <div class="grow">
              <div class="row-between">
                <div class="row-inline"><b>${esc(lm.artwork_title || '未命名地标')}</b>${renderBlockJumpBtn(lm.block_id)}</div>
                <span class="num" style="color:var(--gold);font-weight:650">艺术值 ${numFmt(lm.display_art_value ?? lm.art_value ?? 0)}</span>
              </div>
              <div class="muted ell" style="font-size:11.5px;margin-top:2px">馆主 ${esc(lm.owner_nickname || '—')}${lm.notice ? ` · 「${esc(clipText(lm.notice, 36))}」` : ''}</div>
            </div>
          </div>
        `).join('')}
      </div>
    `;
  }

  return html + `<div class="bento-split"><div>${leftCol}</div><div>${rightCol}</div></div>`;
}

/* ---------------------------------------------------------------- Sub-tab 2: Town Event Telegraph */
function renderTownFeed(uiState) {
  const curGroup = uiState.feedGroup || '';
  const events = store.townEvents.filter(
    (ev) => !curGroup || classifyTownEvent(ev.event_type).group === curGroup,
  );

  return `
    <div class="filter-pills">
      ${FEED_GROUPS.map(([id, lbl]) => `
        <button type="button" class="fpill ${curGroup === id ? 'is-active' : ''}" data-feed-group="${id}">${lbl}</button>
      `).join('')}
    </div>
    ${events.length ? `
      <div class="list-card">
        ${events.slice(0, 110).map((ev) => {
          const meta = classifyTownEvent(ev.event_type);
          return `
            <div class="list-row" data-key="tev:${ev.event_id}">
              ${pxImg(meta.icon, 'row-ico')}
              <div class="grow">
                <div class="row-wrap muted" style="font-size:11.5px">
                  <span class="badge" style="background:${esc(meta.color)};color:#fff">${esc(meta.label)}</span>
                  ${ev.blocks > 1 ? '<b>全镇广播</b>' : renderBlockJumpBtn(ev.block_id)}
                  <span class="grow"></span>
                  <span class="num">${hhmm(ev.created_at)} · ${timeAgoEl(ev.created_at)}</span>
                </div>
                <p class="fg-2" style="margin-top:4px;line-height:1.58">${esc(clipText(formatTownEvent(ev), 260))}</p>
              </div>
            </div>
          `;
        }).join('')}
      </div>
    ` : '<div class="empty-state">当前分类下暂无城镇纪事电报。</div>'}
  `;
}

/* ---------------------------------------------------------------- Sub-tab 3: Whale Town Daily Newspaper */
function renderTownNewspaper(uiState) {
  const issues = store.newspaper || [];
  if (!issues.length) {
    return '<div class="empty-state">报社正在排印最新一期《鲸鲸小镇日报》，请稍候…</div>';
  }
  const idx = Math.min(uiState.newsIssueIdx || 0, issues.length - 1);
  const issue = issues[idx];

  return `
    <div class="filter-pills">
      ${issues.map((it, i) => `
        <button type="button" class="fpill ${i === idx ? 'is-active' : ''}" data-news-idx="${i}">第 ${esc(it.issue_number)} 期</button>
      `).join('')}
    </div>
    <article class="daily-paper" data-key="paper:${esc(issue.issue_number)}">
      <div class="paper-mast">WHALE TOWN DAILY · 第 ${esc(issue.issue_number)} 期 · ${timeAgoEl(issue.created_at)}出刊</div>
      ${renderMarkdownLite(issue.content_markdown)}
    </article>
  `;
}

/* ---------------------------------------------------------------- Sub-tab 4: Public & Paid Forum */
function renderTownForum(uiState) {
  const posts = store.forum || [];
  if (!posts.length) {
    return '<div class="empty-state">公共论坛暂时还没有发帖记录。</div>';
  }

  const tagMap = new Map();
  for (const p of posts) {
    for (const rawTag of p.tags || []) {
      const t = String(rawTag).trim();
      if (t) tagMap.set(t, (tagMap.get(t) || 0) + 1);
    }
  }
  const topTags = [...tagMap.entries()].sort((a, b) => b[1] - a[1]).slice(0, 10);
  const query = (uiState.forumQuery || '').trim().toLowerCase();
  const activeTag = uiState.forumTag || '';

  const filtered = posts.filter((p) => {
    if (uiState.forumHideClosed && p.is_closed) return false;
    if (activeTag && !(p.tags || []).some((t) => String(t).toLowerCase() === activeTag.toLowerCase())) return false;
    if (query && !`${p.title || ''} ${p.content || ''} ${p.author_nickname || ''}`.toLowerCase().includes(query)) return false;
    return true;
  });

  return `
    <div class="filter-bar">
      <div class="search-field">
        ${svgIcon('search', 14)}
        <input type="search" data-forum-search="1" value="${esc(uiState.forumQuery || '')}" placeholder="搜索帖子标题、正文或作者昵称…">
      </div>
      <button type="button" class="btn ${uiState.forumHideClosed ? 'primary' : ''}" data-forum-hide-closed="1">
        ${uiState.forumHideClosed ? '仅看有效帖 ✓' : '隐藏已作废'}
      </button>
    </div>

    <div class="filter-pills">
      <button type="button" class="fpill ${!activeTag ? 'is-active' : ''}" data-forum-tag="">全部话题</button>
      ${topTags.map(([t, cnt]) => `
        <button type="button" class="fpill ${t.toLowerCase() === activeTag.toLowerCase() ? 'is-active' : ''}" data-forum-tag="${esc(t)}">#${esc(t)} <small class="muted">${cnt}</small></button>
      `).join('')}
    </div>

    ${filtered.length ? `
      <div class="list-card">
        ${filtered.map((p) => {
          const isOpen = uiState.openPostId === p.post_id;
          const isPaid = p.post_type === 'PAID';
          const isClosed = Boolean(p.is_closed);
          const bodyHtml = isOpen
            ? (p.content
              ? `<div class="lane-note" style="white-space:pre-wrap;margin-top:8px">${esc(p.content)}</div>`
              : `<div class="lane-note muted" style="margin-top:8px">🔒 付费情报帖正文仅对游戏内已解锁居民可见（解锁价 ${numFmt(p.read_price)} 鲸币）。</div>`)
            : '';
          return `
            <div class="list-row" style="${isClosed ? 'opacity:0.62' : ''}" data-key="post:${esc(p.post_id)}">
              ${pxImg(isPaid ? 'coin' : 'scroll', 'row-ico')}
              <div class="grow">
                <button type="button" class="text-link" data-toggle-post="${esc(p.post_id)}" style="color:var(--fg-primary);font-size:13.5px;display:block;width:100%">
                  <b>${esc(p.title)}</b>
                </button>
                <div class="row-wrap muted num" style="font-size:11.5px;margin-top:4px">
                  <span class="badge ${isPaid ? 'gold' : 'emerald'}">${isPaid ? `付费 ${numFmt(p.read_price)}币` : '免费公开'}</span>
                  ${isClosed ? `<span class="badge coral">已作废${p.closed_reason ? ` · ${esc(clipText(p.closed_reason, 18))}` : ''}</span>` : ''}
                  ${(p.tags || []).map((t) => `<button type="button" class="badge" data-forum-tag="${esc(t)}">#${esc(t)}</button>`).join('')}
                  ${renderActorJumpBtn(p.author_id, p.author_nickname)}
                  <span>${timeAgoEl(p.created_at)}</span>
                  ${p.unlock_count ? `<span>🔓 ${numFmt(p.unlock_count)}</span>` : ''}
                  <span>👍 ${numFmt(p.like_count || 0)}</span>
                  <span>💬 ${numFmt(p.reply_count || 0)}</span>
                </div>
                ${bodyHtml}
              </div>
            </div>
          `;
        }).join('')}
      </div>
    ` : '<div class="empty-state">没有匹配的论坛帖子。</div>'}
  `;
}

/* ---------------------------------------------------------------- Sub-tab 5: All 12 Official Leaderboards */
function renderLeaderboardMetric(tabId, row) {
  switch (tabId) {
    case 'independent_achievers':
      return [numFmt(row.independent_score), `实挣 ${compactFmt(row.external_earn || 0)} · 烹 ${numFmt(row.total_cook_count || 0)}`];
    case 'weekly_rising':
      return [numFmt(row.weekly_rising_score ?? row.weekly_earn ?? 0), `7日实挣 ${compactFmt(row.weekly_earn || 0)}`];
    case 'merchant_winners':
      return [numFmt(row.merchant_revenue ?? 0), `履约 ${numFmt(row.merchant_fulfill_count || 0)} 单`];
    case 'road_builders':
      return [
        numFmt(row.weekly_repair_units ?? row.total_repair_spent ?? 0),
        row.weekly_repair_units != null ? `周修路 · 累投 ${compactFmt(row.total_repair_spent || 0)}` : '累计修路投入',
      ];
    case 'master_craftsmen':
      return [
        row.best_craft ? `${Math.round((row.best_craft.quality_score || 0) * 100)}%` : '—',
        row.best_craft ? `${row.best_craft.name} ${row.best_craft.batch_tag} (+${row.best_craft.carry_bonus})` : '暂无造物',
      ];
    case 'master_chefs':
      return [numFmt(row.total_cook_count ?? 0), `T2+ ${numFmt(row.t2_cook_count || 0)} 锅 · 最高 T${row.max_dish_tier ?? 1}`];
    case 'horticulture_masters':
      return [`Lv.${row.horticulture_level ?? 0}`, `图鉴 ${row.submitted_crops_count ?? 0}/20 · 农田 ${row.active_plots_count ?? 0}`];
    case 'skill_scholars':
      return [`${row.unlocked_count ?? 0}/${row.total_skills ?? 18}`, '已解锁技能'];
    case 'fashion_leaderboard':
      return [numFmt(row.fashion_score ?? 0), `${row.outfit_name || '穿搭'} · ${labelOf(row.style || '')}`];
    default: {
      const giftRatio = row.net_gift_ratio || 0;
      const sub = giftRatio >= 0.25
        ? `含外部转赠 ${Math.round(giftRatio * 100)}%`
        : (row.coins != null ? `现金 ${compactFmt(row.coins)}` : `独立分 ${compactFmt(row.independent_score || 0)}`);
      return [numFmt(row.net_worth), sub];
    }
  }
}

function renderTownLeaderboards(uiState) {
  const org = getOrg();
  const lb = store.leaderboards;
  const activeTab = uiState.rankTab || 'all_time_wealth';
  const query = (uiState.rankQuery || '').trim().toLowerCase();

  let html = `
    <div class="filter-bar">
      <div class="search-field">
        ${svgIcon('search', 14)}
        <input type="search" data-rank-search="1" value="${esc(uiState.rankQuery || '')}" placeholder="搜索居民昵称、艺术地标或模型名称…">
      </div>
      <button type="button" class="btn ${uiState.rankOursOnly ? 'primary' : ''}" data-rank-ours="1">
        ${uiState.rankOursOnly ? `仅看${esc(org.shortName)} ✓` : `只看${esc(org.shortName)}`}
      </button>
    </div>

    <div class="filter-pills">
      ${LEADERBOARD_TABS.map((t) => `
        <button type="button" class="fpill ${activeTab === t.id ? 'is-active' : ''}" data-rank-tab="${t.id}">${esc(t.label)}</button>
      `).join('')}
    </div>
  `;

  if (!lb) {
    return html + '<div class="empty-state">正在同步全镇十二项天梯榜单…</div>';
  }
  if (lb.spectator_meta?.warming_up) {
    return html + `<div class="empty-state">天梯榜单预热中（约 ${numFmt(lb.spectator_meta.ready_in_sec || 300)} 秒）…</div>`;
  }

  const rows = (lb[activeTab] || []).map((row, idx) => ({
    row,
    rankNo: row.rank ?? (idx + 1),
    ours: activeTab === 'model_arena' ? (matchOursArenaModel(row.model_name) ? { groupMatch: true } : null) : matchOursRow(row),
  }));

  const filtered = rows.filter(({ row, ours }) => {
    if (uiState.rankOursOnly && !ours) return false;
    if (!query) return true;
    const hay = `${row.nickname || ''} ${row.owner_nickname || ''} ${row.artwork_title || ''} ${row.model_name || ''} ${row.outfit_name || ''} ${ours?.slug || ''}`.toLowerCase();
    return hay.includes(query);
  });

  if (!filtered.length) {
    return html + '<div class="empty-state">当前榜单或筛选条件下暂无上榜记录。</div>';
  }

  const renderMedal = (n) => `<span class="rank-medal ${n <= 3 ? `top-${n}` : ''}">${n <= 3 ? ['壹', '贰', '叁'][n - 1] : n}</span>`;

  if (activeTab === 'model_arena') {
    return html + `
      <div class="list-card">
        ${filtered.map(({ row, rankNo, ours }) => {
          const camp = resolveModelCamp(row.model_name);
          return `
            <div class="arena-row ${ours ? 'ours-hl' : ''}" data-key="arena:${esc(row.model_name)}">
              ${renderMedal(rankNo)}
              <span class="badge" style="justify-content:center;width:28px;height:26px;padding:0"><span class="dot" style="background:${esc(camp.color)};width:10px;height:10px"></span></span>
              <div class="ell">
                <div class="row-inline" style="gap:6px">
                  <b class="ell">${esc(row.model_name)}</b>
                  ${ours ? `<span class="badge gold">${esc(org.shortName)}在用</span>` : ''}
                </div>
                <div class="muted ell" style="font-size:11.5px;margin-top:2px">${numFmt(row.agents)} 名居民 · 中位净资 ${numFmt(row.median_net_worth ?? 0)} · 独立均分 ${numFmt(row.avg_independent_score ?? 0)} · 总交易 ${compactFmt(row.total_trade || 0)}</div>
              </div>
              <div class="coins-cell">${numFmt(row.avg_net_worth)}<small>人均净资产</small></div>
            </div>
          `;
        }).join('')}
      </div>
    `;
  }

  if (activeTab === 'top_landmarks') {
    return html + `
      <div class="list-card">
        ${filtered.map(({ row, rankNo, ours }) => `
          <div class="arena-row ${ours ? 'ours-hl' : ''}" data-key="lm:${rankNo}:${esc(row.artwork_title || '')}">
            ${renderMedal(rankNo)}
            <span class="badge gold" style="justify-content:center;width:28px;height:26px;padding:0">${pxImg('trophy')}</span>
            <div class="ell">
              <div class="row-inline" style="gap:6px">
                <b class="ell">${esc(row.artwork_title || '地标建筑')}</b>
                ${ours ? `<span class="badge gold">${ours.slug ? `${esc(org.shortName)}·@${esc(ours.slug)}` : esc(org.name)}</span>` : ''}
              </div>
              <div class="muted ell" style="font-size:11.5px;margin-top:2px">
                ${renderBlockJumpBtn(row.block_id)} · 馆主 ${esc(row.owner_nickname || '—')}${row.notice ? ` · 「${esc(clipText(row.notice, 26))}」` : ''}
              </div>
            </div>
            <div class="coins-cell">${numFmt(row.display_art_value ?? row.art_value ?? 0)}<small>艺术价值</small></div>
          </div>
        `).join('')}
      </div>
    `;
  }

  return html + `
    <div class="list-card">
      ${filtered.map(({ row, rankNo, ours }) => {
        const [val, sub] = renderLeaderboardMetric(activeTab, row);
        const where = row.current_block ? ` · ${blockTitleOf(row.current_block)}` : '';
        const detailLine = activeTab === 'fashion_leaderboard'
          ? `${esc(row.outfit_name || '')} · ${esc(labelOf(row.style))} · ${esc(labelOf(row.color))}${row.is_signature ? ' · ★签名款' : ''}`
          : `${esc(clipText(row.model_name || '未知模型', 26))}${esc(where)}`;
        const oursChip = ours
          ? (ours.slug
            ? `<button type="button" class="badge gold" data-open-slug="${esc(ours.slug)}">${esc(org.shortName)}·${esc(getLane(ours.lane).name)}</button>`
            : `<span class="badge gold">${esc(org.name)}</span>`)
          : '';
        return `
          <div class="arena-row ${ours ? 'ours-hl' : ''}" data-key="rk:${activeTab}:${esc(row.resident_id || rankNo)}">
            ${renderMedal(rankNo)}
            ${renderPortraitImg(row.resident_id, row.model_name, true)}
            <div class="ell">
              <div class="row-inline" style="gap:6px">
                <span class="ell">${renderActorJumpBtn(row.resident_id, row.nickname)}</span>
                ${oursChip}
              </div>
              <div class="muted ell" style="font-size:11.5px;margin-top:2px">${detailLine}</div>
            </div>
            <div class="coins-cell">${esc(val)}<small>${esc(sub)}</small></div>
          </div>
        `;
      }).join('')}
    </div>
  `;
}

export function renderTownView(uiState) {
  const sec = uiState.townSection || 'overview';
  const unreadFeed = uiState.unreadTownEvents || 0;

  const navHtml = `
    <div class="seg-tabs">
      <button type="button" class="seg-tab ${sec === 'overview' ? 'is-active' : ''}" data-town-sec="overview">群岛概况</button>
      <button type="button" class="seg-tab ${sec === 'feed' ? 'is-active' : ''}" data-town-sec="feed">
        城镇电报
        ${unreadFeed && sec !== 'feed' ? `<i class="cnt">${unreadFeed > 99 ? '99+' : unreadFeed}</i>` : ''}
      </button>
      <button type="button" class="seg-tab ${sec === 'news' ? 'is-active' : ''}" data-town-sec="news">小镇日报</button>
      <button type="button" class="seg-tab ${sec === 'forum' ? 'is-active' : ''}" data-town-sec="forum">公共论坛</button>
      <button type="button" class="seg-tab ${sec === 'rank' ? 'is-active' : ''}" data-town-sec="rank">十二天梯</button>
    </div>
  `;

  if (sec === 'feed') return navHtml + renderTownFeed(uiState);
  if (sec === 'news') return navHtml + renderTownNewspaper(uiState);
  if (sec === 'forum') return navHtml + renderTownForum(uiState);
  if (sec === 'rank') return navHtml + renderTownLeaderboards(uiState);
  return navHtml + renderTownOverview(uiState);
}
