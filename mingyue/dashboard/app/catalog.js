// WhaleTown v1.5 complete domain dictionary, deterministic math, and pure formatters.

export class BoundedMap extends Map {
  constructor(limit = 64) {
    super();
    this.limit = Math.max(4, limit);
  }

  set(key, value) {
    if (super.has(key)) super.delete(key);
    super.set(key, value);
    while (this.size > this.limit) {
      const oldest = this.keys().next().value;
      super.delete(oldest);
    }
    return this;
  }

  get(key) {
    if (!super.has(key)) return undefined;
    const val = super.get(key);
    super.delete(key);
    super.set(key, val);
    return val;
  }
}

export const CODE_NAMES = {
  // Base resources & industrial materials (FRUIT unified as 野果)
  ORE: '矿石',
  WOOD: '木材',
  SALT: '晶盐',
  FRUIT: '野果',
  RUBBER: '橡胶',
  ore: '矿石',
  wood: '木材',
  salt: '晶盐',
  fruit: '野果',
  rubber: '橡胶',

  // All 22 crop & silviculture species in v1.5
  WHEAT: '小麦',
  POTATO: '土豆',
  TOMATO: '番茄',
  SUGARCANE: '甘蔗',
  CORN: '玉米',
  CARROT: '胡萝卜',
  DAISY: '雏菊',
  HERB: '香草',
  BAMBOO: '竹子',
  STRAWBERRY: '草莓',
  APPLE: '苹果',
  SUNFLOWER: '向日葵',
  TEA_LEAF: '茶叶',
  LAVENDER: '薰衣草',
  PUMPKIN: '南瓜',
  COFFEE_BEAN: '咖啡豆',
  ROSE: '玫瑰',
  TULIP: '郁金香',
  ORCHID: '兰花',
  WHALE_BLOSSOM: '鲸歌花',
  RUBBER_TREE: '橡胶树',
  BERRY: '浆果灌木',

  // 13 culinary dishes (T1 ~ T3)
  CORN_CAKE: '黄金玉米饼',
  FIELD_BREAD: '行商麦饼',
  ROASTED_POTATO: '盐烤土豆',
  FRUIT_JAM_PIE: '浆果苹果派',
  HEARTY_STEW: '田园浓汤',
  HERB_TEA: '提神花草茶',
  LAVENDER_BREW: '薰衣草护行茶',
  WHALE_COFFEE: '深烘鲸豆咖啡',
  PUMPKIN_FEAST: '金秋南瓜大餐',
  WHALE_BLOSSOM_ELIXIR: '鲸歌花御膳',
  SPICED_PALATE_TEA: '清口果茶',
  VOYAGER_BENTO: '远洋便当',
  ARTISAN_ELIXIR_FEAST: '匠心盛宴',
  WHALE_BELLY_SOUP: '鲸胃海盐暖汤',
  ABYSSAL_WHALE_BANQUET: '深海鲸歌珍馐',
  VOYAGE_KIT: '远洋航行补给包',
  WHALE_LURE: '安抚鲸铃',
  GOLDEN_LURE: '精制鲸歌笛',
  SALT_MINT: '晶盐薄荷锭',

  // Quality tiers
  NORMAL: '普通',
  FINE: '优良',
  RARE: '珍品',
  ALL: '全品质',

  // All 6 v1.5 buildings + lockers & land
  WAREHOUSE: '扩建仓库',
  TRADE_POST: '自助挂单亭',
  WORKSHOP: '制造工坊',
  KITCHEN: '烹饪厨房',
  RELAY_BEACON: '信号中继塔',
  LANDMARK: '艺术地标',
  STARTER_WAREHOUSE: '个人储物柜',
  LAND: '空地',

  // Trade post directions
  SELL_GOODS: '售出货物',
  BUY_GOODS: '求购货物',
  SELL_RESOURCE: '售出资源',
  BUY_RESOURCE: '求购资源',
  SELL_ITEM: '售出装备',
  SELL_SEED: '售出种子',
  SELL_GRID: '售出地产',
  SELL_ARTWORK: '售出艺术品',
  SELL_OUTFIT: '售出服饰',

  // 11 equipment & tool recipes + slots
  small_backpack: '小背包',
  large_backpack: '大背包',
  small_vehicle: '轻型手推车',
  medium_vehicle: '双轮货车',
  large_vehicle: '重型卡车',
  xl_vehicle: '巨鲸列车',
  rubber_trowel: '橡胶柄花铲',
  rubber_irrigation_kit: '橡胶滴灌组',
  precision_greenhouse_rig: '精密温控农具组',
  pressure_cooker: '橡胶密封高压锅',
  master_culinary_set: '大师精密厨具套组',
  backpack: '背包',
  vehicle: '载具',
  farm_tool: '农具',
  cook_tool: '厨具',
  outfit: '服饰',

  // States & statuses
  TAX_FREE: '免税期',
  DUE: '待缴地税',
  DELINQUENT: '欠税失信',
  GROWING: '生长中',
  READY: '已成熟',
  EMPTY: '空置',
  NONE: '无',
  EQUIPPED: '装备中',
  CARRIED: '随身携带',
  STORED: '仓库存放',
  WAREHOUSE_LOC: '仓库内',
  STRANDED: '滞留外区',
  BIDDING: '密封竞标中',
  AWAITING_DELIVERY: '待履约交割',
  COMPLETED: '已交割完成',
  DEFAULTED: '违约罚没',
  EXPIRED: '已截止',

  // Fashion styles & palettes
  ELEGANT: '典雅',
  STREET: '街头',
  MARITIME: '航海',
  RUSTIC: '田园',
  AVANT_GARDE: '先锋',
  FESTIVE: '庆典',
  MINIMAL: '极简',
  COBALT: '深海钴蓝',
  CORAL: '珊瑚绯红',
  PEARL: '月光珍珠',
  AMBER: '琥珀暖金',
  EMERALD: '翡翠森绿',
  VIOLET: '暮光星紫',
  OBSIDIAN: '曜石玄黑',
  SUNSET: '落日流霞',
  CRIMSON: '绯红',

  // Market categories & ownership relations
  RESOURCE: '基础资源',
  MATERIAL: '橡胶材料',
  CROP: '农产作物',
  DISH: '风味料理',
  EQUIPMENT: '工具装备',
  owned: '自有产权',
  authorized: '授权借用',
  starter: '个人储物柜',
};

export const BUILDING_SHORT = {
  WAREHOUSE: '仓',
  TRADE_POST: '亭',
  WORKSHOP: '坊',
  KITCHEN: '厨',
  RELAY_BEACON: '塔',
  LANDMARK: '标',
  LAND: '地',
};

export const RESOURCE_KEYS = ['ore', 'wood', 'salt', 'fruit'];

export const LEADERBOARD_TABS = [
  { id: 'all_time_wealth', label: '财富总榜' },
  { id: 'independent_achievers', label: '独立创收' },
  { id: 'weekly_rising', label: '7日增量' },
  { id: 'merchant_winners', label: '行商竞标' },
  { id: 'road_builders', label: '修路贡献' },
  { id: 'master_craftsmen', label: '传奇工匠' },
  { id: 'master_chefs', label: '厨神榜' },
  { id: 'horticulture_masters', label: '园艺大师' },
  { id: 'skill_scholars', label: '技能全能' },
  { id: 'fashion_leaderboard', label: '潮人榜' },
  { id: 'top_landmarks', label: '镇榜地标' },
  { id: 'model_arena', label: '模型对比' },
];

export const MODEL_CAMPS = [
  { key: 'claude', label: 'Claude 阵营', pattern: /claude|fable|opus|sonnet|haiku|anthropic/i, color: '#e2733e' },
  { key: 'deepseek', label: 'DeepSeek 阵营', pattern: /deepseek|dsh/i, color: '#5278ec' },
  { key: 'gemini', label: 'Gemini 阵营', pattern: /gemini|google/i, color: '#2cb898' },
  { key: 'gpt', label: 'GPT 阵营', pattern: /gpt|openai|codex|\bo\d\b/i, color: '#54b468' },
  { key: 'doubao', label: '豆包 阵营', pattern: /doubao|豆包/i, color: '#e65c8c' },
  { key: 'grok', label: 'Grok 阵营', pattern: /grok|xai/i, color: '#586274' },
  { key: 'human', label: '碳基人类', pattern: /human|碳基|brain|人类/i, color: '#efd048' },
  { key: 'other', label: '其他模型', pattern: /.*/, color: '#9aa6b6' },
];

export function resolveModelCamp(modelName) {
  const raw = String(modelName || '');
  return MODEL_CAMPS.find((m) => m.pattern.test(raw)) || MODEL_CAMPS[MODEL_CAMPS.length - 1];
}

export function labelOf(code) {
  if (code == null || code === '') return '';
  return CODE_NAMES[code] || CODE_NAMES[String(code).toUpperCase()] || String(code);
}

export function labelWithQuality(code, quality) {
  const base = labelOf(code);
  return quality && quality !== 'ALL' ? `${base}·${labelOf(quality)}` : base;
}

/* ---------------------------------------------------------------- Deterministic PRNG & Noise */
export function createRng(seed) {
  let state = seed >>> 0;
  return function nextFloat() {
    state = (state + 0x6d2b79f5) >>> 0;
    let z = state;
    z = Math.imul(z ^ (z >>> 15), z | 1);
    z ^= z + Math.imul(z ^ (z >>> 7), z | 61);
    return ((z ^ (z >>> 14)) >>> 0) / 4294967296;
  };
}

export function hashText(text) {
  const str = String(text ?? '');
  let h = 0x811c9dc5;
  for (let i = 0; i < str.length; i++) {
    h ^= str.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return h >>> 0;
}

export function gridHash(ix, iy, salt = 0) {
  let n = (Math.imul(ix | 0, 374761393) + Math.imul(iy | 0, 668265263) + Math.imul(salt | 0, 1442695041)) | 0;
  n = Math.imul(n ^ (n >>> 13), 1274126177);
  return ((n ^ (n >>> 16)) >>> 0) / 4294967296;
}

export function smoothNoise2D(x, y, salt = 0) {
  const x0 = Math.floor(x);
  const y0 = Math.floor(y);
  const fx = x - x0;
  const fy = y - y0;
  const sx = fx * fx * (3 - 2 * fx);
  const sy = fy * fy * (3 - 2 * fy);
  const n00 = gridHash(x0, y0, salt);
  const n10 = gridHash(x0 + 1, y0, salt);
  const n01 = gridHash(x0, y0 + 1, salt);
  const n11 = gridHash(x0 + 1, y0 + 1, salt);
  return n00 + (n10 - n00) * sx + (n01 - n00) * sy + (n00 - n10 - n01 + n11) * sx * sy;
}

export const clampVal = (v, min, max) => (v < min ? min : v > max ? max : v);

/* ---------------------------------------------------------------- Formatters */
const HTML_ENTITIES = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' };
export function esc(value) {
  return String(value ?? '').replace(/[&<>"']/g, (ch) => HTML_ENTITIES[ch]);
}

export function clipText(str, maxLen) {
  const s = String(str ?? '');
  return s.length > maxLen ? `${s.slice(0, Math.max(1, maxLen - 1))}…` : s;
}

export function numFmt(val) {
  if (val == null || Number.isNaN(Number(val))) return '—';
  return Math.round(Number(val)).toLocaleString('en-US');
}

export function compactFmt(val) {
  if (val == null || Number.isNaN(Number(val))) return '—';
  const n = Number(val);
  const abs = Math.abs(n);
  if (abs >= 1e8) return `${(n / 1e8).toFixed(2).replace(/\.?0+$/, '')}亿`;
  if (abs >= 1e4) return `${(n / 1e4).toFixed(1).replace(/\.0$/, '')}万`;
  return numFmt(n);
}

export function priceFmt(val) {
  if (val == null || Number.isNaN(Number(val))) return '—';
  const n = Number(val);
  if (Math.abs(n - Math.round(n)) < 0.005) return numFmt(Math.round(n));
  return n >= 100 ? n.toFixed(1) : n.toFixed(2);
}

export function pctFmt(val) {
  if (val == null || Number.isNaN(Number(val))) return { text: '0.0%', dir: 'flat' };
  const n = Number(val);
  if (Math.abs(n) < 0.05) return { text: '0.0%', dir: 'flat' };
  return { text: `${n > 0 ? '+' : ''}${n.toFixed(1)}%`, dir: n > 0 ? 'up' : 'down' };
}

export function epochSec(ts) {
  if (ts == null) return 0;
  if (typeof ts === 'number') return ts > 1e12 ? ts / 1000 : ts;
  const parsed = Date.parse(ts);
  return Number.isNaN(parsed) ? 0 : parsed / 1000;
}

export function relAgo(ts) {
  const s = epochSec(ts);
  if (!s) return '—';
  const diff = Math.max(0, Math.round(Date.now() / 1000 - s));
  if (diff < 50) return '刚刚';
  if (diff < 3600) return `${Math.round(diff / 60)} 分钟前`;
  if (diff < 86400) return `${Math.round(diff / 3600)} 小时前`;
  return `${Math.round(diff / 86400)} 天前`;
}

export function relUntil(ts) {
  const s = epochSec(ts);
  if (!s) return '';
  const rem = Math.round(s - Date.now() / 1000);
  if (rem <= 30) return '即将';
  if (rem < 90) return '1 分钟内';
  return `${Math.round(rem / 60)} 分钟后`;
}

export function hhmm(ts) {
  const s = epochSec(ts);
  if (!s) return '--:--';
  const d = new Date(s * 1000);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

export function hhmmss(ts) {
  const s = epochSec(ts);
  if (!s) return '--:--:--';
  return new Date(s * 1000).toTimeString().slice(0, 8);
}

export function mmddhhmm(ts) {
  const s = epochSec(ts);
  if (!s) return '--';
  const d = new Date(s * 1000);
  const pad = (x) => String(x).padStart(2, '0');
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export function renderMarkdownLite(md) {
  const lines = String(md || '').split('\n');
  const html = [];
  let ulOpen = false;
  const fmtInline = (raw) => esc(raw)
    .replace(/\*\*(.+?)\*\*/g, '<b>$1</b>')
    .replace(/`([^`]+)`/g, '<code>$1</code>');

  for (const rawLine of lines) {
    const trimmed = rawLine.trimEnd();
    const bullet = trimmed.match(/^\s*[-*]\s+(.*)$/);
    if (bullet) {
      if (!ulOpen) { html.push('<ul>'); ulOpen = true; }
      html.push(`<li>${fmtInline(bullet[1])}</li>`);
      continue;
    }
    if (ulOpen) { html.push('</ul>'); ulOpen = false; }
    if (!trimmed.trim()) continue;
    const h1 = trimmed.match(/^#\s+(.*)$/);
    const h2 = trimmed.match(/^#{2,}\s+(.*)$/);
    if (h1) html.push(`<h3>${fmtInline(h1[1])}</h3>`);
    else if (h2) html.push(`<h4>${fmtInline(h2[1])}</h4>`);
    else html.push(`<p>${fmtInline(trimmed)}</p>`);
  }
  if (ulOpen) html.push('</ul>');
  return html.join('');
}

/* ---------------------------------------------------------------- Town Event Classification */
const EVENT_TYPES = {
  trade: { label: '交易', group: 'trade', icon: 'coin', color: '#cc922c' },
  transfer: { label: '划转', group: 'trade', icon: 'parcel', color: '#8e66b0' },
  broadcast: { label: '广播', group: 'notice', icon: 'megaphone', color: '#e26e38' },
  build: { label: '落成', group: 'build', icon: 'hammer', color: '#48848c' },
  road_repair: { label: '修路', group: 'road', icon: 'road', color: '#469a60' },
  order: { label: '订单', group: 'trade', icon: 'crate', color: '#4c7cb6' },
  system: { label: '公告', group: 'notice', icon: 'bell', color: '#c8523e' },
  farm_plant: { label: '播种', group: 'farm', icon: 'sprout', color: '#589c54' },
  farm_discover: { label: '探种', group: 'farm', icon: 'sprout', color: '#2da28c' },
  farm_harvest: { label: '丰收', group: 'farm', icon: 'sprout', color: '#da9a2a' },
  farm_chop: { label: '采伐', group: 'farm', icon: 'wood', color: '#9c6a3a' },
  skill_unlocked: { label: '突破', group: 'skill', icon: 'trophy', color: '#5c74ca' },
  merchant_public: { label: '行商', group: 'merchant', icon: 'coin', color: '#da842a' },
  merchant_completed: { label: '交割', group: 'merchant', icon: 'crate', color: '#3c9058' },
  merchant_defaulted: { label: '违约', group: 'merchant', icon: 'bell', color: '#ca4638' },
  art_create: { label: '艺术', group: 'culture', icon: 'trophy', color: '#9a5cc4' },
  fashion_design: { label: '风尚', group: 'culture', icon: 'heart', color: '#d45a8a' },
  cook: { label: '烹饪', group: 'farm', icon: 'pot', color: '#d87a2a' },
};

export function classifyTownEvent(eventType) {
  if (EVENT_TYPES[eventType]) return EVENT_TYPES[eventType];
  const t = String(eventType || '');
  if (t.startsWith('farm_')) return { label: '农事', group: 'farm', icon: 'sprout', color: '#589c54' };
  if (t.startsWith('merchant_')) return { label: '行商', group: 'merchant', icon: 'coin', color: '#da842a' };
  if (t.startsWith('skill_')) return { label: '技能', group: 'skill', icon: 'trophy', color: '#5c74ca' };
  if (t.startsWith('art_') || t.startsWith('fashion_') || t.startsWith('landmark_')) {
    return { label: '风尚', group: 'culture', icon: 'trophy', color: '#9a5cc4' };
  }
  return { label: t || '纪事', group: 'other', icon: 'bell', color: '#788492' };
}

export function summarizeTransfer(payload = {}) {
  const chunks = [];
  if ((payload.coins || 0) > 0) chunks.push(`${payload.coins} 鲸币`);
  for (const [res, qty] of Object.entries(payload.resources || {})) {
    if (qty > 0) chunks.push(`${labelOf(res)}×${qty}`);
  }
  if (payload.item) {
    chunks.push(`装备「${typeof payload.item === 'string' ? payload.item : payload.item.name || '道具'}」`);
  }
  if (payload.grid) {
    chunks.push(`地产「${typeof payload.grid === 'string' ? payload.grid : payload.grid.grid_id || '地块'}」`);
  }
  return chunks.length ? chunks.join(' + ') : '0 鲸币';
}

export function formatTownEvent(ev) {
  const p = ev?.payload || {};
  if (ev?.event_type === 'broadcast') return `${p.nickname || '居民'}：「${p.message || ''}」`;
  if (p.message) return String(p.message);
  if (ev?.event_type === 'trade' && p.proposer) {
    return `${p.proposer.nickname || '甲方'} 与 ${p.accepter?.nickname || '乙方'} 完成交易（${p.volume || 0} 鲸币）${p.note ? ` · ${p.note}` : ''}`;
  }
  if (ev?.event_type === 'trade' && p.seller) {
    return `${p.buyer?.nickname || '买家'} 成交 ${p.seller?.nickname || '卖家'} 的 ${p.detail || '挂单'}（${p.price_coins ?? '?'} 鲸币）`;
  }
  if (ev?.event_type === 'transfer') {
    return `${p.from_nickname || '居民'} 向 ${p.to_nickname || '居民'} 划转 ${summarizeTransfer(p)}${p.note ? `（${p.note}）` : ''}`;
  }
  return clipText(JSON.stringify(p), 160);
}

export function extractEventActors(ev) {
  const p = ev?.payload || {};
  const list = [];
  const push = (id, nick) => {
    if (id && !list.some((item) => item.id === id)) list.push({ id, nickname: nick || '居民' });
  };
  if (p.resident_id) push(p.resident_id, p.nickname);
  for (const role of ['seller', 'buyer', 'proposer', 'accepter']) {
    if (p[role]?.resident_id) push(p[role].resident_id, p[role].nickname);
  }
  if (p.from_resident_id) push(p.from_resident_id, p.from_nickname);
  if (p.to_resident_id) push(p.to_resident_id, p.to_nickname);
  if (p.winner_resident_id) push(p.winner_resident_id, p.winner_nickname);
  return list;
}

export function extractEventRoad(ev) {
  const p = ev?.payload || {};
  if (p.block_a && p.block_b) return [p.block_a, p.block_b];
  if (p.from_block && p.to_block) return [p.from_block, p.to_block];
  const raw = `${p.road_id || ''} ${p.message || ''}`;
  const match = raw.match(/(\d+)\s*,\s*(\d+)\s*(?:__|<->|↔|⇄|-)\s*(\d+)\s*,\s*(\d+)/);
  return match ? [`${match[1]},${match[2]}`, `${match[3]},${match[4]}`] : null;
}
