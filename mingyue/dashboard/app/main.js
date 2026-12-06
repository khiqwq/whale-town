// Application Bootstrap Entrypoint: Wires ArchipelagoEngine, Reactive Store, Workbench Shell, Deep-Links & PWA Service Worker.
import {
  store,
  subscribe,
  bootStore,
  getLane,
} from './store.js';
import { createOfflineOverview } from './map/world.js';
import { ArchipelagoEngine } from './map/engine.js';
import { initWorkbenchShell } from './ui/shell.js';
import { showToast } from './ui/modal.js';

function installCrashBanner() {
  const banner = document.getElementById('crash-banner');
  if (!banner) return;
  const report = (label, err) => {
    const msg = err?.stack || err?.message || String(err);
    console.error(`[${label}]`, err);
    banner.hidden = false;
    banner.textContent = `${label}: ${msg.slice(0, 320)}`;
  };
  window.addEventListener('error', (ev) => {
    if (ev.error) report('RuntimeError', ev.error);
  });
  window.addEventListener('unhandledrejection', (ev) => {
    if (ev.reason) report('UnhandledRejection', ev.reason);
  });
}

function enrichTeamRosterForMap(teamData) {
  if (!teamData?.residents) return [];
  return teamData.residents.map((r) => {
    const ln = getLane(r.lane);
    return {
      ...r,
      color: ln.color,
      laneName: ln.name,
    };
  });
}

async function bootstrap() {
  installCrashBanner();

  const canvas = document.getElementById('viewport-canvas');
  let shell = null;

  const engine = new ArchipelagoEngine(canvas, {
    onHoverTarget: (tip, x, y) => shell?.showMapInspector(tip, x, y, 0),
    onInspectTarget: (tip, x, y) => shell?.showMapInspector(tip, x, y, 4200),
    onCenterBlockChanged: (bid) => shell?.updateCenterLocationPill(bid),
    onSelectBlock: (bid) => {
      if (!shell) return;
      shell.uiState.selectedBlockId = bid;
      if (bid && shell.uiState.view === 'town') {
        shell.switchView('town', { subSection: 'overview', ensureVisible: false });
      }
    },
    onSelectActor: (actorId) => {
      if (!shell || !actorId) return;
      const teamMember = (store.team?.residents || []).find((r) => r.rid === actorId);
      if (teamMember) {
        shell.openResidentDossier(teamMember.slug);
      } else {
        shell.uiState.selectedActorId = actorId;
        shell.switchView('town', { subSection: 'overview', ensureVisible: true });
      }
    },
    onFogChanged: () => shell?.renderHudTelemetry(),
    onSystemNotice: (ev) => {
      if (ev?.payload?.message) showToast(`系统公告：${ev.payload.message}`);
    },
  });

  shell = initWorkbenchShell(engine);

  // Sync Store Streams -> Archipelago Map Engine
  subscribe('overview', ({ overview, moved, arrived, departed }) => {
    engine.applyOverview(overview, { moved, arrived, departed });
  });
  subscribe('townEvents', ({ fresh, initial }) => {
    engine.ingestTownEvents(fresh, initial);
  });
  subscribe('team', (team) => {
    engine.syncTeamRoster(enrichTeamRosterForMap(team));
  });
  subscribe('teamBlocks', () => {
    if (store.overview) {
      engine.syncVillagers();
      engine.requestRedraw();
    }
  });
  subscribe('agentEvent', (ev) => {
    if (!ev?.slug || (ev.kind !== 'thought' && ev.kind !== 'conclusion')) return;
    const v = engine.findTeamVillager(ev.slug);
    if (v && ev.text) engine.speakBubble(v, ev.text, 6200);
  });

  // Parse URL Deep-Link Parameters
  const params = new URLSearchParams(window.location.search);
  const viewParam = params.get('view') || params.get('tab');
  const lightParam = params.get('light');
  const wsParam = params.get('workspace') || params.get('layout');

  if (lightParam && ['auto', 'day', 'night'].includes(lightParam)) {
    shell.setLightMode(lightParam, false);
  }
  if (wsParam) {
    const mapped = { side: 'split', full: 'board', split: 'split', wide: 'wide', board: 'board', map: 'map' }[wsParam];
    if (mapped) shell.applyWorkspaceMode(mapped);
  }
  if (viewParam) {
    const viewMap = {
      team: ['fleet', null],
      fleet: ['fleet', null],
      cmd: ['command', null],
      command: ['command', null],
      brain: ['brain', null],
      assets: ['assets', null],
      market: ['market', null],
      town: ['town', 'overview'],
      feed: ['town', 'feed'],
      news: ['town', 'news'],
      forum: ['town', 'forum'],
      rank: ['town', 'rank'],
      settings: ['settings', null],
      config: ['settings', null],
    }[viewParam];
    if (viewMap) shell.switchView(viewMap[0], { subSection: viewMap[1], ensureVisible: false });
  }
  if (params.get('oobe') === '1') {
    window.setTimeout(() => shell.openOobe(1), 80);
  }

  // Boot Store & Apply Offline Fallback if Unreachable
  await bootStore();

  if (!store.overview) {
    const offline = createOfflineOverview(7);
    store.overview = offline;
    engine.applyOverview(offline);
    shell.renderHudTelemetry();
  }
  if (store.team) {
    engine.syncTeamRoster(enrichTeamRosterForMap(store.team));
  }

  const blockParam = params.get('block');
  const followParam = params.get('follow');
  const zoomParam = Number(params.get('zoom'));

  if (blockParam) {
    shell.focusBlockAndInspect(blockParam, false);
  } else if (followParam) {
    const teamV = engine.findTeamVillager(followParam);
    if (teamV) engine.focusVillager(teamV.id, true);
    else engine.focusVillager(followParam, true);
  }
  if (Number.isFinite(zoomParam) && zoomParam >= 0.3 && zoomParam <= 4.5) {
    engine.tgt.zoom = zoomParam;
    engine.cam.zoom = zoomParam;
    engine.requestRedraw();
  }

  // Expose debug handle & register PWA Service Worker
  window.whaleTown = { engine, store, shell };

  if ('serviceWorker' in navigator && window.location.protocol !== 'file:') {
    const registerSw = () => {
      navigator.serviceWorker.register('./sw.js', { scope: './' }).catch(() => {});
    };
    if (document.readyState === 'complete') registerSw();
    else window.addEventListener('load', registerSw, { once: true });
  }
}

bootstrap();
