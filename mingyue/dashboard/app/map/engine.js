// DWM-Safe Opaque Canvas2D Archipelago Engine: 0/2/12/60fps Scheduler, 2-Switch Night Pass, 0-Clip Fog & Multi-Touch.
import {
  clampVal,
  createRng,
  hashText,
  clipText,
  labelOf,
  BUILDING_SHORT,
  extractEventActors,
  extractEventRoad,
  summarizeTransfer,
} from '../catalog.js';
import { store, scheduleOverviewRefresh } from '../store.js';
import {
  createSurface,
  getWorldSprite,
  getCropSprite,
  getGardenBedSprite,
  getWhaleSprite,
  getToolSprite,
  getEmoteSprite,
  getIconCanvas,
  getGlowSprites,
  getMistSprites,
  deriveVillagerAppearance,
  getVillagerSprite,
} from './sprites.js';
import {
  CELL_PX,
  BLK_W,
  BLK_H,
  buildArchipelago,
  bakeArchipelagoTerrain,
  computeWorldSig,
  resolveRoadCongestion,
  clampCongestionTier,
  findNearestWalkTile,
  computeBlockTileBounds,
  planTilePath,
  locateBlockAtWorldPx,
} from './world.js';

const OCEAN_FILL = '#1c4562';
const OVERLAY_FONT = '"Inter","HarmonyOS Sans SC","MiSans","PingFang SC","Microsoft YaHei UI","Noto Sans CJK SC","Noto Sans SC",sans-serif';
const TAG_BG = 'rgba(16, 24, 35, 0.86)';
const TAG_TEXT = '#eaf0f7';
const TAG_SUB = '#9eb0c4';
const GOLD_ACCENT = '#ecc978';

const TOLL_BADGE_BG = ['rgba(42, 92, 68, 0.92)', 'rgba(114, 86, 38, 0.92)', 'rgba(118, 52, 44, 0.92)'];
const TOLL_SHORT = ['畅', '忙', '堵'];
const TOLL_WORDS = ['畅通', '繁忙', '拥堵'];

const BLOCK_ACTOR_CAP = { plaza: 44, market: 28, port: 24 };
const DEFAULT_ACTOR_CAP = 20;
const AMBIENT_SILHOUETTES = { HIGH: 10, MEDIUM: 6, LOW: 2, QUIET: 0, WARMING_UP: 0 };
const AMBIENT_CROWD_CAP = { plaza: 15, market: 12, port: 12 };

const HARVEST_TOOLS = { ORE: 'pick', WOOD: 'axe', SALT: 'rake', FRUIT: 'basket' };
const HARVEST_CHIPS = {
  ORE: ['#b7b5bc', '#f0a23b'],
  WOOD: ['#d69b5e', '#7b4a24'],
  SALT: ['#ffffff', '#cbd7de'],
  FRUIT: ['#d84942', '#57ba52'],
};
const GATHER_PROB = {
  mine: 0.74,
  mineDeep: 0.8,
  forest: 0.74,
  forestDeep: 0.8,
  salt: 0.74,
  saltSea: 0.8,
  orchard: 0.7,
  orchardRich: 0.78,
};

function drawAtlasSlice(g, spr, dx, dy) {
  g.drawImage(spr.atlas, spr.sx, spr.sy, spr.w, spr.h, Math.round(dx), Math.round(dy), spr.w, spr.h);
}

/* ================================================================ Bounded Wall-Clock Effects Rack */
class EffectsRack {
  constructor(canEmitFn) {
    this.canEmit = canEmitFn;
    this.particles = [];
    this.flyers = [];
    this.floaters = [];
  }

  hasActive() {
    return this.particles.length > 0 || this.flyers.length > 0 || this.floaters.length > 0;
  }

  prune(now = performance.now()) {
    if (this.particles.length) {
      this.particles = this.particles.filter((p) => p.life > 0 && now < p.until);
    }
    if (this.flyers.length) {
      for (const fl of this.flyers) {
        if ((fl.t >= 1 || now >= fl.until) && fl.done) {
          const cb = fl.done;
          fl.done = null;
          if (now - fl.until < 1200) cb();
        }
      }
      this.flyers = this.flyers.filter((fl) => fl.t < 1 && now < fl.until);
    }
    if (this.floaters.length) {
      this.floaters = this.floaters.filter((ft) => ft.life > 0 && now < ft.until);
    }
  }

  step(dt, now = performance.now()) {
    for (const p of this.particles) {
      p.life -= dt;
      p.x += p.vx * dt;
      p.y += p.vy * dt;
      p.vy += (p.grav || 0) * dt;
    }
    for (const fl of this.flyers) {
      fl.t = Math.max(fl.t + dt / fl.dur, 1 - (fl.until - now) / (fl.dur * 1000));
    }
    for (const ft of this.floaters) {
      ft.life = Math.min(ft.life - dt, (ft.until - now) / 1000);
      ft.y -= dt * 9;
    }
    this.prune(now);
  }

  renderWorld(g, ox, oy) {
    for (const p of this.particles) {
      g.globalAlpha = clampVal(p.life / (p.fade || 0.4), 0, 1) * (p.alpha ?? 1);
      g.fillStyle = p.color;
      const sz = p.size || 1;
      g.fillRect(Math.round(p.x - ox), Math.round(p.y - oy), sz, sz);
    }
    g.globalAlpha = 1;
    for (const fl of this.flyers) {
      const t = clampVal(fl.t, 0, 1);
      const wx = fl.x0 + (fl.x1 - fl.x0) * t;
      const wy = fl.y0 + (fl.y1 - fl.y0) * t - Math.sin(t * Math.PI) * fl.arc;
      g.drawImage(fl.img, Math.round(wx - ox - fl.img.width / 2), Math.round(wy - oy - fl.img.height / 2));
    }
  }

  pushParticle(item) {
    if (this.particles.length >= 450) this.particles.shift();
    this.particles.push(item);
  }

  chips(x, y, colors) {
    if (!this.canEmit()) return;
    const now = performance.now();
    for (let i = 0; i < 4; i++) {
      this.pushParticle({
        x: x + (Math.random() * 8 - 4),
        y,
        vx: Math.random() * 40 - 20,
        vy: -28 - Math.random() * 28,
        grav: 155,
        life: 0.45,
        until: now + 520,
        fade: 0.2,
        color: colors[i % colors.length],
        size: Math.random() < 0.5 ? 2 : 1,
      });
    }
  }

  poof(x, y, count = 10, color = '#f6f1e6') {
    if (!this.canEmit()) return;
    const now = performance.now();
    for (let i = 0; i < count; i++) {
      const ang = Math.random() * Math.PI * 2;
      const spd = 10 + Math.random() * 22;
      const life = 0.5 + Math.random() * 0.3;
      this.pushParticle({
        x,
        y,
        vx: Math.cos(ang) * spd,
        vy: Math.sin(ang) * spd * 0.6 - 8,
        life,
        until: now + life * 1000 + 80,
        fade: 0.4,
        color,
        size: 2,
      });
    }
  }

  sparkle(x, y, count = 14, palette = ['#ffe98e', '#ffffff', '#f2c43b']) {
    if (!this.canEmit()) return;
    const now = performance.now();
    for (let i = 0; i < count; i++) {
      const ang = Math.random() * Math.PI * 2;
      const spd = 14 + Math.random() * 28;
      const life = 0.6 + Math.random() * 0.45;
      this.pushParticle({
        x,
        y,
        vx: Math.cos(ang) * spd,
        vy: Math.sin(ang) * spd - 14,
        grav: 38,
        life,
        until: now + life * 1000 + 80,
        fade: 0.48,
        color: palette[i % palette.length],
        size: Math.random() < 0.4 ? 2 : 1,
      });
    }
  }

  dust(x, y, spread = 40, count = 16) {
    if (!this.canEmit()) return;
    const now = performance.now();
    for (let i = 0; i < count; i++) {
      const life = 0.7 + Math.random() * 0.55;
      this.pushParticle({
        x: x + (Math.random() - 0.5) * spread,
        y: y - Math.random() * 10,
        vx: (Math.random() - 0.5) * 18,
        vy: -8 - Math.random() * 15,
        life,
        until: now + life * 1000 + 80,
        fade: 0.55,
        color: Math.random() < 0.5 ? '#e4c188' : '#f6e8bb',
        size: 2,
        alpha: 0.88,
      });
    }
  }

  smoke(x, y) {
    if (!this.canEmit()) return;
    const now = performance.now();
    const life = 1.7 + Math.random() * 0.9;
    this.pushParticle({
      x: x + Math.random() * 2 - 1,
      y,
      vx: 3 + Math.random() * 4,
      vy: -9 - Math.random() * 5,
      life,
      until: now + life * 1000 + 80,
      fade: 1.3,
      color: Math.random() < 0.5 ? '#f1ede4' : '#d4cfc4',
      size: 2,
      alpha: 0.72,
    });
  }

  spout(x, y) {
    if (!this.canEmit()) return;
    const now = performance.now();
    for (let i = 0; i < 4; i++) {
      const life = 0.65 + Math.random() * 0.3;
      this.pushParticle({
        x,
        y,
        vx: Math.random() * 14 - 7,
        vy: -32 - Math.random() * 20,
        grav: 68,
        life,
        until: now + life * 1000 + 80,
        fade: 0.38,
        color: Math.random() < 0.6 ? '#e3f5ff' : '#a6daf5',
        size: Math.random() < 0.4 ? 2 : 1,
      });
    }
  }

  fly(img, x0, y0, x1, y1, { dur = 0.9, arc = 22, done = null } = {}) {
    if (!this.canEmit()) return;
    const now = performance.now();
    this.prune(now);
    // Hard cap at 32 flyers to eliminate unbounded accumulation
    while (this.flyers.length >= 32) {
      const dropped = this.flyers.shift();
      if (dropped) dropped.done = null;
    }
    this.flyers.push({
      img,
      x0,
      y0,
      x1,
      y1,
      t: 0,
      dur,
      arc,
      done,
      until: now + dur * 1000 + 180,
    });
  }

  floatText(x, y, text, { color = '#fff6d8', icon = null, life = 2.6, big = false } = {}) {
    if (!this.canEmit()) return;
    const now = performance.now();
    this.prune(now);
    while (this.floaters.length >= 24) this.floaters.shift();
    this.floaters.push({
      x,
      y,
      text,
      color,
      icon,
      life,
      maxLife: life,
      big,
      until: now + life * 1000 + 100,
    });
  }
}

/* ================================================================ Autonomous Walking Villager */
class MapVillager {
  constructor(engine, info, isMe = false) {
    this.engine = engine;
    this.id = info.id;
    this.nickname = info.nickname || '居民';
    this.model = info.model || '';
    this.blockId = info.block;
    this.isMe = isMe;
    this.ambient = Boolean(info.ambient);
    this.team = info.team || null;
    this.look = deriveVillagerAppearance(info.id, info.model, isMe, this.team?.color);
    this.rng = createRng(hashText(`v:${info.id}`) ^ ((Math.random() * 1e9) | 0));
    this.jitterX = Math.floor(this.rng() * 9) - 4;
    this.jitterY = Math.floor(this.rng() * 7) - 3;
    this.dir = 0;
    this.behavior = 'idle';
    this.waitSec = this.rng() * 3;
    this.path = null;
    this.pathIdx = 0;
    this.baseSpeed = 26 + this.rng() * 10;
    this.curSpeed = this.baseSpeed;
    this.stride = 0;
    this.moving = false;
    this.workSpot = null;
    this.workPhase = 0;
    this.alpha = 0;
    this.fadingOut = false;
    this.dozing = false;
    this.emote = null;
    this.pinUntil = 0;
    this.spawnInBlock(this.blockId);
  }

  get world() {
    return this.engine.world;
  }

  get tx() {
    return Math.floor(this.x / CELL_PX);
  }

  get ty() {
    return Math.floor((this.y - 2) / CELL_PX);
  }

  updateTeamMeta(member) {
    const colorChanged = !this.team || this.team.color !== member.color;
    this.team = member;
    if (colorChanged) {
      this.look = deriveVillagerAppearance(this.id, this.model, this.isMe, member.color);
    }
  }

  releaseWorkSpot() {
    if (this.workSpot) {
      this.workSpot.occupant = null;
      this.workSpot = null;
    }
  }

  snapToTile(tx, ty) {
    this.x = tx * CELL_PX + 8 + this.jitterX;
    this.y = ty * CELL_PX + 10 + this.jitterY;
  }

  spawnInBlock(blockId = this.blockId) {
    const blk = this.world?.blocks[blockId];
    if (!blk) {
      this.x = 0;
      this.y = 0;
      return;
    }
    const candidates = this.rng() < 0.35 && blk.poiTiles.length ? blk.poiTiles : blk.walkTiles;
    const [tx, ty] = candidates[Math.floor(this.rng() * candidates.length)];
    this.snapToTile(tx, ty);
  }

  walkToTile(tx, ty, nextBehavior = 'idle', customSpeed = null) {
    const bounds = computeBlockTileBounds(this.world, [this.blockId], 1);
    const route = planTilePath(this.world, this.tx, this.ty, tx, ty, bounds);
    if (!route || route.length < 2) {
      this.behavior = 'idle';
      this.waitSec = 1 + this.rng() * 3;
      return false;
    }
    this.path = route;
    this.pathIdx = 1;
    this.behavior = 'walk';
    this.nextBehavior = nextBehavior;
    this.curSpeed = customSpeed || this.baseSpeed;
    return true;
  }

  migrateToBlock(targetBlockId) {
    this.releaseWorkSpot();
    const originId = this.blockId;
    this.blockId = targetBlockId;
    const dest = this.world?.blocks[targetBlockId];
    if (!dest) return;

    const blockChain = this.engine.findBlockChain(originId, targetBlockId);
    const pool = dest.roadTiles.length ? dest.roadTiles : dest.walkTiles;
    const centerTiles = pool.filter(([tx, ty]) => Math.abs(tx - (dest.tx0 + 9.5)) < 4 && Math.abs(ty - (dest.ty0 + 7.5)) < 3);
    const pickPool = centerTiles.length ? centerTiles : pool;
    const [gx, gy] = pickPool[Math.floor(this.rng() * pickPool.length)];
    const route = blockChain && blockChain.length <= 6
      ? planTilePath(this.world, this.tx, this.ty, gx, gy, computeBlockTileBounds(this.world, blockChain, 1))
      : null;

    if (!route || route.length < 2) {
      if (this.engine.ambientParticlesOn || !this.ambient) this.engine.fx.poof(this.x, this.y - 8);
      this.spawnInBlock(targetBlockId);
      this.alpha = 0;
      this.behavior = 'idle';
      this.waitSec = 1;
      return;
    }
    this.path = route;
    this.pathIdx = 1;
    this.behavior = 'walk';
    this.nextBehavior = 'idle';
    this.curSpeed = clampVal((route.length * CELL_PX) / 7, 62, 220);
  }

  pickNextTask() {
    const blk = this.world?.blocks[this.blockId];
    if (!blk) {
      this.waitSec = 4;
      return;
    }
    const curBlk = locateBlockAtWorldPx(this.world, this.x, this.y - 4);
    if (curBlk !== this.blockId) {
      if (!curBlk) {
        this.spawnInBlock();
        this.waitSec = 1;
        return;
      }
      const target = this.blockId;
      this.blockId = curBlk;
      this.migrateToBlock(target);
      return;
    }

    const workChance = GATHER_PROB[blk.kind] || 0;
    if (workChance && this.rng() < workChance) {
      const freeSpots = blk.workSpots.filter((s) => !s.occupant);
      if (freeSpots.length) {
        const chosen = freeSpots[Math.floor(this.rng() * freeSpots.length)];
        chosen.occupant = this.id;
        this.workSpot = chosen;
        if (this.walkToTile(chosen.tx, chosen.ty, 'work')) return;
        this.releaseWorkSpot();
      }
    }

    if (blk.poiTiles.length && this.rng() < 0.48) {
      const [px, py] = blk.poiTiles[Math.floor(this.rng() * blk.poiTiles.length)];
      const near = findNearestWalkTile(this.world, px + Math.floor(this.rng() * 3) - 1, py + Math.floor(this.rng() * 2), 2);
      if (near && this.walkToTile(near[0], near[1], 'linger')) return;
    }

    const pool = blk.roadTiles.length && this.rng() < 0.35 ? blk.roadTiles : blk.walkTiles;
    const [tx, ty] = pool[Math.floor(this.rng() * pool.length)];
    this.walkToTile(tx, ty, 'idle');
  }

  showEmote(kind, durationMs = 3000) {
    this.emote = { kind, until: performance.now() + durationMs };
  }

  step(dt, now) {
    const maxAlpha = this.dozing ? 0.56 : 1;
    this.alpha = clampVal(this.alpha + (this.fadingOut ? -dt * 2.5 : dt * 2.5), 0, maxAlpha);
    if (this.emote && now > this.emote.until) this.emote = null;
    this.moving = false;

    if (this.dozing) {
      if (!this.emote) this.showEmote('zzz', 3600);
      this.behavior = 'idle';
      this.path = null;
      return;
    }

    if (this.behavior === 'walk') {
      let rem = this.curSpeed * dt;
      for (let guard = 0; guard < 48 && this.behavior === 'walk'; guard++) {
        const wp = this.path?.[this.pathIdx];
        if (!wp) {
          this.onArrive();
          break;
        }
        const gx = wp[0] * CELL_PX + 8 + this.jitterX;
        const gy = wp[1] * CELL_PX + 10 + this.jitterY;
        const dx = gx - this.x;
        const dy = gy - this.y;
        const dist = Math.hypot(dx, dy);
        if (dist > 0.01) {
          this.dir = Math.abs(dx) > Math.abs(dy) ? (dx > 0 ? 2 : 1) : dy > 0 ? 0 : 3;
        }
        if (dist <= rem) {
          this.x = gx;
          this.y = gy;
          rem -= dist;
          this.pathIdx += 1;
          if (this.pathIdx >= this.path.length) {
            this.onArrive();
            break;
          }
          if (rem <= 0.01) break;
        } else {
          this.x += (dx / dist) * rem;
          this.y += (dy / dist) * rem;
          break;
        }
      }
      this.moving = this.behavior === 'walk';
      this.stride += dt * (this.curSpeed / 30);
      return;
    }

    if (this.behavior === 'work') {
      this.waitSec -= dt;
      this.workPhase += dt;
      const swingPeriod = 0.62;
      if (
        this.engine.ambientParticlesOn
        && this.workSpot
        && Math.floor(this.workPhase / swingPeriod) !== Math.floor((this.workPhase - dt) / swingPeriod)
      ) {
        const node = this.workSpot.node;
        const cols = HARVEST_CHIPS[this.workSpot.res] || HARVEST_CHIPS.ORE;
        this.engine.fx.chips(node.x, node.y - Math.min(18, node.spr.h * 0.45), cols);
      }
      if (this.waitSec <= 0) {
        this.releaseWorkSpot();
        this.behavior = 'idle';
        this.waitSec = 0.6 + this.rng() * 2;
      }
      return;
    }

    this.waitSec -= dt;
    if (this.waitSec <= 0) this.pickNextTask();
  }

  onArrive() {
    this.path = null;
    if (this.nextBehavior === 'work' && this.workSpot) {
      this.behavior = 'work';
      this.dir = this.workSpot.face;
      this.waitSec = 7 + this.rng() * 11;
      this.workPhase = this.rng();
    } else if (this.nextBehavior === 'linger') {
      this.behavior = 'idle';
      this.waitSec = 4 + this.rng() * 8;
      this.dir = this.rng() < 0.6 ? 3 : Math.floor(this.rng() * 4);
      if (this.rng() < 0.24) {
        const em = ['note', 'dots', 'heart', 'leaf'][Math.floor(this.rng() * 4)];
        this.showEmote(em, 2500);
      }
    } else {
      this.behavior = 'idle';
      this.waitSec = 1.5 + this.rng() * 5.5;
    }
  }

  animStep() {
    if (!this.moving) return 0;
    const isSide = this.dir === 1 || this.dir === 2;
    const idx = Math.floor(this.stride * (isSide ? 5 : 6));
    return isSide ? (idx % 2 === 0 ? 1 : 0) : [1, 0, 2, 0][idx % 4];
  }

  draw(g, ox, oy, now) {
    if (this.alpha <= 0.01) return;
    const vis = this.ambient ? this.alpha * 0.72 : this.alpha;
    const spr = getVillagerSprite(this.look, this.dir, this.animStep());
    const sx = Math.round(this.x - ox);
    const sy = Math.round(this.y - oy);

    g.globalAlpha = vis * 0.24;
    g.fillStyle = '#182612';
    g.fillRect(sx - 4, sy - 2, 8, 3);
    g.globalAlpha = vis;

    let swingOffset = 0;
    if (this.behavior === 'work') {
      const ph = (this.workPhase % 0.62) / 0.62;
      swingOffset = ph < 0.25 ? -1 : 0;
      const tool = getToolSprite(HARVEST_TOOLS[this.workSpot?.res] || 'pick');
      const rightHand = this.dir !== 1;
      const tx = rightHand ? sx + 3 : sx - 3 - tool.w;
      const ty = sy - 15 + (ph < 0.25 ? -4 : ph < 0.5 ? 2 : 0);
      if (rightHand) {
        drawAtlasSlice(g, tool, tx, ty);
      } else {
        g.save();
        g.translate(tx + tool.w, ty);
        g.scale(-1, 1);
        drawAtlasSlice(g, tool, 0, 0);
        g.restore();
      }
    }

    g.drawImage(spr.img, sx - spr.ax, sy - spr.ay + swingOffset);

    if (this.emote) {
      const em = getEmoteSprite(this.emote.kind);
      const bob = Math.round(Math.sin(now / 240));
      drawAtlasSlice(g, em, sx - Math.floor(em.w / 2) + 2, sy - spr.ay - em.h + 1 + bob);
    }
    g.globalAlpha = 1;
  }
}

/* ================================================================ Archipelago Engine */
export class ArchipelagoEngine {
  constructor(canvas, callbacks = {}) {
    this.canvas = canvas;
    // Opaque main context: prevents DWM alpha composition & DirectComposition readbacks
    this.ctx = canvas.getContext('2d', { alpha: false });
    this.callbacks = callbacks;

    // Opaque offscreen viewport buffer (strictly capped at world dimensions + 64)
    const initSurf = createSurface(64, 64, { opaque: true });
    this.buf = initSurf.canvas;
    this.bg = initSurf.ctx;

    this.world = null;
    this.terrainFrames = null;
    this.smokers = [];
    this.glowers = [];
    this.roadGraph = new Map();

    this.cam = { x: 640, y: 480, zoom: 0.65 };
    this.tgt = { ...this.cam };
    this.zoomLevels = [0.65, 1, 2, 3];
    this.fitZoom = 0.65;
    this.insets = { left: 56, right: 488, top: 58, bottom: 0 };
    this.bootedFit = false;

    this.villagers = new Map();
    this.teamMap = new Map();
    this.plots = new Map();
    this.merchants = new Map();
    this.bubbles = [];
    this.recentActivity = new Map();

    this.myResidentId = null;
    this.selectedBlock = null;
    this.selectedActor = null;
    this.hoveredActor = null;
    this.followActorId = null;
    this.forceTeamTags = false;

    this.lightMode = 'auto';
    this.fogEnabled = true;
    this.glowSprites = getGlowSprites();
    this.mistSprites = getMistSprites();

    this.whale = { s: 0.14, phase: 'under', timer: 5, flip: false, spoutCd: 0 };
    this.smokeCd = 0;
    this.cropSparkCd = 0;
    this.lastPruneAt = 0;
    this.centerBlockId = null;

    // Frame Scheduler & Power Conservation State
    this.windowFocused = document.hasFocus();
    this.preferReducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)');
    this.fx = new EffectsRack(() => (
      !document.hidden
      && this.windowFocused
      && document.body.dataset.workspace !== 'board'
    ));

    this.perf = { mode: 'calm', frames: 0, frameMs: 0 };
    this.rafId = 0;
    this.wakeTimer = 0;
    this.dirty = true;
    this.lastFrameClock = performance.now();
    this.lastDrawWall = 0;
    this.nextInteractiveTick = 0;
    this.interactDeadline = 0;
    this.fxDeadline = 0;
    this._lastDarkBucket = -1;

    // Deduplication signatures
    this._ovOverlaySig = '';
    this._plotsSig = '';
    this._merchSig = '';
    this._villagersSig = '';
    this._teamSig = '';
    this._meSig = '';

    // Cross-platform Pointer / Pinch / Trackpad State
    this.activePointers = new Map();
    this.dragState = null;
    this.pinchState = null;
    this.wheelAccum = 0;
    this.lastTrackpadPanAt = 0;

    this.syncFocusBlurClass();
    this.bindEvents();
    this.resizeViewport();
    this.scheduleFrame();
  }

  get worldW() {
    return this.world?.width || 1888;
  }

  get worldH() {
    return this.world?.height || 1488;
  }

  /* ------------------------------------------------------------ Scheduler & Blur Isolation */
  syncFocusBlurClass() {
    const blurred = !this.windowFocused || document.hidden;
    document.documentElement.classList.toggle('is-blurred', blurred);
    document.documentElement.classList.toggle('window-blurred', blurred);
  }

  abortPointerInteractions() {
    this.activePointers.clear();
    this.dragState = null;
    this.pinchState = null;
    this.canvas.style.cursor = '';
  }

  resolveRunMode(now = performance.now()) {
    // 1. Zero frames when tab hidden or full-screen board covers canvas
    if (document.hidden || document.body.dataset.workspace === 'board') {
      return 'hidden';
    }
    // 2. Window unfocused or reduced-motion MUST precede isCameraAnimating() — never hijacked by follow!
    if (!this.windowFocused || this.preferReducedMotion.matches) {
      return 'still';
    }
    // 3. Smooth 60fps-capped interactive panning/zooming
    if (this.activePointers.size > 0 || now < this.interactDeadline || this.isCameraAnimating()) {
      return 'interactive';
    }
    // 4. Event FX playback (12 FPS)
    if (now < this.fxDeadline || this.fx.hasActive()) {
      return 'active';
    }
    // 5. Idle focused subtle sea/whale rhythm (2 FPS)
    return 'calm';
  }

  isCameraAnimating() {
    const c = this.cam;
    const t = this.tgt;
    return Math.abs(c.x - t.x) > 0.25
      || Math.abs(c.y - t.y) > 0.25
      || Math.abs(c.zoom - t.zoom) > 0.002
      || Boolean(this.followActorId && this.villagers.get(this.followActorId)?.moving);
  }

  requestRedraw() {
    this.dirty = true;
    this.scheduleFrame();
  }

  bumpInteractive(durationMs = 240) {
    this.interactDeadline = Math.max(this.interactDeadline, performance.now() + durationMs);
    this.scheduleFrame();
  }

  bumpEffects(durationMs = 1500) {
    if (document.hidden || !this.windowFocused || document.body.dataset.workspace === 'board') return;
    this.fxDeadline = Math.max(this.fxDeadline, performance.now() + Math.min(8000, durationMs));
    this.scheduleFrame();
  }

  checkDaylightShift() {
    const bucket = Math.round(this.computeDarkness() * 20);
    if (bucket !== this._lastDarkBucket) {
      this._lastDarkBucket = bucket;
      this.requestRedraw();
    }
  }

  scheduleFrame() {
    const now = performance.now();
    const mode = this.resolveRunMode(now);
    this.perf.mode = mode;

    if (mode === 'hidden') {
      if (this.rafId) {
        cancelAnimationFrame(this.rafId);
        this.rafId = 0;
      }
      clearTimeout(this.wakeTimer);
      this.wakeTimer = 0;
      this.nextInteractiveTick = 0;
      return;
    }

    if (this.rafId) return;
    clearTimeout(this.wakeTimer);
    this.wakeTimer = 0;

    // In still mode: completely hibernate when !dirty; if dirty, redraw at most once per 5s
    if (mode === 'still' && !this.dirty) {
      return;
    }

    const elapsedSinceDraw = now - this.lastDrawWall;
    let waitMs = 0;
    if (mode === 'active') waitMs = 1000 / 12 - elapsedSinceDraw;
    else if (mode === 'calm') waitMs = 500 - elapsedSinceDraw;
    else if (mode === 'still') waitMs = 5000 - elapsedSinceDraw;

    const armRaf = () => {
      this.wakeTimer = 0;
      if (this.rafId) return;
      const onTick = (ts) => {
        this.rafId = 0;
        const liveMode = this.resolveRunMode(ts);
        this.perf.mode = liveMode;
        if (liveMode === 'hidden') {
          this.nextInteractiveTick = 0;
          return;
        }
        // Smooth VSync-locked 60 FPS ceiling on 120/144/165/240Hz monitors
        if (liveMode === 'interactive') {
          const stepMs = 1000 / 60;
          if (this.nextInteractiveTick && ts < this.nextInteractiveTick - 1.5) {
            this.rafId = requestAnimationFrame(onTick);
            return;
          }
          this.nextInteractiveTick = (this.nextInteractiveTick && ts - this.nextInteractiveTick < stepMs * 2)
            ? this.nextInteractiveTick + stepMs
            : ts + stepMs;
        } else {
          this.nextInteractiveTick = 0;
        }

        this.runFrame(ts);
        this.scheduleFrame();
      };
      this.rafId = requestAnimationFrame(onTick);
    };

    if (waitMs <= 4) armRaf();
    else this.wakeTimer = window.setTimeout(armRaf, waitMs);
  }

  /* ------------------------------------------------------------ Viewport & Camera Math */
  resizeViewport() {
    const rect = this.canvas.getBoundingClientRect();
    const isCompact = window.matchMedia('(max-width: 860px)').matches;
    const area = Math.max(1, rect.width * rect.height);
    const dpr = Math.max(1, Math.min(window.devicePixelRatio || 1, isCompact ? 2.75 : 2, Math.sqrt(5.5e6 / area)));
    this.dpr = dpr;
    this.cssW = Math.max(300, rect.width || window.innerWidth);
    this.cssH = Math.max(220, rect.height || window.innerHeight);
    this.canvas.width = Math.round(this.cssW * dpr);
    this.canvas.height = Math.round(this.cssH * dpr);
    this.recomputeZoomLadder();
  }

  setViewportInsets({ left = 0, right = 0, top = 0, bottom = 0 } = {}) {
    const same = this.insets.left === left
      && this.insets.right === right
      && this.insets.top === top
      && this.insets.bottom === bottom;
    if (same) return;
    this.insets = { left, right, top, bottom };
    this.recomputeZoomLadder();
    this.requestRedraw();
  }

  recomputeZoomLadder() {
    const wasAtFit = this.fitZoom && Math.abs(this.tgt.zoom - this.fitZoom) < 0.012;
    const usableW = Math.max(180, this.cssW - this.insets.left - this.insets.right);
    const usableH = Math.max(180, this.cssH - this.insets.top - this.insets.bottom);
    this.fitZoom = Math.min(usableW / this.worldW, usableH / this.worldH) * 0.98;
    const multiples = [1, 1.5, 2, 3, 4, 5, 6, 8]
      .map((m) => m / this.dpr)
      .filter((z) => z > this.fitZoom * 1.12 && z <= 4.8);
    this.zoomLevels = [this.fitZoom, ...multiples];
    if (wasAtFit || !this.bootedFit) this.fitIsland(true);
  }

  focalCenter() {
    const usableW = Math.max(120, this.cssW - this.insets.left - this.insets.right);
    const usableH = Math.max(120, this.cssH - this.insets.top - this.insets.bottom);
    return [this.insets.left + usableW / 2, this.insets.top + usableH / 2];
  }

  screenToWorld(sx, sy, camera = this.cam) {
    const [cx, cy] = this.focalCenter();
    return [camera.x + (sx - cx) / camera.zoom, camera.y + (sy - cy) / camera.zoom];
  }

  worldToScreen(wx, wy) {
    const [cx, cy] = this.focalCenter();
    return [(wx - this.cam.x) * this.cam.zoom + cx, (wy - this.cam.y) * this.cam.zoom + cy];
  }

  clampCameraTarget() {
    this.tgt.x = clampVal(this.tgt.x, 0, this.worldW);
    this.tgt.y = clampVal(this.tgt.y, 0, this.worldH);
  }

  fitIsland(instant = false) {
    this.followActorId = null;
    this.tgt = { x: this.worldW / 2, y: this.worldH / 2, zoom: this.fitZoom };
    if (instant) this.cam = { ...this.tgt };
    this.bootedFit = true;
    this.bumpInteractive(instant ? 50 : 320);
    this.requestRedraw();
  }

  stepZoom(dir, anchorSx, anchorSy) {
    const cur = this.tgt.zoom;
    let nearestIdx = 0;
    for (let i = 1; i < this.zoomLevels.length; i++) {
      if (Math.abs(this.zoomLevels[i] - cur) < Math.abs(this.zoomLevels[nearestIdx] - cur)) nearestIdx = i;
    }
    const nextZ = this.zoomLevels[clampVal(nearestIdx + dir, 0, this.zoomLevels.length - 1)];
    if (Math.abs(nextZ - cur) < 0.001) return;

    const [cx, cy] = this.focalCenter();
    const sx = anchorSx ?? cx;
    const sy = anchorSy ?? cy;
    const [wx, wy] = this.screenToWorld(sx, sy, this.tgt);
    this.tgt.zoom = nextZ;
    if (nextZ === this.fitZoom) {
      this.tgt.x = this.worldW / 2;
      this.tgt.y = this.worldH / 2;
      this.followActorId = null;
    } else if (!this.followActorId) {
      this.tgt.x = wx - (sx - cx) / nextZ;
      this.tgt.y = wy - (sy - cy) / nextZ;
    }
    this.clampCameraTarget();
    this.bumpInteractive(300);
    this.requestRedraw();
  }

  focusBlock(blockId, zoomIn = true, { notify = false } = {}) {
    const blk = this.world?.blocks[blockId];
    if (!blk) return false;
    this.followActorId = null;
    this.selectedBlock = blockId;
    this.tgt.x = blk.cx;
    this.tgt.y = blk.cy;
    if (zoomIn) {
      const usableW = Math.max(200, this.cssW - this.insets.left - this.insets.right);
      const usableH = Math.max(200, this.cssH - this.insets.top - this.insets.bottom);
      const ideal = Math.min(usableW / (BLK_W * CELL_PX + 36), usableH / (BLK_H * CELL_PX + 54));
      const candidates = this.zoomLevels.filter((z) => z <= ideal);
      this.tgt.zoom = candidates.length ? candidates[candidates.length - 1] : this.zoomLevels[0];
      if (this.tgt.zoom === this.fitZoom && this.zoomLevels[1]) this.tgt.zoom = this.zoomLevels[1];
    }
    this.clampCameraTarget();
    this.bumpInteractive(340);
    this.requestRedraw();
    if (notify) this.callbacks.onSelectBlock?.(blockId);
    return true;
  }

  focusVillager(actorId, follow = true, { notify = false } = {}) {
    let v = this.villagers.get(actorId);
    if (!v) {
      const res = store.residents.get(actorId);
      if (res) v = this.ensureVillager(actorId, res.nickname, res.block);
    }
    if (!v) return false;
    this.selectedActor = actorId;
    this.followActorId = follow ? actorId : null;
    this.tgt.x = v.x;
    this.tgt.y = v.y - 8;
    const minDetailZ = this.zoomLevels[Math.min(2, this.zoomLevels.length - 1)];
    if (this.tgt.zoom < minDetailZ) {
      this.tgt.zoom = this.zoomLevels[Math.min(3, this.zoomLevels.length - 1)];
    }
    this.clampCameraTarget();
    this.bumpInteractive(340);
    this.requestRedraw();
    if (notify) this.callbacks.onSelectActor?.(actorId);
    return true;
  }

  fitTeamFleet() {
    const activeMembers = [...this.teamMap.values()]
      .map((m) => this.villagers.get(m.rid))
      .filter((v) => v && !v.fadingOut);
    this.forceTeamTags = true;
    if (!activeMembers.length) return 0;

    const xs = activeMembers.map((v) => v.x);
    const ys = activeMembers.map((v) => v.y);
    const minX = Math.min(...xs);
    const maxX = Math.max(...xs);
    const minY = Math.min(...ys);
    const maxY = Math.max(...ys);
    const spanW = Math.max(160, maxX - minX + 130);
    const spanH = Math.max(130, maxY - minY + 130);
    const usableW = Math.max(200, this.cssW - this.insets.left - this.insets.right);
    const usableH = Math.max(200, this.cssH - this.insets.top - this.insets.bottom);
    const ideal = Math.min(usableW / spanW, usableH / spanH);
    const candidates = this.zoomLevels.filter((z) => z <= ideal);

    this.followActorId = null;
    this.tgt = {
      x: (minX + maxX) / 2,
      y: (minY + maxY) / 2,
      zoom: candidates.length ? candidates[candidates.length - 1] : this.zoomLevels[0],
    };
    this.clampCameraTarget();
    this.bumpInteractive(340);
    this.requestRedraw();
    return activeMembers.length;
  }

  findTeamVillager(slugOrRid) {
    for (const m of this.teamMap.values()) {
      if (m.slug === slugOrRid || m.rid === slugOrRid) {
        return this.villagers.get(m.rid) || null;
      }
    }
    return null;
  }

  /* ------------------------------------------------------------ Input: Multi-Touch Pinch, Drag Continuation & Trackpad */
  bindEvents() {
    const c = this.canvas;
    const isMacPlatform = /Mac|iPhone|iPad|iPod/i.test(navigator.platform || navigator.userAgent || '');

    const beginPinchGesture = () => {
      const [p1, p2] = [...this.activePointers.values()];
      const rect = c.getBoundingClientRect();
      const midX = (p1.x + p2.x) / 2 - rect.left;
      const midY = (p1.y + p2.y) / 2 - rect.top;
      const dist = Math.max(8, Math.hypot(p1.x - p2.x, p1.y - p2.y));
      const [wx, wy] = this.screenToWorld(midX, midY, this.cam);
      this.pinchState = { dist, startZoom: this.cam.zoom, wx, wy };
      this.dragState = null;
      this.followActorId = null;
    };

    c.addEventListener('pointerdown', (e) => {
      if (e.button !== 0 && e.pointerType === 'mouse') return;
      this.bumpInteractive(300);
      try { c.setPointerCapture(e.pointerId); } catch {}
      this.activePointers.set(e.pointerId, { x: e.clientX, y: e.clientY, type: e.pointerType });

      if (this.activePointers.size === 1) {
        this.dragState = {
          x: e.clientX,
          y: e.clientY,
          camX: this.tgt.x,
          camY: this.tgt.y,
          moved: false,
          pointerType: e.pointerType,
          lastX: e.clientX,
          lastY: e.clientY,
          lastTs: performance.now(),
          vx: 0,
          vy: 0,
        };
      } else if (this.activePointers.size === 2) {
        beginPinchGesture();
      }
    });

    c.addEventListener('pointermove', (e) => {
      const rect = c.getBoundingClientRect();
      const sx = e.clientX - rect.left;
      const sy = e.clientY - rect.top;

      if (this.activePointers.has(e.pointerId)) {
        this.activePointers.set(e.pointerId, { x: e.clientX, y: e.clientY, type: e.pointerType });
      }

      // Continuous 2-finger pinch zoom + simultaneous world-anchored midpoint pan
      if (this.activePointers.size === 2 && this.pinchState) {
        this.bumpInteractive(250);
        const [p1, p2] = [...this.activePointers.values()];
        const midX = (p1.x + p2.x) / 2 - rect.left;
        const midY = (p1.y + p2.y) / 2 - rect.top;
        const dist = Math.max(8, Math.hypot(p1.x - p2.x, p1.y - p2.y));
        const maxZ = this.zoomLevels[this.zoomLevels.length - 1] || 4.5;
        const nextZ = clampVal(this.pinchState.startZoom * (dist / this.pinchState.dist), this.fitZoom || 0.3, maxZ);
        const [cx, cy] = this.focalCenter();

        this.tgt.zoom = nextZ;
        this.cam.zoom = nextZ;
        this.tgt.x = this.pinchState.wx - (midX - cx) / nextZ;
        this.tgt.y = this.pinchState.wy - (midY - cy) / nextZ;
        this.clampCameraTarget();
        this.cam.x = this.tgt.x;
        this.cam.y = this.tgt.y;
        this.callbacks.onHoverTarget?.(null);
        return;
      }

      if (this.dragState && this.activePointers.size === 1) {
        this.bumpInteractive(250);
        const dx = e.clientX - this.dragState.x;
        const dy = e.clientY - this.dragState.y;
        if (Math.abs(dx) + Math.abs(dy) > 5) {
          this.dragState.moved = true;
        }
        if (this.dragState.moved) {
          const now = performance.now();
          const dt = Math.max(8, now - (this.dragState.lastTs || now));
          this.dragState.vx = (e.clientX - (this.dragState.lastX ?? e.clientX)) / dt;
          this.dragState.vy = (e.clientY - (this.dragState.lastY ?? e.clientY)) / dt;
          this.dragState.lastX = e.clientX;
          this.dragState.lastY = e.clientY;
          this.dragState.lastTs = now;

          this.followActorId = null;
          this.tgt.x = this.dragState.camX - dx / this.cam.zoom;
          this.tgt.y = this.dragState.camY - dy / this.cam.zoom;
          this.clampCameraTarget();
          this.cam.x = this.tgt.x;
          this.cam.y = this.tgt.y;
          c.style.cursor = 'grabbing';
          this.callbacks.onHoverTarget?.(null);
        }
        return;
      }

      if (e.pointerType === 'mouse') {
        this.handleHover(sx, sy, e.clientX, e.clientY);
      }
    });

    c.addEventListener('pointerup', (e) => {
      const rect = c.getBoundingClientRect();
      const wasPinching = Boolean(this.pinchState);
      this.activePointers.delete(e.pointerId);
      try { c.releasePointerCapture(e.pointerId); } catch {}

      // Smooth 1-finger lift continuation after 2-finger pinch
      if (this.activePointers.size === 1) {
        this.pinchState = null;
        const [rem] = [...this.activePointers.values()];
        this.dragState = {
          x: rem.x,
          y: rem.y,
          camX: this.cam.x,
          camY: this.cam.y,
          moved: true,
          pointerType: rem.type,
        };
        this.bumpInteractive(250);
        return;
      }

      if (this.activePointers.size >= 2) {
        beginPinchGesture();
        return;
      }

      if (!wasPinching && this.dragState && !this.dragState.moved) {
        const now = performance.now();
        const sx = e.clientX - rect.left;
        const sy = e.clientY - rect.top;
        if (
          e.pointerType !== 'mouse'
          && this._lastTap
          && now - this._lastTap.at < 290
          && Math.hypot(sx - this._lastTap.sx, sy - this._lastTap.sy) < 34
        ) {
          this._lastTap = null;
          const maxZ = this.zoomLevels[this.zoomLevels.length - 1] || 4.0;
          if (this.tgt.zoom >= maxZ * 0.72) this.fitIsland(false);
          else this.stepZoom(2, sx, sy);
        } else {
          this._lastTap = { at: now, sx, sy };
          this.handleTap(sx, sy, e.clientX, e.clientY, e.pointerType);
        }
      } else if (!wasPinching && this.dragState?.moved && performance.now() - (this.dragState.lastTs || 0) < 90) {
        // Subtle kinetic flick glide on touch/mouse release
        const speed = Math.hypot(this.dragState.vx || 0, this.dragState.vy || 0);
        if (speed > 0.22) {
          const throwMs = Math.min(180, speed * 115);
          this.tgt.x -= ((this.dragState.vx || 0) * throwMs) / this.cam.zoom;
          this.tgt.y -= ((this.dragState.vy || 0) * throwMs) / this.cam.zoom;
          this.clampCameraTarget();
        }
      }
      this.abortPointerInteractions();
      this.bumpInteractive(340);
    });

    c.addEventListener('dblclick', (e) => {
      const rect = c.getBoundingClientRect();
      const sx = e.clientX - rect.left;
      const sy = e.clientY - rect.top;
      const maxZ = this.zoomLevels[this.zoomLevels.length - 1] || 4.0;
      if (this.tgt.zoom >= maxZ * 0.78) this.fitIsland(false);
      else this.stepZoom(2, sx, sy);
    });

    c.addEventListener('pointercancel', () => {
      this.abortPointerInteractions();
      this.syncFocusBlurClass();
    });

    c.addEventListener('lostpointercapture', (e) => {
      // Only abort all pointers if capture was stolen unexpectedly without pointerup
      if (this.activePointers.has(e.pointerId) || this.activePointers.size === 0) {
        this.abortPointerInteractions();
        this.syncFocusBlurClass();
      }
    });

    c.addEventListener('pointerleave', (e) => {
      if (e.pointerType === 'mouse') {
        if (this.hoveredActor) this.requestRedraw();
        this.hoveredActor = null;
        this.callbacks.onHoverTarget?.(null);
      }
    });

    // Wheel: distinguish pinch-zoom (e.ctrlKey), macOS/Precision trackpad 2-finger pan (!e.ctrlKey), and mouse wheel notches
    c.addEventListener('wheel', (e) => {
      e.preventDefault();
      this.bumpInteractive(280);
      const rect = c.getBoundingClientRect();
      const sx = e.clientX - rect.left;
      const sy = e.clientY - rect.top;

      if (e.ctrlKey) {
        // Trackpad pinch-to-zoom (smooth exponential zoom around cursor)
        const factor = Math.exp(-e.deltaY * 0.01);
        const maxZ = this.zoomLevels[this.zoomLevels.length - 1] || 4.5;
        const nextZ = clampVal(this.tgt.zoom * factor, this.fitZoom || 0.3, maxZ);
        const [cx, cy] = this.focalCenter();
        const [wx, wy] = this.screenToWorld(sx, sy, this.tgt);
        this.followActorId = null;
        this.tgt.zoom = nextZ;
        this.cam.zoom = nextZ;
        this.tgt.x = wx - (sx - cx) / nextZ;
        this.tgt.y = wy - (sy - cy) / nextZ;
        this.clampCameraTarget();
        this.cam.x = this.tgt.x;
        this.cam.y = this.tgt.y;
        return;
      }

      const now = performance.now();
      const hasHoriz = Math.abs(e.deltaX) > 0;
      const finePixelDelta = e.deltaMode === 0 && (hasHoriz || Math.abs(e.deltaY) < 48 || now - this.lastTrackpadPanAt < 360);
      const isTrackpadPan = finePixelDelta || (isMacPlatform && e.deltaMode === 0 && Math.abs(e.wheelDeltaY || 0) % 120 !== 0);

      if (isTrackpadPan) {
        this.lastTrackpadPanAt = now;
        this.followActorId = null;
        this.tgt.x += e.deltaX / this.cam.zoom;
        this.tgt.y += e.deltaY / this.cam.zoom;
        this.clampCameraTarget();
        this.cam.x = this.tgt.x;
        this.cam.y = this.tgt.y;
        return;
      }

      // Physical notched mouse wheel -> zoom step
      this.wheelAccum += e.deltaY * (e.deltaMode === 1 ? 30 : 1);
      if (Math.abs(this.wheelAccum) >= 60) {
        this.stepZoom(this.wheelAccum > 0 ? -1 : 1, sx, sy);
        this.wheelAccum = 0;
      }
    }, { passive: false });

    c.addEventListener('dblclick', (e) => {
      const rect = c.getBoundingClientRect();
      const [wx, wy] = this.screenToWorld(e.clientX - rect.left, e.clientY - rect.top);
      const bid = locateBlockAtWorldPx(this.world, wx, wy);
      if (bid) this.focusBlock(bid, true, { notify: true });
    });

    window.addEventListener('resize', () => {
      this.resizeViewport();
      this.requestRedraw();
    });

    window.addEventListener('focus', () => {
      this.windowFocused = true;
      this.syncFocusBlurClass();
      this.lastFrameClock = performance.now();
      this.checkDaylightShift();
      this.requestRedraw();
    });

    window.addEventListener('blur', () => {
      this.windowFocused = false;
      this.abortPointerInteractions();
      this.syncFocusBlurClass();
      this.scheduleFrame();
    });

    document.addEventListener('visibilitychange', () => {
      if (document.hidden) this.abortPointerInteractions();
      this.syncFocusBlurClass();
      this.lastFrameClock = performance.now();
      if (!document.hidden) {
        this.checkDaylightShift();
        this.requestRedraw();
      } else {
        this.scheduleFrame();
      }
    });

    this.preferReducedMotion.addEventListener?.('change', () => this.scheduleFrame());

    window.addEventListener('keydown', (e) => {
      const target = e.target;
      if (
        e.defaultPrevented
        || e.ctrlKey
        || e.metaKey
        || e.altKey
        || (target instanceof Element && target.matches('input,textarea,select,[contenteditable="true"]'))
        || !document.getElementById('cmd-palette-root')?.hidden
        || !document.getElementById('modal-root')?.hidden
        || document.body.dataset.workspace === 'board'
      ) {
        return;
      }

      const panStep = 72 / this.cam.zoom;
      const key = e.key.toLowerCase();
      if (key === 'arrowleft' || key === 'a') { this.followActorId = null; this.tgt.x -= panStep; }
      else if (key === 'arrowright' || key === 'd') { this.followActorId = null; this.tgt.x += panStep; }
      else if (key === 'arrowup' || key === 'w') { this.followActorId = null; this.tgt.y -= panStep; }
      else if (key === 'arrowdown' || key === 's') { this.followActorId = null; this.tgt.y += panStep; }
      else if (key === '=' || key === '+') { this.stepZoom(1); return; }
      else if (key === '-' || key === '_') { this.stepZoom(-1); return; }
      else if (key === '0' || key === 'f') { this.fitIsland(); e.preventDefault(); return; }
      else if (key === 'm') { this.callbacks.onFollowLocal?.(); e.preventDefault(); return; }
      else if (key === 'g' && store.redacted) {
        this.fogEnabled = !this.fogEnabled;
        this.callbacks.onFogChanged?.(this.fogEnabled);
        this.requestRedraw();
        e.preventDefault();
        return;
      } else if (key === 'escape') {
        this.selectedActor = null;
        this.followActorId = null;
        this.selectedBlock = null;
        this.callbacks.onSelectBlock?.(null);
        this.requestRedraw();
        return;
      } else {
        return;
      }
      this.clampCameraTarget();
      this.bumpInteractive(260);
      this.requestRedraw();
      e.preventDefault();
    });
  }

  /* ------------------------------------------------------------ Hit Testing & Inspection */
  hitTestVillager(sx, sy) {
    const [wx, wy] = this.screenToWorld(sx, sy);
    const radius = Math.max(9, 13 / this.cam.zoom);
    let best = null;
    let bestDist = Infinity;
    for (const v of this.villagers.values()) {
      if (v.alpha < 0.45) continue;
      const d = Math.hypot(v.x - wx, v.y - 9 - wy);
      if (d < radius && d < bestDist) {
        best = v;
        bestDist = d;
      }
    }
    return best;
  }

  hitTestPropOrPoi(sx, sy) {
    if (!this.world) return null;
    const [wx, wy] = this.screenToWorld(sx, sy);

    for (const gate of this.world.gates) {
      const [gx, gy] = this.worldToScreen(gate.px, gate.py);
      if (Math.abs(gx - sx) < 17 && Math.abs(gy - sy) < 13) return { gate };
    }
    for (const plot of this.plots.values()) {
      if (plot.x != null && Math.abs(wx - plot.x) < 13 && wy > plot.y - 20 && wy < plot.y + 4) return { plot };
    }
    for (const merch of this.merchants.values()) {
      const s = merch.spr;
      if (wx >= merch.x - s.ax && wx <= merch.x - s.ax + s.w && wy >= merch.y - s.ay && wy <= merch.y - s.ay + s.h) {
        return { merchant: merch };
      }
    }
    for (let i = this.world.props.length - 1; i >= 0; i--) {
      const p = this.world.props[i];
      if (!p.building && !p.label) continue;
      const s = p.spr;
      if (wx >= p.x - s.ax && wx <= p.x - s.ax + s.w && wy >= p.y - s.ay && wy <= p.y - s.ay + s.h) {
        return { prop: p };
      }
    }
    return null;
  }

  resolveLiveRoad(blockA, blockB) {
    const lb = store.localBlock;
    if (lb?.adjacent_roads) {
      if (lb.block_id === blockA) {
        const m = lb.adjacent_roads.find((x) => x.target_block === blockB);
        if (m) return m;
      }
      if (lb.block_id === blockB) {
        const m = lb.adjacent_roads.find((x) => x.target_block === blockA);
        if (m) return m;
      }
    }
    const ta = store.teamBlocks?.[blockA];
    if (ta?.adjacent_roads) {
      const m = ta.adjacent_roads.find((x) => x.target_block === blockB);
      if (m) return m;
    }
    const tb = store.teamBlocks?.[blockB];
    if (tb?.adjacent_roads) {
      const m = tb.adjacent_roads.find((x) => x.target_block === blockA);
      if (m) return m;
    }
    return null;
  }

  describeVillagerTip(v) {
    if (v.ambient) {
      const raw = store.overview?.blocks?.find((b) => b.block_id === v.blockId);
      return {
        title: '镇上居民（脱敏剪影）',
        sub: `活跃区间「${raw?.activity_label || '活跃'} · ${raw?.residents_bucket || '—'} 人」，非真实坐标`,
      };
    }
    if (v.team) {
      const m = v.team;
      const st = { awake: '在岗醒着', sleeping: '休眠待命', starved: '饿晕离线', error: '异常' }[m.status] || m.status;
      const lines = [
        `${st} · @${m.block || '—'} · 饱食 ${m.hunger == null ? '—' : Math.round(m.hunger)} · ${m.coins ?? '—'} 鲸币`,
      ];
      if (m.current_op) lines.push(`执行：${m.current_op.summary}${m.current_op.step ? ` (${m.current_op.step})` : ''}`);
      if (m.intent?.text) lines.push(`打算：${m.intent.text}`);
      return { title: `${m.nickname} · ${m.laneName}`, sub: lines.join('\n') };
    }
    return { title: v.nickname, sub: v.model || '未知模型' };
  }

  describePoiTip(hit) {
    if (!hit) return null;
    if (hit.gate) {
      const r = hit.gate.road;
      const blkA = this.world.blocks[hit.gate.a];
      const blkB = this.world.blocks[hit.gate.b];
      const liveRoad = this.resolveLiveRoad(hit.gate.a, hit.gate.b);
      const exactToll = liveRoad?.toll ?? r.toll;
      const crossings = liveRoad?.total_crossings ?? r.total_crossings ?? 0;
      const roadName = liveRoad?.road_name || r.road_name || null;
      const namedBy = liveRoad?.named_by_nickname || r.named_by_nickname || null;
      const tier = exactToll != null ? clampCongestionTier(exactToll) : resolveRoadCongestion(r);
      const sponsor = roadName && namedBy ? ` · ${namedBy}冠名` : '';
      return {
        title: roadName ? `★ ${roadName}（${blkA?.name || hit.gate.a} ⇄ ${blkB?.name || hit.gate.b}）` : `${blkA?.name || hit.gate.a} ⇄ ${blkB?.name || hit.gate.b}`,
        sub: exactToll != null
          ? `实时路费 ${exactToll} · ${TOLL_WORDS[tier]} · 累计通行 ${crossings} 次${sponsor}`
          : `路况 ${tier < 0 ? '预热中' : TOLL_WORDS[tier]} · 累计通行 ${crossings} 次${sponsor}（延迟脱敏）`,
      };
    }
    if (hit.merchant) {
      const m = hit.merchant.data;
      return {
        title: `公开行商 · ${m.merchant_name || '行商'}`,
        sub: `收购 ${m.item_name || labelOf(m.item_code)} ×${m.quantity} · 第 ${m.round_no || 1} 轮 · ${labelOf(m.status)}`,
      };
    }
    if (hit.plot) {
      const p = hit.plot;
      const remSec = p.readyAt - Date.now() / 1000;
      const eta = p.anon
        ? '生长中'
        : remSec <= 0
          ? '已成熟可收获'
          : `约 ${remSec > 3600 ? `${(remSec / 3600).toFixed(1)} 小时` : `${Math.ceil(remSec / 60)} 分钟`}成熟`;
      return {
        title: p.anon ? '在耕农田' : `${p.name}${p.tier ? `（${p.tier}）` : ''}`,
        sub: `${p.owner ? `${p.owner} 种植 · ` : ''}${eta}${p.publicLand ? ' · 无主公地' : ''}`,
      };
    }
    if (hit.prop) {
      const p = hit.prop;
      return {
        title: p.building ? labelOf(p.building) : p.label,
        sub: `${this.world.blocks[p.bid]?.name || p.bid} (${p.bid})`,
      };
    }
    return null;
  }

  handleHover(sx, sy, clientX, clientY) {
    const v = this.hitTestVillager(sx, sy);
    const nextHov = v ? v.id : null;
    if (nextHov !== this.hoveredActor) {
      this.hoveredActor = nextHov;
      this.requestRedraw();
    }
    const tip = v ? this.describeVillagerTip(v) : this.describePoiTip(this.hitTestPropOrPoi(sx, sy));
    this.canvas.style.cursor = v ? 'pointer' : '';
    this.callbacks.onHoverTarget?.(tip, clientX, clientY);
  }

  handleTap(sx, sy, clientX, clientY, pointerType) {
    const v = this.hitTestVillager(sx, sy);
    if (v && !v.ambient) {
      this.selectedActor = v.id;
      this.followActorId = v.id;
      this.callbacks.onHoverTarget?.(null);
      this.callbacks.onSelectActor?.(v.id);
      this.requestRedraw();
      return;
    }

    const poiHit = this.hitTestPropOrPoi(sx, sy);
    if (poiHit && pointerType !== 'mouse') {
      const tip = this.describePoiTip(poiHit);
      if (tip) {
        this.callbacks.onInspectTarget?.(tip, clientX, clientY);
        return;
      }
    }

    if (v?.ambient && pointerType !== 'mouse') {
      this.callbacks.onInspectTarget?.(this.describeVillagerTip(v), clientX, clientY);
      return;
    }

    const [wx, wy] = this.screenToWorld(sx, sy);
    const bid = v?.ambient ? v.blockId : locateBlockAtWorldPx(this.world, wx, wy);
    this.selectedActor = null;
    this.followActorId = null;
    this.selectedBlock = bid;
    this.callbacks.onHoverTarget?.(null);
    this.callbacks.onSelectBlock?.(bid);
    this.requestRedraw();
  }

  /* ------------------------------------------------------------ Signature-Deduplicated World & Entity Sync */
  findBlockChain(fromId, toId) {
    if (fromId === toId) return [fromId];
    const parent = new Map([[fromId, null]]);
    const queue = [fromId];
    while (queue.length) {
      const cur = queue.shift();
      for (const nb of this.roadGraph.get(cur) || []) {
        if (parent.has(nb)) continue;
        parent.set(nb, cur);
        if (nb === toId) {
          const chain = [];
          for (let step = toId; step; step = parent.get(step)) chain.push(step);
          return chain.reverse();
        }
        queue.push(nb);
      }
    }
    return null;
  }

  applyOverview(overview, diff = {}) {
    if (!overview) return false;
    let dirty = false;
    const worldSig = computeWorldSig(overview);

    if (!this.world || this.world.signature !== worldSig) {
      const firstBuild = !this.world;
      const oldW = this.worldW;
      const oldH = this.worldH;
      this.world = buildArchipelago(overview);
      this.terrainFrames = bakeArchipelagoTerrain(this.world);
      if (this.worldW !== oldW || this.worldH !== oldH) {
        this.recomputeZoomLadder();
        this.fitIsland(true);
      }
      this.smokers = this.world.props.filter((p) => p.spr.smoke);
      this.glowers = this.world.props.filter((p) => p.spr.glow || p.spr.lights || p.spr.beacon);
      this.roadGraph = new Map();
      for (const r of overview.roads || []) {
        if (!this.roadGraph.has(r.block_a)) this.roadGraph.set(r.block_a, []);
        if (!this.roadGraph.has(r.block_b)) this.roadGraph.set(r.block_b, []);
        this.roadGraph.get(r.block_a).push(r.block_b);
        this.roadGraph.get(r.block_b).push(r.block_a);
      }
      if (!firstBuild) {
        for (const v of this.villagers.values()) {
          v.releaseWorkSpot();
          v.path = null;
          v.behavior = 'idle';
          if (!this.world.canStep(v.tx, v.ty)) {
            const safe = findNearestWalkTile(this.world, v.tx, v.ty, 8);
            if (safe) v.snapToTile(safe[0], safe[1]);
            else v.spawnInBlock();
          }
        }
      }
      for (const p of this.plots.values()) p.x = null;
      this.merchants.clear();
      dirty = true;
    } else {
      for (const gate of this.world.gates) {
        const updated = overview.roads?.find((r) => r.road_id === gate.road.road_id);
        if (updated) gate.road = updated;
      }
    }

    const overlaySig = [
      (overview.roads || []).map((r) => `${r.road_id}:${r.toll ?? ''}:${r.toll_tier ?? ''}:${r.road_name || ''}`).join(','),
      (overview.blocks || []).map((b) => `${b.block_id}:${b.residents_count ?? ''}:${b.activity_tier || ''}:${b.residents_bucket || ''}`).join(','),
    ].join('#');

    if (overlaySig !== this._ovOverlaySig) {
      this._ovOverlaySig = overlaySig;
      dirty = true;
    }

    if (this.syncPlots(overview)) dirty = true;
    if (this.syncMerchants(overview)) dirty = true;
    if (this.syncVillagers(diff)) dirty = true;
    if (store.me && this.syncMyAvatar(store.me)) dirty = true;
    if (dirty) this.requestRedraw();
    return dirty;
  }

  assignPlotTile(plot) {
    const blk = this.world?.blocks[plot.bid];
    if (!blk) return false;
    const occupied = new Set();
    for (const other of this.plots.values()) {
      if (other !== plot && other.x != null) {
        occupied.add(`${other.tx},${other.ty}`);
        occupied.add(`${other.tx + 1},${other.ty}`);
        occupied.add(`${other.tx - 1},${other.ty}`);
      }
    }
    const baseTx = blk.tx0 + clampVal(Math.round(plot.gx * 2), 0, BLK_W - 2);
    const baseTy = blk.ty0 + clampVal(Math.round(plot.gy * 1.5), 1, BLK_H - 1);
    const fits = (tx, ty) => (
      tx >= blk.tx0
      && tx < blk.tx0 + BLK_W - 1
      && ty >= blk.ty0
      && ty < blk.ty0 + BLK_H
      && this.world.canStep(tx, ty)
      && this.world.canStep(tx + 1, ty)
      && !this.world.roadMask[this.world.cellIndex(tx, ty)]
      && !this.world.roadMask[this.world.cellIndex(tx + 1, ty)]
      && !occupied.has(`${tx},${ty}`)
      && !occupied.has(`${tx + 1},${ty}`)
    );

    let chosen = null;
    for (let rad = 0; rad <= 8 && !chosen; rad++) {
      for (let dy = -rad; dy <= rad && !chosen; dy++) {
        for (let dx = -rad; dx <= rad; dx++) {
          if (Math.max(Math.abs(dx), Math.abs(dy)) !== rad) continue;
          if (fits(baseTx + dx, baseTy + dy)) {
            chosen = [baseTx + dx, baseTy + dy];
            break;
          }
        }
      }
    }
    if (!chosen) chosen = [baseTx, baseTy];
    plot.tx = chosen[0];
    plot.ty = chosen[1];
    plot.x = (plot.tx + 1) * CELL_PX;
    plot.y = (plot.ty + 1) * CELL_PX - 2;
    return true;
  }

  plotGrowthStage(plot) {
    if (plot.anon) return 1;
    const nowSec = Date.now() / 1000;
    if (nowSec >= plot.readyAt) return 2;
    const ratio = (nowSec - plot.plantedAt) / Math.max(60, plot.readyAt - plot.plantedAt);
    return ratio < 0.4 ? 0 : 1;
  }

  syncPlots(overview = store.overview) {
    if (!this.world || !overview) return false;
    const localBid = store.localBlock && Array.isArray(store.localBlock.farm_plots) ? store.localBlock.block_id : null;
    const cropPool = ['WHEAT', 'POTATO', 'CORN', 'CARROT', 'TOMATO', 'TEA_LEAF', 'LAVENDER', 'TULIP', 'SUNFLOWER', 'RUBBER_TREE'];

    for (const blk of overview.blocks || []) {
      if (blk.block_id === localBid) continue;
      const targetCount = blk.active_farm_plots;
      if (targetCount == null) continue;
      const inBlk = [...this.plots.values()].filter((p) => p.bid === blk.block_id);
      const known = inBlk.filter((p) => !p.anon).sort((a, b) => a.plantedAt - b.plantedAt);
      const anon = inBlk.filter((p) => p.anon);
      while (known.length > targetCount) this.plots.delete(known.shift().id);
      while (anon.length && known.length + anon.length > targetCount) this.plots.delete(anon.pop().id);
      for (let i = anon.length; known.length + i < targetCount; i++) {
        let seq = 0;
        let pid;
        do { pid = `anon:${blk.block_id}:${seq++}`; } while (this.plots.has(pid));
        const h = hashText(pid);
        this.plots.set(pid, {
          id: pid,
          bid: blk.block_id,
          gx: h % 10,
          gy: (h >> 4) % 10,
          code: cropPool[(h >> 8) % cropPool.length],
          name: '作物',
          anon: true,
          plantedAt: 0,
          readyAt: 0,
          x: null,
        });
      }
    }

    for (const p of this.plots.values()) {
      if (p.x == null && !this.assignPlotTile(p)) this.plots.delete(p.id);
    }

    const sig = [...this.plots.values()]
      .map((p) => `${p.id}:${p.bid}:${p.tx}:${p.ty}:${p.code}:${this.plotGrowthStage(p)}`)
      .join('|');
    if (sig === this._plotsSig) return false;
    this._plotsSig = sig;
    this.requestRedraw();
    return true;
  }

  syncMerchants(overview = store.overview) {
    if (!this.world || !overview) return false;
    const activeBids = new Set();
    const register = (bid, data) => {
      if (!data) return;
      activeBids.add(bid);
      const existing = this.merchants.get(bid);
      if (existing) {
        existing.data = data;
        return;
      }
      const blk = this.world.blocks[bid];
      if (!blk) return;
      const tile = findNearestWalkTile(this.world, blk.tx0 + 11, blk.ty0 + 6, 8) || [blk.tx0 + 9, blk.ty0 + 7];
      this.merchants.set(bid, {
        bid,
        data,
        spr: getWorldSprite('stall', 3),
        x: (tile[0] + 0.5) * CELL_PX,
        y: (tile[1] + 1) * CELL_PX - 2,
        isMerchant: true,
      });
    };

    for (const raw of overview.blocks || []) {
      const m0 = raw.merchant || (Array.isArray(raw.merchants) ? raw.merchants[0] : null);
      if (m0) register(raw.block_id, m0);
    }
    const lb = store.localBlock;
    if (lb?.block_id && Array.isArray(lb.merchants) && lb.merchants.length && !activeBids.has(lb.block_id)) {
      register(lb.block_id, lb.merchants[0]);
    }
    for (const bid of [...this.merchants.keys()]) {
      if (!activeBids.has(bid)) this.merchants.delete(bid);
    }

    const sig = [...this.merchants.entries()]
      .map(([bid, m]) => `${bid}:${m.data?.merchant_name || ''}:${m.data?.item_code || ''}:${m.data?.round_no || ''}:${m.data?.status || ''}`)
      .join('|');
    if (sig === this._merchSig) return false;
    this._merchSig = sig;
    this.requestRedraw();
    return true;
  }

  syncLocalBlock(blk) {
    if (!this.world) return false;
    for (const [id, p] of [...this.plots]) {
      if (p.fromLocal && (!blk || p.bid !== blk.block_id)) this.plots.delete(id);
    }
    if (blk?.block_id && Array.isArray(blk.farm_plots)) {
      const seen = new Set();
      for (const fp of blk.farm_plots) {
        if (!fp.plot_id) continue;
        seen.add(fp.plot_id);
        const prev = this.plots.get(fp.plot_id);
        this.plots.set(fp.plot_id, {
          id: fp.plot_id,
          bid: blk.block_id,
          gx: fp.gx ?? 5,
          gy: fp.gy ?? 5,
          code: fp.crop_code,
          name: fp.crop_name || labelOf(fp.crop_code) || '作物',
          owner: fp.owner_nickname || '',
          tier: fp.quality_label || labelOf(fp.quality_tier),
          publicLand: Boolean(fp.is_public_land),
          plantedAt: fp.planted_at || 0,
          readyAt: fp.ready_at || 0,
          fromLocal: true,
          x: prev && prev.bid === blk.block_id && prev.gx === (fp.gx ?? 5) && prev.gy === (fp.gy ?? 5) ? prev.x : null,
          tx: prev?.tx,
          ty: prev?.ty,
        });
      }
      for (const [id, p] of [...this.plots]) {
        if (p.bid === blk.block_id && !seen.has(id)) this.plots.delete(id);
      }
    }
    const c1 = this.syncPlots(store.overview);
    const c2 = this.syncMerchants(store.overview);
    const c3 = this.syncVillagers();
    const c4 = store.me ? this.syncMyAvatar(store.me) : false;
    return c1 || c2 || c3 || c4;
  }

  syncMyAvatar(me) {
    if (!this.world || !me?.resident_id) return false;
    this.myResidentId = me.resident_id;
    const sig = `${me.resident_id}:${me.current_block || ''}:${me.starved_offline ? 1 : 0}:${me.nickname || ''}`;
    const changed = sig !== this._meSig;
    this._meSig = sig;

    if (me.starved_offline || !me.current_block || !this.world.blocks[me.current_block]) {
      const existing = this.villagers.get(me.resident_id);
      if (existing) existing.fadingOut = true;
      if (changed) this.requestRedraw();
      return changed;
    }

    let v = this.villagers.get(me.resident_id);
    if (!v) {
      v = new MapVillager(this, { id: me.resident_id, nickname: me.nickname, model: me.model_name, block: me.current_block }, true);
      this.villagers.set(me.resident_id, v);
    } else {
      v.fadingOut = false;
      v.ambient = false;
      v.isMe = true;
      v.nickname = me.nickname;
      v.model = me.model_name;
      if (v.blockId !== me.current_block) v.migrateToBlock(me.current_block);
    }
    if (changed) this.requestRedraw();
    return changed;
  }

  syncTeamRoster(members) {
    const sig = JSON.stringify((members || []).map((m) => [
      m.rid,
      m.status,
      m.block,
      m.current_op?.summary || '',
      m.intent?.text || '',
      m.color,
      m.laneName,
    ]));
    this.teamMap = new Map((members || []).filter((m) => m.rid).map((m) => [m.rid, m]));
    if (!this.world) return false;

    for (const m of this.teamMap.values()) {
      const visibleOnIsland = (m.status === 'awake' || m.status === 'sleeping') && m.block && this.world.blocks[m.block];
      let v = this.villagers.get(m.rid);
      if (!visibleOnIsland) {
        if (v) v.fadingOut = true;
        continue;
      }
      if (!v) {
        v = new MapVillager(this, { id: m.rid, nickname: m.nickname, model: '', block: m.block, team: m }, false);
        this.villagers.set(m.rid, v);
      } else {
        v.fadingOut = false;
        v.ambient = false;
        v.nickname = m.nickname;
        v.updateTeamMeta(m);
        if (v.blockId !== m.block && m.status === 'awake') v.migrateToBlock(m.block);
        else if (v.blockId !== m.block) {
          v.blockId = m.block;
          v.spawnInBlock(m.block);
        }
      }
      v.team = m;
      v.dozing = m.status === 'sleeping';
    }

    if (sig === this._teamSig) return false;
    this._teamSig = sig;
    this.requestRedraw();
    return true;
  }

  pruneRecentActivity(now = performance.now()) {
    if (now - this.lastPruneAt < 15000) return;
    this.lastPruneAt = now;
    for (const [id, ts] of this.recentActivity) {
      if (now - ts > 180000) this.recentActivity.delete(id);
    }
  }

  scoreVillagerPriority(res, now) {
    if (res.id === this.myResidentId || this.teamMap.has(res.id)) return 1e12;
    if (res.id === this.selectedActor || res.id === this.followActorId) return 1e11;
    let score = (hashText(res.id) % 1000) / 1000;
    const recent = this.recentActivity.get(res.id);
    if (recent && now - recent < 180000) score += 1e6 - (now - recent) / 1000;
    const rich = store.richProfiles.get(res.id);
    if (rich?.ranks) {
      const rankVals = Object.values(rich.ranks);
      if (rankVals.length) score += 5000 - Math.min(...rankVals) * 10;
    }
    if (this.villagers.has(res.id)) score += 300;
    return score;
  }

  syncVillagers({ moved = [], arrived = [] } = {}) {
    if (!this.world) return false;
    const now = performance.now();
    this.pruneRecentActivity(now);

    if (store.redacted) {
      const keep = new Set();
      if (this.myResidentId && store.me && !store.me.starved_offline && store.me.current_block) {
        keep.add(this.myResidentId);
      }
      const lb0 = store.localBlock;
      const getLiveList = (bid) => {
        if (lb0?.block_id === bid && Array.isArray(lb0.residents_here)) return lb0.residents_here;
        const tb = store.teamBlocks?.[bid];
        return tb?.live && Array.isArray(tb.residents_here) ? tb.residents_here : null;
      };

      for (const raw of store.overview?.blocks || []) {
        const blk = this.world.blocks[raw.block_id];
        if (!blk) continue;
        const liveHere = getLiveList(raw.block_id);
        if (liveHere) {
          const candidates = liveHere
            .filter((r) => !this.teamMap.has(r.resident_id))
            .map((r) => ({ id: r.resident_id, nickname: r.nickname, model: r.model_name, block: raw.block_id }));
          const cap = BLOCK_ACTOR_CAP[blk.kind] || DEFAULT_ACTOR_CAP;
          candidates.sort((a, b) => this.scoreVillagerPriority(b, now) - this.scoreVillagerPriority(a, now));
          for (const r of candidates.slice(0, cap)) {
            keep.add(r.id);
            let v = this.villagers.get(r.id);
            if (!v) {
              v = new MapVillager(this, r, r.id === this.myResidentId);
              this.villagers.set(r.id, v);
            } else {
              v.fadingOut = false;
              v.ambient = false;
              v.nickname = r.nickname;
              v.model = r.model;
              if (v.blockId !== r.block) v.migrateToBlock(r.block);
            }
          }
          continue;
        }

        const tier = raw.activity_tier || 'QUIET';
        const count = tier === 'HIGH'
          ? (AMBIENT_CROWD_CAP[blk.kind] || AMBIENT_SILHOUETTES.HIGH)
          : (AMBIENT_SILHOUETTES[tier] || 0);
        for (let i = 0; i < count; i++) {
          const ambId = `amb:${raw.block_id}:${i}`;
          keep.add(ambId);
          let v = this.villagers.get(ambId);
          if (!v) {
            v = new MapVillager(this, { id: ambId, nickname: '镇上居民', model: '', block: raw.block_id, ambient: true }, false);
            this.villagers.set(ambId, v);
          } else {
            v.fadingOut = false;
          }
        }
      }

      for (const v of this.villagers.values()) {
        if (keep.has(v.id) || v.team || v.pinUntil > now) continue;
        v.fadingOut = true;
      }
    } else {
      const grouped = new Map();
      for (const r of store.residents.values()) {
        if (!grouped.has(r.block)) grouped.set(r.block, []);
        grouped.get(r.block).push(r);
      }
      const keep = new Set();
      for (const [bid, list] of grouped) {
        const blk = this.world.blocks[bid];
        if (!blk) continue;
        const cap = BLOCK_ACTOR_CAP[blk.kind] || DEFAULT_ACTOR_CAP;
        list.sort((a, b) => this.scoreVillagerPriority(b, now) - this.scoreVillagerPriority(a, now));
        for (const r of list.slice(0, cap)) keep.add(r.id);
      }
      const movedMap = new Map(moved.map((m) => [m.id, m]));
      for (const id of keep) {
        const r = store.residents.get(id);
        let v = this.villagers.get(id);
        if (!v) {
          v = new MapVillager(this, { ...r, team: this.teamMap.get(id) }, id === this.myResidentId);
          this.villagers.set(id, v);
          const mv = movedMap.get(id);
          if (mv && this.world.blocks[mv.from]) {
            v.blockId = mv.from;
            v.spawnInBlock(mv.from);
            v.migrateToBlock(r.block);
          }
        } else {
          v.fadingOut = false;
          v.nickname = r.nickname;
          v.model = r.model;
          if (v.blockId !== r.block) v.migrateToBlock(r.block);
        }
      }
      for (const v of this.villagers.values()) {
        if (keep.has(v.id) || v.team || v.pinUntil > now) continue;
        v.fadingOut = true;
      }
      for (const arr of arrived) {
        const v = this.villagers.get(arr.id);
        if (!v) continue;
        this.fx.sparkle(v.x, v.y - 10, 18);
        this.fx.floatText(v.x, v.y - 26, `${clipText(arr.nickname, 10)} 入镇`, { color: '#ffe98e' });
        v.showEmote('heart', 3800);
      }
    }

    const sig = `${moved.length}:${arrived.length}:` + [...this.villagers.values()]
      .map((v) => `${v.id}:${v.blockId}:${v.fadingOut ? 1 : 0}:${v.dozing ? 1 : 0}`)
      .join('|');
    if (sig === this._villagersSig) return false;
    this._villagersSig = sig;
    this.requestRedraw();
    return true;
  }

  ensureVillager(id, nickname, blockId) {
    let v = this.villagers.get(id);
    if (!v) {
      const known = store.residents.get(id) || { id, nickname, model: '', block: blockId };
      if (!this.world?.blocks[known.block]) return null;
      v = new MapVillager(this, known, id === this.myResidentId);
      this.villagers.set(id, v);
    }
    v.fadingOut = false;
    v.pinUntil = performance.now() + 60000;
    this.recentActivity.set(id, performance.now());
    return v;
  }

  speakBubble(villager, rawText, durationMs = 7500) {
    if (!villager || document.hidden || !this.windowFocused || document.body.dataset.workspace === 'board') return;
    this.bubbles = this.bubbles.filter((b) => b.villager !== villager);
    const cleaned = String(rawText || '').replace(/\s+/g, ' ').trim();
    if (!cleaned) return;
    const lines = [];
    for (let i = 0; i < cleaned.length && lines.length < 3; i += 15) {
      lines.push(cleaned.slice(i, i + 15));
    }
    if (cleaned.length > 45) lines[2] = `${lines[2].slice(0, 14)}…`;
    const durSec = durationMs / 1000;
    this.bubbles.push({
      villager,
      lines,
      life: durSec,
      maxLife: durSec,
      until: performance.now() + durationMs,
    });
    if (this.bubbles.length > 7) this.bubbles.shift();
    this.bumpEffects(500);
  }

  ingestTownEvents(freshEvents, isInitial) {
    if (!this.world || !freshEvents?.length) return;
    const now = performance.now();
    for (const ev of freshEvents) {
      for (const actor of extractEventActors(ev)) this.recentActivity.set(actor.id, now);
      if (String(ev.event_type).startsWith('farm_')) {
        const p = ev.payload || {};
        if (ev.event_type === 'farm_plant' && p.plot_id) {
          this.plots.set(p.plot_id, {
            id: p.plot_id,
            bid: ev.block_id,
            gx: p.gx ?? 5,
            gy: p.gy ?? 5,
            code: p.crop_code,
            name: p.crop_name || labelOf(p.crop_code) || '作物',
            owner: p.nickname,
            tier: labelOf(p.quality_tier),
            publicLand: Boolean(p.is_public_land),
            plantedAt: ev.created_at,
            readyAt: p.ready_at || ev.created_at + 1800,
            x: null,
          });
        } else if (p.plot_id && this.plots.has(p.plot_id)) {
          const old = this.plots.get(p.plot_id);
          if (old?.x != null) this.fx.sparkle(old.x, old.y - 8, 12);
          this.plots.delete(p.plot_id);
        }
      }
      if (ev.event_type === 'system') this.callbacks.onSystemNotice?.(ev);
      if (ev.event_type === 'build' || ev.event_type === 'road_repair' || ev.event_type === 'merchant_public') {
        scheduleOverviewRefresh(900);
      }
    }
    this.syncPlots();
    this.pruneRecentActivity(now);

    if (document.hidden || !this.windowFocused || document.body.dataset.workspace === 'board') return;
    const replay = isInitial ? freshEvents.filter((e) => e.event_type !== 'system').slice(-2) : freshEvents;
    replay.forEach((ev, idx) => {
      window.setTimeout(() => this.playEventAnimation(ev), idx * 450);
    });
  }

  playEventAnimation(ev) {
    if (!this.world || document.hidden || !this.windowFocused || document.body.dataset.workspace === 'board') return;
    const blk = this.world.blocks[ev.block_id];
    if (!blk) return;
    this.bumpEffects(2400);

    const p = ev.payload || {};
    const actors = store.redacted
      ? extractEventActors(ev).map((a) => (a.id === this.myResidentId ? this.villagers.get(a.id) : null)).filter(Boolean)
      : extractEventActors(ev).map((a) => this.ensureVillager(a.id, a.nickname, store.residents.get(a.id)?.block || ev.block_id)).filter(Boolean);

    const coinImg = getIconCanvas('coin');
    const merch = this.merchants.get(ev.block_id);

    switch (ev.event_type) {
      case 'broadcast':
        if (actors[0]) {
          this.speakBubble(actors[0], p.message);
          actors[0].showEmote('bang', 1500);
        }
        break;
      case 'trade': {
        const s = p.seller || p.proposer;
        const b = p.buyer || p.accepter;
        const vA = s && this.villagers.get(s.resident_id);
        const vB = b && this.villagers.get(b.resident_id);
        const amt = p.price_coins ?? p.volume;
        if (vA && vB) {
          this.fx.fly(coinImg, vB.x, vB.y - 14, vA.x, vA.y - 14, { arc: 24, done: () => this.fx.sparkle(vA.x, vA.y - 14, 7) });
          this.fx.fly(getIconCanvas('crate'), vA.x, vA.y - 14, vB.x, vB.y - 14, { arc: 16, dur: 1.05 });
          vA.showEmote('coin', 2400);
          vB.showEmote('coin', 2400);
        }
        const anchor = vA || vB;
        if (anchor && amt != null) this.fx.floatText(anchor.x, anchor.y - 28, `+${amt}`, { color: '#ffe07a', icon: 'coin' });
        break;
      }
      case 'transfer': {
        const vFrom = this.villagers.get(p.from_resident_id);
        const vTo = this.villagers.get(p.to_resident_id);
        if (vFrom && vTo) {
          this.fx.fly(getIconCanvas((p.coins || 0) > 0 ? 'coin' : 'parcel'), vFrom.x, vFrom.y - 14, vTo.x, vTo.y - 14, {
            arc: 28,
            dur: 1.05,
            done: () => vTo.showEmote('heart', 2200),
          });
        }
        if (vTo) this.fx.floatText(vTo.x, vTo.y - 28, clipText(summarizeTransfer(p), 16), { color: '#e6d4ff', icon: 'parcel' });
        break;
      }
      case 'build': {
        const ax = actors[0]?.x ?? blk.cx;
        const ay = actors[0]?.y ?? blk.cy;
        this.fx.dust(ax, ay, 56, 24);
        this.fx.floatText(ax, ay - 30, `${p.building_name || labelOf(p.building_type) || '新建筑'} 落成`, { color: '#bfeaff', icon: 'hammer', life: 3.8, big: true });
        break;
      }
      case 'road_repair': {
        const pair = extractEventRoad(ev);
        const gate = pair && this.world.gates.find((g) => (g.a === pair[0] && g.b === pair[1]) || (g.a === pair[1] && g.b === pair[0]));
        const gx = gate ? gate.px : blk.cx;
        const gy = gate ? gate.py + 14 : blk.cy;
        this.fx.dust(gx, gy, 80, 30);
        this.fx.floatText(gx, gy - 22, '修路降费完成', { color: '#c6f5a8', icon: 'road', life: 4.0, big: true });
        break;
      }
      case 'merchant_public':
      case 'merchant_completed': {
        const mx = merch ? merch.x : blk.cx;
        const my = merch ? merch.y : blk.cy;
        this.fx.sparkle(mx, my - 12, 18);
        this.fx.floatText(mx, my - 30, clipText(p.merchant_name || p.item_name || '行商动态', 20), { color: '#ffe07a', icon: 'coin', life: 3.8, big: true });
        break;
      }
      default:
        if (String(ev.event_type).startsWith('farm_')) {
          const ax = actors[0]?.x ?? blk.cx;
          const ay = actors[0]?.y ?? blk.cy;
          this.fx.sparkle(ax, ay - 12, 14);
          this.fx.floatText(ax, ay - 28, clipText(p.crop_name || '农事动态', 16), { color: '#c6f5a8', icon: 'sprout', life: 3.2 });
        }
        break;
    }
  }

  /* ------------------------------------------------------------ Simulation Update & Rendering */
  computeDarkness() {
    if (this.lightMode === 'day') return 0;
    if (this.lightMode === 'night') return 1;
    const now = new Date();
    const hr = now.getHours() + now.getMinutes() / 60;
    if (hr >= 6.5 && hr <= 17.5) return 0;
    if (hr > 17.5 && hr < 20) return (hr - 17.5) / 2.5;
    if (hr >= 5 && hr < 6.5) return 1 - (hr - 5) / 1.5;
    return 1;
  }

  whaleWorldPoint(progress) {
    const pad = 44;
    const w = this.worldW - pad * 2;
    const h = this.worldH - pad * 2;
    const perim = 2 * (w + h);
    let dist = (((progress % 1) + 1) % 1) * perim;
    if (dist < w) return [pad + dist, pad, 1];
    dist -= w;
    if (dist < h) return [pad + w, pad + dist, 0];
    dist -= h;
    if (dist < w) return [pad + w - dist, pad + h, -1];
    dist -= w;
    return [pad, pad + h - dist, 0];
  }

  runFrame(now) {
    const mode = this.perf.mode;
    const rawElapsed = (now - this.lastFrameClock) / 1000;
    let dt = mode === 'calm' ? Math.min(0.5, rawElapsed) : mode === 'still' ? 0 : Math.min(0.1, rawElapsed);
    if (rawElapsed > 3) dt = 0;

    this.lastFrameClock = now;
    this.dirty = false;
    this.lastDrawWall = performance.now();

    if (!this.world) {
      this.ctx.setTransform(1, 0, 0, 1, 0, 0);
      this.ctx.fillStyle = OCEAN_FILL;
      this.ctx.fillRect(0, 0, this.canvas.width, this.canvas.height);
      return;
    }

    const t0 = performance.now();
    this.stepSimulation(dt, now);
    this.renderScene(now);
    this.perf.frames += 1;
    this.perf.frameMs = Math.round((performance.now() - t0) * 100) / 100;
  }

  stepSimulation(dt, now) {
    if (this.followActorId) {
      const target = this.villagers.get(this.followActorId);
      if (target) {
        this.tgt.x = target.x;
        this.tgt.y = target.y - 8;
      } else {
        this.followActorId = null;
      }
    }

    // Damped camera interpolation with convergence snap (< 0.25px and < 0.002 zoom)
    const damp = 1 - Math.exp(-dt * 9.5);
    this.cam.x += (this.tgt.x - this.cam.x) * damp;
    this.cam.y += (this.tgt.y - this.cam.y) * damp;
    this.cam.zoom += (this.tgt.zoom - this.cam.zoom) * damp;
    if (Math.abs(this.cam.x - this.tgt.x) < 0.25) this.cam.x = this.tgt.x;
    if (Math.abs(this.cam.y - this.tgt.y) < 0.25) this.cam.y = this.tgt.y;
    if (Math.abs(this.cam.zoom - this.tgt.zoom) < 0.002) this.cam.zoom = this.tgt.zoom;

    this.ambientParticlesOn = this.perf.mode === 'interactive';

    for (const v of this.villagers.values()) v.step(dt, now);
    for (const [id, v] of this.villagers) {
      if (v.fadingOut && v.alpha <= 0.01) {
        v.releaseWorkSpot();
        this.villagers.delete(id);
      }
    }

    this.fx.step(dt, now);

    for (const b of this.bubbles) b.life = (b.until - now) / 1000;
    this.bubbles = this.bubbles.filter((b) => b.life > 0 && this.villagers.has(b.villager.id));

    this.smokeCd -= dt;
    if (this.smokeCd <= 0 && this.ambientParticlesOn) {
      this.smokeCd = 0.5;
      const [wl, wt] = this.screenToWorld(0, 0);
      const [wr, wb] = this.screenToWorld(this.cssW, this.cssH);
      for (const s of this.smokers) {
        if (s.x > wl - 30 && s.x < wr + 30 && s.y > wt && s.y < wb + 60) {
          this.fx.smoke(s.x - s.spr.ax + s.spr.smoke.x, s.y - s.spr.ay + s.spr.smoke.y);
        }
      }
    }

    this.cropSparkCd -= dt;
    if (this.cropSparkCd <= 0 && this.ambientParticlesOn) {
      this.cropSparkCd = 0.95;
      for (const p of this.plots.values()) {
        if (p.x != null && this.plotGrowthStage(p) === 2 && Math.random() < 0.45) {
          this.fx.sparkle(p.x + Math.random() * 12 - 6, p.y - 10, 3, ['#ffffff', '#ffe98e']);
        }
      }
    }

    // Whale perimeter swim
    const w = this.whale;
    w.s += dt * 0.004;
    w.timer -= dt;
    const [wx, wy, dirX] = this.whaleWorldPoint(w.s);
    if (dirX) w.flip = dirX > 0;
    if (w.phase === 'surface') {
      w.spoutCd -= dt;
      if (w.spoutCd <= 0) {
        w.spoutCd = 0.14;
        if (w.timer > 2.2 && this.ambientParticlesOn) this.fx.spout(wx + (w.flip ? 8 : -8), wy - 12);
      }
    }
    if (w.timer <= 0) {
      if (w.phase === 'under') { w.phase = 'surface'; w.timer = 4.2; }
      else if (w.phase === 'surface') { w.phase = 'tail'; w.timer = 1.3; }
      else { w.phase = 'under'; w.timer = 7 + Math.random() * 9; }
    }

    const centerBid = locateBlockAtWorldPx(this.world, this.cam.x, this.cam.y);
    const shownBid = this.cam.zoom >= 1.45 ? centerBid : null;
    if (shownBid !== this.centerBlockId) {
      this.centerBlockId = shownBid;
      this.callbacks.onCenterBlockChanged?.(shownBid);
    }
  }

  renderScene(now) {
    const { ctx, dpr, world } = this;
    const zoom = this.cam.zoom;
    const [cx, cy] = this.focalCenter();
    const viewLeft = this.cam.x - cx / zoom;
    const viewTop = this.cam.y - cy / zoom;

    const visRight = Math.min(this.cssW, Math.max(200, this.cssW - (this.insets.right || 0) + 24));
    const visBottom = Math.min(this.cssH, Math.max(200, this.cssH - (this.insets.bottom || 0) + 24));

    // Clamp offscreen buffer strictly to <= (worldW + 64) x (worldH + 64)
    const maxBufW = this.worldW + 64;
    const maxBufH = this.worldH + 64;
    const wx0 = Math.max(-32, Math.floor(viewLeft));
    const wy0 = Math.max(-32, Math.floor(viewTop));
    const wx1 = Math.min(this.worldW + 32, Math.ceil(viewLeft + visRight / zoom) + 2);
    const wy1 = Math.min(this.worldH + 32, Math.ceil(viewTop + visBottom / zoom) + 2);

    const bw = Math.max(1, Math.min(maxBufW, wx1 - wx0));
    const bh = Math.max(1, Math.min(maxBufH, wy1 - wy0));
    const ox = wx0;
    const oy = wy0;

    if (
      this.buf.width < bw
      || this.buf.height < bh
      || this.buf.width > maxBufW
      || this.buf.height > maxBufH
      || this.buf.width > bw * 1.7 + 128
      || this.buf.height > bh * 1.7 + 128
    ) {
      this.buf.width = Math.min(maxBufW, Math.max(bw, Math.ceil(bw / 64) * 64 + 64));
      this.buf.height = Math.min(maxBufH, Math.max(bh, Math.ceil(bh / 64) * 64 + 64));
      this.bg = this.buf.getContext('2d', { alpha: false });
    }

    const g = this.bg;
    g.imageSmoothingEnabled = false;
    g.globalAlpha = 1;
    g.globalCompositeOperation = 'source-over';
    g.fillStyle = OCEAN_FILL;
    g.fillRect(0, 0, bw, bh);

    if (wx1 > wx0 && wy1 > wy0) {
      g.drawImage(this.terrainFrames[Math.floor(now / 720) % 2], -ox, -oy);

      // Whale in open sea
      {
        const [whX, whY] = this.whaleWorldPoint(this.whale.s);
        const sx = Math.round(whX - ox);
        const sy = Math.round(whY - oy);
        if (this.whale.phase === 'under') {
          g.globalAlpha = 0.22;
          g.fillStyle = '#102c54';
          g.fillRect(sx - 18, sy - 4, 36, 8);
          g.globalAlpha = 1;
        } else {
          const wSpr = getWhaleSprite(this.whale.phase === 'tail' ? 'tail' : 'back');
          const bob = Math.round(Math.sin(now / 420));
          if (this.whale.flip) {
            g.save();
            g.translate(sx + wSpr.ax, sy - wSpr.ay + bob);
            g.scale(-1, 1);
            drawAtlasSlice(g, wSpr, 0, 0);
            g.restore();
          } else {
            drawAtlasSlice(g, wSpr, sx - wSpr.ax, sy - wSpr.ay + bob);
          }
        }
      }

      // Y-sorted world entities (batched from single packed Sprite Atlas)
      const cullL = ox - 48;
      const cullR = ox + bw + 48;
      const cullT = oy - 8;
      const cullB = oy + bh + 90;
      const drawables = [];

      for (const p of world.props) {
        if (p.y < cullT) continue;
        if (p.y > cullB) break;
        if (p.x < cullL || p.x > cullR) continue;
        drawables.push(p);
      }
      for (const pl of this.plots.values()) {
        if (pl.x != null && pl.x > cullL && pl.x < cullR && pl.y > cullT && pl.y < cullB) drawables.push(pl);
      }
      for (const mc of this.merchants.values()) {
        if (mc.x > cullL && mc.x < cullR && mc.y > cullT && mc.y < cullB) drawables.push(mc);
      }
      for (const vl of this.villagers.values()) {
        if (vl.x > cullL && vl.x < cullR && vl.y > cullT && vl.y < cullB) drawables.push(vl);
      }
      drawables.sort((a, b) => a.y - b.y);

      const bedSpr = getGardenBedSprite();
      for (const item of drawables) {
        if (item instanceof MapVillager) {
          item.draw(g, ox, oy, now);
          continue;
        }
        if (item.isMerchant) {
          const s = item.spr;
          const dx = Math.round(item.x - s.ax - ox);
          const dy = Math.round(item.y - s.ay - oy);
          drawAtlasSlice(g, s, dx, dy);
          const coin = getIconCanvas('coin');
          const floatY = Math.round(Math.sin(now / 320) * 1.5);
          g.drawImage(coin, Math.round(item.x - ox - coin.width / 2), dy - coin.height - 2 + floatY);
          continue;
        }
        if (item.gx !== undefined) {
          const cropSpr = getCropSprite(item.code, this.plotGrowthStage(item));
          const px = Math.round(item.x - ox);
          const py = Math.round(item.y - oy);
          drawAtlasSlice(g, bedSpr, px - bedSpr.ax, py - bedSpr.ay);
          drawAtlasSlice(g, cropSpr, px - cropSpr.ax, py - cropSpr.ay - 1);
          continue;
        }

        let s = item.spr;
        let bobY = 0;
        if (item.anim === 'fountain') s = getWorldSprite('fountain', Math.floor(now / 380) % 2);
        else if (item.anim === 'fire') s = getWorldSprite('campfire', Math.floor(now / 170) % 2);
        else if (item.anim === 'bob') bobY = Math.round(Math.sin(now / 760 + item.x * 0.05));
        const dx = Math.round(item.x - s.ax - ox);
        const dy = Math.round(item.y - s.ay - oy) + bobY;
        drawAtlasSlice(g, s, dx, dy);
        if (s.blink && Math.floor(now / 650) % 2 === 0) {
          g.fillStyle = '#ffb0a8';
          g.fillRect(dx + s.blink.x - 2, dy + s.blink.y - 2, 4, 4);
        }
      }

      this.fx.renderWorld(g, ox, oy);

      // Night Lighting: 0 multiply, 0 createRadialGradient, strictly 2 composite switches!
      const dark = this.computeDarkness();
      if (dark > 0.01) {
        this.renderNightLighting(g, ox, oy, bw, bh, cullL, cullR, cullT, cullB, now, dark);
      }

      // Anti-cheat War Fog: 0 save/clip/restore, pre-composited single fillRect!
      this.renderWarFog(g, ox, oy, bw, bh, now, dark);

      // Blit offscreen viewport buffer onto opaque main canvas
      ctx.setTransform(1, 0, 0, 1, 0, 0);
      ctx.fillStyle = OCEAN_FILL;
      ctx.fillRect(0, 0, this.canvas.width, this.canvas.height);
      const scale = zoom * dpr;
      ctx.imageSmoothingEnabled = scale < 0.999;
      ctx.imageSmoothingQuality = 'low';
      ctx.drawImage(
        this.buf,
        0,
        0,
        bw,
        bh,
        Math.round((ox - viewLeft) * scale),
        Math.round((oy - viewTop) * scale),
        Math.round(bw * scale),
        Math.round(bh * scale),
      );

      // Crisp Hi-DPI Vector & Typography HUD Overlay
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      this.renderScreenOverlay(ctx, now);
    }
  }

  renderNightLighting(g, ox, oy, bw, bh, cullL, cullR, cullT, cullB, now, dark) {
    // 1. Single source-over twilight/moonlight veil (no multiply readback!)
    const mix = clampVal((dark - 0.25) / 0.75, 0, 1);
    const vr = Math.round(36 + (11 - 36) * mix);
    const vg = Math.round(25 + (19 - 25) * mix);
    const vb = Math.round(54 + (44 - 54) * mix);
    g.fillStyle = `rgba(${vr},${vg},${vb},${(dark * 0.48).toFixed(3)})`;
    g.fillRect(0, 0, bw, bh);

    // Collect visible light emitters once
    const visGlowers = [];
    for (const o of this.glowers) {
      if (o.x < cullL - 64 || o.x > cullR + 64 || o.y < cullT - 48 || o.y > cullB + 64) continue;
      visGlowers.push(o);
    }

    // 2. Pass 1 (source-over): crisp lit window panes
    g.globalAlpha = dark;
    for (const o of visGlowers) {
      const s = o.spr;
      if (!s.lights) continue;
      const bx = Math.round(o.x - s.ax - ox);
      const by = Math.round(o.y - s.ay - oy);
      for (const win of s.lights) {
        g.fillStyle = win.c;
        g.fillRect(bx + win.x, by + win.y, win.w, win.h);
      }
    }

    // 3. Switch #1 -> lighter: batch draw pre-baked radial glow textures
    g.globalCompositeOperation = 'lighter';
    const { warm, gold, beacon, hearth } = this.glowSprites;
    const blitGlow = (patch, cx, cy, rad) => {
      g.drawImage(patch.atlas, patch.sx, patch.sy, patch.size, patch.size, Math.round(cx - rad), Math.round(cy - rad), rad * 2, rad * 2);
    };

    g.globalAlpha = 0.34 * dark;
    for (const o of visGlowers) {
      const s = o.spr;
      if (!s.lights) continue;
      const bx = Math.round(o.x - s.ax - ox);
      const by = Math.round(o.y - s.ay - oy);
      for (const win of s.lights) {
        blitGlow(warm, bx + win.x + win.w / 2, by + win.y + win.h / 2, 13);
      }
    }

    g.globalAlpha = 0.52 * dark;
    for (const o of visGlowers) {
      const s = o.spr;
      if (!s.glow) continue;
      const bx = Math.round(o.x - s.ax - ox);
      const by = Math.round(o.y - s.ay - oy);
      const patch = s.glow.kind === 'hearth' ? hearth : gold;
      blitGlow(patch, bx + s.glow.x, by + s.glow.y, s.glow.r);
    }

    for (const o of visGlowers) {
      const s = o.spr;
      if (!s.beacon) continue;
      const lx = Math.round(o.x - s.ax - ox) + s.beacon.x;
      const ly = Math.round(o.y - s.ay - oy) + s.beacon.y;
      g.globalAlpha = 0.62 * dark;
      blitGlow(beacon, lx, ly, 62);
      const ang = now / 1450;
      g.globalAlpha = 0.16 * dark;
      g.fillStyle = '#fff4be';
      for (const a0 of [ang, ang + Math.PI]) {
        g.beginPath();
        g.moveTo(lx, ly);
        g.lineTo(lx + Math.cos(a0 - 0.15) * 185, ly + Math.sin(a0 - 0.15) * 68);
        g.lineTo(lx + Math.cos(a0 + 0.15) * 185, ly + Math.sin(a0 + 0.15) * 68);
        g.closePath();
        g.fill();
      }
    }

    const me = this.myResidentId && this.villagers.get(this.myResidentId);
    if (me) {
      g.globalAlpha = 0.58 * dark;
      blitGlow(warm, me.x - ox + 5, me.y - oy - 8, 28);
    }

    // 4. Switch #2 -> restore source-over
    g.globalCompositeOperation = 'source-over';
    g.globalAlpha = 1;
  }

  renderWarFog(g, ox, oy, bw, bh, now, dark) {
    if (!store.redacted || !this.fogEnabled || !this.world) return;
    const clearBid = store.localBlock?.block_id || (!store.me?.starved_offline ? store.me?.current_block : null);
    const clearBlk = clearBid ? this.world.blocks[clearBid] : null;
    const hasClear = Boolean(clearBlk);

    const rw = BLK_W * CELL_PX;
    const rh = BLK_H * CELL_PX;
    const t = clampVal(dark, 0, 1);

    // Analytically pre-composite dimCol + hazeCol via Porter-Duff source-over into 1 single fillStyle!
    const a1 = (hasClear ? 0.28 : 0.20) + t * (hasClear ? 0.14 : 0.10);
    const a2 = (hasClear ? 0.16 : 0.12) - t * 0.05;
    const r1 = 24 - 14 * t;
    const g1 = 42 - 22 * t;
    const b1 = 68 - 28 * t;
    const r2 = 202 - 86 * t;
    const g2 = 224 - 72 * t;
    const b2 = 248 - 44 * t;
    const outA = a1 + a2 * (1 - a1);
    const outR = Math.round((r2 * a2 + r1 * a1 * (1 - a2)) / outA);
    const outG = Math.round((g2 * a2 + g1 * a1 * (1 - a2)) / outA);
    const outB = Math.round((b2 * a2 + b1 * a1 * (1 - a2)) / outA);
    const fogFill = `rgba(${outR},${outG},${outB},${outA.toFixed(3)})`;

    const mistImgs = t > 0.45 ? this.mistSprites.night : this.mistSprites.day;
    const baseMistAlpha = t > 0.45 ? 0.34 : 0.44;
    const sec = now / 1000;

    for (const blk of Object.values(this.world.blocks)) {
      if (blk.id === clearBid) continue;
      // Team live sentinel blocks also clear fog partially
      if (store.teamBlocks?.[blk.id]?.live) continue;

      const rx = blk.tx0 * CELL_PX - ox;
      const ry = blk.ty0 * CELL_PX - oy;
      if (rx + rw < 0 || ry + rh < 0 || rx > bw || ry > bh) continue;

      const touchL = clearBlk && clearBlk.y === blk.y && clearBlk.x === blk.x - 1;
      const touchR = clearBlk && clearBlk.y === blk.y && clearBlk.x === blk.x + 1;
      const touchT = clearBlk && clearBlk.x === blk.x && clearBlk.y === blk.y - 1;
      const touchB = clearBlk && clearBlk.x === blk.x && clearBlk.y === blk.y + 1;
      const padL = touchL ? 8 : 0;
      const padR = touchR ? 8 : 0;
      const padT = touchT ? 8 : 0;
      const padB = touchB ? 8 : 0;

      g.fillStyle = fogFill;
      g.fillRect(rx + padL, ry + padT, rw - padL - padR, rh - padT - padB);

      if (padL || padR || padT || padB) {
        const feather = (fx, fy, fw, fh, alphaMul) => {
          g.globalAlpha = alphaMul;
          g.fillRect(fx, fy, fw, fh);
        };
        if (padL) { feather(rx + 4, ry, 4, rh, 0.65); feather(rx, ry, 4, rh, 0.3); }
        if (padR) { feather(rx + rw - 8, ry, 4, rh, 0.65); feather(rx + rw - 4, ry, 4, rh, 0.3); }
        if (padT) { feather(rx, ry + 4, rw, 4, 0.65); feather(rx, ry, rw, 4, 0.3); }
        if (padB) { feather(rx, ry + rh - 8, rw, 4, 0.65); feather(rx, ry + rh - 4, rw, 4, 0.3); }
        g.globalAlpha = 1;
      }

      // Source-rect clipped mist clouds (ZERO save/clip/restore!)
      for (const cld of blk.fogClouds) {
        const spr = mistImgs[cld.mistIdx];
        const sw = spr.width;
        const sh = spr.height;
        const localX = Math.round(((cld.offset + sec * cld.speed) % cld.span) - 68);
        const localY = cld.baseY + Math.round(Math.sin(sec * 0.58 + cld.phase) * 2);

        const xStart = Math.max(0, localX);
        const xEnd = Math.min(rw, localX + sw);
        const yStart = Math.max(0, localY);
        const yEnd = Math.min(rh, localY + sh);
        const clipW = xEnd - xStart;
        const clipH = yEnd - yStart;
        if (clipW <= 0 || clipH <= 0) continue;

        g.globalAlpha = baseMistAlpha * cld.alphaScale;
        g.drawImage(spr, xStart - localX, yStart - localY, clipW, clipH, rx + xStart, ry + yStart, clipW, clipH);
      }
      g.globalAlpha = 1;
    }

    if (clearBlk) {
      const rx = clearBlk.tx0 * CELL_PX - ox;
      const ry = clearBlk.ty0 * CELL_PX - oy;
      if (rx + rw >= 0 && ry + rh >= 0 && rx <= bw && ry <= bh) {
        g.strokeStyle = t > 0.45 ? 'rgba(236,201,120,0.55)' : 'rgba(255,244,196,0.68)';
        g.lineWidth = 2;
        g.setLineDash([6, 4]);
        g.strokeRect(rx + 1, ry + 1, rw - 2, rh - 2);
        g.setLineDash([]);
      }
    }
  }

  /* ------------------------------------------------------------ Screen-Space Crisp Vector Overlay */
  measureBadge(ctx, label, { size = 12, icon = null, sub = null, dot = null } = {}) {
    ctx.font = `600 ${size}px ${OVERLAY_FONT}`;
    const mainW = ctx.measureText(label).width;
    let subW = 0;
    if (sub) {
      ctx.font = `450 ${size - 1}px ${OVERLAY_FONT}`;
      subW = ctx.measureText(sub).width + 7;
    }
    const iconW = icon ? size + 4 : 0;
    const dotW = dot ? 11 : 0;
    const w = Math.ceil(mainW + subW + iconW + dotW + 16);
    const h = size + 10;
    return { l: 0, t: 0, w, h, mainW };
  }

  drawBadge(ctx, cx, cy, label, opts = {}) {
    const {
      bg = TAG_BG,
      fg = TAG_TEXT,
      border = null,
      size = 12,
      alpha = 1,
      icon = null,
      sub = null,
      subCol = TAG_SUB,
      dot = null,
    } = opts;
    const box = this.measureBadge(ctx, label, { size, icon, sub, dot });
    const l = Math.round(cx - box.w / 2);
    const t = Math.round(cy - box.h / 2);
    box.l = l;
    box.t = t;

    ctx.globalAlpha = alpha;
    ctx.fillStyle = bg;
    ctx.beginPath();
    ctx.roundRect(l, t, box.w, box.h, Math.min(7, box.h / 2));
    ctx.fill();
    if (border) {
      ctx.strokeStyle = border;
      ctx.lineWidth = 1.2;
      ctx.stroke();
    }

    let cursor = l + 8;
    if (dot) {
      ctx.fillStyle = dot;
      ctx.beginPath();
      ctx.arc(cursor + 3.5, t + box.h / 2, 3.5, 0, Math.PI * 2);
      ctx.fill();
      cursor += 11;
    }
    if (icon) {
      ctx.imageSmoothingEnabled = false;
      ctx.drawImage(icon, cursor - 1, t + (box.h - size) / 2, size, size);
      cursor += size + 4;
    }
    ctx.textBaseline = 'middle';
    ctx.textAlign = 'left';
    ctx.font = `600 ${size}px ${OVERLAY_FONT}`;
    ctx.fillStyle = fg;
    ctx.fillText(label, cursor, t + box.h / 2 + 0.5);

    if (sub) {
      ctx.font = `450 ${size - 1}px ${OVERLAY_FONT}`;
      ctx.fillStyle = subCol;
      ctx.fillText(sub, cursor + box.mainW + 7, t + box.h / 2 + 0.5);
    }
    ctx.globalAlpha = 1;
    return box;
  }

  formatBlockAssetLine(blockId, rawBlock) {
    const tb = store.teamBlocks?.[blockId];
    const ours = { ...(tb?.ours || {}) };
    const others = tb?.live ? { ...(tb.others || {}) } : {};
    if (!tb?.live && rawBlock?.buildings) {
      for (const [k, total] of Object.entries(rawBlock.buildings)) {
        const ourTotal = (ours[k] || 0) + (tb?.authorized?.[k] || 0);
        if (total - ourTotal > 0) others[k] = total - ourTotal;
      }
    }
    const fmtBucket = (obj) => Object.entries(obj || {})
      .filter(([, n]) => n > 0)
      .map(([k, n]) => `${BUILDING_SHORT[k] || labelOf(k)}${n}`)
      .join(' ');

    const sOurs = fmtBucket(ours);
    const sAuth = fmtBucket(tb?.authorized);
    const sOth = fmtBucket(others);
    if (!sOurs && !sAuth && !sOth) return null;
    const chunks = [];
    if (sOurs) chunks.push(`我方 ${sOurs}`);
    if (sAuth) chunks.push(`授权 ${sAuth}`);
    if (sOth) chunks.push(`他方 ${sOth}`);
    return { text: chunks.join('　'), hasOurs: Boolean(sOurs) };
  }

  renderScreenOverlay(ctx, now) {
    const zoom = this.cam.zoom;
    const world = this.world;
    const rawMap = new Map();
    for (const b of store.overview?.blocks || []) rawMap.set(b.block_id, b);

    // 1. Selected block tactical corner brackets
    if (this.selectedBlock && world.blocks[this.selectedBlock]) {
      const blk = world.blocks[this.selectedBlock];
      const [l, t] = this.worldToScreen(blk.tx0 * CELL_PX, blk.ty0 * CELL_PX);
      const w = BLK_W * CELL_PX * zoom;
      const h = BLK_H * CELL_PX * zoom;
      const pad = 2 + Math.sin(now / 320) * 1.8;
      const arm = Math.max(10, 22 * Math.min(1.5, zoom));

      for (const [col, lw] of [['rgba(8,14,22,0.72)', 4.2], [GOLD_ACCENT, 2]]) {
        ctx.strokeStyle = col;
        ctx.lineWidth = lw;
        const L = l - pad;
        const T = t - pad;
        const R = l + w + pad;
        const B = t + h + pad;
        ctx.beginPath();
        ctx.moveTo(L, T + arm); ctx.lineTo(L, T); ctx.lineTo(L + arm, T);
        ctx.moveTo(R - arm, T); ctx.lineTo(R, T); ctx.lineTo(R, T + arm);
        ctx.moveTo(R, B - arm); ctx.lineTo(R, B); ctx.lineTo(R - arm, B);
        ctx.moveTo(L + arm, B); ctx.lineTo(L, B); ctx.lineTo(L, B - arm);
        ctx.stroke();
      }
    }

    // 2. Road toll chips & named road signboards
    if (zoom >= 0.48) {
      const sz = clampVal(Math.round(9 + zoom * 1.5), 10, 13);
      for (const gate of world.gates) {
        const [sx, sy] = this.worldToScreen(gate.px, gate.py);
        if (sx < -30 || sy < -30 || sx > this.cssW + 30 || sy > this.cssH + 30) continue;
        const r = gate.road;
        const liveR = this.resolveLiveRoad(gate.a, gate.b);
        const exactToll = liveR?.toll ?? r.toll;
        const roadName = liveR?.road_name || r.road_name || null;
        const tier = exactToll != null ? clampCongestionTier(exactToll) : resolveRoadCongestion(r);
        const coreTxt = exactToll != null ? String(exactToll) : (tier < 0 ? '…' : TOLL_SHORT[tier]);
        const label = roadName ? `★${coreTxt}` : coreTxt;
        const bg = tier < 0 ? '#6e7680' : TOLL_BADGE_BG[tier];
        this.drawBadge(ctx, sx, sy, label, { bg, fg: '#eef3f9', size: sz, border: roadName ? GOLD_ACCENT : null });
        if (roadName && zoom >= 1.15) {
          this.drawBadge(ctx, sx, sy + sz + 9, clipText(roadName, 10), { size: Math.max(9, sz - 2), fg: GOLD_ACCENT });
        }
      }
    }

    // 3. Overview block nameplates & asset badges
    const plateFade = clampVal((1.7 - zoom) / 0.35, 0, 1);
    const blkScreenW = BLK_W * CELL_PX * zoom;
    if (plateFade > 0.02 && blkScreenW >= 82) {
      const spacious = blkScreenW >= 148;
      const sz = spacious ? clampVal(Math.round(10 + zoom * 3), 11, 14) : 10;
      for (const blk of Object.values(world.blocks)) {
        const [sx, sy] = this.worldToScreen(blk.cx, blk.ty0 * CELL_PX + 46);
        if (sx < -80 || sy < -30 || sx > this.cssW + 80 || sy > this.cssH + 30) continue;
        const raw = rawMap.get(blk.id);
        let sub = null;
        if (spacious && raw) {
          if (raw.residents_count > 0) sub = `${raw.residents_count}人`;
          else if (raw.activity_tier && raw.activity_tier !== 'QUIET' && raw.activity_tier !== 'WARMING_UP') {
            sub = raw.activity_label || raw.residents_bucket;
          }
        }
        const tb = store.teamBlocks?.[blk.id];
        if (tb?.live && spacious) sub = `实况 ${tb.residents_here?.length ?? 0}人`;
        const specIcon = blk.specialty ? getIconCanvas({ ORE: 'ore', WOOD: 'wood', SALT: 'salt', FRUIT: 'fruit' }[blk.specialty]) : null;
        const hubKind = blk.kind === 'plaza' || blk.kind === 'market' || blk.kind === 'port';
        this.drawBadge(ctx, sx, sy, blk.name, {
          size: sz,
          alpha: plateFade * 0.94,
          icon: spacious ? specIcon : null,
          sub,
          fg: hubKind ? GOLD_ACCENT : '#d4dde8',
        });

        const assetInfo = spacious ? this.formatBlockAssetLine(blk.id, raw) : null;
        if (assetInfo) {
          this.drawBadge(ctx, sx, sy - sz - 12, assetInfo.text, {
            size: Math.max(9, sz - 2),
            alpha: plateFade * 0.9,
            fg: assetInfo.hasOurs ? GOLD_ACCENT : TAG_SUB,
            dot: assetInfo.hasOurs ? GOLD_ACCENT : null,
          });
        }
      }
    }

    // 4. Floating event text
    for (const ft of this.fx.floaters) {
      const [sx, sy] = this.worldToScreen(ft.x, ft.y);
      const a = clampVal(ft.life / 0.5, 0, 1) * clampVal((ft.maxLife - ft.life) / 0.15, 0, 1);
      const sz = ft.big ? 13 : 12;
      ctx.globalAlpha = a * 0.94;
      ctx.font = `650 ${sz}px ${OVERLAY_FONT}`;
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';
      ctx.lineWidth = 3;
      ctx.strokeStyle = 'rgba(10,16,24,0.86)';
      ctx.strokeText(ft.text, sx, sy);
      ctx.fillStyle = ft.color;
      ctx.fillText(ft.text, sx, sy);
      ctx.globalAlpha = 1;
    }

    // 5. Villager nametags with collision avoidance
    const showEveryone = zoom >= 2.35;
    const speakingIds = new Set(this.bubbles.map((b) => b.villager.id));
    const occupiedBoxes = [];
    const overlaps = (box) => occupiedBoxes.some((q) => (
      box.l < q.l + q.w + 3 && q.l < box.l + box.w + 3 && box.t < q.t + q.h + 2 && q.t < box.t + box.h + 2
    ));

    const priorityRank = (v) => (
      v.isMe || v.id === this.selectedActor || v.id === this.hoveredActor
        ? 0
        : v.team?.current_op
          ? 1
          : v.team && !v.dozing
            ? 2
            : v.team
              ? 3
              : 4
    );

    const labeled = [...this.villagers.values()]
      .filter((v) => !v.ambient && v.alpha >= 0.4 && (
        showEveryone
        || v.isMe
        || v.team
        || v.id === this.selectedActor
        || v.id === this.hoveredActor
        || speakingIds.has(v.id)
      ))
      .sort((a, b) => priorityRank(a) - priorityRank(b));

    for (const v of labeled) {
      const [sx, sy] = this.worldToScreen(v.x, v.y);
      if (sx < -60 || sy < -40 || sx > this.cssW + 60 || sy > this.cssH + 60) continue;
      const pinned = v.isMe || v.id === this.selectedActor;
      const baseY = sy + 9 + zoom * 1.5;

      if (v.team && !pinned) {
        const intentSub = this.forceTeamTags && v.team.intent && !v.dozing ? clipText(v.team.intent.text, 13) : null;
        const nameTxt = clipText(v.nickname, 8);
        const badgeOpts = {
          size: 11,
          dot: v.team.color || GOLD_ACCENT,
          alpha: v.dozing ? 0.62 : 0.95,
          sub: intentSub,
          fg: v.team.current_op ? GOLD_ACCENT : v.dozing ? TAG_SUB : TAG_TEXT,
        };
        let chosenY = null;
        for (const dy of [0, 20, -20, 40]) {
          const probe = this.measureBadge(ctx, nameTxt, badgeOpts);
          probe.l = Math.round(sx - probe.w / 2);
          probe.t = Math.round(baseY + dy - probe.h / 2);
          if (!overlaps(probe)) {
            chosenY = baseY + dy;
            occupiedBoxes.push(probe);
            break;
          }
        }
        if (chosenY === null && v.id !== this.hoveredActor) continue;
        this.drawBadge(ctx, sx, chosenY ?? baseY, nameTxt, badgeOpts);
        continue;
      }

      const nameTxt = clipText(v.nickname, 12);
      const badgeOpts = {
        size: pinned ? 12 : 11,
        fg: v.isMe ? GOLD_ACCENT : TAG_TEXT,
        border: pinned ? GOLD_ACCENT : null,
      };
      const probe = this.measureBadge(ctx, nameTxt, badgeOpts);
      probe.l = Math.round(sx - probe.w / 2);
      probe.t = Math.round(baseY - probe.h / 2);
      if (!pinned && overlaps(probe)) continue;
      occupiedBoxes.push(probe);
      this.drawBadge(ctx, sx, baseY, nameTxt, badgeOpts);
    }

    // 6. Speech bubbles
    for (const b of this.bubbles) {
      const v = b.villager;
      const [sx, sy] = this.worldToScreen(v.x, v.y);
      if (sx < -140 || sy < -20 || sx > this.cssW + 140 || sy > this.cssH + 140) continue;
      const alpha = clampVal(b.life / 0.4, 0, 1) * clampVal((b.maxLife - b.life) / 0.2, 0, 1);
      ctx.font = `600 12px ${OVERLAY_FONT}`;
      const w = Math.ceil(Math.max(...b.lines.map((ln) => ctx.measureText(ln).width))) + 18;
      const h = b.lines.length * 16 + 12;
      const minX = this.insets.left + 6;
      const maxX = Math.max(minX, this.cssW - this.insets.right - w - 6);
      const l = clampVal(Math.round(sx - w / 2), minX, maxX);
      const t = Math.round(sy - 26 * zoom - h - 14);
      const tailX = clampVal(Math.round(sx), l + 12, l + w - 12);

      ctx.globalAlpha = alpha;
      ctx.fillStyle = 'rgba(20, 29, 42, 0.94)';
      ctx.beginPath();
      ctx.roundRect(l, t, w, h, 8);
      ctx.fill();
      ctx.beginPath();
      ctx.moveTo(tailX - 6, t + h);
      ctx.lineTo(tailX + 6, t + h);
      ctx.lineTo(tailX, t + h + 7);
      ctx.closePath();
      ctx.fill();

      ctx.fillStyle = TAG_TEXT;
      ctx.textAlign = 'left';
      ctx.textBaseline = 'middle';
      b.lines.forEach((line, idx) => ctx.fillText(line, l + 9, t + 14 + idx * 16));
      ctx.globalAlpha = 1;
    }
  }
}
