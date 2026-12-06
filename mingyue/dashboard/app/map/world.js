// Dynamic NxN Archipelago World Builder, Dual-Frame Opaque Terrain Baker, and Zero-Alloc 8-Way BFS.
import { createRng, hashText, gridHash, smoothNoise2D, clampVal } from '../catalog.js';
import { getWorldSprite, createSurface } from './sprites.js';

export const CELL_PX = 16;
export const BLK_W = 20;
export const BLK_H = 15;
export const SEA_MARGIN = 9;
export const DEFAULT_DIM = 5;

export const TERRAIN = {
  ABYSS: 0,
  SEA: 1,
  LAGOON: 2,
  SALTPAN: 3,
  BEACH: 4,
  SALTFLAT: 5,
  STONE: 6,
  LAWN: 7,
  MEADOW: 8,
  WOODLAND: 9,
  PLAZA_STONE: 10,
  PAVED_ROAD: 11,
  DIRT_ROAD: 12,
  ROUGH_TRACK: 13,
  PIER_PLANK: 14,
};

const isAquatic = (t) => t <= TERRAIN.SALTPAN;
const isVegetated = (t) => t === TERRAIN.LAWN || t === TERRAIN.MEADOW || t === TERRAIN.WOODLAND;
const isRoadway = (t) => t >= TERRAIN.PLAZA_STONE && t <= TERRAIN.ROUGH_TRACK;

export const BIOME_LABELS = {
  plaza: '中心广场',
  market: '商业集市',
  port: '远洋大港',
  station: '自由港驿',
  street: '居民街区',
  wild: '荒野商道',
  mine: '浅层矿区',
  mineDeep: '极北深矿',
  forest: '浅层林场',
  forestDeep: '原始巨林',
  salt: '晶盐晒场',
  saltSea: '晶盐内海',
  orchard: '郊野果园',
  orchardRich: '丰产果园',
};

export const ACTIVITY_WEIGHT = {
  HIGH: 4,
  MEDIUM: 3,
  LOW: 2,
  QUIET: 1,
  WARMING_UP: 0,
};

const TIER_MAP = { LOW: 0, MEDIUM: 1, HIGH: 2, UNKNOWN: -1 };

export function resolveRoadCongestion(road) {
  if (road == null) return 0;
  if (typeof road === 'number') return road <= 15 ? 0 : road <= 35 ? 1 : 2;
  if (typeof road === 'string') return TIER_MAP[road] ?? -1;
  if (road.toll != null && !Number.isNaN(Number(road.toll))) {
    const v = Number(road.toll);
    return v <= 15 ? 0 : v <= 35 ? 1 : 2;
  }
  if (road.toll_tier != null) return TIER_MAP[road.toll_tier] ?? -1;
  return -1;
}

export function clampCongestionTier(road) {
  const t = resolveRoadCongestion(road);
  return t < 0 ? 1 : t;
}

export function resolveGridDim(overview) {
  const declared = Number(overview?.town?.grid_dim);
  if (Number.isInteger(declared) && declared >= 1 && declared <= 15) return declared;
  let maxCoord = 0;
  for (const blk of overview?.blocks || []) {
    maxCoord = Math.max(maxCoord, (blk.x ?? 0) + 1, (blk.y ?? 0) + 1);
  }
  return maxCoord >= 1 ? maxCoord : DEFAULT_DIM;
}

export function classifyBlockBiome(blk, dim = DEFAULT_DIM) {
  const title = blk.name || '';
  const onPerimeter = dim >= 5
    ? (blk.x === 0 || blk.y === 0 || blk.x === dim - 1 || blk.y === dim - 1)
    : /深|巨|晶盐海|丰产/.test(title);

  switch (blk.specialty) {
    case 'ORE': return onPerimeter ? 'mineDeep' : 'mine';
    case 'WOOD': return onPerimeter ? 'forestDeep' : 'forest';
    case 'SALT': return onPerimeter ? 'saltSea' : 'salt';
    case 'FRUIT': return onPerimeter ? 'orchardRich' : 'orchard';
    default: break;
  }
  if (/广场/.test(title)) return 'plaza';
  if (/集市/.test(title)) return 'market';
  if (/大港|港口/.test(title)) return 'port';
  if (/驿站|自由港/.test(title)) return 'station';
  if (/新手街/.test(title)) return 'street';
  const center = Math.floor(dim / 2);
  if (blk.x === center && blk.y === center) return 'plaza';
  return 'wild';
}

// Strictly excludes road toll/tollTier so fluctuating road tolls NEVER rebake 20MB terrain!
export function computeWorldSig(overview) {
  const dim = resolveGridDim(overview);
  const blkPart = (overview.blocks || [])
    .map((b) => {
      const bld = Object.entries(b.buildings || {})
        .filter(([, n]) => n > 0)
        .sort(([a], [c]) => a.localeCompare(c))
        .map(([k, n]) => `${k}:${n}`)
        .join(',');
      return `${b.block_id}:${b.name || ''}:${b.specialty || ''}:${bld}`;
    })
    .join('|');
  const roadTopo = (overview.roads || [])
    .map((r) => `${r.block_a}-${r.block_b}`)
    .join(',');
  return `${dim}#${blkPart}#${roadTopo}`;
}

const OFFLINE_PRESET_5X5 = [
  ['极北深矿', 'ORE'], ['北境荒道', null], ['北港驿站', null], ['东北林道', null], ['极东巨林', 'WOOD'],
  ['西北商道', null], ['浅层矿区', 'ORE'], ['北郊果园', 'FRUIT'], ['浅层林区', 'WOOD'], ['东境商道', null],
  ['西部自由港', null], ['西新手街', null], ['鲸鲸广场', null], ['东新手街', null], ['东部自由港', null],
  ['西南商道', null], ['浅层盐场', 'SALT'], ['南新手街', null], ['内圈集市', null], ['东南商道', null],
  ['极南晶盐海', 'SALT'], ['南境荒道', null], ['南境丰产果园', 'FRUIT'], ['东南航道', null], ['远洋大港', null],
];

export function createOfflineOverview() {
  const blocks = [];
  const roads = [];
  for (let y = 0; y < DEFAULT_DIM; y++) {
    for (let x = 0; x < DEFAULT_DIM; x++) {
      const [name, specialty] = OFFLINE_PRESET_5X5[y * DEFAULT_DIM + x];
      blocks.push({
        block_id: `${x},${y}`,
        x,
        y,
        name,
        specialty,
        description: '',
        residents_count: 0,
        residents: [],
        buildings: {},
        occupied_grids: 0,
      });
      const core = (ax, ay) => ax >= 1 && ax <= 3 && ay >= 1 && ay <= 3;
      if (x < DEFAULT_DIM - 1) {
        roads.push({
          road_id: `${x},${y}__${x + 1},${y}`,
          block_a: `${x},${y}`,
          block_b: `${x + 1},${y}`,
          toll: core(x, y) && core(x + 1, y) ? 10 : 40,
          total_crossings: 0,
        });
      }
      if (y < DEFAULT_DIM - 1) {
        roads.push({
          road_id: `${x},${y}__${x},${y + 1}`,
          block_a: `${x},${y}`,
          block_b: `${x},${y + 1}`,
          toll: core(x, y) && core(x, y + 1) ? 10 : 40,
          total_crossings: 0,
        });
      }
    }
  }
  return { town: { name: '鲸鲸小镇', grid_dim: DEFAULT_DIM }, blocks, roads, summary: {} };
}

const BIOME_GROUND = {
  plaza: TERRAIN.LAWN,
  market: TERRAIN.LAWN,
  port: TERRAIN.LAWN,
  station: TERRAIN.LAWN,
  street: TERRAIN.LAWN,
  wild: TERRAIN.LAWN,
  mine: TERRAIN.LAWN,
  mineDeep: TERRAIN.STONE,
  forest: TERRAIN.WOODLAND,
  forestDeep: TERRAIN.WOODLAND,
  salt: TERRAIN.BEACH,
  saltSea: TERRAIN.SALTFLAT,
  orchard: TERRAIN.MEADOW,
  orchardRich: TERRAIN.MEADOW,
};

const PERIMETER_LOTS = [
  [6, 0], [11, 0], [6, 12], [11, 12], [3, 0], [14, 0], [3, 12], [14, 12],
  [0, 3], [17, 3], [0, 9], [17, 9], [0, 0], [17, 0], [0, 12], [17, 12],
];
const HARBOR_LOTS = [[6, 0], [3, 0], [0, 0], [0, 3], [3, 3], [6, 3], [0, 9], [3, 6], [0, 6], [6, 6]];

// LANDMARK placed first so prestigious monuments secure prime plaza/harbor frontage
const BUILDING_PRIORITY = ['LANDMARK', 'WORKSHOP', 'KITCHEN', 'TRADE_POST', 'WAREHOUSE', 'RELAY_BEACON'];

function precomputeBlockFogClouds(blockId) {
  const baseSeed = hashText(`mist:${blockId}`);
  const span = BLK_W * CELL_PX + 92;
  const maxH = BLK_H * CELL_PX - 26;
  const clouds = [];
  for (let i = 0; i < 6; i++) {
    const h = hashText(`${baseSeed}:${i}`);
    clouds.push({
      mistIdx: h % 4,
      speed: 4.2 + ((h >> 4) % 50) * 0.1,
      offset: (h >> 8) % span,
      baseY: 7 + ((h >> 16) % maxH),
      phase: i * 1.65,
      alphaScale: 0.72 + ((h >> 2) % 4) * 0.08,
      span,
    });
  }
  return clouds;
}

export function buildArchipelago(overview) {
  const dim = resolveGridDim(overview);
  const tilesW = dim * BLK_W + SEA_MARGIN * 2;
  const tilesH = dim * BLK_H + SEA_MARGIN * 2;
  const pixelW = tilesW * CELL_PX;
  const pixelH = tilesH * CELL_PX;

  const tiles = new Uint8Array(tilesW * tilesH);
  const blocked = new Uint8Array(tilesW * tilesH);
  const roadMask = new Uint8Array(tilesW * tilesH);
  const props = [];
  const blocks = {};
  const gates = [];

  const cellIndex = (tx, ty) => ty * tilesW + tx;
  const inside = (tx, ty) => tx >= 0 && ty >= 0 && tx < tilesW && ty < tilesH;

  const minLandX = SEA_MARGIN;
  const minLandY = SEA_MARGIN;
  const maxLandX = SEA_MARGIN + dim * BLK_W - 1;
  const maxLandY = SEA_MARGIN + dim * BLK_H - 1;

  for (const raw of overview.blocks || []) {
    const kind = classifyBlockBiome(raw, dim);
    const tx0 = SEA_MARGIN + raw.x * BLK_W;
    const ty0 = SEA_MARGIN + raw.y * BLK_H;
    blocks[raw.block_id] = {
      id: raw.block_id,
      x: raw.x,
      y: raw.y,
      name: raw.name,
      specialty: raw.specialty,
      kind,
      tx0,
      ty0,
      cx: (tx0 + 10) * CELL_PX,
      cy: (ty0 + 8) * CELL_PX,
      buildings: raw.buildings || {},
      workSpots: [],
      poiTiles: [],
      walkTiles: [],
      roadTiles: [],
      resProps: [],
      overflowCount: 0,
      fogClouds: precomputeBlockFogClouds(raw.block_id),
    };
  }

  const blockByCoord = (bx, by) => blocks[`${bx},${by}`];
  const portBlk = Object.values(blocks).find((b) => b.kind === 'port');
  const saltSeaBlk = Object.values(blocks).find((b) => b.kind === 'saltSea');

  // 1. Coastline & Biome Ground
  for (let ty = 0; ty < tilesH; ty++) {
    for (let tx = 0; tx < tilesW; tx++) {
      const distOut = Math.max(minLandX - tx, tx - maxLandX, minLandY - ty, ty - maxLandY);
      const n0 = smoothNoise2D(tx * 0.21, ty * 0.21, 7);
      let terrain;
      if (distOut > 0) {
        const beachWidth = 0.9 + n0 * 3.0 + smoothNoise2D(tx * 0.58, ty * 0.58, 8) * 0.85;
        terrain = distOut < beachWidth
          ? TERRAIN.BEACH
          : distOut < beachWidth + 2.3 + smoothNoise2D(tx * 0.3, ty * 0.3, 9) * 1.5
            ? TERRAIN.SEA
            : TERRAIN.ABYSS;
      } else {
        const wx = tx + (smoothNoise2D(tx * 0.32, ty * 0.32, 11) - 0.5) * 3.2;
        const wy = ty + (smoothNoise2D(tx * 0.32 + 37, ty * 0.32 + 37, 12) - 0.5) * 3.2;
        const owner = blockByCoord(
          clampVal(Math.floor((wx - SEA_MARGIN) / BLK_W), 0, dim - 1),
          clampVal(Math.floor((wy - SEA_MARGIN) / BLK_H), 0, dim - 1),
        );
        terrain = owner ? BIOME_GROUND[owner.kind] : TERRAIN.LAWN;
        if (owner?.kind === 'mine' && smoothNoise2D(tx * 0.28, ty * 0.28, 21) > 0.5) terrain = TERRAIN.STONE;
        if (owner?.kind === 'salt' && smoothNoise2D(tx * 0.3, ty * 0.3, 22) > 0.52) terrain = TERRAIN.SALTFLAT;
        if (owner?.kind === 'wild') {
          const patch = smoothNoise2D(tx * 0.25, ty * 0.25, 25 + owner.x * 5 + owner.y);
          if (patch < 0.3) terrain = TERRAIN.MEADOW;
        }
        if (distOut > -2.5 * smoothNoise2D(tx * 0.27, ty * 0.27, 31) + 0.4 && terrain !== TERRAIN.STONE && terrain !== TERRAIN.SALTFLAT) {
          terrain = TERRAIN.BEACH;
        }
      }
      if (portBlk && tx >= portBlk.tx0 && ty >= portBlk.ty0 && (tx - portBlk.tx0 >= 16 || ty - portBlk.ty0 >= 12)) {
        terrain = TERRAIN.SEA;
      }
      if (saltSeaBlk) {
        const lx = tx - saltSeaBlk.tx0;
        const ly = ty - saltSeaBlk.ty0;
        const ell = ((lx + 2) / 10.5) ** 2 + ((16 - ly) / 8.2) ** 2;
        if (lx < 12 && ly > 5 && ell < 1 + (n0 - 0.5) * 0.34) terrain = TERRAIN.LAGOON;
        else if (lx < 14 && ly > 3 && ell < 1.5 && !isAquatic(terrain)) terrain = TERRAIN.SALTFLAT;
      }
      tiles[cellIndex(tx, ty)] = terrain;
    }
  }

  // 2. Plazas, Saltpans & Harbor Piers
  const paintRectLocal = (blk, lx, ly, w, h, t) => {
    for (let dy = 0; dy < h; dy++) {
      for (let dx = 0; dx < w; dx++) {
        if (inside(blk.tx0 + dx + lx, blk.ty0 + dy + ly)) {
          tiles[cellIndex(blk.tx0 + lx + dx, blk.ty0 + ly + dy)] = t;
        }
      }
    }
  };

  for (const blk of Object.values(blocks)) {
    if (blk.kind === 'plaza' || blk.kind === 'market') paintRectLocal(blk, 3, 3, 14, 9, TERRAIN.PLAZA_STONE);
    if (blk.kind === 'port') {
      paintRectLocal(blk, 12, 0, 4, 12, TERRAIN.PLAZA_STONE);
      paintRectLocal(blk, 3, 9, 13, 3, TERRAIN.PLAZA_STONE);
      paintRectLocal(blk, 16, 7, 6, 2, TERRAIN.PIER_PLANK);
      paintRectLocal(blk, 9, 12, 2, 4, TERRAIN.PIER_PLANK);
      paintRectLocal(blk, 17, 12, 3, 3, TERRAIN.STONE);
    }
    if (blk.kind === 'salt') {
      for (const [px, py] of [[2, 2], [13, 2], [2, 10], [13, 10]]) paintRectLocal(blk, px, py, 5, 3, TERRAIN.SALTPAN);
    }
    if (blk.kind === 'station') {
      if (blk.x === 0) paintRectLocal(blk, -6, 7, 6, 2, TERRAIN.PIER_PLANK);
      if (blk.x === dim - 1) paintRectLocal(blk, BLK_W, 7, 6, 2, TERRAIN.PIER_PLANK);
      if (blk.y === 0) paintRectLocal(blk, 9, -6, 2, 6, TERRAIN.PIER_PLANK);
      if (blk.y === dim - 1) paintRectLocal(blk, 9, BLK_H, 2, 6, TERRAIN.PIER_PLANK);
    }
  }

  // 3. Inter-Block Roads (Neutral timeless stone/cobble road surface independent of toll fluctuations)
  const layRoad = (tx, ty, innerRoad) => {
    if (!inside(tx, ty)) return;
    const i = cellIndex(tx, ty);
    roadMask[i] = 1;
    if (tiles[i] !== TERRAIN.PIER_PLANK && tiles[i] !== TERRAIN.PLAZA_STONE) {
      tiles[i] = innerRoad ? TERRAIN.PAVED_ROAD : TERRAIN.DIRT_ROAD;
    }
  };

  for (const r of overview.roads || []) {
    const a = blocks[r.block_a];
    const b = blocks[r.block_b];
    if (!a || !b) continue;
    const [p, q] = a.x + a.y <= b.x + b.y ? [a, b] : [b, a];
    const isCore = p.x > 0 && p.y > 0 && q.x < dim - 1 && q.y < dim - 1;
    if (p.y === q.y) {
      for (let tx = p.tx0 + 9; tx <= q.tx0 + 10; tx++) {
        layRoad(tx, p.ty0 + 7, isCore);
        layRoad(tx, p.ty0 + 8, isCore);
      }
      gates.push({ road: r, a: p.id, b: q.id, tx: q.tx0, ty: p.ty0 + 6, px: (q.tx0 + 0.5) * CELL_PX, py: (p.ty0 + 6) * CELL_PX - 6 });
    } else {
      for (let ty = p.ty0 + 7; ty <= q.ty0 + 8; ty++) {
        layRoad(p.tx0 + 9, ty, isCore);
        layRoad(p.tx0 + 10, ty, isCore);
      }
      gates.push({ road: r, a: p.id, b: q.id, tx: p.tx0 + 11, ty: q.ty0, px: (p.tx0 + 11.5) * CELL_PX, py: q.ty0 * CELL_PX - 6 });
    }
  }

  // 4. Structures, Landmarks & Natural Resources
  const canPlaceTile = (tx, ty, allowRoad = false) => {
    if (!inside(tx, ty)) return false;
    const i = cellIndex(tx, ty);
    if (isAquatic(tiles[i]) || tiles[i] === TERRAIN.PIER_PLANK || blocked[i]) return false;
    if (!allowRoad && roadMask[i]) return false;
    return true;
  };

  const footprintFree = (tx, ty, w = 1, h = 1, allowRoad = false) => {
    for (let dy = 0; dy < h; dy++) {
      for (let dx = 0; dx < w; dx++) {
        if (!canPlaceTile(tx + dx, ty + dy, allowRoad)) return false;
      }
    }
    return true;
  };

  const placeProp = (blk, spriteName, variant, tx, ty, w = 1, h = 1, extra = {}) => {
    const spr = getWorldSprite(spriteName, variant);
    for (let dy = 0; dy < h; dy++) {
      for (let dx = 0; dx < w; dx++) {
        if (inside(tx + dx, ty + dy)) blocked[cellIndex(tx + dx, ty + dy)] = 1;
      }
    }
    const entity = {
      name: spriteName,
      variant,
      spr,
      x: (tx + w / 2) * CELL_PX + (extra.dx || 0),
      y: (ty + h) * CELL_PX - 2 + (extra.dy || 0),
      tx,
      ty,
      w,
      h,
      bid: blk.id,
      ...extra,
    };
    props.push(entity);
    if (extra.res) blk.resProps.push(entity);
    if (extra.poi) blk.poiTiles.push([tx + Math.floor(w / 2), ty + h]);
    return entity;
  };

  const tryLocal = (blk, name, variant, lx, ly, w = 1, h = 1, extra = {}) => (
    footprintFree(blk.tx0 + lx, blk.ty0 + ly, w, h)
      ? placeProp(blk, name, variant, blk.tx0 + lx, blk.ty0 + ly, w, h, extra)
      : null
  );

  const floatProp = (blk, name, variant, px, py, extra = {}) => {
    const entity = {
      name,
      variant,
      spr: getWorldSprite(name, variant),
      x: blk.tx0 * CELL_PX + px,
      y: blk.ty0 * CELL_PX + py,
      tx: -1,
      ty: -1,
      w: 0,
      h: 0,
      bid: blk.id,
      ...extra,
    };
    props.push(entity);
    return entity;
  };

  const placeBlockBuildings = (blk, candidateLots) => {
    const queue = [];
    for (const kind of BUILDING_PRIORITY) {
      const count = blk.buildings[kind] || 0;
      for (let i = 0; i < count; i++) queue.push(kind);
    }
    for (const [kind, count] of Object.entries(blk.buildings)) {
      if (!BUILDING_PRIORITY.includes(kind)) {
        for (let i = 0; i < count; i++) queue.push('WAREHOUSE');
      }
    }
    let cursor = 0;
    for (const bType of queue) {
      while (cursor < candidateLots.length && !footprintFree(blk.tx0 + candidateLots[cursor][0], blk.ty0 + candidateLots[cursor][1] + 1, 3, 2, true)) {
        cursor += 1;
      }
      if (cursor >= candidateLots.length) {
        blk.overflowCount += 1;
        continue;
      }
      const [lx, ly] = candidateLots[cursor++];
      if (bType === 'RELAY_BEACON') {
        placeProp(blk, bType, 0, blk.tx0 + lx + 1, blk.ty0 + ly + 2, 1, 1, { building: bType, poi: true });
      } else if (bType === 'TRADE_POST') {
        placeProp(blk, bType, 0, blk.tx0 + lx, blk.ty0 + ly + 2, 3, 1, { building: bType, poi: true });
      } else {
        placeProp(blk, bType, 0, blk.tx0 + lx, blk.ty0 + ly + 1, 3, 2, { building: bType, poi: true });
      }
    }
    return candidateLots.slice(cursor);
  };

  const scatterNatural = (blk, rng, targetCount, picker, gap = 1) => {
    let placed = 0;
    for (let attempt = 0; attempt < targetCount * 13 && placed < targetCount; attempt++) {
      const lx = Math.floor(rng() * BLK_W);
      const ly = Math.floor(rng() * BLK_H);
      const tx = blk.tx0 + lx;
      const ty = blk.ty0 + ly;
      if (!footprintFree(tx, ty)) continue;
      if (isRoadway(tiles[cellIndex(tx, ty)])) continue;
      let clear = true;
      for (let dy = -gap; dy <= gap && clear; dy++) {
        for (let dx = -gap; dx <= gap; dx++) {
          if (inside(tx + dx, ty + dy) && (blocked[cellIndex(tx + dx, ty + dy)] || roadMask[cellIndex(tx + dx, ty + dy)])) {
            clear = false;
            break;
          }
        }
      }
      if (!clear) continue;
      const [sName, sVar, ex] = picker(rng);
      placeProp(blk, sName, sVar, tx, ty, 1, 1, { dx: Math.floor(rng() * 5) - 2, ...(ex || {}) });
      placed += 1;
    }
  };

  const pickWoodTree = (rng) => (rng() < 0.6 ? ['oak', Math.floor(rng() * 6)] : ['pine', Math.floor(rng() * 6)]);

  for (const blk of Object.values(blocks)) {
    const rng = createRng(hashText(`block:${blk.id}`));
    switch (blk.kind) {
      case 'plaza': {
        placeProp(blk, 'fountain', 0, blk.tx0 + 8, blk.ty0 + 5, 4, 3, { anim: 'fountain' });
        placeProp(blk, 'lockers', 0, blk.tx0 + 4, blk.ty0 + 3, 2, 1, { poi: true, label: '个人储物柜' });
        placeProp(blk, 'board', 0, blk.tx0 + 13, blk.ty0 + 3, 2, 1, { poi: true, label: '城镇告示栏' });
        for (const [lx, ly] of [[3, 5], [16, 5], [3, 10], [16, 10]]) tryLocal(blk, 'lamp', 0, lx, ly);
        tryLocal(blk, 'bench', 0, 5, 11, 2, 1, { poi: true });
        tryLocal(blk, 'bench', 0, 13, 11, 2, 1, { poi: true });
        const rem = placeBlockBuildings(blk, PERIMETER_LOTS);
        for (const [lx, ly] of rem) {
          if (rng() < 0.7) tryLocal(blk, rng() < 0.5 ? 'oak' : 'pine', Math.floor(rng() * 6), lx + 1, ly + 1);
        }
        break;
      }
      case 'market': {
        let sv = 0;
        for (const [lx, ly] of [[4, 3], [7, 3], [11, 3], [14, 3], [4, 10], [14, 10]]) {
          tryLocal(blk, 'stall', sv++, lx, ly, 2, 2, { poi: true });
        }
        tryLocal(blk, 'well', 0, 12, 10);
        for (const [lx, ly] of [[3, 6], [16, 6], [3, 9], [16, 9]]) tryLocal(blk, 'lamp', 0, lx, ly);
        const rem = placeBlockBuildings(blk, PERIMETER_LOTS);
        for (const [lx, ly] of rem) {
          if (rng() < 0.65) tryLocal(blk, 'oak', Math.floor(rng() * 5), lx + 1, ly + 1);
        }
        break;
      }
      case 'port': {
        floatProp(blk, 'ship', 0, 18.4 * CELL_PX, 6.6 * CELL_PX, { anim: 'bob' });
        floatProp(blk, 'boat', 1, 12.5 * CELL_PX, 13.5 * CELL_PX, { anim: 'bob' });
        placeProp(blk, 'lighthouse', 0, blk.tx0 + 18, blk.ty0 + 13, 1, 1, { label: '远洋灯塔' });
        for (const [lx, ly] of [[12, 9], [15, 6], [11, 11]]) tryLocal(blk, 'lamp', 0, lx, ly);
        tryLocal(blk, 'anchor', 0, 7, 10);
        tryLocal(blk, 'crates', 0, 13, 4);
        placeBlockBuildings(blk, HARBOR_LOTS);
        break;
      }
      case 'mine':
      case 'mineDeep': {
        const deep = blk.kind === 'mineDeep';
        if (deep) {
          tryLocal(blk, 'mine', 0, 3, 1, 4, 3, { poi: true, label: '深层矿脉入口' });
          tryLocal(blk, 'lamp', 0, 8, 5);
        } else {
          tryLocal(blk, 'shaft', 0, 4, 3, 2, 2, { poi: true, label: '矿井绞车' });
        }
        tryLocal(blk, 'cart', 0, 7, 5);
        placeBlockBuildings(blk, PERIMETER_LOTS);
        scatterNatural(blk, rng, deep ? 16 : 10, (r) => ['oreRock', Math.floor(r() * 6), { res: 'ORE' }], 1);
        scatterNatural(blk, rng, 6, (r) => ['pine', Math.floor(r() * 6)], 1);
        break;
      }
      case 'forest':
      case 'forestDeep': {
        const deep = blk.kind === 'forestDeep';
        if (!deep) tryLocal(blk, 'cottage', 2, 13, 2, 3, 2, { poi: true, label: '护林木屋' });
        placeBlockBuildings(blk, PERIMETER_LOTS);
        if (deep) scatterNatural(blk, rng, 8, (r) => ['oakBig', Math.floor(r() * 3), { res: 'WOOD' }], 2);
        scatterNatural(blk, rng, deep ? 24 : 30, (r) => [...pickWoodTree(r), { res: 'WOOD' }], 1);
        scatterNatural(blk, rng, 4, () => ['stump', 0], 0);
        break;
      }
      case 'salt':
      case 'saltSea': {
        tryLocal(blk, 'hut', 0, blk.kind === 'salt' ? 6 : 13, 4, 2, 2, { poi: true, label: '盐场值班棚' });
        placeBlockBuildings(blk, PERIMETER_LOTS);
        scatterNatural(blk, rng, 12, (r) => [blk.kind === 'saltSea' && r() < 0.55 ? 'crystal' : 'saltpile', 0, { res: 'SALT' }], 1);
        break;
      }
      case 'orchard':
      case 'orchardRich': {
        const rich = blk.kind === 'orchardRich';
        tryLocal(blk, 'barn', 0, 14, 11, 3, 2, { poi: true, label: rich ? '丰产果仓' : '果园谷仓' });
        placeBlockBuildings(blk, PERIMETER_LOTS);
        const xs = rich ? [1, 3, 5, 7, 12, 14, 16, 18] : [1, 4, 7, 12, 15, 18];
        let fv = 0;
        for (const ly of [2, 5, 11, 13]) {
          for (const lx of xs) {
            tryLocal(blk, rich ? 'fruitTreeRich' : 'fruitTree', fv++, lx, ly, 1, 1, { res: 'FRUIT' });
          }
        }
        tryLocal(blk, 'scarecrow', 0, 6, 9);
        break;
      }
      case 'station': {
        tryLocal(blk, 'inn', 0, 12, 3, 4, 3, { poi: true, label: '港驿客栈' });
        tryLocal(blk, 'campfire', 0, 4, 11, 1, 1, { anim: 'fire' });
        tryLocal(blk, 'lamp', 0, 8, 6);
        placeBlockBuildings(blk, PERIMETER_LOTS);
        scatterNatural(blk, rng, 8, pickWoodTree, 1);
        break;
      }
      case 'street': {
        let cv = blk.x + blk.y * 2;
        for (const [lx, ly] of [[3, 3], [13, 3], [3, 11], [14, 11]]) {
          tryLocal(blk, 'cottage', cv++, lx, ly, 3, 2, { poi: true });
        }
        for (const [lx, ly] of [[8, 4], [11, 11]]) tryLocal(blk, 'lamp', 0, lx, ly);
        placeBlockBuildings(blk, PERIMETER_LOTS);
        scatterNatural(blk, rng, 7, pickWoodTree, 1);
        break;
      }
      default: {
        tryLocal(blk, 'milestone', 0, 11, 6);
        if (rng() < 0.48) tryLocal(blk, 'campfire', 0, 12, 11, 1, 1, { anim: 'fire' });
        placeBlockBuildings(blk, PERIMETER_LOTS);
        scatterNatural(blk, rng, 12, pickWoodTree, 1);
        scatterNatural(blk, rng, 5, (r) => ['bush', Math.floor(r() * 3)], 0);
        break;
      }
    }
  }

  for (const gate of gates) {
    const owner = blocks[gate.b];
    if (owner && footprintFree(gate.tx, gate.ty, 1, 1, false)) {
      placeProp(owner, 'sign', 0, gate.tx, gate.ty, 1, 1, { gate });
    }
  }

  // 5. Walkability Grid & Activity Spots
  const walkable = new Uint8Array(tilesW * tilesH);
  for (let ty = 0; ty < tilesH; ty++) {
    for (let tx = 0; tx < tilesW; tx++) {
      const i = cellIndex(tx, ty);
      walkable[i] = !blocked[i] && !isAquatic(tiles[i]) ? 1 : 0;
    }
  }
  const canStep = (tx, ty) => inside(tx, ty) && walkable[cellIndex(tx, ty)] === 1;

  for (const blk of Object.values(blocks)) {
    for (let ly = 0; ly < BLK_H; ly++) {
      for (let lx = 0; lx < BLK_W; lx++) {
        const tx = blk.tx0 + lx;
        const ty = blk.ty0 + ly;
        if (!canStep(tx, ty)) continue;
        blk.walkTiles.push([tx, ty]);
        if (roadMask[cellIndex(tx, ty)]) blk.roadTiles.push([tx, ty]);
      }
    }
    for (const node of blk.resProps) {
      const sides = [[node.tx - 1, node.ty, 2], [node.tx + node.w, node.ty, 1], [node.tx, node.ty + 1, 3]];
      for (const [sx, sy, dir] of sides) {
        if (canStep(sx, sy)) {
          blk.workSpots.push({ tx: sx, ty: sy, face: dir, res: node.res, node });
          break;
        }
      }
    }
    blk.poiTiles = blk.poiTiles.filter(([px, py]) => canStep(px, py));
    if (!blk.walkTiles.length) blk.walkTiles.push([blk.tx0 + 9, blk.ty0 + 7]);
  }

  props.sort((a, b) => a.y - b.y);

  return {
    dim,
    tilesW,
    tilesH,
    width: pixelW,
    height: pixelH,
    tiles,
    roadMask,
    walkable,
    canStep,
    cellIndex,
    props,
    blocks,
    gates,
    signature: computeWorldSig(overview),
  };
}

/* ================================================================ Dual-Frame Opaque Terrain Baker */
const TERRAIN_SWATCH = {
  [TERRAIN.ABYSS]: ['#1c4562', '#245374', '#163952'],
  [TERRAIN.SEA]: ['#2c6284', '#3c789c', '#255574'],
  [TERRAIN.LAGOON]: ['#5b9ab0', '#84becf', '#4b8ba2'],
  [TERRAIN.SALTPAN]: ['#84b8c5', '#c2dfe5', '#70a6b4'],
  [TERRAIN.BEACH]: ['#d8c89a', '#e6d8b0', '#c4b282'],
  [TERRAIN.SALTFLAT]: ['#f0f2ed', '#ffffff', '#d4dddc'],
  [TERRAIN.STONE]: ['#a89b87', '#beb19b', '#8e816b'],
  [TERRAIN.LAWN]: ['#5d9c48', '#72ae5a', '#4d883c'],
  [TERRAIN.MEADOW]: ['#6aa655', '#82b76a', '#599346'],
  [TERRAIN.WOODLAND]: ['#467d3c', '#568e4a', '#3a6c33'],
  [TERRAIN.PLAZA_STONE]: ['#ccba9e', '#ded0b6', '#a69478'],
  [TERRAIN.PAVED_ROAD]: ['#dbd0b8', '#eae0cc', '#b6a58a'],
  [TERRAIN.DIRT_ROAD]: ['#d4ab6e', '#e2bf86', '#bb9255'],
  [TERRAIN.ROUGH_TRACK]: ['#b28c5b', '#c5a172', '#916e3d'],
  [TERRAIN.PIER_PLANK]: ['#b87940', '#d69b5e', '#8d5328'],
};

const WILDFLOWERS = ['#ffffff', '#ffe268', '#f698b6', '#c498f0', '#ff8868'];

function bakeSingleTile(ctx, kind, pxX, pxY, tx, ty, waterFrame) {
  const [base, hi, lo] = TERRAIN_SWATCH[kind];
  const rng = createRng(((tx * 73856093) ^ (ty * 19349663)) >>> 0);
  ctx.fillStyle = base;
  ctx.fillRect(pxX, pxY, CELL_PX, CELL_PX);

  if (isVegetated(kind)) {
    for (let i = 0; i < 4; i++) {
      const gx = pxX + 1 + Math.floor(rng() * 13);
      const gy = pxY + 1 + Math.floor(rng() * 12);
      ctx.fillStyle = hi;
      ctx.fillRect(gx, gy, 1, 2);
      ctx.fillStyle = lo;
      ctx.fillRect(gx + 1, gy + 1, 1, 2);
    }
    const blossomRoll = rng();
    const rate = kind === TERRAIN.MEADOW ? 0.2 : kind === TERRAIN.LAWN ? 0.06 : 0.025;
    if (blossomRoll < rate) {
      const fx = pxX + 4 + Math.floor(rng() * 8);
      const fy = pxY + 4 + Math.floor(rng() * 8);
      ctx.fillStyle = WILDFLOWERS[Math.floor(rng() * WILDFLOWERS.length)];
      ctx.fillRect(fx - 1, fy, 3, 1);
      ctx.fillRect(fx, fy - 1, 1, 3);
    }
  } else if (kind === TERRAIN.PLAZA_STONE || kind === TERRAIN.PAVED_ROAD) {
    const brickH = kind === TERRAIN.PLAZA_STONE ? 4 : 8;
    ctx.fillStyle = lo;
    ctx.fillRect(pxX, pxY, CELL_PX, CELL_PX);
    for (let sy = 0; sy < CELL_PX; sy += brickH) {
      const rowIdx = Math.floor((ty * CELL_PX + sy) / brickH);
      const shift = (rowIdx & 1) * 4;
      for (let sx = -shift; sx < CELL_PX; sx += 8) {
        const x0 = Math.max(0, sx);
        const x1 = Math.min(CELL_PX, sx + 7);
        if (x1 <= x0) continue;
        const h = gridHash(Math.floor((tx * CELL_PX + sx) / 8), rowIdx, 5);
        ctx.fillStyle = h > 0.72 ? hi : base;
        ctx.fillRect(pxX + x0, pxY + sy, x1 - x0, brickH - 1);
      }
    }
  } else if (kind === TERRAIN.PIER_PLANK) {
    for (let dx = 0; dx < CELL_PX; dx += 4) {
      ctx.fillStyle = lo;
      ctx.fillRect(pxX + dx + 3, pxY, 1, CELL_PX);
      ctx.fillStyle = hi;
      ctx.fillRect(pxX + dx, pxY, 1, CELL_PX);
    }
  } else if (isAquatic(kind)) {
    const waves = kind === TERRAIN.ABYSS ? 1 : 2;
    for (let i = 0; i < waves; i++) {
      const wx = pxX + 1 + ((Math.floor(rng() * 10) + waterFrame * 3) % 11);
      const wy = pxY + 3 + Math.floor(rng() * 10);
      ctx.fillStyle = hi;
      ctx.fillRect(wx, wy, 3 + Math.floor(rng() * 2), 1);
    }
  } else {
    for (let i = 0; i < 3; i++) {
      ctx.fillStyle = lo;
      ctx.fillRect(pxX + Math.floor(rng() * 14), pxY + Math.floor(rng() * 14), 2, 1);
    }
  }
}

function bakeShorelineTransitions(ctx, world, kind, pxX, pxY, tx, ty, waterFrame) {
  const { tilesW, tilesH, tiles } = world;
  const sample = (x, y) => (x < 0 || y < 0 || x >= tilesW || y >= tilesH ? TERRAIN.ABYSS : tiles[y * tilesW + x]);
  const dirs = [[0, -1], [1, 0], [0, 1], [-1, 0]];
  for (let side = 0; side < 4; side++) {
    const nb = sample(tx + dirs[side][0], ty + dirs[side][1]);
    if (nb === kind) continue;
    if (isAquatic(kind) && kind !== TERRAIN.SALTPAN && (!isAquatic(nb) || nb === TERRAIN.SALTPAN) && nb !== TERRAIN.PIER_PLANK) {
      const seed = (tx * 31 + ty * 17 + side * 7) | 0;
      for (let i = 0; i < CELL_PX; i++) {
        const foam = gridHash(seed, i + waterFrame * 5, 3);
        if (foam <= 0.32) continue;
        ctx.fillStyle = '#e8f6ff';
        if (side === 0) ctx.fillRect(pxX + i, pxY + 1, 1, 1);
        else if (side === 2) ctx.fillRect(pxX + i, pxY + CELL_PX - 2, 1, 1);
        else if (side === 3) ctx.fillRect(pxX + 1, pxY + i, 1, 1);
        else ctx.fillRect(pxX + CELL_PX - 2, pxY + i, 1, 1);
      }
    }
  }
}

export function bakeArchipelagoTerrain(world) {
  const { tilesW, tilesH, width, height, tiles, props } = world;
  const frames = [];

  for (let frameIdx = 0; frameIdx < 2; frameIdx++) {
    const { canvas, ctx } = createSurface(width, height, { opaque: true });
    ctx.imageSmoothingEnabled = false;

    if (frameIdx === 0) {
      for (let ty = 0; ty < tilesH; ty++) {
        for (let tx = 0; tx < tilesW; tx++) {
          const t = tiles[ty * tilesW + tx];
          bakeSingleTile(ctx, t, tx * CELL_PX, ty * CELL_PX, tx, ty, 0);
          bakeShorelineTransitions(ctx, world, t, tx * CELL_PX, ty * CELL_PX, tx, ty, 0);
        }
      }
      // Bake static contact shadows once into ground texture
      ctx.fillStyle = 'rgba(24,34,16,0.22)';
      for (const p of props) {
        if (p.anim === 'bob') continue;
        const rx = Math.max(4, Math.round(p.spr.w * 0.35));
        const ry = Math.max(2, Math.round(rx * 0.3));
        for (let dy = -ry; dy <= ry; dy++) {
          const hw = Math.round(rx * Math.sqrt(Math.max(0, 1 - (dy * dy) / ((ry + 0.5) * (ry + 0.5)))));
          ctx.fillRect(Math.round(p.x - hw), Math.round(p.y - 1 + dy), hw * 2, 1);
        }
      }
    } else {
      ctx.drawImage(frames[0], 0, 0);
      for (let ty = 0; ty < tilesH; ty++) {
        for (let tx = 0; tx < tilesW; tx++) {
          const t = tiles[ty * tilesW + tx];
          if (!isAquatic(t)) continue;
          bakeSingleTile(ctx, t, tx * CELL_PX, ty * CELL_PX, tx, ty, 1);
          bakeShorelineTransitions(ctx, world, t, tx * CELL_PX, ty * CELL_PX, tx, ty, 1);
        }
      }
    }
    frames.push(canvas);
  }
  return frames;
}

/* ================================================================ Zero-Allocation 8-Way BFS Pathfinding */
let bfsVisited = new Uint32Array(0);
let bfsParent = new Int32Array(0);
let bfsQueue = new Int32Array(0);
let bfsEpoch = 0;
const STEP_DIRS = [[1, 0], [-1, 0], [0, 1], [0, -1], [1, 1], [1, -1], [-1, 1], [-1, -1]];

function ensureBfsBuffers(totalCells) {
  if (bfsVisited.length >= totalCells) return;
  bfsVisited = new Uint32Array(totalCells);
  bfsParent = new Int32Array(totalCells);
  bfsQueue = new Int32Array(totalCells);
  bfsEpoch = 0;
}

export function findNearestWalkTile(world, tx, ty, maxRadius = 6) {
  if (world.canStep(tx, ty)) return [tx, ty];
  for (let rad = 1; rad <= maxRadius; rad++) {
    for (let dy = -rad; dy <= rad; dy++) {
      for (let dx = -rad; dx <= rad; dx++) {
        if (Math.max(Math.abs(dx), Math.abs(dy)) !== rad) continue;
        if (world.canStep(tx + dx, ty + dy)) return [tx + dx, ty + dy];
      }
    }
  }
  return null;
}

export function computeBlockTileBounds(world, blockIds, pad = 1) {
  let x0 = world.tilesW;
  let y0 = world.tilesH;
  let x1 = 0;
  let y1 = 0;
  for (const id of blockIds) {
    const b = world.blocks[id];
    if (!b) continue;
    x0 = Math.min(x0, b.tx0 - pad);
    y0 = Math.min(y0, b.ty0 - pad);
    x1 = Math.max(x1, b.tx0 + BLK_W - 1 + pad);
    y1 = Math.max(y1, b.ty0 + BLK_H - 1 + pad);
  }
  return [Math.max(0, x0), Math.max(0, y0), Math.min(world.tilesW - 1, x1), Math.min(world.tilesH - 1, y1)];
}

export function planTilePath(world, sx, sy, gx, gy, bounds = null) {
  const start = findNearestWalkTile(world, sx, sy);
  const goal = findNearestWalkTile(world, gx, gy);
  if (!start || !goal) return null;

  const { tilesW, tilesH, walkable } = world;
  ensureBfsBuffers(tilesW * tilesH);
  const [minX, minY, maxX, maxY] = bounds || [0, 0, tilesW - 1, tilesH - 1];
  bfsEpoch += 1;

  const sIdx = start[1] * tilesW + start[0];
  const gIdx = goal[1] * tilesW + goal[0];
  let head = 0;
  let tail = 0;
  bfsVisited[sIdx] = bfsEpoch;
  bfsParent[sIdx] = -1;
  bfsQueue[tail++] = sIdx;

  let reached = sIdx === gIdx;
  while (head < tail && !reached) {
    const cur = bfsQueue[head++];
    const cx = cur % tilesW;
    const cy = (cur / tilesW) | 0;
    for (let d = 0; d < 8; d++) {
      const nx = cx + STEP_DIRS[d][0];
      const ny = cy + STEP_DIRS[d][1];
      if (nx < minX || ny < minY || nx > maxX || ny > maxY) continue;
      const nIdx = ny * tilesW + nx;
      if (bfsVisited[nIdx] === bfsEpoch || !walkable[nIdx]) continue;
      if (d >= 4 && (!walkable[cy * tilesW + nx] || !walkable[ny * tilesW + cx])) continue;
      bfsVisited[nIdx] = bfsEpoch;
      bfsParent[nIdx] = cur;
      bfsQueue[tail++] = nIdx;
      if (nIdx === gIdx) {
        reached = true;
        break;
      }
    }
  }
  if (!reached) return null;

  const route = [];
  for (let node = gIdx; node !== -1; node = bfsParent[node]) {
    route.push([node % tilesW, (node / tilesW) | 0]);
  }
  route.reverse();
  return route;
}

export function locateBlockAtWorldPx(world, wx, wy) {
  if (!world) return null;
  const bx = Math.floor((wx / CELL_PX - SEA_MARGIN) / BLK_W);
  const by = Math.floor((wy / CELL_PX - SEA_MARGIN) / BLK_H);
  if (bx < 0 || by < 0 || bx >= world.dim || by >= world.dim) return null;
  const id = `${bx},${by}`;
  return world.blocks[id] ? id : null;
}
