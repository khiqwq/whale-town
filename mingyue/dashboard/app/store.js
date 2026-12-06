// Reactive centralized application store with bounded LRU caches and visibility-gated polling.
import { BoundedMap, epochSec } from './catalog.js';
import { fetchJson, NOT_MODIFIED, connectTeamStream, controlActions } from './api.js';

const subscribers = new Map();

export function subscribe(topic, listener) {
  if (!subscribers.has(topic)) subscribers.set(topic, new Set());
  subscribers.get(topic).add(listener);
  return () => subscribers.get(topic)?.delete(listener);
}

export function publish(topic, payload) {
  const group = subscribers.get(topic);
  if (!group) return;
  for (const fn of group) {
    try {
      fn(payload);
    } catch (err) {
      console.error(`[store:${topic}]`, err);
    }
  }
}

const PERSON_LEADERBOARD_KEYS = [
  'all_time_wealth',
  'independent_achievers',
  'weekly_rising',
  'merchant_winners',
  'road_builders',
  'master_craftsmen',
  'master_chefs',
  'horticulture_masters',
  'skill_scholars',
  'fashion_leaderboard',
];

const BOSS_SEEN_STORAGE_KEY = 'mingyue.v4.seenBossMsgId';
let seenBossMsgId = 0;
try {
  seenBossMsgId = Number(localStorage.getItem(BOSS_SEEN_STORAGE_KEY) || 0) || 0;
} catch {}

export const store = {
  online: true,
  lastSyncAt: 0,
  towns: null,
  overview: null,
  spectatorMeta: null,
  redacted: false,
  residents: new Map(),       // resident_id -> { id, nickname, model, block }
  leaderboards: null,
  richProfiles: new Map(),    // resident_id -> merged leaderboard profile + ranks
  townEvents: [],             // newest -> oldest (capped at 180)
  newspaper: [],
  forum: [],

  // Bounded LRU caches (prevents unbounded growth during multi-day sessions)
  marketSummaries: new BoundedMap(32),
  marketKlines: new BoundedMap(48),
  marketSummaryError: null,
  receipts: new BoundedMap(48),
  residentDetails: new BoundedMap(48),
  inboxes: new BoundedMap(48),
  dmThreads: new BoundedMap(48),

  // Team / Mingyue fleet & configuration layer
  team: null,
  config: null,
  agentStream: [],            // oldest -> newest (capped at 600)
  comms: [],                  // oldest -> newest (capped at 300)
  assets: null,
  teamBlocks: {},
};

/* ---------------------------------------------------------------- Dynamic Brand & Grid Resolvers */
export function getOrg() {
  const raw = store.team?.org || {};
  const name = String(raw.name || store.team?.model_name || '溟月集团').trim() || '溟月集团';
  const hubTitle = String(raw.hub_title || raw.hubTitle || (raw.name ? `${name}中枢` : '溟月中枢')).trim() || '溟月中枢';
  const shortName = String(
    raw.short_name
    || raw.shortName
    || name.replace(/(集团|商会|舰队|团队|公会|中枢)$/, '')
    || name,
  ).trim() || name;
  const rawAliases = raw.arena_aliases || raw.arenaAliases;
  const aliases = Array.isArray(rawAliases) && rawAliases.length
    ? rawAliases.map((a) => String(a).trim()).filter(Boolean)
    : (raw.name ? [name, shortName] : ['溟月', 'mingyue']);
  return { name, hubTitle, shortName, aliases };
}

export function getLanes() {
  return store.team?.lanes || [];
}

export function getLane(laneId) {
  if (laneId === 'boss') return { id: 'boss', name: '指挥官', color: '#ecc978' };
  if (laneId === 'all') return { id: 'all', name: '全线广播', color: '#9fb0c5' };
  return getLanes().find((l) => l.id === laneId) || { id: laneId, name: String(laneId || '未知'), color: '#7c8da3' };
}

export function findMemberBySlug(slug) {
  return (store.team?.residents || []).find((r) => r.slug === slug) || null;
}

export function findMemberByRid(rid) {
  if (!rid) return null;
  return (store.team?.residents || []).find((r) => r.rid === rid) || null;
}

export function canOperate() {
  return store.team?.viewer?.can_control !== false;
}

export function matchOursRow(row) {
  if (!row) return null;
  if (row.resident_id) {
    const m = findMemberByRid(row.resident_id);
    if (m) return m;
  }
  const nick = String(row.nickname || row.owner_nickname || '').trim();
  if (nick) {
    const byNick = (store.team?.residents || []).find((r) => r.nickname && r.nickname === nick);
    if (byNick) return byNick;
  }
  const org = getOrg();
  const modelStr = String(row.model_name || '').toLowerCase();
  const nickLower = nick.toLowerCase();
  const hitOrg = [org.name, org.shortName, ...org.aliases]
    .filter(Boolean)
    .some((token) => {
      const t = token.toLowerCase();
      return (t.length >= 2 && (nickLower.startsWith(t) || modelStr.includes(t)));
    });
  return hitOrg ? { slug: null, lane: null, groupMatch: true } : null;
}

export function matchOursArenaModel(modelName) {
  const mn = String(modelName || '').toLowerCase();
  if (!mn) return false;
  const org = getOrg();
  if ([org.name, org.shortName, ...org.aliases].some((a) => a && mn.includes(a.toLowerCase()))) {
    return true;
  }
  const activeModels = new Set();
  if (store.team?.brain?.model) activeModels.add(String(store.team.brain.model).toLowerCase());
  for (const lane of store.team?.lanes || []) {
    if (lane.brain_state?.model) activeModels.add(String(lane.brain_state.model).toLowerCase());
    if (lane.model) activeModels.add(String(lane.model).toLowerCase());
  }
  for (const m of activeModels) {
    const tail = m.split('/').pop();
    if (tail && tail.length >= 3 && (mn.includes(tail) || tail.includes(mn))) return true;
  }
  return false;
}

export function getGridMeta(overview = store.overview) {
  let dim = Number(overview?.town?.grid_dim) || 0;
  if (!(Number.isInteger(dim) && dim >= 1 && dim <= 15)) {
    dim = 0;
    for (const b of overview?.blocks || []) {
      dim = Math.max(dim, (b.x ?? 0) + 1, (b.y ?? 0) + 1);
    }
    if (!dim) {
      for (const bid of Object.keys(store.teamBlocks || {})) {
        const [x, y] = bid.split(',').map(Number);
        if (Number.isInteger(x) && Number.isInteger(y)) dim = Math.max(dim, x + 1, y + 1);
      }
      for (const r of store.team?.residents || []) {
        if (!r.block) continue;
        const [x, y] = r.block.split(',').map(Number);
        if (Number.isInteger(x) && Number.isInteger(y)) dim = Math.max(dim, x + 1, y + 1);
      }
    }
    if (dim < 1) dim = 5;
  }

  let plazaId = null;
  for (const b of overview?.blocks || []) {
    if (/广场/.test(b.name || '')) {
      plazaId = b.block_id;
      break;
    }
  }
  if (!plazaId) {
    const center = Math.floor(dim / 2);
    plazaId = `${center},${center}`;
  }
  return { dim, plazaId };
}

/* ---------------------------------------------------------------- Unread Boss Messages */
export function getUnreadBossCount() {
  let count = 0;
  for (const msg of store.comms) {
    if (msg.to === 'boss' && msg.from !== 'boss' && (msg.id || 0) > seenBossMsgId) {
      count += 1;
    }
  }
  return count;
}

export function ackBossMessages() {
  let maxId = seenBossMsgId;
  for (const msg of store.comms) {
    if (msg.to === 'boss' && msg.from !== 'boss' && (msg.id || 0) > maxId) {
      maxId = msg.id;
    }
  }
  if (maxId > seenBossMsgId) {
    seenBossMsgId = maxId;
    try {
      localStorage.setItem(BOSS_SEEN_STORAGE_KEY, String(seenBossMsgId));
    } catch {}
    publish('unreadBoss', 0);
  }
}

/* ---------------------------------------------------------------- Polling Tasks */
function setOnlineStatus(flag) {
  if (store.online === flag) return;
  store.online = flag;
  publish('online', flag);
}

let highestEventId = 0;
let initialEventBatch = true;
let commsAfterId = 0;
let agentAfterSeq = 0;

function mergeSystemBursts(events) {
  const merged = [];
  const buckets = new Map();
  for (const ev of events) {
    if (ev.event_type === 'system') {
      const k = `${ev.payload?.message || ''}|${Math.round((ev.created_at || 0) / 20)}`;
      const existing = buckets.get(k);
      if (existing) {
        existing.blocks = (existing.blocks || 1) + 1;
        continue;
      }
      const copy = { ...ev, blocks: 1 };
      buckets.set(k, copy);
      merged.push(copy);
    } else {
      merged.push(ev);
    }
  }
  return merged;
}

export async function syncOverviewNow() {
  const ov = await fetchJson('/api/spectator/overview', { conditional: true });
  setOnlineStatus(true);
  if (ov === NOT_MODIFIED) {
    store.lastSyncAt = Date.now();
    return;
  }
  if (!ov || !Array.isArray(ov.blocks)) throw new Error('Invalid overview payload');

  const meta = ov.spectator_meta || null;
  const hasResidentLists = ov.blocks.some((b) => Array.isArray(b.residents));
  const redacted = meta?.mode === 'DELAYED_REDACTED' || !hasResidentLists;
  const nextMap = new Map();
  if (hasResidentLists) {
    for (const blk of ov.blocks) {
      for (const r of blk.residents || []) {
        nextMap.set(r.resident_id, {
          id: r.resident_id,
          nickname: r.nickname,
          model: r.model_name,
          block: blk.block_id,
        });
      }
    }
  }

  const moved = [];
  const arrived = [];
  const departed = [];
  if (store.overview && hasResidentLists) {
    for (const [id, cur] of nextMap) {
      const prev = store.residents.get(id);
      if (!prev) arrived.push(cur);
      else if (prev.block !== cur.block) moved.push({ ...cur, from: prev.block });
    }
    for (const [id, prev] of store.residents) {
      if (!nextMap.has(id)) departed.push(prev);
    }
  }

  store.overview = ov;
  store.spectatorMeta = meta;
  store.redacted = redacted;
  store.residents = nextMap;
  store.lastSyncAt = Date.now();
  publish('overview', { overview: ov, moved, arrived, departed });
}

let overviewSoonTimer = 0;
export function scheduleOverviewRefresh(delayMs = 1200) {
  if (overviewSoonTimer) return;
  overviewSoonTimer = window.setTimeout(() => {
    overviewSoonTimer = 0;
    if (!document.hidden) syncOverviewNow().catch(() => {});
  }, delayMs);
}

async function syncTowns() {
  const data = await fetchJson('/api/spectator/towns', { conditional: true });
  if (data === NOT_MODIFIED) return;
  store.towns = data;
  publish('towns', data);
}

async function syncTownEvents() {
  const data = await fetchJson('/api/spectator/events?limit=100', { conditional: true });
  if (data === NOT_MODIFIED) return;
  const sorted = (data.events || []).slice().sort((a, b) => a.event_id - b.event_id);
  const unseen = sorted.filter((e) => e.event_id > highestEventId);
  if (!unseen.length) return;
  highestEventId = unseen[unseen.length - 1].event_id;
  const fresh = mergeSystemBursts(unseen);
  store.townEvents = [...fresh.slice().reverse(), ...store.townEvents].slice(0, 180);
  const initial = initialEventBatch;
  initialEventBatch = false;
  publish('townEvents', { fresh, initial });
}

async function syncLeaderboards() {
  const lb = await fetchJson('/api/spectator/leaderboards', { conditional: true });
  if (lb === NOT_MODIFIED) return;
  store.leaderboards = lb;
  const profiles = new Map();
  for (const key of PERSON_LEADERBOARD_KEYS) {
    (lb[key] || []).forEach((entry, idx) => {
      if (!entry?.resident_id) return;
      const existing = profiles.get(entry.resident_id) || { ...entry, ranks: {} };
      Object.assign(existing, entry, { ranks: existing.ranks });
      existing.ranks[key] = entry.rank ?? (idx + 1);
      profiles.set(entry.resident_id, existing);
    });
  }
  store.richProfiles = profiles;
  publish('leaderboards', lb);
}

async function syncNewspaper() {
  const data = await fetchJson('/api/spectator/newspaper', { conditional: true });
  if (data === NOT_MODIFIED) return;
  store.newspaper = data.issues || [];
  publish('newspaper', store.newspaper);
}

async function syncForum() {
  const data = await fetchJson('/api/spectator/forum?limit=30', { conditional: true });
  if (data === NOT_MODIFIED) return;
  store.forum = (data.posts || []).slice().sort((a, b) => epochSec(b.created_at) - epochSec(a.created_at));
  publish('forum', store.forum);
}

/* ---------------------------------------------------------------- On-Demand Loaders */
const inflightRequests = new Map();

export function fetchMarketSummary({ townId = 'A', source = 'ALL', category = '' } = {}, { force = false } = {}) {
  const qs = new URLSearchParams({ town_id: townId, source });
  if (category) qs.set('category', category);
  const key = qs.toString();
  const hit = store.marketSummaries.get(key);
  if (!force && hit && Date.now() - hit.at < 18000) return Promise.resolve(hit.data);
  if (inflightRequests.has(`ms:${key}`)) return inflightRequests.get(`ms:${key}`);

  const req = fetchJson(`/api/spectator/market/summary?${key}`, { conditional: !force })
    .then((res) => {
      store.marketSummaryError = null;
      if (res !== NOT_MODIFIED) {
        store.marketSummaries.set(key, { at: Date.now(), data: res });
        publish('market', { kind: 'summary', key, data: res });
        return res;
      }
      if (hit) hit.at = Date.now();
      return hit?.data || null;
    })
    .catch((err) => {
      store.marketSummaryError = err.message || '行情榜单同步失败';
      publish('market', { kind: 'summary_error', key, error: store.marketSummaryError });
      throw err;
    })
    .finally(() => inflightRequests.delete(`ms:${key}`));

  inflightRequests.set(`ms:${key}`, req);
  return req;
}

export function fetchMarketKline(
  { townId = 'A', itemCode = 'ORE', qualityTier = 'ALL', interval = '1h', source = 'ALL', limit = 120 } = {},
  { force = false } = {},
) {
  const qs = new URLSearchParams({
    town_id: townId,
    item_code: itemCode,
    quality_tier: qualityTier,
    interval,
    limit: String(limit),
    source,
  });
  const key = qs.toString();
  const hit = store.marketKlines.get(key);
  if (!force && hit && Date.now() - hit.at < 18000) return Promise.resolve(hit.data);
  if (inflightRequests.has(`mk:${key}`)) return inflightRequests.get(`mk:${key}`);

  const req = fetchJson(`/api/spectator/market/kline?${key}`, { conditional: !force })
    .then((res) => {
      if (res !== NOT_MODIFIED) {
        store.marketKlines.set(key, { at: Date.now(), data: res });
        publish('market', { kind: 'kline', key, data: res });
        return res;
      }
      if (hit) hit.at = Date.now();
      return hit?.data || null;
    })
    .finally(() => inflightRequests.delete(`mk:${key}`));

  inflightRequests.set(`mk:${key}`, req);
  return req;
}

export async function fetchReceipt(woId) {
  if (!woId) return null;
  const cached = store.receipts.get(woId);
  if (cached && !cached.error) return cached;
  const data = await fetchJson(`/team/receipt/${encodeURIComponent(woId)}`);
  store.receipts.set(woId, data);
  return data;
}

export async function fetchResidentDossier(slug) {
  if (!slug) return null;
  const data = await fetchJson(`/team/resident/${encodeURIComponent(slug)}`);
  store.residentDetails.set(slug, data);
  publish('residentDetail', { slug, data });
  return data;
}

export async function fetchResidentInbox(slug) {
  if (!slug) return null;
  const data = await fetchJson(`/team/inbox/${encodeURIComponent(slug)}`);
  store.inboxes.set(slug, data);
  publish('residentDetail', { slug, inbox: data });
  return data;
}

export async function fetchDmThread(slug, peerId) {
  if (!slug || !peerId) return null;
  const key = `${slug}|${peerId}`;
  const data = await fetchJson(`/team/dm/${encodeURIComponent(slug)}/${encodeURIComponent(peerId)}`);
  store.dmThreads.set(key, data);
  publish('residentDetail', { slug, threadKey: key, thread: data });
  return data;
}

export async function fetchSystemConfig({ includeMcpToken = false } = {}) {
  const res = await controlActions.configGet(includeMcpToken);
  if (res?.ok) {
    store.config = res;
    publish('config', res);
  }
  return res;
}

/* ---------------------------------------------------------------- Team Pollers */
export async function syncTeamStateNow() {
  const data = await fetchJson('/team/state', { conditional: false });
  store.team = data;
  publish('team', data);
  return data;
}

async function syncTeamState() {
  const data = await fetchJson('/team/state', { conditional: true });
  if (data === NOT_MODIFIED) return;
  store.team = data;
  publish('team', data);
}

async function syncTeamComms() {
  const data = await fetchJson(`/team/comms?after=${commsAfterId}`);
  const fresh = data.messages || [];
  if (!fresh.length) return;
  commsAfterId = fresh[fresh.length - 1].id;
  store.comms = [...store.comms, ...fresh].slice(-300);
  publish('comms', fresh);
}

async function syncTeamBlocks() {
  const data = await fetchJson('/team/blocks', { conditional: true });
  if (data === NOT_MODIFIED) return;
  store.teamBlocks = data || {};
  publish('teamBlocks', store.teamBlocks);
}

async function syncTeamAssets() {
  const data = await fetchJson('/team/assets', { conditional: true });
  if (data === NOT_MODIFIED) return;
  store.assets = data;
  publish('assets', data);
}

function appendAgentEvent(ev) {
  if (!ev || ev.seq <= agentAfterSeq) return;
  agentAfterSeq = ev.seq;
  store.agentStream.push(ev);
  if (store.agentStream.length > 600) {
    store.agentStream.splice(0, store.agentStream.length - 600);
  }
  publish('agentEvent', ev);
}

/* ---------------------------------------------------------------- Poller Engine */
const activePollers = new Set();

function createPoller(task, intervalOrFn, { critical = false } = {}) {
  const job = {
    timer: 0,
    busy: false,
    errors: 0,
    nextAllowedAt: 0,
    getInterval: () => (typeof intervalOrFn === 'function' ? intervalOrFn() : intervalOrFn),
    async execute() {
      clearTimeout(job.timer);
      job.timer = 0;
      if (document.hidden || job.busy) return;
      job.busy = true;
      try {
        await task();
        job.errors = 0;
      } catch (err) {
        job.errors += 1;
        if (critical && job.errors >= 2) setOnlineStatus(false);
        if (job.errors <= 2) console.warn('[poller]', err.message);
      } finally {
        job.busy = false;
      }
      if (!document.hidden) {
        const mult = Math.min(4, 1 + job.errors);
        job.timer = window.setTimeout(job.execute, job.getInterval() * mult);
      }
    },
    wake(minSpacingMs = 0) {
      if (document.hidden) return;
      const now = Date.now();
      const wait = Math.max(0, job.nextAllowedAt + minSpacingMs - now);
      job.nextAllowedAt = now + wait;
      clearTimeout(job.timer);
      job.timer = window.setTimeout(job.execute, wait);
    },
  };
  activePollers.add(job);
  job.execute();
  return job;
}

function resumePollers() {
  if (document.hidden) return;
  for (const job of activePollers) {
    if (!job.timer && !job.busy) job.execute();
  }
}

document.addEventListener('visibilitychange', resumePollers);
window.addEventListener('pageshow', resumePollers);

const FAST_MS = { state: 3000, comms: 3000, assets: 10000, blocks: 8000 };
const SLOW_MS = { state: 60000, comms: 60000, assets: 120000, blocks: 60000 };
const DIRTY_GAP_MS = { state: 2500, comms: 2500, assets: 9000, blocks: 10000 };

export async function bootStore() {
  try {
    await syncTeamState();
  } catch (err) {
    console.warn('[boot] initial /team/state failed:', err.message);
  }

  let sseHealthy = false;
  const teamJobs = {
    state: createPoller(syncTeamState, () => (sseHealthy ? SLOW_MS.state : FAST_MS.state)),
    comms: createPoller(syncTeamComms, () => (sseHealthy ? SLOW_MS.comms : FAST_MS.comms)),
    assets: createPoller(syncTeamAssets, () => (sseHealthy ? SLOW_MS.assets : FAST_MS.assets)),
    blocks: createPoller(syncTeamBlocks, () => (sseHealthy ? SLOW_MS.blocks : FAST_MS.blocks)),
  };

  const streamHandle = connectTeamStream({
    getAfterSeq: () => agentAfterSeq,
    onEvent: appendAgentEvent,
    onHello: () => {
      sseHealthy = true;
      for (const job of Object.values(teamJobs)) job.wake(0);
    },
    onDirty: (resources) => {
      const throttle = document.hasFocus() ? 1 : 6;
      for (const name of resources) {
        if (teamJobs[name]) teamJobs[name].wake((DIRTY_GAP_MS[name] || 3000) * throttle);
      }
    },
    onDrop: () => {
      sseHealthy = false;
      // Immediately wake sleeping 60-120s team pollers onto fast 3-10s cadence
      if (!document.hidden) {
        for (const job of Object.values(teamJobs)) job.wake(150);
      }
    },
  });

  if (streamHandle.mode === 'poll') {
    createPoller(async () => {
      const data = await fetchJson(`/team/events?after=${agentAfterSeq}`);
      for (const ev of data.events || []) appendAgentEvent(ev);
    }, 2200);
  }

  try {
    await syncOverviewNow();
  } catch (err) {
    console.warn('[boot] initial overview failed:', err.message);
    setOnlineStatus(false);
  }

  createPoller(syncTownEvents, () => (store.redacted ? 18000 : 5000));
  createPoller(syncOverviewNow, () => (store.redacted ? 18000 : 8000), { critical: true });
  createPoller(syncLeaderboards, 45000);
  createPoller(syncNewspaper, 120000);
  createPoller(syncForum, 60000);
  createPoller(syncTowns, 120000);
}
