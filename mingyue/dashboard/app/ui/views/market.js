// View 5: Town Market & Persistent Hi-DPI Candlestick Chart + Real-Time Sentinel Order Tape.
import {
  esc,
  numFmt,
  compactFmt,
  priceFmt,
  pctFmt,
  mmddhhmm,
  labelOf,
  labelWithQuality,
  clampVal,
} from '../../catalog.js';
import {
  store,
  getOrg,
  getGridMeta,
  fetchMarketSummary,
  fetchMarketKline,
} from '../../store.js';
import { svgIcon, timeAgoEl } from '../dom.js';

const SOURCE_FILTERS = [
  ['ALL', '全部成交'],
  ['TRADE_POST', '挂单亭'],
  ['MERCHANT', '行商交割'],
];

const CATEGORY_FILTERS = [
  ['', '全品种'],
  ['RESOURCE', '基础资源'],
  ['MATERIAL', '橡胶材料'],
  ['CROP', '农产作物'],
  ['DISH', '风味料理'],
  ['EQUIPMENT', '工具装备'],
];

const KLINE_INTERVALS = ['15m', '1h', '4h', '1d'];

const QUALITY_FILTERS = [
  ['ALL', '全品质'],
  ['NORMAL', '普通'],
  ['FINE', '优良'],
  ['RARE', '珍品'],
];

const SORT_MODES = [
  ['turnover', '成交额'],
  ['change', '涨跌幅'],
  ['volume', '成交量'],
];

const FALLBACK_CODES = [
  'ORE',
  'SALT',
  'WOOD',
  'FRUIT',
  'RUBBER',
  'ROASTED_POTATO',
  'FIELD_BREAD',
  'large_backpack',
];

function resolveTownId() {
  return store.overview?.town?.town_id || store.overview?.town_id || 'A';
}

function readCachedSummary(uiState) {
  const qs = new URLSearchParams({
    town_id: resolveTownId(),
    source: uiState.mktSource || 'ALL',
  });
  if (uiState.mktCategory) qs.set('category', uiState.mktCategory);
  return store.marketSummaries.get(qs.toString())?.data || null;
}

function readCachedKline(uiState) {
  const qs = new URLSearchParams({
    town_id: resolveTownId(),
    item_code: uiState.mktItem || 'ORE',
    quality_tier: uiState.mktQuality || 'ALL',
    interval: uiState.mktInterval || '1h',
    limit: '120',
    source: uiState.mktSource || 'ALL',
  });
  return store.marketKlines.get(qs.toString())?.data || null;
}

export function ensureMarketData(uiState, { force = false } = {}) {
  const townId = resolveTownId();
  const source = uiState.mktSource || 'ALL';
  const category = uiState.mktCategory || '';
  const itemCode = uiState.mktItem || 'ORE';
  const qualityTier = uiState.mktQuality || 'ALL';
  const interval = uiState.mktInterval || '1h';

  fetchMarketSummary({ townId, source, category }, { force })
    .then((summary) => {
      const list = summary?.items || [];
      if (list.length && !list.some((x) => x.item_code === uiState.mktItem)) {
        uiState.mktItem = list[0].item_code;
        fetchMarketKline(
          { townId, itemCode: uiState.mktItem, qualityTier, interval, source },
          { force },
        ).catch(() => {});
      }
    })
    .catch(() => {});

  fetchMarketKline({ townId, itemCode, qualityTier, interval, source }, { force }).catch(() => {});
}

function renderSparkline(points, changePct = 0) {
  const nums = Array.isArray(points) ? points.map(Number).filter(Number.isFinite) : [];
  if (nums.length < 2) {
    return '<svg class="spark-svg" viewBox="0 0 72 24" aria-hidden="true"></svg>';
  }
  const low = Math.min(...nums);
  const high = Math.max(...nums);
  const span = high - low || 1;
  const w = 72;
  const h = 24;
  const pad = 2.5;
  const poly = nums
    .map((v, idx) => {
      const x = pad + (idx / (nums.length - 1)) * (w - pad * 2);
      const y = h - pad - ((v - low) / span) * (h - pad * 2);
      return `${x.toFixed(1)},${y.toFixed(1)}`;
    })
    .join(' ');
  const stroke = changePct > 0.05 ? 'var(--up)' : changePct < -0.05 ? 'var(--down)' : 'var(--fg-muted)';
  return `<svg class="spark-svg" viewBox="0 0 ${w} ${h}" aria-hidden="true"><polyline fill="none" stroke="${stroke}" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" points="${poly}"/></svg>`;
}

function formatOhlcBar(candle) {
  if (!candle) {
    return '<span class="muted">当前时间周期暂无公开成交柱</span>';
  }
  const chgVal = candle.o ? ((candle.c - candle.o) / candle.o) * 100 : 0;
  const chg = pctFmt(chgVal);
  const col = chg.dir === 'up' ? 'var(--up)' : chg.dir === 'down' ? 'var(--down)' : 'var(--fg-primary)';
  return `
    <span><b>${esc(mmddhhmm(candle.t))}</b></span>
    <span>开 <b>${priceFmt(candle.o)}</b></span>
    <span>高 <b>${priceFmt(candle.h)}</b></span>
    <span>低 <b>${priceFmt(candle.l)}</b></span>
    <span>收 <b style="color:${col}">${priceFmt(candle.c)} (${chg.text})</b></span>
    <span>量 <b>${numFmt(candle.v)}</b> · ${numFmt(candle.trades || 0)}笔${candle.vwap != null ? ` · 均 ${priceFmt(candle.vwap)}` : ''}</span>
  `;
}

function renderLiveSentinelMarkets(liveMarkets) {
  const org = getOrg();
  const { plazaId } = getGridMeta();
  const entries = Object.entries(liveMarkets || {}).sort(
    (a, b) => (b[1]?.updated_at || 0) - (a[1]?.updated_at || 0),
  );

  if (!entries.length) {
    return `
      <div class="empty-state">
        当前尚未捕获到实时求购挂单或行商盘口。<br>
        <span class="muted">当 ${esc(org.shortName)} 在 ${esc(plazaId)} 中心广场或各集市区块有醒号驻守时，哨兵程序会自动回传零延迟求购单与在场行商。</span>
      </div>
    `;
  }

  return `
    <div class="muted" style="font-size:12px;margin-bottom:10px">
      以下由 ${esc(org.shortName)} 在岗醒号于各区块实时扫描回传（<b>零延迟实况</b>，区别于观战端公开延迟统计）：
    </div>
    <div class="bento-cards">
      ${entries.map(([bid, snap]) => {
        const buys = snap.buys || [];
        const merchants = snap.merchants || [];
        return `
          <div class="bento-card" data-key="live-mkt:${esc(bid)}">
            <div class="row-between">
              <div class="row-inline">
                <button type="button" class="text-link mono" data-focus-block="${esc(bid)}"><b>区块 @${esc(bid)}</b></button>
                ${snap.via ? `<span class="badge cyan">哨兵 @${esc(snap.via)}</span>` : ''}
              </div>
              <span class="muted" style="font-size:11.5px">${timeAgoEl(snap.updated_at)}</span>
            </div>

            ${merchants.length ? `
              <div style="margin-top:9px">
                <div class="muted" style="font-size:11px;margin-bottom:4px">在场收购行商 (${merchants.length})</div>
                ${merchants.map((mc) => `
                  <div class="lane-note" style="margin-top:4px">
                    <span class="badge gold">行商</span>
                    <b>${esc(mc.merchant_name || mc.id || '行商')}</b>
                    收购 <b>${esc(labelWithQuality(mc.item || mc.item_code, mc.min_quality))}</b>
                    ×<span class="num">${numFmt(mc.qty ?? mc.quantity ?? 0)}</span>
                    · 第 ${mc.round ?? mc.round_no ?? 1} 轮 · ${esc(labelOf(mc.status))}
                    ${mc.bidding_sec ? `（余 ${mc.bidding_sec}s）` : ''}
                  </div>
                `).join('')}
              </div>
            ` : ''}

            <div style="margin-top:10px">
              <div class="muted" style="font-size:11px;margin-bottom:4px">自助挂单亭求购单 (${buys.length})</div>
              ${buys.length ? `
                <div class="table-scroll">
                  <table class="data-table">
                    <thead>
                      <tr>
                        <th>求购标的</th>
                        <th class="num-r">数量</th>
                        <th class="num-r">总价 / 单价</th>
                        <th>状态</th>
                      </tr>
                    </thead>
                    <tbody>
                      ${buys.map((b) => {
                        const name = b.goods
                          ? labelWithQuality(b.goods, b.quality)
                          : labelOf(b.resource || b.item_code || b.side);
                        const qty = Math.max(1, Number(b.qty ?? b.quantity ?? 1));
                        const total = Number(b.price ?? b.price_coins ?? 0);
                        const unit = (total / qty).toFixed(1);
                        const locked = Boolean(b.reserved_for || b.reserved_for_resident_id);
                        return `
                          <tr>
                            <td>
                              <b>${esc(name)}</b>
                              ${b.seller_nickname || b.seller ? `<div class="muted" style="font-size:10.5px">${esc(b.seller_nickname || b.seller)}</div>` : ''}
                            </td>
                            <td class="num-r">${numFmt(qty)}</td>
                            <td class="num-r">
                              <b>${numFmt(total)}</b>
                              <div class="muted" style="font-size:10.5px">${unit}/单位</div>
                            </td>
                            <td>${locked ? '<span class="badge amber">定向锁单</span>' : '<span class="badge emerald">公开可吃</span>'}</td>
                          </tr>
                        `;
                      }).join('')}
                    </tbody>
                  </table>
                </div>
              ` : '<div class="muted" style="font-size:12px">当前暂无求购挂单</div>'}
            </div>
          </div>
        `;
      }).join('')}
    </div>
  `;
}

export function renderMarketView(uiState) {
  const org = getOrg();
  const liveMarkets = store.team?.markets || {};
  const liveTotal = Object.values(liveMarkets).reduce(
    (sum, m) => sum + (m.buys?.length || 0) + (m.merchants?.length || 0),
    0,
  );
  const mode = uiState.mktMode || 'official';

  let html = `
    <div class="row-between" style="margin-bottom:4px">
      <div class="seg-tabs" style="margin-bottom:8px">
        <button type="button" class="seg-tab ${mode === 'official' ? 'is-active' : ''}" data-mkt-mode="official">全镇公开行情 & K 线</button>
        <button type="button" class="seg-tab ${mode === 'live' ? 'is-active' : ''}" data-mkt-mode="live">
          ${esc(org.shortName)}实况盘口
          ${liveTotal ? `<i class="cnt">${liveTotal}</i>` : ''}
        </button>
      </div>
      <button type="button" class="btn" data-mkt-refresh="1" style="margin-bottom:8px">刷新行情</button>
    </div>
  `;

  if (mode === 'live') {
    return html + renderLiveSentinelMarkets(liveMarkets);
  }

  const summary = readCachedSummary(uiState);
  const kline = readCachedKline(uiState);
  const meta = summary?.spectator_meta || kline?.spectator_meta || store.spectatorMeta || {};
  const delayMin = meta.delay_sec ? Math.round(meta.delay_sec / 60) : 0;
  const catCounts = summary?.catalog_counts || {};

  html += `
    <div class="row-between" style="margin-bottom:8px">
      <div class="filter-pills" style="margin:0">
        ${SOURCE_FILTERS.map(([id, lbl]) => `
          <button type="button" class="fpill ${(uiState.mktSource || 'ALL') === id ? 'is-active' : ''}" data-mkt-src="${id}">${lbl}</button>
        `).join('')}
      </div>
      <span class="muted" style="font-size:11.5px">${delayMin > 0 ? `反外挂延迟 ${delayMin}m · 公开成交统计` : '公开成交统计'}</span>
    </div>

    <div class="filter-pills">
      ${CATEGORY_FILTERS.map(([id, lbl]) => {
        const cnt = id && catCounts[id] ? ` ${catCounts[id]}` : '';
        return `<button type="button" class="fpill ${(uiState.mktCategory || '') === id ? 'is-active' : ''}" data-mkt-cat="${id}">${lbl}${cnt}</button>`;
      }).join('')}
    </div>
  `;

  const items = (summary?.items || []).slice();
  const activeCode = uiState.mktItem || items[0]?.item_code || 'ORE';
  const activeItem = items.find((it) => it.item_code === activeCode) || null;
  const candles = kline?.candles || [];
  const latestCandle = candles[candles.length - 1] || null;
  const titleName = activeItem?.name || labelOf(kline?.name || activeCode);
  const chg = pctFmt(activeItem?.change_24h_pct);

  const klineCol = `
    <div class="bento-card" data-key="mkt:kline-card">
      <div class="row-between">
        <div class="row-wrap">
          <b style="font-size:15px;letter-spacing:-0.02em">${esc(titleName)}</b>
          <span class="badge mono">${esc(activeCode)}</span>
          <span class="badge cyan">${esc(labelOf(uiState.mktQuality || 'ALL'))}</span>
        </div>
        <div class="seg-tabs" style="margin:0">
          ${KLINE_INTERVALS.map((iv) => `
            <button type="button" class="seg-tab ${(uiState.mktInterval || '1h') === iv ? 'is-active' : ''}" data-mkt-iv="${iv}">${iv}</button>
          `).join('')}
        </div>
      </div>

      <div class="filter-pills" style="margin-top:8px;margin-bottom:8px">
        ${QUALITY_FILTERS.map(([qCode, qLbl]) => `
          <button type="button" class="fpill ${(uiState.mktQuality || 'ALL') === qCode ? 'is-active' : ''}" data-mkt-q="${qCode}">${qLbl}</button>
        `).join('')}
      </div>

      ${!summary ? `
        <div class="filter-pills" style="margin-bottom:8px">
          ${FALLBACK_CODES.map((code) => `
            <button type="button" class="fpill ${activeCode === code ? 'is-active' : ''}" data-mkt-item="${code}">${esc(labelOf(code))}</button>
          `).join('')}
        </div>
      ` : ''}

      ${activeItem ? `
        <div class="kline-hero">
          <span class="last-p">${priceFmt(activeItem.last_price)}</span>
          <span class="chg-badge ${chg.dir}">${chg.text}</span>
          <span class="muted" style="font-size:12px">
            24h 高 <b class="fg-2">${priceFmt(activeItem.high_24h)}</b> ·
            低 <b class="fg-2">${priceFmt(activeItem.low_24h)}</b> ·
            额 <b class="fg-2">${compactFmt(activeItem.turnover_24h)}</b>
          </span>
        </div>
      ` : ''}

      <div id="kline-ohlc" class="kline-ohlc-bar" data-key="mkt:ohlc-bar">${formatOhlcBar(latestCandle)}</div>

      <div class="kline-stage" data-preserve-canvas="kline" data-key="mkt:kline-stage">
        <canvas id="kline-canvas"></canvas>
      </div>

      <div class="row-wrap muted" style="font-size:11px;margin-top:8px">
        <span><b style="color:var(--up)">■</b> 阳线</span>
        <span><b style="color:var(--down)">■</b> 阴线</span>
        <span><b style="color:#f0b15d">━</b> MA5</span>
        <span><b style="color:#68b8e8">━</b> MA10</span>
        <span class="grow"></span>
        <span>悬停或滑动查看单根成交明细</span>
      </div>
    </div>
  `;

  const query = (uiState.mktQuery || '').trim().toLowerCase();
  const sortMode = uiState.mktSort || 'turnover';
  const filteredItems = items
    .filter((it) => (
      !query
      || String(it.name || '').toLowerCase().includes(query)
      || String(labelOf(it.item_code)).toLowerCase().includes(query)
      || String(it.item_code || '').toLowerCase().includes(query)
    ))
    .sort((a, b) => {
      if (sortMode === 'change') return (b.change_24h_pct || 0) - (a.change_24h_pct || 0);
      if (sortMode === 'volume') return (b.volume_24h || 0) - (a.volume_24h || 0);
      return (b.turnover_24h || 0) - (a.turnover_24h || 0);
    });

  let tickerBody = '';
  if (!summary) {
    tickerBody = store.marketSummaryError
      ? `
        <div class="empty-state">
          24h 成交榜单暂未就绪（${esc(store.marketSummaryError)}）。<br>
          <span class="muted">左侧 K 线可直接切换品种查看。</span>
          <div style="margin-top:8px"><button type="button" class="btn primary" data-mkt-refresh="1">重试拉取</button></div>
        </div>
      `
      : '<div class="empty-state">正在同步全镇 24h 成交行情榜单…</div>';
  } else if (!filteredItems.length) {
    tickerBody = '<div class="empty-state">当前分类或搜索词下暂无成交品种。</div>';
  } else {
    tickerBody = `
      <div class="ticker-list">
        ${filteredItems.map((it) => {
          const itemChg = pctFmt(it.change_24h_pct);
          const qBadge = it.quality_tier && it.quality_tier !== 'NORMAL' && it.quality_tier !== 'ALL'
            ? `<span class="badge ${it.quality_tier === 'RARE' ? 'gold' : 'emerald'}" style="padding:0 5px;font-size:10.5px">${esc(labelOf(it.quality_tier))}</span>`
            : '';
          return `
            <div class="ticker-item ${it.item_code === activeCode ? 'is-selected' : ''}" data-mkt-item="${esc(it.item_code)}" data-key="tk:${esc(it.item_code)}">
              <div class="ell">
                <div class="row-inline" style="gap:5px"><b>${esc(it.name || labelOf(it.item_code))}</b>${qBadge}</div>
                <div class="muted ell" style="font-size:11px">${esc(it.item_code)} · 量 ${compactFmt(it.volume_24h)} · 额 ${compactFmt(it.turnover_24h)}</div>
              </div>
              ${renderSparkline(it.sparkline, it.change_24h_pct)}
              <div style="text-align:right">
                <div style="font-weight:700;font-size:13px">${priceFmt(it.last_price)}</div>
                <span class="chg-badge ${itemChg.dir}" style="font-size:10.5px">${itemChg.text}</span>
              </div>
            </div>
          `;
        }).join('')}
      </div>
    `;
  }

  const listCol = `
    <div>
      <div class="sec-head" style="margin-top:0">24h 成交活跃榜 <small>${summary ? `${filteredItems.length} 个品种` : '加载中…'}</small></div>
      <div class="filter-bar">
        <div class="search-field">
          ${svgIcon('search', 14)}
          <input type="search" data-mkt-search="1" value="${esc(uiState.mktQuery || '')}" placeholder="搜索品种名称或英文代码…">
        </div>
        <div class="seg-tabs" style="margin:0">
          ${SORT_MODES.map(([id, lbl]) => `
            <button type="button" class="seg-tab ${sortMode === id ? 'is-active' : ''}" data-mkt-sort="${id}">${lbl}</button>
          `).join('')}
        </div>
      </div>
      ${tickerBody}
    </div>
  `;

  return html + `<div class="bento-split"><div>${klineCol}</div><div>${listCol}</div></div>`;
}

/* ================================================================ Persistent Single-Canvas Hi-DPI Candlestick Engine */
let klineHoverIndex = -1;
let lastKlineRenderSig = '';

function resolveThemeChartPalette() {
  const styles = getComputedStyle(document.documentElement);
  return {
    bg: styles.getPropertyValue('--bg-card-alt').trim() || '#141c28',
    grid: styles.getPropertyValue('--border-subtle').trim() || 'rgba(148,168,196,0.12)',
    muted: styles.getPropertyValue('--fg-muted').trim() || '#6c7c93',
    text: styles.getPropertyValue('--fg-primary').trim() || '#ebf0f7',
    up: styles.getPropertyValue('--up').trim() || '#34c78a',
    down: styles.getPropertyValue('--down').trim() || '#ef6461',
  };
}

function computeMovingAverage(candles, period) {
  const out = new Array(candles.length).fill(null);
  let rolling = 0;
  for (let i = 0; i < candles.length; i++) {
    rolling += Number(candles[i].c || 0);
    if (i >= period) rolling -= Number(candles[i - period].c || 0);
    if (i >= period - 1) out[i] = rolling / period;
  }
  return out;
}

export function mountOrUpdateKline(uiState, { forceRedraw = false } = {}) {
  if ((uiState.mktMode || 'official') !== 'official') return;
  const canvas = document.getElementById('kline-canvas');
  if (!(canvas instanceof HTMLCanvasElement)) return;

  const rect = canvas.getBoundingClientRect();
  if (rect.width < 24 || rect.height < 24) return;

  const kline = readCachedKline(uiState);
  const candles = kline?.candles || [];
  const lastC = candles[candles.length - 1];
  const dpr = clampVal(window.devicePixelRatio || 1, 1, 2.5);
  const W = Math.round(rect.width);
  const H = Math.round(rect.height);
  const themeKey = document.documentElement.dataset.theme || 'auto';
  const darkPref = window.matchMedia?.('(prefers-color-scheme: light)').matches ? 'L' : 'D';
  const sig = [
    `${W}x${H}@${dpr}`,
    `${themeKey}:${darkPref}`,
    uiState.mktItem || 'ORE',
    uiState.mktQuality || 'ALL',
    uiState.mktInterval || '1h',
    uiState.mktSource || 'ALL',
    candles.length,
    lastC ? `${lastC.t}:${lastC.c}:${lastC.h}:${lastC.l}:${lastC.v}` : 'empty',
  ].join('|');

  // Bind pointer crosshair handlers strictly ONCE on the persistent canvas node
  if (!canvas._klineBound) {
    canvas._klineBound = true;
    const handlePointer = (clientX) => {
      const stateRef = canvas._klineMeta;
      if (!stateRef || !stateRef.candles.length) return;
      const r = canvas.getBoundingClientRect();
      const localX = clientX - r.left;
      const { padL, plotW, candles: list } = stateRef;
      const idx = clampVal(
        Math.floor(((localX - padL) / Math.max(1, plotW)) * list.length),
        0,
        list.length - 1,
      );
      if (idx !== klineHoverIndex) {
        klineHoverIndex = idx;
        drawKlineFrame(canvas, list, klineHoverIndex);
        const bar = document.getElementById('kline-ohlc');
        if (bar) bar.innerHTML = formatOhlcBar(list[idx]);
      }
    };

    canvas.addEventListener('pointermove', (e) => handlePointer(e.clientX));
    canvas.addEventListener('pointerdown', (e) => {
      if (e.pointerType !== 'mouse') handlePointer(e.clientX);
    });
    canvas.addEventListener('pointerleave', () => {
      if (klineHoverIndex === -1) return;
      klineHoverIndex = -1;
      const list = canvas._klineMeta?.candles || [];
      drawKlineFrame(canvas, list, -1);
      const bar = document.getElementById('kline-ohlc');
      if (bar) bar.innerHTML = formatOhlcBar(list[list.length - 1] || null);
    });
  }

  if (!forceRedraw && sig === lastKlineRenderSig && klineHoverIndex === -1) {
    return;
  }
  lastKlineRenderSig = sig;
  klineHoverIndex = -1;

  const targetPw = Math.round(W * dpr);
  const targetPh = Math.round(H * dpr);
  if (canvas.width !== targetPw || canvas.height !== targetPh) {
    canvas.width = targetPw;
    canvas.height = targetPh;
  }

  drawKlineFrame(canvas, candles, -1, W, H, dpr);
}

function drawKlineFrame(canvas, candles, hoverIdx, wArg, hArg, dprArg) {
  const rect = canvas.getBoundingClientRect();
  const W = wArg || Math.round(rect.width);
  const H = hArg || Math.round(rect.height);
  const dpr = dprArg || clampVal(window.devicePixelRatio || 1, 1, 2.5);
  if (W < 24 || H < 24) return;

  const ctx = canvas._ctx2d || (canvas._ctx2d = canvas.getContext('2d', { alpha: false }));
  const pal = resolveThemeChartPalette();

  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.fillStyle = pal.bg;
  ctx.fillRect(0, 0, W, H);

  const padL = 10;
  const padR = 54;
  const padT = 12;
  const padB = 22;
  const plotW = Math.max(40, W - padL - padR);
  const totalPlotH = Math.max(60, H - padT - padB);
  const priceH = Math.round(totalPlotH * 0.74);
  const volTop = padT + priceH + 8;
  const volH = Math.max(20, totalPlotH - priceH - 8);

  canvas._klineMeta = { padL, plotW, candles };

  if (!candles.length) {
    ctx.fillStyle = pal.muted;
    ctx.font = '500 12.5px Inter, system-ui, sans-serif';
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.fillText('当前品种与筛选条件下暂无 K 线成交柱', W / 2, H / 2);
    return;
  }

  let minP = Infinity;
  let maxP = -Infinity;
  let maxV = 1;
  for (const c of candles) {
    if (c.l < minP) minP = Number(c.l);
    if (c.h > maxP) maxP = Number(c.h);
    if ((c.v || 0) > maxV) maxV = Number(c.v);
  }
  const padRange = (maxP - minP || Math.max(1, maxP * 0.08)) * 0.08;
  const pLow = Math.max(0, minP - padRange);
  const pHigh = maxP + padRange;
  const pSpan = pHigh - pLow || 1;

  const yOfPrice = (p) => padT + (1 - (p - pLow) / pSpan) * priceH;
  const stepX = plotW / candles.length;
  const bodyW = clampVal(Math.floor(stepX * 0.68), 2, 14);
  const xCenter = (i) => padL + (i + 0.5) * stepX;

  // Horizontal price grid & right-axis labels
  ctx.strokeStyle = pal.grid;
  ctx.lineWidth = 1;
  ctx.font = '500 10.5px "JetBrains Mono", monospace';
  ctx.fillStyle = pal.muted;
  ctx.textAlign = 'left';
  ctx.textBaseline = 'middle';
  for (let g = 0; g <= 3; g++) {
    const ratio = g / 3;
    const y = Math.round(padT + ratio * priceH) + 0.5;
    const val = pHigh - ratio * pSpan;
    ctx.beginPath();
    ctx.moveTo(padL, y);
    ctx.lineTo(padL + plotW, y);
    ctx.stroke();
    ctx.fillText(priceFmt(val), padL + plotW + 6, y);
  }

  // Divider between price & volume panes
  ctx.beginPath();
  ctx.moveTo(padL, volTop - 4.5);
  ctx.lineTo(padL + plotW, volTop - 4.5);
  ctx.stroke();

  // Candlesticks & Volume Bars
  for (let i = 0; i < candles.length; i++) {
    const c = candles[i];
    const isUp = Number(c.c) >= Number(c.o);
    const col = isUp ? pal.up : pal.down;
    const cx = Math.round(xCenter(i));
    const yHigh = yOfPrice(Number(c.h));
    const yLow = yOfPrice(Number(c.l));
    const yOpen = yOfPrice(Number(c.o));
    const yClose = yOfPrice(Number(c.c));
    const topY = Math.min(yOpen, yClose);
    const botY = Math.max(yOpen, yClose);

    ctx.strokeStyle = col;
    ctx.lineWidth = 1.15;
    ctx.beginPath();
    ctx.moveTo(cx + 0.5, yHigh);
    ctx.lineTo(cx + 0.5, yLow);
    ctx.stroke();

    ctx.fillStyle = col;
    const bh = Math.max(1.5, botY - topY);
    ctx.fillRect(Math.round(cx - bodyW / 2), topY, bodyW, bh);

    // Volume bar
    const vh = Math.max(1, ((Number(c.v) || 0) / maxV) * volH);
    ctx.globalAlpha = 0.42;
    ctx.fillRect(Math.round(cx - bodyW / 2), volTop + volH - vh, bodyW, vh);
    ctx.globalAlpha = 1;
  }

  // MA5 & MA10 overlays
  const drawMaLine = (values, color) => {
    ctx.strokeStyle = color;
    ctx.lineWidth = 1.35;
    ctx.beginPath();
    let started = false;
    for (let i = 0; i < values.length; i++) {
      if (values[i] == null) continue;
      const x = xCenter(i);
      const y = yOfPrice(values[i]);
      if (!started) {
        ctx.moveTo(x, y);
        started = true;
      } else {
        ctx.lineTo(x, y);
      }
    }
    if (started) ctx.stroke();
  };

  drawMaLine(computeMovingAverage(candles, 5), '#f0b15d');
  drawMaLine(computeMovingAverage(candles, 10), '#68b8e8');

  // Bottom time axis labels
  ctx.fillStyle = pal.muted;
  ctx.textAlign = 'left';
  ctx.textBaseline = 'bottom';
  ctx.fillText(mmddhhmm(candles[0].t), padL, H - 4);
  if (candles.length > 2) {
    const mid = Math.floor(candles.length / 2);
    ctx.textAlign = 'center';
    ctx.fillText(mmddhhmm(candles[mid].t), xCenter(mid), H - 4);
  }
  ctx.textAlign = 'right';
  ctx.fillText(mmddhhmm(candles[candles.length - 1].t), padL + plotW, H - 4);

  // Interactive Crosshair
  if (hoverIdx >= 0 && hoverIdx < candles.length) {
    const c = candles[hoverIdx];
    const cx = Math.round(xCenter(hoverIdx)) + 0.5;
    const cy = Math.round(yOfPrice(Number(c.c))) + 0.5;

    ctx.save();
    ctx.setLineDash([4, 3]);
    ctx.strokeStyle = pal.muted;
    ctx.lineWidth = 1;
    ctx.beginPath();
    ctx.moveTo(cx, padT);
    ctx.lineTo(cx, volTop + volH);
    ctx.moveTo(padL, cy);
    ctx.lineTo(padL + plotW, cy);
    ctx.stroke();
    ctx.restore();

    ctx.fillStyle = pal.text;
    ctx.beginPath();
    ctx.arc(cx, cy, 3, 0, Math.PI * 2);
    ctx.fill();
  }
}
