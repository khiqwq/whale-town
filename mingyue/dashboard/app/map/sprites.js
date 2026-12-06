// Single-texture shelf-packed Sprite Atlas, pre-baked radial Glow Atlas, and bounded LRU villager sprites.
import { BoundedMap, createRng, hashText, resolveModelCamp } from '../catalog.js';

export const PAL = {
  outline: '#36261b',
  outlineDeep: '#221710',
  foliageDark: '#1f6632',
  foliageMid: '#31903f',
  foliageBright: '#57ba52',
  foliageTip: '#8bd864',
  coniferDark: '#1b5539',
  coniferMid: '#297648',
  coniferLight: '#439e5f',
  bark: '#7b4a24',
  barkDark: '#583317',
  barkLight: '#9f6938',
  slate: '#8d8c94',
  slateDark: '#696772',
  slateLight: '#b7b5bc',
  slateSpec: '#dcdadf',
  copperOre: '#f0a23b',
  copperHi: '#ffd47c',
  crystalA: '#5fcde2',
  crystalB: '#cbf7fc',
  saltPure: '#f6f8f7',
  saltShade: '#cbd7de',
  saltBase: '#a6b8c4',
  brineLight: '#d2f6fa',
  brineMid: '#8cdbeb',
  brineDark: '#54accf',
  timber: '#b87940',
  timberDark: '#94572b',
  timberLight: '#d69b5e',
  timberBeam: '#6b3d1d',
  plaster: '#f3e3bc',
  plasterShade: '#dbc494',
  plasterDeep: '#bea272',
  masonry: '#bcb3a5',
  masonryDark: '#988e80',
  masonryLight: '#dad3c7',
  marble: '#f5f2eb',
  marbleShade: '#d8d2c5',
  tileRed: '#c7543e',
  tileRedDark: '#9d3a2c',
  tileRedLight: '#e2795e',
  tileBlue: '#4b7ab4',
  tileBlueDark: '#355b8d',
  tileBlueLight: '#76a1d6',
  tileGreen: '#5a9a56',
  tileGreenDark: '#3f763e',
  tileGreenLight: '#85bf79',
  tileTeal: '#4a7f87',
  tileTealDark: '#345e66',
  tileTealLight: '#70a6ab',
  tileBrown: '#885838',
  tileBrownDark: '#674028',
  tileBrownLight: '#ac7950',
  tileRoyal: '#8862a8',
  tileRoyalDark: '#664684',
  tileRoyalLight: '#ac88c8',
  pane: '#8ed0e6',
  paneSpec: '#d6f2f9',
  warmLamp: '#ffe07a',
  gold: '#f2c43b',
  goldDark: '#c69028',
  goldSpec: '#ffe98e',
  crimson: '#d84942',
  crimsonDark: '#a6302d',
  tangerine: '#f2992e',
  blossom: '#f08ea8',
  plum: '#9a5bc0',
  seaMid: '#2e6587',
  seaLight: '#4f86a6',
  seaDark: '#265776',
  seaFoam: '#cae0eb',
  pureWhite: '#ffffff',
};

export function createSurface(w, h, { opaque = false, readback = false } = {}) {
  const canvas = document.createElement('canvas');
  canvas.width = Math.max(1, Math.ceil(w));
  canvas.height = Math.max(1, Math.ceil(h));
  const opts = {};
  if (opaque) opts.alpha = false;
  if (readback) opts.willReadFrequently = true;
  const ctx = canvas.getContext('2d', Object.keys(opts).length ? opts : undefined);
  return { canvas, ctx };
}

function pxRect(g, fill, x, y, w = 1, h = 1) {
  g.fillStyle = fill;
  g.fillRect(Math.round(x), Math.round(y), Math.round(w), Math.round(h));
}

function pxDisc(g, fill, cx, cy, rx, ry) {
  g.fillStyle = fill;
  for (let dy = -ry; dy <= ry; dy++) {
    const k = 1 - (dy * dy) / ((ry + 0.42) * (ry + 0.42));
    if (k <= 0) continue;
    const halfW = Math.max(1, Math.round(rx * Math.sqrt(k)));
    g.fillRect(Math.round(cx - halfW), Math.round(cy + dy), halfW * 2, 1);
  }
}

function parseHexRgb(hex) {
  const v = parseInt(hex.slice(1), 16);
  return [(v >> 16) & 255, (v >> 8) & 255, v & 255];
}

function tintHex(hex, mul) {
  const [r, g, b] = parseHexRgb(hex);
  const clampByte = (n) => Math.max(0, Math.min(255, Math.round(n * mul)));
  return `rgb(${clampByte(r)},${clampByte(g)},${clampByte(b)})`;
}

function addPixelOutline(sourceCanvas, strokeHex = PAL.outline) {
  const w = sourceCanvas.width;
  const h = sourceCanvas.height;
  const srcCtx = sourceCanvas.getContext('2d', { willReadFrequently: true });
  const srcBytes = srcCtx.getImageData(0, 0, w, h).data;
  const { canvas: dstCanvas, ctx: dstCtx } = createSurface(w, h);
  const dstImg = dstCtx.createImageData(w, h);
  const dst = dstImg.data;
  const [or, og, ob] = parseHexRgb(strokeHex);

  const alphaAt = (x, y) => (x < 0 || y < 0 || x >= w || y >= h ? 0 : srcBytes[(y * w + x) * 4 + 3]);

  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      const idx = (y * w + x) * 4;
      if (srcBytes[idx + 3] > 38) {
        dst[idx] = srcBytes[idx];
        dst[idx + 1] = srcBytes[idx + 1];
        dst[idx + 2] = srcBytes[idx + 2];
        dst[idx + 3] = 255;
      } else if (
        alphaAt(x - 1, y) > 38
        || alphaAt(x + 1, y) > 38
        || alphaAt(x, y - 1) > 38
        || alphaAt(x, y + 1) > 38
      ) {
        dst[idx] = or;
        dst[idx + 1] = og;
        dst[idx + 2] = ob;
        dst[idx + 3] = 255;
      }
    }
  }
  dstCtx.putImageData(dstImg, 0, 0);
  return dstCanvas;
}

function drawPatternGrid(rows, paletteMap) {
  const h = rows.length;
  const w = Math.max(...rows.map((r) => r.length));
  const { canvas, ctx } = createSurface(w, h);
  for (let y = 0; y < h; y++) {
    const line = rows[y];
    for (let x = 0; x < line.length; x++) {
      const col = paletteMap[line[x]];
      if (col) pxRect(ctx, col, x, y, 1, 1);
    }
  }
  return canvas;
}

/* ================================================================ Shelf-Packed Single GPU Atlas */
class ShelfAtlas {
  constructor(width = 1024, height = 1024) {
    const { canvas, ctx } = createSurface(width, height);
    ctx.imageSmoothingEnabled = false;
    this.canvas = canvas;
    this.ctx = ctx;
    this.width = width;
    this.height = height;
    this.cursorX = 2;
    this.cursorY = 2;
    this.shelfH = 0;
    this.entries = new Map();
  }

  pack(key, sourceCanvas, meta = {}) {
    const w = sourceCanvas.width;
    const h = sourceCanvas.height;
    const pad = 2;
    if (this.cursorX + w + pad > this.width) {
      this.cursorX = 2;
      this.cursorY += this.shelfH + pad;
      this.shelfH = 0;
    }
    if (this.cursorY + h + pad > this.height) {
      // Fallback standalone slice only if atlas ever overflows
      const rec = {
        atlas: sourceCanvas,
        sx: 0,
        sy: 0,
        w,
        h,
        ax: meta.ax ?? Math.floor(w / 2),
        ay: meta.ay ?? h - 1,
        ...meta,
      };
      this.entries.set(key, rec);
      return rec;
    }

    const sx = this.cursorX;
    const sy = this.cursorY;
    this.ctx.drawImage(sourceCanvas, sx, sy);
    this.cursorX += w + pad;
    if (h > this.shelfH) this.shelfH = h;

    const record = {
      atlas: this.canvas,
      sx,
      sy,
      w,
      h,
      ax: meta.ax ?? Math.floor(w / 2),
      ay: meta.ay ?? h - 1,
      ...meta,
    };
    this.entries.set(key, record);
    return record;
  }

  get(key) {
    return this.entries.get(key) || null;
  }
}

let sharedAtlas = null;

function ensureAtlas() {
  if (!sharedAtlas) sharedAtlas = new ShelfAtlas(1024, 1024);
  return sharedAtlas;
}

function buildIntoAtlas(key, w, h, painter, { ax, ay, outline = true, meta = {} } = {}) {
  const atlas = ensureAtlas();
  const hit = atlas.get(key);
  if (hit) return hit;

  const { canvas, ctx } = createSurface(w, h, { readback: outline });
  const extraMeta = painter(ctx) || {};
  const finalCanvas = outline ? addPixelOutline(canvas) : canvas;
  return atlas.pack(key, finalCanvas, {
    ax: ax ?? Math.floor(w / 2),
    ay: ay ?? h - 1,
    ...meta,
    ...extraMeta,
  });
}

/* ================================================================ Pre-Baked Glow & Mist Atlases */
let cachedGlowPack = null;

// 4 pre-baked radial glow patches on one tiny atlas: warm, gold, beacon, hearth (0 createRadialGradient per frame!)
export function getGlowSprites() {
  if (cachedGlowPack) return cachedGlowPack;
  const cell = 64;
  const specs = [
    { key: 'warm', rgb: '255,214,116' },
    { key: 'gold', rgb: '255,222,136' },
    { key: 'beacon', rgb: '255,242,176' },
    { key: 'hearth', rgb: '255,156,66' },
  ];
  const { canvas, ctx } = createSurface(cell * specs.length, cell);
  const out = {};
  specs.forEach((item, idx) => {
    const ox = idx * cell;
    const cx = ox + cell / 2;
    const cy = cell / 2;
    const grad = ctx.createRadialGradient(cx, cy, 1, cx, cy, cell / 2 - 1);
    grad.addColorStop(0, `rgba(${item.rgb},1)`);
    grad.addColorStop(0.55, `rgba(${item.rgb},0.36)`);
    grad.addColorStop(1, `rgba(${item.rgb},0)`);
    ctx.fillStyle = grad;
    ctx.fillRect(ox, 0, cell, cell);
    out[item.key] = { atlas: canvas, sx: ox, sy: 0, size: cell };
  });
  cachedGlowPack = out;
  return out;
}

let cachedMistPack = null;

export function getMistSprites() {
  if (cachedMistPack) return cachedMistPack;
  const templates = [
    { w: 54, h: 17, puffs: [[13, 10, 12, 5], [27, 8, 15, 6], [41, 10, 12, 5], [27, 12, 22, 4]] },
    { w: 40, h: 13, puffs: [[10, 8, 9, 4], [21, 6, 11, 5], [31, 8, 8, 4], [20, 9, 17, 3]] },
    { w: 64, h: 19, puffs: [[14, 12, 13, 6], [29, 8, 16, 7], [44, 9, 14, 6], [53, 12, 10, 5], [32, 14, 27, 4]] },
    { w: 32, h: 12, puffs: [[9, 7, 8, 4], [17, 5, 9, 4], [24, 7, 7, 4], [16, 8, 13, 3]] },
  ];
  const makeSet = (outer, mid, core) => templates.map((tpl) => {
    const { canvas, ctx } = createSurface(tpl.w, tpl.h);
    for (const [cx, cy, rx, ry] of tpl.puffs) pxDisc(ctx, outer, cx, cy, rx, ry);
    for (const [cx, cy, rx, ry] of tpl.puffs) pxDisc(ctx, mid, cx, cy - 1, Math.max(2, rx - 2), Math.max(1, ry - 1));
    for (const [cx, cy, rx, ry] of tpl.puffs.slice(0, -1)) pxDisc(ctx, core, cx - 1, cy - 2, Math.max(2, rx - 4), Math.max(1, ry - 2));
    return canvas;
  });
  cachedMistPack = {
    day: makeSet('#cde2f4', '#e4f1fc', '#ffffff'),
    night: makeSet('#5676a4', '#7ea1d2', '#b5d0f4'),
  };
  return cachedMistPack;
}

/* ================================================================ Flora, Geology & Props */
function paintBroadleafTree(g, cx, footY, scale, rng, fruitPair = null) {
  const trunkW = Math.round(5 * scale);
  const trunkH = Math.round(12 * scale);
  pxRect(g, PAL.bark, cx - trunkW / 2, footY - trunkH, trunkW, trunkH);
  pxRect(g, PAL.barkDark, cx + trunkW / 2 - Math.max(1, Math.round(1.5 * scale)), footY - trunkH, Math.max(1, Math.round(1.5 * scale)), trunkH);
  pxRect(g, PAL.barkLight, cx - trunkW / 2, footY - trunkH, 1, trunkH - 1);
  pxRect(g, PAL.bark, cx - trunkW / 2 - 1, footY - 2, trunkW + 2, 2);

  const crownY = footY - trunkH - Math.round(6 * scale);
  const clusters = [
    [-7 * scale, 3 * scale, 8 * scale, 7 * scale],
    [7 * scale, 3 * scale, 8 * scale, 7 * scale],
    [0, -4 * scale, 10 * scale, 8 * scale],
    [0, 4 * scale, 9 * scale, 6 * scale],
  ];
  for (const [dx, dy, rx, ry] of clusters) pxDisc(g, PAL.foliageDark, cx + dx, crownY + dy + 2, Math.round(rx), Math.round(ry));
  for (const [dx, dy, rx, ry] of clusters) pxDisc(g, PAL.foliageMid, cx + dx, crownY + dy - 1, Math.round(rx - 1), Math.round(ry - 1));
  pxDisc(g, PAL.foliageBright, cx - 3 * scale, crownY - 6 * scale, Math.round(6 * scale), Math.round(4 * scale));
  pxDisc(g, PAL.foliageBright, cx + 5 * scale, crownY - 1 * scale, Math.round(3 * scale), Math.round(2 * scale));

  const speckles = Math.round(14 * scale * scale);
  for (let i = 0; i < speckles; i++) {
    const ang = rng() * Math.PI * 2;
    const rad = rng();
    const sx = cx + Math.cos(ang) * rad * 12.5 * scale;
    const sy = crownY + Math.sin(ang) * rad * 8.5 * scale;
    pxRect(g, sy < crownY ? PAL.foliageTip : PAL.foliageDark, sx, sy, rng() < 0.45 ? 2 : 1, 1);
  }

  if (fruitPair) {
    const count = Math.round(6 * scale * scale) + 2;
    for (let i = 0; i < count; i++) {
      const ang = rng() * Math.PI * 2;
      const rad = 0.25 + rng() * 0.68;
      const fx = Math.round(cx + Math.cos(ang) * rad * 11.5 * scale);
      const fy = Math.round(crownY + 2 + Math.sin(ang) * rad * 7.5 * scale);
      pxRect(g, fruitPair[1], fx, fy, 2, 2);
      pxRect(g, fruitPair[0], fx, fy, 2, 1);
      pxRect(g, '#fff6dc', fx, fy, 1, 1);
    }
  }
}

function paintConifer(g, w, h, scale, seed) {
  const cx = Math.floor(w / 2);
  const foot = h - 2;
  const tw = Math.max(3, Math.round(4 * scale));
  pxRect(g, PAL.bark, cx - tw / 2, foot - 8 * scale, tw, 8 * scale);
  pxRect(g, PAL.barkDark, cx + tw / 2 - 1, foot - 8 * scale, 1, 8 * scale);
  for (let layer = 0; layer < 4; layer++) {
    const yTop = foot - 8 * scale - (4 - layer) * 8 * scale - 2 * scale;
    const lh = 13 * scale;
    const maxHalf = (5 + layer * 2.2) * scale;
    for (let r = 0; r < lh; r++) {
      const half = Math.max(1, Math.round(((r + 1) / lh) * maxHalf));
      const y = Math.round(yTop + r);
      pxRect(g, r >= lh - 2 ? PAL.coniferDark : PAL.coniferMid, cx - half, y, half * 2, 1);
      pxRect(g, PAL.coniferLight, cx - half, y, Math.max(1, Math.round(half * 0.52)), 1);
    }
  }
  const rng = createRng(seed);
  for (let i = 0; i < 9 * scale; i++) {
    pxRect(g, PAL.coniferDark, cx - 6 * scale + rng() * 12 * scale, foot - 38 * scale + rng() * 26 * scale, 1, 1);
  }
}

function paintBoulder(g, w, h, large, veinKind, seed) {
  const rng = createRng(seed);
  const cx = w / 2;
  const cy = h - (large ? 9 : 6);
  pxDisc(g, PAL.slateDark, cx, cy + 1, large ? 13 : 8, large ? 8 : 5);
  pxDisc(g, PAL.slate, cx - 1, cy, large ? 12 : 7, large ? 7 : 4);
  pxDisc(g, PAL.slateLight, cx - 3, cy - (large ? 3 : 2), large ? 7 : 4, large ? 3 : 2);
  pxRect(g, PAL.slateSpec, cx - 5, cy - (large ? 5 : 3), large ? 4 : 2, 1);
  if (veinKind) {
    const [cMain, cHi] = veinKind === 'crystal' ? [PAL.crystalA, PAL.crystalB] : [PAL.copperOre, PAL.copperHi];
    const n = large ? 5 : 3;
    for (let i = 0; i < n; i++) {
      const vx = Math.round(cx - (large ? 9 : 5) + rng() * (large ? 17 : 9));
      const vy = Math.round(cy - (large ? 4 : 2) + rng() * (large ? 8 : 4));
      pxRect(g, cMain, vx, vy, 2, 2);
      pxRect(g, cHi, vx, vy, 1, 1);
    }
  }
}

/* ================================================================ Architectural Builders (All 6 v1.5 Buildings) */
const ROOF_SETS = {
  red: [PAL.tileRed, PAL.tileRedDark, PAL.tileRedLight],
  blue: [PAL.tileBlue, PAL.tileBlueDark, PAL.tileBlueLight],
  green: [PAL.tileGreen, PAL.tileGreenDark, PAL.tileGreenLight],
  teal: [PAL.tileTeal, PAL.tileTealDark, PAL.tileTealLight],
  brown: [PAL.tileBrown, PAL.tileBrownDark, PAL.tileBrownLight],
  royal: [PAL.tileRoyal, PAL.tileRoyalDark, PAL.tileRoyalLight],
};

function paintGableShell(g, x, y, w, roofH, wallH, opts = {}) {
  const litWindows = [];
  const [rMid, rDark, rLight] = ROOF_SETS[opts.roof || 'red'];
  const wall = opts.wall || PAL.plaster;
  const wallShade = opts.wallShade || PAL.plasterShade;
  const frameCol = opts.trim || PAL.timberBeam;
  const wallTop = y + roofH;

  pxRect(g, wall, x, wallTop, w, wallH);
  if (opts.planks) {
    for (let dx = 3; dx < w; dx += 4) pxRect(g, wallShade, x + dx, wallTop, 1, wallH);
  }
  if (opts.masonry) {
    for (let dy = 3; dy < wallH; dy += 4) pxRect(g, wallShade, x, wallTop + dy, w, 1);
    for (let dy = 0; dy < wallH; dy += 4) {
      for (let dx = ((dy >> 2) & 1) * 4 + 2; dx < w; dx += 8) pxRect(g, wallShade, x + dx, wallTop + dy, 1, 3);
    }
  }
  if (opts.beams) {
    for (let dx = 0; dx < w; dx += opts.beams) pxRect(g, frameCol, x + dx, wallTop, 1, wallH);
    pxRect(g, frameCol, x + w - 1, wallTop, 1, wallH);
    pxRect(g, frameCol, x, wallTop + Math.floor(wallH / 2), w, 1);
  }

  pxRect(g, 'rgba(32,20,10,0.26)', x, wallTop, w, 2);
  pxRect(g, wallShade, x, wallTop + wallH - 2, w, 2);

  for (let r = 0; r < roofH; r++) {
    const inset = Math.max(0, 3 - Math.floor(r / 2));
    pxRect(g, r % 4 === 3 ? rDark : rMid, x - 2 + inset, y + r, w + 4 - inset * 2, 1);
  }
  pxRect(g, rLight, x + 1, y, w - 2, 1);
  pxRect(g, rDark, x - 2, y + roofH - 1, w + 4, 1);

  for (const chX of opts.chimneys || []) {
    pxRect(g, PAL.masonryDark, x + chX, y - 4, 5, 8);
    pxRect(g, PAL.masonry, x + chX, y - 4, 4, 7);
    pxRect(g, PAL.masonryLight, x + chX, y - 4, 4, 1);
    pxRect(g, PAL.outline, x + chX - 1, y - 5, 7, 1);
  }

  const doorW = opts.doorW ?? 6;
  const doorH = opts.doorH ?? 10;
  if (doorW > 0) {
    const dx = x + (opts.doorX ?? Math.floor((w - doorW) / 2));
    const dy = wallTop + wallH - doorH;
    pxRect(g, frameCol, dx - 1, dy - 1, doorW + 2, doorH + 1);
    pxRect(g, opts.doorCol || PAL.timberDark, dx, dy, doorW, doorH);
    pxRect(g, PAL.timberLight, dx, dy, 1, doorH);
    pxRect(g, PAL.gold, dx + doorW - 2, dy + Math.floor(doorH / 2), 1, 1);
  }

  for (const [wx, wy, glowHex] of opts.windows || []) {
    pxRect(g, frameCol, x + wx - 1, wallTop + wy - 1, 7, 7);
    pxRect(g, PAL.pane, x + wx, wallTop + wy, 5, 5);
    pxRect(g, PAL.paneSpec, x + wx, wallTop + wy, 2, 2);
    pxRect(g, frameCol, x + wx + 2, wallTop + wy, 1, 5);
    pxRect(g, frameCol, x + wx, wallTop + wy + 2, 5, 1);
    litWindows.push({ x: x + wx, y: wallTop + wy, w: 5, h: 5, c: glowHex || PAL.warmLamp });
  }
  return litWindows;
}

function paintWoodCrate(g, x, y, size = 10) {
  pxRect(g, PAL.timberDark, x, y, size, size);
  pxRect(g, PAL.timber, x + 1, y + 1, size - 2, size - 2);
  pxRect(g, PAL.timberLight, x + 1, y + 1, size - 2, 1);
  for (let i = 0; i < size - 2; i++) pxRect(g, PAL.timberDark, x + 1 + i, y + 1 + i, 1, 1);
}

function paintStripedAwning(g, x, y, w, h, stripeA, stripeB = PAL.plaster) {
  for (let i = 0; i < w; i++) {
    const even = Math.floor(i / 4) % 2 === 0;
    pxRect(g, even ? stripeA : stripeB, x + i, y, 1, h + (even ? 2 : 0));
  }
  pxRect(g, 'rgba(255,255,255,0.34)', x, y, w, 1);
}

const STRUCTURE_PAINTERS = {
  cottage(variant = 0) {
    const roofs = ['red', 'blue', 'green', 'royal', 'brown'];
    const walls = [
      [PAL.plaster, PAL.plasterShade],
      ['#ebe0d1', '#cebfa8'],
      [PAL.timber, PAL.timberDark],
      ['#f1dac4', '#d5b898'],
    ];
    const [wall, wallShade] = walls[variant % walls.length];
    return buildIntoAtlas(`cottage:${variant}`, 44, 44, (g) => ({
      lights: paintGableShell(g, 4, 6, 36, 15, 20, {
        roof: roofs[variant % roofs.length],
        wall,
        wallShade,
        planks: variant % walls.length === 2,
        doorX: variant % 2 ? 6 : 24,
        windows: variant % 2 ? [[19, 6], [28, 6]] : [[4, 6], [13, 6]],
        chimneys: [variant % 2 ? 26 : 6],
      }),
    }), { meta: { smoke: { x: variant % 2 ? 32 : 12, y: 1 } } });
  },

  hut() {
    return buildIntoAtlas('hut:0', 34, 36, (g) => ({
      lights: paintGableShell(g, 4, 6, 26, 12, 16, {
        roof: 'blue',
        wall: '#edf2f0',
        wallShade: '#cedadc',
        windows: [[16, 4]],
        doorX: 4,
        doorH: 9,
      }),
    }));
  },

  inn() {
    return buildIntoAtlas('inn:0', 70, 58, (g) => {
      const lights = paintGableShell(g, 5, 8, 60, 20, 28, {
        roof: 'red',
        beams: 12,
        doorW: 8,
        doorH: 12,
        chimneys: [8, 46],
        windows: [[6, 6], [18, 6], [40, 6], [50, 6], [6, 17], [50, 17]],
      });
      paintStripedAwning(g, 27, 42, 16, 3, PAL.tileRed);
      pxRect(g, PAL.gold, 34, 31, 2, 3);
      return { lights };
    }, { meta: { smoke: { x: 15, y: 2 } } });
  },

  barn() {
    return buildIntoAtlas('barn:0', 52, 50, (g) => ({
      lights: paintGableShell(g, 5, 6, 42, 18, 24, {
        roof: 'brown',
        wall: '#b8463c',
        wallShade: '#95342c',
        planks: true,
        trim: '#f6ead2',
        doorW: 16,
        doorH: 15,
        doorCol: '#a43a32',
      }),
    }));
  },

  WAREHOUSE() {
    return buildIntoAtlas('WAREHOUSE:0', 50, 48, (g) => {
      paintGableShell(g, 4, 5, 40, 16, 25, {
        roof: 'teal',
        wall: PAL.timber,
        wallShade: PAL.timberDark,
        planks: true,
        doorW: 16,
        doorH: 16,
        doorCol: PAL.timberDark,
      });
      paintWoodCrate(g, 37, 36, 10);
      paintWoodCrate(g, 39, 28, 8);
      return {};
    });
  },

  WORKSHOP() {
    return buildIntoAtlas('WORKSHOP:0', 50, 50, (g) => {
      pxRect(g, PAL.masonryDark, 33, 2, 9, 22);
      pxRect(g, PAL.masonry, 33, 2, 7, 22);
      pxRect(g, PAL.masonryLight, 33, 2, 7, 1);
      const lights = paintGableShell(g, 4, 8, 40, 16, 24, {
        roof: 'brown',
        wall: PAL.masonry,
        wallShade: PAL.masonryDark,
        masonry: true,
        doorX: 6,
        doorW: 8,
        doorH: 12,
        windows: [[26, 8, '#ff9d3e']],
      });
      pxRect(g, '#ff8828', 30, 40, 5, 5);
      pxRect(g, '#ffd47c', 31, 42, 3, 3);
      return { lights };
    }, { meta: { smoke: { x: 37, y: 0 }, glow: { x: 32, y: 42, r: 28, kind: 'hearth' } } });
  },

  KITCHEN() {
    return buildIntoAtlas('KITCHEN:0', 50, 50, (g) => {
      pxRect(g, PAL.tileRedDark, 8, 2, 8, 18);
      pxRect(g, PAL.tileRed, 8, 2, 6, 18);
      const lights = paintGableShell(g, 4, 8, 40, 16, 24, {
        roof: 'red',
        wall: PAL.plaster,
        wallShade: PAL.plasterShade,
        beams: 14,
        doorX: 6,
        doorW: 8,
        doorH: 12,
        windows: [[24, 8, '#ffd47c']],
      });
      paintStripedAwning(g, 22, 27, 18, 4, PAL.tangerine);
      pxRect(g, PAL.masonryDark, 32, 41, 10, 5);
      pxRect(g, '#ff8828', 34, 42, 6, 3);
      return { lights };
    }, { meta: { smoke: { x: 11, y: 0 } } });
  },

  TRADE_POST() {
    return buildIntoAtlas('TRADE_POST:0', 36, 42, (g) => {
      pxRect(g, PAL.timberBeam, 30, 6, 2, 34);
      paintGableShell(g, 4, 5, 24, 9, 26, {
        roof: 'brown',
        wall: PAL.timber,
        wallShade: PAL.timberDark,
        planks: true,
        doorW: 0,
      });
      pxRect(g, '#4f3522', 7, 20, 18, 9);
      pxRect(g, PAL.crimson, 10, 25, 3, 3);
      pxRect(g, PAL.tangerine, 14, 25, 3, 3);
      pxRect(g, PAL.saltPure, 18, 25, 3, 3);
      pxRect(g, PAL.timberLight, 5, 29, 22, 3);
      paintStripedAwning(g, 3, 14, 26, 5, PAL.tileTeal);
      pxDisc(g, PAL.goldDark, 31, 7, 4, 4);
      pxDisc(g, PAL.gold, 31, 6, 3, 3);
      return {};
    });
  },

  RELAY_BEACON() {
    return buildIntoAtlas('RELAY_BEACON:0', 22, 54, (g) => {
      pxRect(g, PAL.masonryDark, 5, 47, 12, 5);
      pxRect(g, PAL.masonry, 5, 47, 12, 3);
      for (let y = 12; y < 48; y++) {
        const off = Math.round(1 + ((y - 12) / 36) * 4);
        pxRect(g, '#8c96a4', 10 - off, y, 1, 1);
        pxRect(g, '#5e6876', 11 + off, y, 1, 1);
        if ((y - 12) % 7 === 0) pxRect(g, '#747e8c', 10 - off, y, off * 2 + 2, 1);
      }
      pxRect(g, '#5e6876', 10, 4, 2, 9);
      pxRect(g, PAL.crimson, 9, 2, 4, 3);
      pxDisc(g, '#cad5df', 15, 17, 3, 3);
      pxRect(g, PAL.crystalA, 15, 16, 1, 1);
      return {};
    }, { meta: { blink: { x: 11, y: 3 } } });
  },

  // 6th Official v1.5 Building: LANDMARK (艺术地标 — Marble Colonnade & Golden Whale Sculpture)
  LANDMARK() {
    return buildIntoAtlas('LANDMARK:0', 50, 54, (g) => {
      // Stepped marble plinth
      pxRect(g, PAL.marbleShade, 3, 46, 44, 6);
      pxRect(g, PAL.marble, 4, 45, 42, 5);
      pxRect(g, PAL.marbleShade, 7, 41, 36, 5);
      pxRect(g, PAL.marble, 8, 40, 34, 4);
      pxRect(g, PAL.goldDark, 8, 40, 34, 1);

      // Classical marble columns + royal velvet backdrop
      pxRect(g, '#35294d', 13, 22, 24, 18);
      pxRect(g, PAL.tileRoyal, 15, 24, 20, 16);
      for (const colX of [10, 18, 29, 37]) {
        pxRect(g, PAL.marbleShade, colX, 21, 3, 19);
        pxRect(g, PAL.marble, colX, 21, 2, 19);
        pxRect(g, PAL.gold, colX - 1, 20, 5, 2);
        pxRect(g, PAL.marbleLight || PAL.pureWhite, colX, 39, 3, 1);
      }

      // Pediment & golden crest
      for (let r = 0; r < 9; r++) {
        const span = 40 - r * 4;
        const lx = 25 - Math.floor(span / 2);
        pxRect(g, r === 0 ? PAL.gold : PAL.marble, lx, 19 - r, span, 1);
      }
      // Sculpted golden-azure whale finial atop pediment
      pxDisc(g, PAL.goldDark, 24, 9, 7, 4);
      pxDisc(g, PAL.gold, 23, 8, 6, 3);
      pxRect(g, PAL.goldSpec, 20, 6, 4, 1);
      pxRect(g, PAL.gold, 30, 5, 3, 4);
      pxRect(g, PAL.goldSpec, 31, 3, 4, 2);
      pxRect(g, PAL.crystalA, 21, 8, 2, 2);

      // Gallery uplights at base
      pxRect(g, PAL.warmLamp, 14, 38, 4, 2);
      pxRect(g, PAL.warmLamp, 32, 38, 4, 2);
      return {
        lights: [
          { x: 14, y: 38, w: 4, h: 2, c: '#ffe89a' },
          { x: 32, y: 38, w: 4, h: 2, c: '#ffe89a' },
        ],
      };
    }, { meta: { glow: { x: 25, y: 26, r: 38, kind: 'gold' } } });
  },

  stall(variant = 0) {
    const stripes = [PAL.tileRed, PAL.tileBlue, PAL.tileGreen, PAL.gold, PAL.tileRoyal];
    return buildIntoAtlas(`stall:${variant}`, 34, 34, (g) => {
      const rng = createRng(910 + variant);
      pxRect(g, PAL.timberBeam, 3, 12, 2, 20);
      pxRect(g, PAL.timberBeam, 29, 12, 2, 20);
      pxRect(g, PAL.timber, 3, 23, 28, 9);
      pxRect(g, PAL.timberLight, 3, 22, 28, 2);
      const wares = [PAL.crimson, PAL.tangerine, PAL.saltPure, PAL.slateLight, PAL.foliageBright, PAL.plum, PAL.gold];
      for (let i = 0; i < 6; i++) {
        pxRect(g, wares[Math.floor(rng() * wares.length)], 5 + i * 4, 19, 3, 3);
      }
      paintStripedAwning(g, 1, 4, 32, 8, stripes[variant % stripes.length]);
      return {};
    });
  },

  fountain(frame = 0) {
    return buildIntoAtlas(`fountain:${frame}`, 64, 56, (g) => {
      pxDisc(g, PAL.masonryDark, 32, 39, 29, 14);
      pxDisc(g, PAL.masonry, 32, 37, 29, 13);
      pxDisc(g, PAL.masonryLight, 32, 36, 27, 11);
      pxDisc(g, PAL.seaDark, 32, 36, 24, 9);
      pxDisc(g, PAL.seaMid, 32, 35, 23, 8);
      const ripples = frame ? [[14, 36, 6], [38, 39, 7], [26, 31, 5]] : [[17, 38, 6], [41, 36, 6], [28, 40, 6]];
      for (const [rx, ry, rw] of ripples) pxRect(g, PAL.seaLight, rx, ry, rw, 1);
      pxRect(g, PAL.masonry, 28, 24, 8, 12);
      pxDisc(g, '#4b6e9c', 31, 18, 10, 5);
      pxDisc(g, '#6b92c2', 30, 16, 8, 3);
      pxRect(g, '#4b6e9c', 40, 12, 5, 4);
      const drops = frame
        ? [[30, 4, 2, 9], [27, 5, 2, 3], [33, 3, 2, 3]]
        : [[30, 5, 2, 8], [28, 3, 2, 3], [33, 5, 2, 3]];
      for (const [dx, dy, dw, dh] of drops) pxRect(g, PAL.seaFoam, dx, dy, dw, dh);
      return {};
    }, { ay: 52 });
  },

  lighthouse() {
    return buildIntoAtlas('lighthouse:0', 40, 80, (g) => {
      pxDisc(g, PAL.slateDark, 20, 73, 18, 5);
      pxDisc(g, PAL.slate, 19, 72, 16, 4);
      for (let y = 24; y < 72; y++) {
        const hw = Math.round(7 + ((y - 24) / 48) * 4);
        const stripe = Math.floor((y - 24) / 10) % 2 === 0;
        pxRect(g, stripe ? PAL.tileRed : '#f7f1e4', 20 - hw, y, hw * 2, 1);
        pxRect(g, stripe ? PAL.tileRedDark : '#d2cbbd', 20 + hw - 3, y, 3, 1);
      }
      pxRect(g, PAL.timberDark, 17, 62, 6, 10);
      pxRect(g, '#5d6775', 9, 20, 22, 3);
      pxRect(g, PAL.warmLamp, 14, 13, 12, 7);
      pxRect(g, '#fff8d2', 17, 14, 6, 5);
      for (let r = 0; r < 7; r++) pxRect(g, PAL.tileRed, 12 + r, 11 - r, 16 - r * 2, 1);
      return { lights: [{ x: 14, y: 13, w: 12, h: 7, c: '#fff2a6' }] };
    }, { meta: { beacon: { x: 20, y: 16 } } });
  },

  ship() {
    return buildIntoAtlas('ship:0', 80, 66, (g) => {
      pxRect(g, PAL.timberBeam, 39, 6, 2, 40);
      pxRect(g, PAL.timberBeam, 58, 16, 2, 30);
      pxRect(g, PAL.timberBeam, 20, 22, 2, 24);
      pxRect(g, PAL.crimson, 41, 5, 7, 4);
      const drawSail = (sx, sy, sw, sh) => {
        pxRect(g, '#f6edd6', sx, sy, sw, sh);
        pxRect(g, '#ddd0b2', sx, sy + sh - 2, sw, 2);
        pxRect(g, PAL.pureWhite, sx, sy, sw, 1);
      };
      drawSail(27, 11, 26, 20);
      drawSail(50, 20, 18, 14);
      drawSail(13, 26, 15, 12);
      for (let y = 46; y < 60; y++) {
        const t = (y - 46) / 14;
        const l = Math.round(8 + t * 7);
        const r = Math.round(74 - t * 9);
        pxRect(g, y < 49 ? PAL.timberLight : PAL.timber, l, y, r - l, 1);
      }
      return {};
    }, { ay: 60 });
  },

  boat(variant = 0) {
    return buildIntoAtlas(`boat:${variant}`, 30, 16, (g) => {
      const hull = variant % 2 ? '#3e8ea8' : PAL.timber;
      for (let y = 6; y < 13; y++) {
        const t = (y - 6) / 7;
        const l = Math.round(2 + t * 4);
        const r = Math.round(28 - t * 4);
        pxRect(g, hull, l, y, r - l, 1);
      }
      pxRect(g, PAL.timberLight, 2, 6, 26, 1);
      pxRect(g, PAL.plaster, 12, 4, 6, 3);
      return {};
    }, { ay: 12 });
  },

  mine() {
    return buildIntoAtlas('mine:0', 58, 46, (g) => {
      pxDisc(g, '#6e6558', 29, 30, 27, 15);
      pxDisc(g, '#867c6d', 20, 22, 14, 12);
      pxDisc(g, '#867c6d', 40, 20, 13, 13);
      pxDisc(g, '#9c9282', 28, 24, 22, 13);
      pxRect(g, '#18110c', 22, 26, 14, 19);
      pxRect(g, PAL.timberDark, 18, 22, 3, 23);
      pxRect(g, PAL.timberDark, 37, 22, 3, 23);
      pxRect(g, PAL.timber, 16, 19, 26, 4);
      pxRect(g, PAL.warmLamp, 14, 27, 2, 4);
      return { lights: [{ x: 14, y: 27, w: 2, h: 4, c: PAL.warmLamp }] };
    });
  },

  shaft() {
    return buildIntoAtlas('shaft:0', 36, 38, (g) => {
      pxDisc(g, '#6e6558', 18, 31, 15, 5);
      pxDisc(g, PAL.outlineDeep, 18, 30, 11, 3);
      for (let y = 6; y < 32; y++) {
        const t = (y - 6) / 26;
        pxRect(g, PAL.timber, Math.round(16 - t * 10), y, 2, 1);
        pxRect(g, PAL.timberDark, Math.round(19 + t * 10), y, 2, 1);
      }
      pxRect(g, PAL.timberDark, 9, 18, 19, 2);
      pxDisc(g, PAL.slateDark, 18, 8, 4, 4);
      pxRect(g, PAL.plasterDeep, 18, 12, 1, 12);
      return {};
    });
  },

  tent() {
    return buildIntoAtlas('tent:0', 30, 24, (g) => {
      for (let y = 3; y < 22; y++) {
        const hw = Math.round(((y - 3) / 19) * 13);
        for (let x = -hw; x < hw; x++) {
          pxRect(g, Math.floor((x + 40) / 4) % 2 ? '#eadcc0' : '#6e96c4', 15 + x, y, 1, 1);
        }
      }
      for (let y = 11; y < 22; y++) {
        const hw = Math.round(((y - 11) / 11) * 4);
        pxRect(g, PAL.outlineDeep, 15 - hw, y, hw * 2, 1);
      }
      return {};
    });
  },
};

const PROP_PAINTERS = {
  stump: () => buildIntoAtlas('stump:0', 14, 11, (g) => {
    pxRect(g, PAL.barkDark, 2, 4, 10, 6);
    pxRect(g, PAL.bark, 2, 4, 8, 5);
    pxDisc(g, PAL.timberLight, 7, 4, 5, 2);
  }),
  logs: () => buildIntoAtlas('logs:0', 24, 16, (g) => {
    for (const [lx, ly] of [[2, 9], [8, 9], [5, 4]]) {
      pxRect(g, PAL.bark, lx, ly, 14, 5);
      pxRect(g, PAL.barkLight, lx, ly, 14, 1);
      pxRect(g, PAL.timberLight, lx + 12, ly, 3, 5);
    }
  }),
  saltpile: () => buildIntoAtlas('saltpile:0', 18, 13, (g) => {
    for (let y = 2; y < 12; y++) {
      const hw = Math.round(((y - 1) / 11) * 8);
      pxRect(g, PAL.saltPure, 9 - hw, y, hw * 2, 1);
      pxRect(g, PAL.saltShade, 9 + Math.round(hw * 0.3), y, Math.round(hw * 0.7), 1);
    }
  }),
  crystal: (v = 0) => buildIntoAtlas(`crystal:${v}`, 18, 22, (g) => {
    const spike = (cx, top, bot, maxW) => {
      for (let y = top; y <= bot; y++) {
        const hw = Math.min(maxW, Math.max(1, Math.round((y - top + 1) * 0.8)));
        pxRect(g, PAL.brineMid, cx - hw, y, hw * 2, 1);
        pxRect(g, PAL.brineLight, cx - hw, y, Math.max(1, hw - 1), 1);
      }
    };
    spike(5, 9, 19, 3);
    spike(13, 7, 19, 3);
    spike(9, 2, 20, 4);
    if (v % 2) spike(15, 13, 19, 2);
  }),
  fenceH: () => buildIntoAtlas('fenceH:0', 18, 12, (g) => {
    pxRect(g, PAL.timberDark, 2, 2, 2, 9);
    pxRect(g, PAL.timberDark, 14, 2, 2, 9);
    pxRect(g, PAL.timber, 1, 4, 16, 2);
    pxRect(g, PAL.timber, 1, 8, 16, 2);
  }),
  lamp: () => buildIntoAtlas('lamp:0', 12, 30, (g) => {
    pxRect(g, '#4b505d', 5, 9, 2, 19);
    pxRect(g, '#4b505d', 3, 27, 6, 2);
    pxRect(g, '#4b505d', 2, 2, 8, 1);
    pxRect(g, '#fff2b6', 3, 3, 6, 5);
    pxRect(g, PAL.warmLamp, 4, 4, 4, 3);
    return { lights: [{ x: 3, y: 3, w: 6, h: 5, c: '#ffe68c' }] };
  }, { meta: { glow: { x: 6, y: 5, r: 40, kind: 'gold' } } }),
  sign: () => buildIntoAtlas('sign:0', 16, 20, (g) => {
    pxRect(g, PAL.timberDark, 7, 8, 2, 11);
    pxRect(g, PAL.plaster, 2, 2, 12, 8);
    pxRect(g, PAL.timberDark, 2, 2, 12, 1);
    pxRect(g, PAL.plasterDeep, 4, 5, 8, 1);
  }),
  board: () => buildIntoAtlas('board:0', 30, 28, (g) => {
    pxRect(g, PAL.timberDark, 4, 8, 2, 19);
    pxRect(g, PAL.timberDark, 24, 8, 2, 19);
    pxRect(g, '#c8a56a', 4, 8, 22, 12);
    pxRect(g, PAL.pureWhite, 6, 10, 5, 6);
    pxRect(g, '#fff0a8', 13, 9, 5, 5);
    pxRect(g, PAL.pureWhite, 19, 11, 5, 7);
    for (let r = 0; r < 5; r++) pxRect(g, PAL.tileRed, 2 + (4 - r), 2 + r, 26 - (4 - r) * 2, 1);
  }),
  lockers: () => buildIntoAtlas('lockers:0', 38, 24, (g) => {
    for (let i = 0; i < 3; i++) {
      const lx = 2 + i * 11;
      pxRect(g, PAL.timberDark, lx, 4, 12, 18);
      pxRect(g, PAL.timber, lx + 1, 5, 10, 16);
      pxRect(g, PAL.gold, lx + 5, 9, 2, 2);
      pxRect(g, PAL.gold, lx + 5, 16, 2, 2);
    }
  }),
  bench: () => buildIntoAtlas('bench:0', 22, 13, (g) => {
    pxRect(g, PAL.timber, 2, 2, 18, 4);
    pxRect(g, PAL.timberLight, 1, 7, 20, 3);
    pxRect(g, PAL.timberBeam, 3, 10, 2, 2);
    pxRect(g, PAL.timberBeam, 17, 10, 2, 2);
  }),
  barrel: () => buildIntoAtlas('barrel:0', 12, 15, (g) => {
    pxRect(g, PAL.timber, 2, 2, 8, 12);
    pxRect(g, '#5d6775', 2, 4, 8, 1);
    pxRect(g, '#5d6775', 2, 10, 8, 1);
  }),
  crate: () => buildIntoAtlas('crate:0', 14, 14, (g) => paintWoodCrate(g, 2, 2, 10)),
  crates: () => buildIntoAtlas('crates:0', 26, 22, (g) => {
    paintWoodCrate(g, 2, 10, 10);
    paintWoodCrate(g, 13, 10, 10);
    paintWoodCrate(g, 7, 1, 10);
  }),
  basket: (v = 0) => buildIntoAtlas(`basket:${v}`, 14, 12, (g) => {
    const col = [PAL.crimson, PAL.tangerine, PAL.plum, PAL.gold][v % 4];
    pxDisc(g, col, 7, 4, 4, 2);
    pxRect(g, '#b88948', 2, 5, 10, 6);
  }),
  hay: () => buildIntoAtlas('hay:0', 18, 13, (g) => {
    pxRect(g, '#dab548', 2, 3, 14, 9);
    pxRect(g, '#f0d36a', 2, 3, 14, 2);
  }),
  cart: () => buildIntoAtlas('cart:0', 22, 16, (g) => {
    pxRect(g, PAL.timber, 3, 4, 14, 7);
    pxRect(g, PAL.copperOre, 9, 2, 4, 3);
    pxDisc(g, PAL.outlineDeep, 7, 12, 3, 3);
    pxDisc(g, PAL.outlineDeep, 14, 12, 3, 3);
  }),
  handcart: () => buildIntoAtlas('handcart:0', 26, 17, (g) => {
    pxRect(g, PAL.timber, 5, 5, 14, 7);
    pxRect(g, PAL.timberDark, 19, 7, 6, 1);
    pxDisc(g, PAL.outlineDeep, 12, 13, 3, 3);
    pxRect(g, PAL.crimson, 8, 3, 3, 3);
    pxRect(g, PAL.saltPure, 12, 3, 3, 3);
  }),
  well: () => buildIntoAtlas('well:0', 22, 28, (g) => {
    pxRect(g, PAL.timberDark, 3, 5, 2, 16);
    pxRect(g, PAL.timberDark, 17, 5, 2, 16);
    for (let r = 0; r < 5; r++) pxRect(g, PAL.tileBlue, 1 + (4 - r), 1 + r, 20 - (4 - r) * 2, 1);
    pxRect(g, PAL.masonry, 2, 17, 18, 9);
    pxRect(g, PAL.seaDark, 4, 18, 14, 2);
  }),
  scarecrow: () => buildIntoAtlas('scarecrow:0', 18, 28, (g) => {
    pxRect(g, PAL.timberDark, 8, 8, 2, 19);
    pxRect(g, PAL.timberDark, 2, 11, 14, 2);
    pxRect(g, '#c85a48', 5, 10, 8, 9);
    pxRect(g, '#e8cf9a', 6, 4, 6, 6);
    pxRect(g, '#b88948', 3, 4, 12, 1);
  }),
  campfire: (frame = 0) => buildIntoAtlas(`campfire:${frame}`, 16, 16, (g) => {
    pxRect(g, PAL.barkDark, 3, 11, 10, 3);
    const flames = frame ? [[6, 3, 3, 8], [5, 6, 6, 5]] : [[7, 4, 3, 7], [5, 7, 6, 4]];
    for (const [fx, fy, fw, fh] of flames) pxRect(g, '#f2662c', fx, fy, fw, fh);
    pxRect(g, '#ffb23e', 6, 7, 4, 4);
    pxRect(g, '#ffe98e', 7, 9, 2, 2);
  }, { meta: { glow: { x: 8, y: 8, r: 44, kind: 'hearth' } } }),
  milestone: () => buildIntoAtlas('milestone:0', 12, 14, (g) => {
    pxRect(g, PAL.masonryDark, 3, 3, 7, 10);
    pxRect(g, PAL.masonry, 3, 3, 5, 9);
  }),
  rake: () => buildIntoAtlas('rake:0', 10, 20, (g) => {
    pxRect(g, PAL.timberDark, 4, 2, 2, 16);
    pxRect(g, '#5d6775', 1, 16, 8, 2);
  }),
  anchor: () => buildIntoAtlas('anchor:0', 14, 16, (g) => {
    pxRect(g, '#4b505d', 6, 3, 2, 10);
    pxRect(g, '#4b505d', 4, 5, 6, 1);
    pxRect(g, '#4b505d', 3, 13, 8, 1);
  }),
};

export function getWorldSprite(name, variant = 0) {
  switch (name) {
    case 'oak': {
      const s = 1 + (variant % 3) * 0.08;
      const w = Math.round(38 * s) + 2;
      const h = Math.round(40 * s) + 2;
      return buildIntoAtlas(`oak:${variant}`, w, h, (g) => paintBroadleafTree(g, Math.floor(w / 2), h - 2, s, createRng(101 + variant * 17)), { ay: h - 3 });
    }
    case 'oakBig': {
      const s = 1.72;
      const w = Math.round(38 * s) + 2;
      const h = Math.round(40 * s) + 2;
      return buildIntoAtlas(`oakBig:${variant}`, w, h, (g) => paintBroadleafTree(g, Math.floor(w / 2), h - 2, s, createRng(305 + variant * 13)), { ay: h - 3 });
    }
    case 'fruitTree':
    case 'fruitTreeRich': {
      const rich = name === 'fruitTreeRich';
      const s = rich ? 1.08 : 0.86;
      const w = Math.round(38 * s) + 2;
      const h = Math.round(40 * s) + 2;
      const fruits = [
        [PAL.crimson, PAL.crimsonDark],
        [PAL.tangerine, '#c26e18'],
        [PAL.plum, '#6d3b92'],
        [PAL.gold, PAL.goldDark],
      ];
      return buildIntoAtlas(`${name}:${variant}`, w, h, (g) => paintBroadleafTree(g, Math.floor(w / 2), h - 2, s, createRng((rich ? 709 : 503) + variant * 7), fruits[variant % 4]), { ay: h - 3 });
    }
    case 'pine': {
      const s = 1 + (variant % 3) * 0.1;
      const w = Math.round(24 * s) + 2;
      const h = Math.round(42 * s) + 2;
      return buildIntoAtlas(`pine:${variant}`, w, h, (g) => paintConifer(g, w, h, s, 211 + variant * 11), { ay: h - 3 });
    }
    case 'rock':
      return buildIntoAtlas(`rock:${variant}`, 18, 14, (g) => paintBoulder(g, 18, 14, false, null, 13 + variant));
    case 'rockBig':
      return buildIntoAtlas(`rockBig:${variant}`, 30, 22, (g) => paintBoulder(g, 30, 22, true, null, 43 + variant));
    case 'oreRock':
      return buildIntoAtlas(`oreRock:${variant}`, variant % 3 === 2 ? 30 : 18, variant % 3 === 2 ? 22 : 14, (g) => paintBoulder(g, variant % 3 === 2 ? 30 : 18, variant % 3 === 2 ? 22 : 14, variant % 3 === 2, variant % 2 ? 'crystal' : 'copper', 73 + variant));
    case 'bush':
      return buildIntoAtlas(`bush:${variant}`, 16, 13, (g) => {
        const rng = createRng(29 + variant);
        pxDisc(g, PAL.foliageDark, 8, 8, 7, 4);
        pxDisc(g, PAL.foliageMid, 8, 7, 6, 4);
        pxDisc(g, PAL.foliageBright, 6, 5, 3, 2);
        const berry = variant % 3 === 0 ? PAL.crimson : variant % 3 === 2 ? '#f6e268' : null;
        if (berry) {
          for (let i = 0; i < 4; i++) pxRect(g, berry, 3 + rng() * 10, 5 + rng() * 5, 1, 1);
        }
      });
    default:
      if (STRUCTURE_PAINTERS[name]) return STRUCTURE_PAINTERS[name](variant);
      if (PROP_PAINTERS[name]) return PROP_PAINTERS[name](variant);
      return PROP_PAINTERS.crate();
  }
}

/* ================================================================ All 22 v1.5 Crop Species */
export const CROP_SPECIES = {
  WHEAT: ['grain', '#eac44c', '#c2922a'],
  POTATO: ['bush', '#5aa83a', '#caa06a'],
  TOMATO: ['bush', '#4e9a3c', '#e2463a'],
  SUGARCANE: ['cane', '#8ac85a', '#5a9a3a'],
  CORN: ['corn', '#f5cb42', '#4c9e3e'],
  CARROT: ['root', '#f47b2a', '#58b448'],
  DAISY: ['flower', '#ffffff', '#f2c43b'],
  HERB: ['bush', '#3e8c5a', '#9be2b2'],
  BAMBOO: ['cane', '#a6d868', '#68a638'],
  STRAWBERRY: ['bush', '#56b048', '#e8345a'],
  APPLE: ['orchard', '#4aa848', '#e0403a'],
  SUNFLOWER: ['sunflower', '#f8c830', '#784820'],
  TEA_LEAF: ['tea', '#2e8846', '#98e668'],
  LAVENDER: ['spike', '#9866e8', '#d4b4ff'],
  PUMPKIN: ['gourd', '#f08a2a', '#c05e18'],
  COFFEE_BEAN: ['bush', '#3e7a3a', '#a8482a'],
  ROSE: ['flower', '#e8405a', '#ffb2c2'],
  TULIP: ['tulip', '#f04c78', '#ffd86a'],
  ORCHID: ['flower', '#c084f0', '#fff0a8'],
  WHALE_BLOSSOM: ['sunflower', '#6ac8f0', '#2c4a7c'],
  RUBBER_TREE: ['rubber', '#329048', '#f6f8f7'],
  WOOD: ['orchard', '#3a9a48', '#7b4a24'],
};

export const ALL_CROP_CODES = Object.keys(CROP_SPECIES);

function paintCropStage(g, code, stage) {
  const spec = CROP_SPECIES[code] || ['bush', '#58b04a', '#f2c43b'];
  const [archetype, primary, accent] = spec;
  const stem = '#3e8a3a';
  const leaf = '#57b048';
  const tip = '#8ad862';
  const cols = [5, 10, 15];

  if (stage === 0) {
    for (const x of cols) {
      pxRect(g, stem, x, 15, 1, 2);
      pxRect(g, tip, x - 1, 14, 1, 1);
      pxRect(g, tip, x + 1, 14, 1, 1);
    }
    return;
  }
  if (stage === 1) {
    for (const x of cols) {
      pxRect(g, stem, x, 12, 1, 5);
      pxRect(g, leaf, x - 2, 12, 2, 2);
      pxRect(g, leaf, x + 1, 11, 2, 2);
      pxRect(g, tip, x - 1, 10, 2, 1);
    }
    return;
  }

  switch (archetype) {
    case 'grain':
      for (const x of [4, 7, 10, 13, 16]) {
        pxRect(g, accent, x, 9, 1, 8);
        pxRect(g, primary, x - 1, 5, 3, 5);
        pxRect(g, '#fff2ad', x, 5, 1, 2);
      }
      break;
    case 'cane':
      for (const x of cols) {
        pxRect(g, accent, x, 3, 2, 14);
        pxRect(g, primary, x, 3, 1, 14);
        pxRect(g, primary, x - 2, 4, 2, 1);
        pxRect(g, primary, x + 2, 7, 2, 1);
      }
      break;
    case 'corn':
      for (const x of cols) {
        pxRect(g, accent, x, 4, 2, 13);
        pxRect(g, leaf, x - 2, 9, 2, 2);
        pxRect(g, primary, x + 1, 7, 2, 5);
        pxRect(g, '#fff4b4', x + 1, 7, 1, 3);
      }
      break;
    case 'root':
      for (const x of cols) {
        pxRect(g, accent, x - 1, 8, 3, 4);
        pxRect(g, tip, x, 7, 1, 2);
        pxRect(g, primary, x - 1, 13, 3, 4);
        pxRect(g, '#ffb478', x, 13, 1, 2);
      }
      break;
    case 'tea':
      for (const x of [5, 11, 16]) {
        pxDisc(g, primary, x, 13, 4, 4);
        pxDisc(g, leaf, x, 11, 3, 2);
        pxRect(g, accent, x - 1, 9, 2, 2);
      }
      break;
    case 'spike':
      for (const x of [4, 8, 12, 16]) {
        pxRect(g, stem, x, 11, 1, 6);
        pxRect(g, primary, x - 1, 5, 2, 7);
        pxRect(g, accent, x, 5, 1, 4);
      }
      break;
    case 'tulip':
      for (const x of cols) {
        pxRect(g, stem, x, 10, 1, 7);
        pxRect(g, leaf, x - 2, 13, 2, 3);
        pxRect(g, primary, x - 2, 6, 5, 4);
        pxRect(g, accent, x - 1, 6, 3, 1);
      }
      break;
    case 'flower':
      for (const x of cols) {
        pxRect(g, stem, x, 10, 1, 7);
        pxRect(g, primary, x - 1, 7, 3, 3);
        pxRect(g, primary, x, 6, 1, 5);
        pxRect(g, primary, x - 2, 8, 5, 1);
        pxRect(g, accent, x, 8, 1, 1);
      }
      break;
    case 'sunflower':
      for (const x of [6, 14]) {
        pxRect(g, stem, x, 7, 1, 10);
        pxDisc(g, primary, x + 1, 5, 4, 4);
        pxDisc(g, accent, x + 1, 5, 2, 2);
      }
      break;
    case 'gourd':
      pxRect(g, leaf, 3, 11, 14, 3);
      for (const x of [6, 13]) {
        pxDisc(g, accent, x, 14, 4, 3);
        pxDisc(g, primary, x, 13, 3, 3);
      }
      break;
    case 'rubber':
      pxRect(g, PAL.bark, 9, 8, 4, 9);
      pxRect(g, accent, 9, 11, 4, 1);
      pxRect(g, accent, 12, 12, 2, 3);
      pxDisc(g, PAL.foliageDark, 10, 6, 7, 5);
      pxDisc(g, primary, 10, 5, 6, 4);
      break;
    case 'orchard':
      pxRect(g, PAL.bark, 9, 10, 3, 7);
      pxDisc(g, PAL.foliageDark, 10, 8, 7, 5);
      pxDisc(g, primary, 10, 6, 6, 5);
      if (code !== 'WOOD') {
        for (const [fx, fy] of [[6, 7], [12, 5], [10, 9], [14, 8]]) pxRect(g, accent, fx, fy, 2, 2);
      }
      break;
    default:
      for (const x of cols) {
        pxDisc(g, primary, x + 1, 12, 3, 3);
      }
      for (const [bx, by] of [[4, 12], [8, 14], [11, 11], [15, 13]]) pxRect(g, accent, bx, by, 2, 2);
  }
}

export function getCropSprite(code, stage) {
  return buildIntoAtlas(`crop:${code}:${stage}`, 22, 20, (g) => paintCropStage(g, code, stage), {
    ay: 17,
    outline: stage > 0,
  });
}

export function getGardenBedSprite() {
  return buildIntoAtlas('gardenBed', 26, 16, (g) => {
    pxRect(g, PAL.timberDark, 1, 2, 24, 12);
    pxRect(g, PAL.timberLight, 1, 2, 24, 1);
    pxRect(g, '#795133', 2, 3, 22, 10);
    for (let y = 5; y < 13; y += 3) pxRect(g, '#613f28', 3, y, 20, 1);
  }, { ay: 13 });
}

export function getWhaleSprite(pose = 'back') {
  return buildIntoAtlas(`whale:${pose}`, 50, 26, (g) => {
    if (pose === 'tail') {
      pxRect(g, '#2c4a7c', 23, 10, 4, 12);
      pxRect(g, '#2c4a7c', 15, 5, 9, 4);
      pxRect(g, '#2c4a7c', 26, 5, 9, 4);
    } else {
      pxDisc(g, '#2c4a7c', 23, 20, 19, 8);
      pxDisc(g, '#3f66a3', 21, 17, 15, 5);
      pxRect(g, PAL.pureWhite, 9, 19, 2, 2);
      pxRect(g, '#2c4a7c', 40, 11, 6, 5);
    }
  }, { ay: 22 });
}

/* ================================================================ Tools, Emotes & Crisp Pixel UI Icons */
const PIXEL_PAL = {
  k: PAL.outline,
  w: '#fffaf0',
  r: PAL.crimson,
  R: PAL.crimsonDark,
  g: PAL.gold,
  G: PAL.goldDark,
  L: PAL.goldSpec,
  n: PAL.foliageMid,
  N: PAL.foliageDark,
  b: PAL.tileBlue,
  B: PAL.tileBlueDark,
  o: PAL.tangerine,
  t: PAL.timber,
  T: PAL.timberDark,
  c: PAL.plaster,
  C: PAL.plasterDeep,
  s: '#aab2c0',
  S: '#e6ebf2',
};

const TOOL_ROWS = {
  pick: ['..ssss...', '.sSSSSs..', 'ss..tSSs.', '....t.ss.', '...t.....', '..t......', '.t.......', 't........'],
  axe: ['....sss..', '...sSSSs.', '...tSSSs.', '..t.sss..', '.t.......', 't........'],
  rake: ['s.s.s....', 'sssss....', '..t......', '...t.....', '....t....', '.....t...', '......t..'],
  basket: ['.........', '.TTTTTT..', 'T.r..r.T.', 'TccccccT.', 'TcTcTccT.', '.TTTTTT..'],
};

const EMOTE_ROWS = {
  dots: ['.kkkkkkkk.', 'kwwwwwwwwk', 'kwwwwwwwwk', 'kwkwkwkwwk', 'kwwwwwwwwk', '.kkkkkkkk.', '...kk.....', '...k......'],
  bang: ['.kkkkkkkk.', 'kwwwrrwwwk', 'kwwwrrwwwk', 'kwwwrrwwwk', 'kwwwwwwwwk', 'kwwwrrwwwk', '.kkkkkkkk.', '...kk.....', '...k......'],
  note: ['.kkkkkkkk.', 'kwwwbbbwwk', 'kwwwbwbwwk', 'kwwwbwbwwk', 'kwbbbwbbwk', 'kwbbwwbbwk', '.kkkkkkkk.', '...kk.....', '...k......'],
  heart: ['.kkkkkkkk.', 'kwrrwwrrwk', 'kwrrrrrrwk', 'kwrrrrrrwk', 'kwwrrrrwwk', 'kwwwrrwwwk', '.kkkkkkkk.', '...kk.....', '...k......'],
  coin: ['.kkkkkkkk.', 'kwwwggwwwk', 'kwwgGGgwwk', 'kwwgGggwwk', 'kwwgGGgwwk', 'kwwwggwwwk', '.kkkkkkkk.', '...kk.....', '...k......'],
  hammer: ['.kkkkkkkk.', 'kwkkkkkwwk', 'kwkkkkkwwk', 'kwwwowwwwk', 'kwwwowwwwk', 'kwwwowwwwk', '.kkkkkkkk.', '...kk.....', '...k......'],
  leaf: ['.kkkkkkkk.', 'kwwwwnnwwk', 'kwwnnnnwwk', 'kwnnnnwwwk', 'kwnnwwwwwk', 'kwwkwwwwwk', '.kkkkkkkk.', '...kk.....', '...k......'],
  zzz: ['.kkkkkkkk.', 'kwbbbwwwwk', 'kwwbwwbbwk', 'kwbbbwwbwk', 'kwwwwwbbwk', 'kwwwwwwwwk', '.kkkkkkkk.', '...kk.....', '...k......'],
};

const ICON_ROWS = {
  fruit: ['......kk....', '.....kNk....', '..kkknkkk...', '.krrrkrrrk..', 'krwrrrrrrRk.', 'krwrrrrrrRk.', 'krrrrrrrrRk.', 'krrrrrrrRRk.', '.krrrrrRRk..', '..kRRRRRk...', '...kkkkk....'],
  coin: ['...kkkkkk...', '..kgggggGk..', '.kgLLggggGk.', 'kgLggkkggGGk', 'kgLgkggkgGGk', 'kgggkggggGGk', 'kgggkggkgGGk', 'kggggkkggGGk', '.kgggggGGGk.', '..kGGGGGGk..', '...kkkkkk...'],
  ticket: ['............', '.kkkkkkkkkk.', 'kccccckcccck', 'kcbbbcwcbbck', '.kcccckcccck', '.kcbbbwcbbck', 'kccccckcccck', 'kcbbccwcbcck', 'kccccckcccck', '.kkkkkkkkkk.', '............'],
  backpack: ['....kkkk....', '...kT..Tk...', '..kkkkkkkk..', '.ktttttttTk.', '.ktkkkkkktk.', '.ktcccccCtk.', 'kktckkkcCtkk', 'ktktcccCCtkT', 'ktkttttttTkT', '.kTTTTTTTTk.', '..kkkkkkkk..'],
  heart: ['............', '..kk...kk...', '.krrk.krrk..', 'krwrrkrrrRk.', 'krwrrrrrrRk.', 'krrrrrrrrRk.', '.krrrrrrRk..', '..krrrrRk...', '...krrRk....', '....kRk.....', '.....k......'],
  megaphone: ['............', '........kk..', '......kkok.k', '....kkoook..', 'kkkkooooook.', 'kwwooooooookk', 'kwwooooooook', 'kkkkooooook.', '.kTkkkoook..', '.kTk..kkok.k', '.kkk....kk..'],
  hammer: ['............', '..kkkkkkk...', '.kSSSSSSsk..', '.kSsssssssk.', '.kkkktkkksk.', '....ktk.kk..', '....ktk.....', '....ktk.....', '....ktk.....', '....kTk.....', '....kkk.....'],
  crate: ['............', 'kkkkkkkkkkkk', 'ktttttttttTk', 'ktkTTTTTTktk', 'ktTkttttkTtk', 'ktTtkttktTtk', 'ktTttkkttTtk', 'ktTtkttktTtk', 'ktTkttttkTtk', 'ktkTTTTTTktk', 'kkkkkkkkkkkk'],
  parcel: ['............', '.kkkkkkkkkk.', 'kcccckrkcccCk', 'kcccckrkcccCk', 'kkkkkkrkkkkk', 'krrrrrrrrrrk', 'kkkkkkrkkkkk', 'kcccckrkcccCk', 'kcccckrkcccCk', 'kCCCCkRkCCCCk', '.kkkkkkkkkk.'],
  road: ['............', '.....kk.....', '....kook....', '....kook....', '...kwwwwk...', '...koooook..', '..koooooook.', '..kwwwwwwwk.', '.kooooooooook', 'kkkkkkkkkkkkk', 'kTTTTTTTTTTTk'],
  bell: ['.....kk.....', '....kggk....', '...kgLggk...', '..kgLgggGk..', '..kgLgggGk..', '..kgLgggGk..', '.kgLgggggGk.', 'kgggggggggGk', 'kkkkkkkkkkkk', '....kGGk....', '.....kk.....'],
  trophy: ['.kkkkkkkkkk.', 'kkgLggggGGkk', 'k.kgLgggGk.k', 'kkkgLgggGkkk', '..kgLgggGk..', '...kgggGk...', '....kgGk....', '....kgGk....', '...kkggkk...', '..kTTTTTTk..', '..kkkkkkkk..'],
  paper: ['............', 'kkkkkkkkkkk.', 'kwwwwwwwwwkk', 'kwkkkkkkkwkck', 'kwwwwwwwwwkck', 'kwkkkwkkkwkck', 'kwkkkwwwwwkck', 'kwkkkwkkkwkck', 'kwwwwwwwwwkck', 'kkkkkkkkkkkck', '.kkkkkkkkkkk.'],
  scroll: ['............', '.kkkkkkkkk..', 'kcckccccccCk', 'kCCkcccccccCk', '.kkkckkkkcCk', '...kcccccck.', '...kckkkcck.', '...kcccccck.', '.kkkckkcccckk', 'kccckccccCkCk', '.kkkkkkkkkkk.'],
  person: ['....kkkk....', '...kTTTTk...', '..kTccccTk..', '..kckcckck..', '..kccccck...', '...kkcckk...', '..kbbbbbbk..', '.kbbbbbbbbk.', '.kbbbbbbbbk.', '.kcbbbbbbck.', '..kkkkkkkk..'],
  map: ['............', 'kkkk..kkkk..', 'knnnkkccckkk', 'knnnnkccccbk', 'knnNnkccrcbk', 'knnnnkcccbbk', 'knNnnkcccbbk', 'knnnnkcccbbk', 'knnnkkccckbk', 'kkkk..kkkkkk', '............'],
  sprout: ['............', '..kkk..kkk..', '.knnnkknnNk.', '.knnnnnnnNk.', '..knnnNNNk..', '...kkkNkk...', '.....kNk....', '.....kNk....', '..kkkkTkkkk.', '.kTtTtttTtTk', '..kkkkkkkkk.'],
  pot: ['...w..w.....', '....w..w....', '..kkkkkkkk..', '.kssssssssk.', 'kkSSSSSSSSkk', 'kskkkkkkkksk', '.kssSSssssk.', '.kssssssssk.', '..kssssssk..', '...koorrk...', '..kkkkkkkk..'],
};

export function getToolSprite(toolName) {
  const atlas = ensureAtlas();
  const key = `tool:${toolName}`;
  return atlas.get(key) || atlas.pack(key, drawPatternGrid(TOOL_ROWS[toolName] || TOOL_ROWS.pick, PIXEL_PAL));
}

export function getEmoteSprite(emoteName) {
  const atlas = ensureAtlas();
  const key = `emote:${emoteName}`;
  return atlas.get(key) || atlas.pack(key, drawPatternGrid(EMOTE_ROWS[emoteName] || EMOTE_ROWS.dots, PIXEL_PAL));
}

const standaloneIconCache = new BoundedMap(96);
const iconDataUrlCache = new BoundedMap(96);

export function getIconCanvas(name) {
  const hit = standaloneIconCache.get(name);
  if (hit) return hit;
  let canvas;
  if (ICON_ROWS[name]) {
    canvas = drawPatternGrid(ICON_ROWS[name], PIXEL_PAL);
  } else {
    const alias = { ore: ['oreRock', 0], wood: ['logs', 0], salt: ['saltpile', 0], cart: ['handcart', 0], landmark: ['LANDMARK', 0] }[name];
    if (alias) {
      const spr = getWorldSprite(alias[0], alias[1]);
      const surf = createSurface(spr.w, spr.h);
      surf.ctx.drawImage(spr.atlas, spr.sx, spr.sy, spr.w, spr.h, 0, 0, spr.w, spr.h);
      canvas = surf.canvas;
    } else {
      canvas = drawPatternGrid(ICON_ROWS.crate, PIXEL_PAL);
    }
  }
  standaloneIconCache.set(name, canvas);
  return canvas;
}

export function getIconDataUrl(name) {
  const hit = iconDataUrlCache.get(name);
  if (hit) return hit;
  const url = getIconCanvas(name).toDataURL();
  iconDataUrlCache.set(name, url);
  return url;
}

/* ================================================================ Bounded Villager & Portrait Sprites */
const SKIN_TONES = ['#fbd8b2', '#f2c198', '#dfa878', '#c88a5a', '#a26b43', '#ffe3c8'];
const HAIR_TONES = ['#3a2a1e', '#6c4020', '#a2632b', '#daa542', '#e8dcc8', '#c2463b', '#2f507b', '#5d8b55', '#8a5fa8', '#1f202a'];
const TUNIC_TONES = ['#d85249', '#e8823a', '#e8b838', '#6ab24a', '#3e9a7a', '#3e8fc8', '#4f64c2', '#8a5fc0', '#c85a9a', '#788898'];
const TROUSER_TONES = ['#3e4e7a', '#5a4032', '#495a49', '#686878', '#2e3a4a', '#88683a'];
const CAP_TONES = ['#e8cf7a', '#c7543e', '#4b7ab4', '#5a9a56', '#8862a8', '#f0f0e6'];

export function deriveVillagerAppearance(id, modelName, isMe = false, laneColor = null) {
  const rng = createRng(hashText(String(id || 'anon')));
  const look = {
    skin: SKIN_TONES[Math.floor(rng() * SKIN_TONES.length)],
    hair: HAIR_TONES[Math.floor(rng() * HAIR_TONES.length)],
    cut: Math.floor(rng() * 4),
    tunic: TUNIC_TONES[Math.floor(rng() * TUNIC_TONES.length)],
    trousers: TROUSER_TONES[Math.floor(rng() * TROUSER_TONES.length)],
    hat: rng() < 0.44 ? 1 + Math.floor(rng() * 3) : 0,
    hatCol: CAP_TONES[Math.floor(rng() * CAP_TONES.length)],
    scarf: resolveModelCamp(modelName).color,
    lantern: false,
  };
  if (isMe) {
    Object.assign(look, { hat: 1, hatCol: '#f2c43b', tunic: '#f2c43b', trousers: '#2e3a4a', lantern: true });
  }
  if (laneColor) {
    Object.assign(look, { hat: 1, hatCol: laneColor, scarf: laneColor, lantern: true });
  }
  look.sig = `${look.skin}|${look.hair}|${look.cut}|${look.tunic}|${look.trousers}|${look.hat}|${look.hatCol}|${look.scarf}|${look.lantern ? 1 : 0}`;
  return look;
}

function paintVillagerFrame(g, look, facing, step) {
  const ox = 2;
  const bounce = step === 0 ? 0 : -1;
  const oy = 4 + bounce;
  const p = (col, x, y, w = 1, h = 1) => pxRect(g, col, ox + x, oy + y, w, h);
  const tunicShade = tintHex(look.tunic, 0.78);
  const hatShade = tintHex(look.hatCol, 0.75);
  const legBase = 14 - bounce;

  if (facing === 'side') {
    if (step === 1) {
      p(look.trousers, 4, legBase, 2, 3);
      p(PAL.outlineDeep, 3, legBase + 3, 3, 1);
      p(look.trousers, 8, legBase, 2, 3);
      p(PAL.outlineDeep, 8, legBase + 3, 3, 1);
    } else {
      p(look.trousers, 5, legBase, 4, 3);
      p(PAL.outlineDeep, 5, legBase + 3, 5, 1);
    }
    p(look.tunic, 4, 9, 6, 5);
    p(tunicShade, 4, 13, 6, 1);
    p(look.scarf, 4, 9, 6, 1);
    p(look.scarf, 3, 10, 2, 2);
    p(look.skin, 2, 3, 10, 6);
    p(look.hair, 2, 1, 10, 2);
    p(look.hair, 2, 3, 5, 4);
    p(PAL.outline, 9, 5, 1, 2);
    if (look.lantern) {
      p(PAL.outline, 9, 11, 4, 5);
      p('#ffd95a', 10, 12, 2, 3);
    }
  } else {
    const isBack = facing === 'back';
    const liftL = step === 1 ? 1 : 0;
    const liftR = step === 2 ? 1 : 0;
    p(look.trousers, 4, legBase, 2, 3 - liftL);
    p(PAL.outlineDeep, 4, legBase + 3 - liftL, 2, 1);
    p(look.trousers, 8, legBase, 2, 3 - liftR);
    p(PAL.outlineDeep, 8, legBase + 3 - liftR, 2, 1);
    p(look.tunic, 3, 9, 8, 5);
    p(tunicShade, 3, 13, 8, 1);
    p(look.scarf, 3, 9, 8, 1);
    if (!isBack) p(look.scarf, 4, 10, 2, 2);
    p(look.skin, 2, 3, 10, 6);
    p(look.hair, 2, 1, 10, 2);
    if (isBack) {
      p(look.hair, 2, 1, 10, 7);
    } else {
      p(PAL.outline, 4, 5, 1, 2);
      p(PAL.outline, 9, 5, 1, 2);
      p('#f29a9a', 3, 7, 1, 1);
      p('#f29a9a', 10, 7, 1, 1);
    }
    if (look.lantern && !isBack) {
      p(PAL.outline, 11, 11, 4, 5);
      p('#ffd95a', 12, 12, 2, 3);
    }
  }

  if (look.hat === 1) {
    p(look.hatCol, 3, -2, 8, 3);
    p(look.hatCol, 0, 1, 14, 2);
    p(hatShade, 0, 2, 14, 1);
  } else if (look.hat === 2) {
    p(look.hatCol, 2, -1, 10, 4);
    p(hatShade, 2, 2, 10, 1);
  } else if (look.hat === 3) {
    p(look.hatCol, 2, -2, 10, 5);
    p('#f6f1e6', 6, -3, 2, 1);
  }
}

const villagerCache = new BoundedMap(256);
const portraitUrlCache = new BoundedMap(256);

export function getVillagerSprite(look, dir, step) {
  const key = `${look.sig}|${dir}|${step}`;
  const hit = villagerCache.get(key);
  if (hit) return hit;

  const { canvas, ctx } = createSurface(18, 24, { readback: true });
  const facing = dir === 0 ? 'front' : dir === 3 ? 'back' : 'side';
  const normStep = facing === 'side' ? (step === 1 ? 1 : 0) : step;
  paintVillagerFrame(ctx, look, facing, normStep);
  let img = addPixelOutline(canvas);
  if (dir === 1) {
    const flipped = createSurface(18, 24);
    flipped.ctx.translate(18, 0);
    flipped.ctx.scale(-1, 1);
    flipped.ctx.drawImage(img, 0, 0);
    img = flipped.canvas;
  }
  const spriteRec = { img, w: 18, h: 24, ax: 9, ay: 22 };
  villagerCache.set(key, spriteRec);
  return spriteRec;
}

export function getPortraitDataUrl(look) {
  const hit = portraitUrlCache.get(look.sig);
  if (hit) return hit;
  const front = getVillagerSprite(look, 0, 0);
  const { canvas, ctx } = createSurface(16, 15);
  ctx.drawImage(front.img, 1, 0, 16, 15, 0, 0, 16, 15);
  const url = canvas.toDataURL();
  portraitUrlCache.set(look.sig, url);
  return url;
}
