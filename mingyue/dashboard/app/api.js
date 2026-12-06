// Conditional ETag/304 HTTP transport, all 27 /team/control actions, and self-healing SSE stream.
import { BoundedMap } from './catalog.js';

export const NOT_MODIFIED = Symbol('NOT_MODIFIED');

const etagCache = new BoundedMap(72);
const sigCache = new BoundedMap(72);
const VOLATILE_FIELDS = new Set(['now', 'seq', 'sweeps', 'viewer_at', 'generated_at']);

export const netMetrics = {
  apiVersion: 1,
  requests: 0,
  hits304: 0,
  hitsSig: 0,
};

function stableSignature(payload) {
  return JSON.stringify(payload, (k, v) => (VOLATILE_FIELDS.has(k) ? undefined : v));
}

export async function fetchJson(url, { conditional = false } = {}) {
  const headers = { Accept: 'application/json' };
  const prevTag = conditional ? etagCache.get(url) : undefined;
  if (prevTag) headers['If-None-Match'] = prevTag;

  netMetrics.requests += 1;
  const res = await fetch(url, { headers, cache: 'no-store' });

  const ver = Number(res.headers.get('X-Mingyue-Api'));
  if (ver > 0) netMetrics.apiVersion = Math.max(netMetrics.apiVersion, ver);

  if (conditional && res.status === 304) {
    netMetrics.hits304 += 1;
    return NOT_MODIFIED;
  }
  if (!res.ok) {
    throw new Error(`${url} -> HTTP ${res.status}`);
  }

  const nextTag = res.headers.get('ETag');
  if (conditional && nextTag) etagCache.set(url, nextTag);

  const data = await res.json();
  if (conditional && !(netMetrics.apiVersion >= 2 && nextTag)) {
    const sig = stableSignature(data);
    if (sigCache.get(url) === sig) {
      netMetrics.hitsSig += 1;
      return NOT_MODIFIED;
    }
    sigCache.set(url, sig);
  }
  return data;
}

export async function postControl(body) {
  const res = await fetch('/team/control', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      'X-Mingyue': '1',
    },
    body: JSON.stringify(body),
  });
  let payload = null;
  try {
    payload = await res.json();
  } catch {
    payload = { ok: false, error: `HTTP ${res.status}` };
  }
  if (!res.ok && payload && payload.ok === undefined) {
    return { ok: false, error: payload.error || `HTTP ${res.status}` };
  }
  return payload;
}

// Complete typed bindings for all 27 /team/control actions
export const controlActions = {
  pauseAll: () => postControl({ action: 'pause' }),
  resumeAll: () => postControl({ action: 'resume' }),
  pauseLane: (lane) => postControl({ action: 'pause_lane', lane }),
  resumeLane: (lane) => postControl({ action: 'resume_lane', lane }),
  runLane: (lane) => postControl({ action: 'run_lane', lane }),
  setMode: (mode, confirm) => postControl({ action: 'set_mode', mode, ...(confirm ? { confirm } : {}) }),
  sweep: (slug = null) => postControl(slug ? { action: 'sweep', slug } : { action: 'sweep' }),
  assignResident: (slug, lane) => postControl({ action: 'assign', slug, lane }),
  say: (to, text) => postControl({ action: 'say', to, text }),
  setPolicy: (fields) => postControl({ action: 'policy_set', ...fields }),
  createAgent: (fields) => postControl({ action: 'agent_create', ...fields }),
  updateAgent: (lane, fields) => postControl({ action: 'agent_update', lane, ...fields }),
  deleteAgent: (lane) => postControl({ action: 'agent_delete', lane }),
  toggleTrigger: (lane, name, on) => postControl({ action: 'trigger', lane, name, on }),
  proposeAccount: (nickname, lane, reason) => postControl({ action: 'account_propose', nickname, lane, reason }),
  decideAccount: (id, approve) => postControl({ action: 'account_decide', id, approve }),
  retryAccount: (id) => postControl({ action: 'account_retry', id }),
  reviveResident: (slug, why) => postControl({ action: 'revive', slug, ...(why ? { why } : {}) }),
  clearMemory: (lane) => postControl({ action: 'memory_clear', lane }),
  pinMemory: (lane, text) => postControl({ action: 'memory_pin', lane, text }),
  unpinMemory: (lane, index) => postControl({ action: 'memory_unpin', lane, index }),
  addGoal: (fields) => postControl({ action: 'goal_add', ...fields }),
  updateGoal: (id, fields) => postControl({ action: 'goal_update', id, ...fields }),
  deleteGoal: (id) => postControl({ action: 'goal_delete', id }),
  releasePossession: (lane) => postControl({ action: 'possess_release', lane }),
  releaseAllPossessions: () => postControl({ action: 'possess_release_all' }),
  setBrainLimits: (parallelThinkers, maxCyclesPerHour) => postControl({
    action: 'brain_set',
    parallel_thinkers: parallelThinkers,
    max_cycles_per_hour: maxCyclesPerHour,
  }),
  // OOBE, Browser Configuration Studio, Credential Vault, Probes & Migration
  configGet: (includeMcpToken = false) => postControl({ action: 'config_get', include_mcp_token: includeMcpToken }),
  configUpdate: (patch) => postControl({ action: 'config_update', patch }),
  oobeComplete: (completed = true) => postControl({ action: 'oobe_complete', completed }),
  townTest: (baseUrl) => postControl({ action: 'town_test', ...(baseUrl ? { base_url: baseUrl } : {}) }),
  llmTest: (fields = {}) => postControl({ action: 'llm_test', ...fields }),
  llmModels: (fields = {}) => postControl({ action: 'llm_models', ...fields }),
  credImport: (payload) => postControl({ action: 'cred_import', ...payload }),
  credRetire: (slug) => postControl({ action: 'cred_retire', slug }),
  credRestore: (slug, lane = 'park') => postControl({ action: 'cred_restore', slug, lane }),
  mcpRotateToken: () => postControl({ action: 'mcp_rotate_token' }),
  quickWo: (slug, op) => postControl({ action: 'quick_wo', slug, op }),
  backupExport: (kind = 'template') => postControl({ action: 'backup_export', kind }),
  backupImport: (bundle) => postControl({ action: 'backup_import', bundle }),
  serverShutdown: () => postControl({ action: 'server_shutdown' }),
};

const BACKOFF_STEPS_MS = [2000, 5000, 15000];

export function connectTeamStream({ getAfterSeq, onEvent, onHello, onDirty, onDrop }) {
  const disableSse = typeof window.EventSource !== 'function'
    || new URLSearchParams(window.location.search).has('nostream');

  if (disableSse) {
    return { mode: 'poll' };
  }

  let es = null;
  let helloTimeout = 0;
  let reconnectTimer = 0;
  let backoffIdx = 0;
  let notified = false;

  const markDropped = () => {
    const hadNotify = notified;
    notified = false;
    if (hadNotify) onDrop?.();
  };

  const teardown = () => {
    clearTimeout(helloTimeout);
    helloTimeout = 0;
    if (es) {
      try { es.close(); } catch {}
      es = null;
    }
  };

  const scheduleReconnect = () => {
    if (reconnectTimer || document.hidden) return;
    const delay = BACKOFF_STEPS_MS[Math.min(backoffIdx, BACKOFF_STEPS_MS.length - 1)];
    backoffIdx += 1;
    reconnectTimer = window.setTimeout(() => {
      reconnectTimer = 0;
      if (!document.hidden && !es) open();
    }, delay);
  };

  const open = () => {
    if (document.hidden) return;
    teardown();
    clearTimeout(reconnectTimer);
    reconnectTimer = 0;

    const seq = getAfterSeq();
    es = new EventSource(`/team/stream?after=${seq}&notify=1`);

    helloTimeout = window.setTimeout(() => {
      helloTimeout = 0;
      if (!notified) markDropped();
    }, 5000);

    es.onmessage = (msg) => {
      try {
        const parsed = JSON.parse(msg.data);
        backoffIdx = 0;
        onEvent?.(parsed);
      } catch (err) {
        console.warn('[sse] malformed event', err);
      }
    };

    es.addEventListener('hello', () => {
      clearTimeout(helloTimeout);
      helloTimeout = 0;
      backoffIdx = 0;
      notified = true;
      netMetrics.apiVersion = Math.max(netMetrics.apiVersion, 2);
      onHello?.();
    });

    es.addEventListener('dirty', (msg) => {
      backoffIdx = 0;
      try {
        const resources = JSON.parse(msg.data)?.r;
        if (Array.isArray(resources) && resources.length) onDirty?.(resources);
      } catch {}
    });

    es.onerror = () => {
      clearTimeout(helloTimeout);
      helloTimeout = 0;
      markDropped();

      if (document.hidden) {
        teardown();
        clearTimeout(reconnectTimer);
        reconnectTimer = 0;
        return;
      }

      if (!es || es.readyState === EventSource.CLOSED) {
        teardown();
        scheduleReconnect();
      }
    };
  };

  open();

  document.addEventListener('visibilitychange', () => {
    if (document.hidden) {
      clearTimeout(reconnectTimer);
      reconnectTimer = 0;
      teardown();
      notified = false;
    } else if (!es) {
      backoffIdx = 0;
      clearTimeout(reconnectTimer);
      reconnectTimer = 0;
      open();
    }
  });

  window.addEventListener('online', () => {
    if (!document.hidden && !es) {
      backoffIdx = 0;
      clearTimeout(reconnectTimer);
      reconnectTimer = 0;
      open();
    }
  });

  return {
    mode: 'sse',
    isNotified: () => notified,
  };
}
