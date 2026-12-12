// node --test （在本目录下运行）
// 守护居民档案 leftCol 的空态：items/seeds/plots 全空时不渲染对应分区标题。
import { test } from 'node:test';
import assert from 'node:assert/strict';

const noop = () => {};
const fakeEl = () => ({
  addEventListener: noop, removeEventListener: noop, appendChild: noop,
  classList: { add: noop, remove: noop, toggle: noop, contains: () => false },
  style: {}, setAttribute: noop, querySelector: () => null, querySelectorAll: () => [],
});
globalThis.document = {
  hidden: false, hasFocus: () => true, addEventListener: noop, removeEventListener: noop,
  getElementById: () => null, querySelector: () => null, querySelectorAll: () => [],
  createElement: fakeEl, body: fakeEl(), activeElement: null,
};
globalThis.window = { addEventListener: noop, removeEventListener: noop, matchMedia: () => ({ matches: false }), setTimeout, clearTimeout, location: {} };
globalThis.localStorage = { getItem: () => null, setItem: noop, removeItem: noop };

const { store } = await import('../../store.js');
const { renderFleetView } = await import('./fleet.js');

const TOOLS_HEAD = '持有工具与装备';
const SEEDS_HEAD = '持有种子与在耕农田';

function renderDossier(overrides = {}) {
  store.team = {
    mode: 'observe',
    viewer: { can_control: false },
    lanes: [{ id: 'farm', name: '农务', color: '#7fd6b0', members: ['alice'] }],
    residents: [{
      slug: 'alice', rid: 'r1', nickname: '爱丽丝', lane: 'farm', status: 'awake',
      block: '1,1', hunger: 400, coins: 0, tc: 0, weight: 0, max_weight: 100,
    }],
    ...overrides.team,
  };
  store.residentDetails = new Map([['alice', {
    items: [], seeds: [], plots: [], inv: {}, goods: {}, grids: [], history: [], events: [],
    ...overrides.detail,
  }]]);
  store.inboxes = new Map([['alice', { ok: false }]]);
  store.dmThreads = new Map();
  return renderFleetView({ dossierSlug: 'alice' });
}

test('items/seeds/plots 全为空时不渲染两个持有分区标题', () => {
  const html = renderDossier();
  assert.ok(html.includes('随身物资与料理'), '基线分区应存在，确认渲染了 leftCol');
  assert.equal(html.includes(TOOLS_HEAD), false);
  assert.equal(html.includes(SEEDS_HEAD), false);
});

test('有 items 时渲染工具分区标题（对照，避免空态断言永远成立）', () => {
  const html = renderDossier({ detail: { items: [{ name: '锄头', slot: 'tool', where: 'inv', durability: 1, max_durability: 2 }] } });
  assert.ok(html.includes(TOOLS_HEAD));
  assert.equal(html.includes(SEEDS_HEAD), false);
});
