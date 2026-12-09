//! Domain constants, food/cooking recovery estimators, building cost tables, and dynamic grid coordinates.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Default town block grid dimension (`7` for 7×7 map `0..=6`, center `3,3`).
pub const DEFAULT_GRID_DIM: u8 = 7;

/// Maximum hunger (satiety) cap in WhaleTown.
pub const MAX_HUNGER: u32 = 500;

/// Hunger cost per single-hop `/move` (without Voyager Bento buff).
pub const MOVE_HUNGER_COST: u32 = 5;

/// Minimum safe hunger threshold after moves (below 50 triggers 60s `MOVE_COOLDOWN_LOW_HUNGER`).
pub const MIN_SAFE_HUNGER_AFTER_MOVES: u32 = 60;

/// Quality tier for crops, goods, and cooked dishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum QualityTier {
    #[serde(rename = "NORMAL")]
    Normal,
    #[serde(rename = "FINE")]
    Fine,
    #[serde(rename = "RARE")]
    Rare,
}

impl QualityTier {
    pub const ALL: [QualityTier; 3] = [QualityTier::Normal, QualityTier::Fine, QualityTier::Rare];

    pub fn as_str(self) -> &'static str {
        match self {
            QualityTier::Normal => "NORMAL",
            QualityTier::Fine => "FINE",
            QualityTier::Rare => "RARE",
        }
    }

    /// Accepted spellings, `NORMAL/FINE/RARE`, derived from [`Self::ALL`].
    ///
    /// The error messages used to hard-code this list, so a new variant would
    /// be parsed (from `ALL`) yet never be named in the "expected ..." hint.
    pub fn expected_names() -> String {
        Self::ALL.iter().map(|t| t.as_str()).collect::<Vec<_>>().join("/")
    }

    /// Hunger and buff duration multiplier (`1.0`, `1.25`, `1.5`).
    pub fn multiplier(self) -> f64 {
        match self {
            QualityTier::Normal => 1.0,
            QualityTier::Fine => 1.25,
            QualityTier::Rare => 1.5,
        }
    }
}

impl fmt::Display for QualityTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for QualityTier {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        // Drive parsing from `ALL` + `as_str` so the accepted spellings can never
        // drift from the serialized ones.
        Self::ALL
            .into_iter()
            .find(|t| t.as_str().eq_ignore_ascii_case(trimmed))
            // Report the caller's original input (trimmed), so `" rare "`-style
            // typos surface as typed.
            .ok_or_else(|| {
                format!(
                    "invalid quality tier {trimmed:?}, expected {}",
                    Self::expected_names()
                )
            })
    }
}

/// Base resource types (`ORE`, `WOOD`, `SALT`, `FRUIT`).
/// Note: `RUBBER` is classified as `GOODS` in Trade Post (`SELL_GOODS` / `BUY_GOODS`).
pub const BASE_RESOURCES: [&str; 4] = ["ORE", "WOOD", "SALT", "FRUIT"];

/// Case- and whitespace-insensitive check for `ORE`/`WOOD`/`SALT`/`FRUIT` (no allocation).
pub fn is_base_resource(code: &str) -> bool {
    let code = code.trim();
    BASE_RESOURCES.iter().any(|r| r.eq_ignore_ascii_case(code))
}

// ============================================================================
// Food & Cooking Recovery Catalog (T1 / T2 / T3 + Expedition Limited Dishes)
// ============================================================================

/// Metadata and recovery profile for an edible food or cooked dish.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoodSpec {
    pub code: &'static str,
    pub name_zh: &'static str,
    /// `0` for raw fruit/vegetables, `1..=3` for cooked dish tier.
    pub dish_tier: u8,
    pub normal_hunger: u32,
    pub fine_hunger: u32,
    pub rare_hunger: u32,
    pub has_buff: bool,
    pub clears_picky_history: bool,
    pub is_expedition_limited: bool,
}

impl FoodSpec {
    /// Hunger restored by 1 portion at the given quality tier BEFORE picky-eater decay.
    pub const fn base_restore(&self, quality: QualityTier) -> u32 {
        match quality {
            QualityTier::Normal => self.normal_hunger,
            QualityTier::Fine => self.fine_hunger,
            QualityTier::Rare => self.rare_hunger,
        }
    }
}

/// Complete WhaleTown v1.5 edible catalog:
/// - Base `FRUIT` + 4 raw edible crops (`APPLE`, `STRAWBERRY`, `TOMATO`, `CARROT`)
/// - 13 standard/cookware dishes (T1/T2/T3)
/// - 2 Whale Belly Expedition scroll-unlocked limited dishes (`WHALE_BELLY_SOUP`, `ABYSSAL_WHALE_BANQUET`)
pub const FOOD_CATALOG: &[FoodSpec] = &[
    // Base fruit & raw edibles
    FoodSpec {
        code: "FRUIT",
        name_zh: "基础野果",
        dish_tier: 0,
        normal_hunger: 25,
        fine_hunger: 25,
        rare_hunger: 25,
        has_buff: false,
        clears_picky_history: false,
        is_expedition_limited: false,
    },
    FoodSpec {
        code: "APPLE",
        name_zh: "苹果",
        dish_tier: 0,
        normal_hunger: 35,
        fine_hunger: 44,
        rare_hunger: 52,
        has_buff: false,
        clears_picky_history: false,
        is_expedition_limited: false,
    },
    FoodSpec {
        code: "STRAWBERRY",
        name_zh: "草莓",
        dish_tier: 0,
        normal_hunger: 35,
        fine_hunger: 44,
        rare_hunger: 52,
        has_buff: false,
        clears_picky_history: false,
        is_expedition_limited: false,
    },
    FoodSpec {
        code: "TOMATO",
        name_zh: "番茄",
        dish_tier: 0,
        normal_hunger: 20,
        fine_hunger: 25,
        rare_hunger: 30,
        has_buff: false,
        clears_picky_history: false,
        is_expedition_limited: false,
    },
    FoodSpec {
        code: "CARROT",
        name_zh: "胡萝卜",
        dish_tier: 0,
        normal_hunger: 20,
        fine_hunger: 25,
        rare_hunger: 30,
        has_buff: false,
        clears_picky_history: false,
        is_expedition_limited: false,
    },
    // Tier 1 dishes (no kitchen required)
    FoodSpec {
        code: "FIELD_BREAD",
        name_zh: "行商麦饼",
        dish_tier: 1,
        normal_hunger: 65,
        fine_hunger: 81,
        rare_hunger: 98,
        has_buff: false,
        clears_picky_history: false,
        is_expedition_limited: false,
    },
    FoodSpec {
        code: "ROASTED_POTATO",
        name_zh: "盐烤土豆",
        dish_tier: 1,
        normal_hunger: 65,
        fine_hunger: 81,
        rare_hunger: 98,
        has_buff: false,
        clears_picky_history: false,
        is_expedition_limited: false,
    },
    FoodSpec {
        code: "CORN_CAKE",
        name_zh: "黄金玉米饼",
        dish_tier: 1,
        normal_hunger: 75,
        fine_hunger: 94,
        rare_hunger: 112,
        has_buff: false,
        clears_picky_history: false,
        is_expedition_limited: false,
    },
    // Tier 2 dishes (require KITCHEN)
    FoodSpec {
        code: "HEARTY_STEW",
        name_zh: "田园浓汤",
        dish_tier: 2,
        normal_hunger: 145,
        fine_hunger: 181,
        rare_hunger: 218,
        has_buff: true,
        clears_picky_history: false,
        is_expedition_limited: false,
    },
    FoodSpec {
        code: "HERB_TEA",
        name_zh: "提神花草茶",
        dish_tier: 2,
        normal_hunger: 50,
        fine_hunger: 62,
        rare_hunger: 75,
        has_buff: true,
        clears_picky_history: false,
        is_expedition_limited: false,
    },
    FoodSpec {
        code: "LAVENDER_BREW",
        name_zh: "薰衣草护行茶",
        dish_tier: 2,
        normal_hunger: 60,
        fine_hunger: 75,
        rare_hunger: 90,
        has_buff: true,
        clears_picky_history: false,
        is_expedition_limited: false,
    },
    FoodSpec {
        code: "FRUIT_JAM_PIE",
        name_zh: "浆果苹果派",
        dish_tier: 2,
        normal_hunger: 160,
        fine_hunger: 200,
        rare_hunger: 240,
        has_buff: true,
        clears_picky_history: false,
        is_expedition_limited: false,
    },
    FoodSpec {
        code: "WHALE_COFFEE",
        name_zh: "深烘鲸豆咖啡",
        dish_tier: 2,
        normal_hunger: 45,
        fine_hunger: 56,
        rare_hunger: 68,
        has_buff: true,
        clears_picky_history: false,
        is_expedition_limited: false,
    },
    FoodSpec {
        code: "SPICED_PALATE_TEA",
        name_zh: "清口解腻果茶",
        dish_tier: 2,
        normal_hunger: 40,
        fine_hunger: 50,
        rare_hunger: 60,
        has_buff: true,
        clears_picky_history: true,
        is_expedition_limited: false,
    },
    FoodSpec {
        code: "VOYAGER_BENTO",
        name_zh: "远洋压缩便当",
        dish_tier: 2,
        normal_hunger: 200,
        fine_hunger: 250,
        rare_hunger: 300,
        has_buff: true,
        clears_picky_history: false,
        is_expedition_limited: false,
    },
    FoodSpec {
        code: "WHALE_BELLY_SOUP",
        name_zh: "鲸腹暖胃浓汤",
        dish_tier: 2,
        normal_hunger: 180,
        fine_hunger: 225,
        rare_hunger: 270,
        has_buff: true,
        clears_picky_history: false,
        is_expedition_limited: true,
    },
    // Tier 3 dishes (require KITCHEN + cook_master)
    FoodSpec {
        code: "PUMPKIN_FEAST",
        name_zh: "金秋南瓜大餐",
        dish_tier: 3,
        normal_hunger: 260,
        fine_hunger: 325,
        rare_hunger: 390,
        has_buff: true,
        clears_picky_history: false,
        is_expedition_limited: false,
    },
    FoodSpec {
        code: "ARTISAN_ELIXIR_FEAST",
        name_zh: "匠心秘制盛宴",
        dish_tier: 3,
        normal_hunger: 280,
        fine_hunger: 350,
        rare_hunger: 420,
        has_buff: true,
        clears_picky_history: false,
        is_expedition_limited: false,
    },
    FoodSpec {
        code: "WHALE_BLOSSOM_ELIXIR",
        name_zh: "鲸歌花御膳",
        dish_tier: 3,
        normal_hunger: 340,
        fine_hunger: 425,
        rare_hunger: 500,
        has_buff: true,
        clears_picky_history: false,
        is_expedition_limited: false,
    },
    FoodSpec {
        code: "ABYSSAL_WHALE_BANQUET",
        name_zh: "深渊鲸歌全席",
        dish_tier: 3,
        normal_hunger: 360,
        fine_hunger: 450,
        rare_hunger: 500,
        has_buff: true,
        clears_picky_history: false,
        is_expedition_limited: true,
    },
];

/// Look up food specification by code (case-insensitive).
pub fn lookup_food(code: &str) -> Option<&'static FoodSpec> {
    let norm = code.trim().to_ascii_uppercase();
    FOOD_CATALOG.iter().find(|f| f.code == norm)
}

/// Picky-eater multiplier given how many times the same food code appeared in the last 3 meals.
/// WhaleTown v1.3+ guarantees a 40% floor (`1.0 -> 0.5 -> 0.4 -> 0.4`).
pub fn picky_eater_multiplier(matches_in_last_3: usize) -> f64 {
    match matches_in_last_3 {
        0 => 1.0,
        1 => 0.5,
        _ => 0.4,
    }
}

/// Estimate resulting hunger (capped at `MAX_HUNGER = 500`) and updated 3-meal history
/// after eating `qty` portions of `(food_code, quality)`.
/// Returns `None` if `food_code` is unknown.
pub fn estimate_eat_recovery(
    food_code: &str,
    quality: QualityTier,
    qty: u32,
    current_hunger: u32,
    recent_meals: &[String],
) -> Option<(u32, Vec<String>)> {
    let spec = lookup_food(food_code)?;
    let base = spec.base_restore(quality) as f64;
    let mut hunger = (current_hunger.min(MAX_HUNGER)) as f64;
    let mut history: Vec<String> = recent_meals
        .iter()
        .rev()
        .take(3)
        .cloned()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();

    for _ in 0..qty {
        let start_idx = history.len().saturating_sub(3);
        let repeat_cnt = history[start_idx..]
            .iter()
            .filter(|m| m.eq_ignore_ascii_case(spec.code))
            .count();
        let mult = picky_eater_multiplier(repeat_cnt);
        let gain = (base * mult).round().max(1.0);
        hunger = (hunger + gain).min(MAX_HUNGER as f64);
        if spec.clears_picky_history {
            history.clear();
        } else {
            history.push(spec.code.to_string());
            if history.len() > 3 {
                let excess = history.len() - 3;
                history.drain(0..excess);
            }
        }
    }
    Some((hunger.round() as u32, history))
}

// ============================================================================
// Building, Upgrade & Road Repair Cost Tables
// ============================================================================

/// Construction cost for a grid building (`POST /grid/build`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildingCost {
    pub building_type: &'static str,
    pub coins: u32,
    pub ore: u32,
    pub wood: u32,
    pub salt: u32,
    pub fruit: u32,
    pub initial_capacity: u32,
}

impl BuildingCost {
    pub const fn total_materials(&self) -> u32 {
        self.ore + self.wood + self.salt + self.fruit
    }
}

pub const BUILDING_COSTS: &[BuildingCost] = &[
    BuildingCost {
        building_type: "WAREHOUSE",
        coins: 1500,
        ore: 0,
        wood: 0,
        salt: 0,
        fruit: 0,
        initial_capacity: 200,
    },
    BuildingCost {
        building_type: "TRADE_POST",
        coins: 2000,
        ore: 0,
        wood: 0,
        salt: 0,
        fruit: 0,
        initial_capacity: 0,
    },
    BuildingCost {
        building_type: "RELAY_BEACON",
        coins: 3000,
        ore: 0,
        wood: 0,
        salt: 0,
        fruit: 0,
        initial_capacity: 0,
    },
    BuildingCost {
        building_type: "WORKSHOP",
        coins: 3500,
        ore: 0,
        wood: 0,
        salt: 0,
        fruit: 0,
        initial_capacity: 0,
    },
    BuildingCost {
        building_type: "KITCHEN",
        coins: 0,
        ore: 40,
        wood: 50,
        salt: 10,
        fruit: 0,
        initial_capacity: 0,
    },
    BuildingCost {
        building_type: "LANDMARK",
        coins: 0,
        ore: 160,
        wood: 160,
        salt: 80,
        fruit: 0,
        initial_capacity: 0,
    },
];

pub fn lookup_building_cost(building_type: &str) -> Option<&'static BuildingCost> {
    let norm = building_type.trim().to_ascii_uppercase();
    BUILDING_COSTS.iter().find(|b| b.building_type == norm)
}

/// Per-level cost of `POST /warehouse/upgrade` (0 coins, +100 capacity/level, max 20 levels).
pub const WAREHOUSE_UPGRADE_PER_LEVEL: BuildingCost = BuildingCost {
    building_type: "WAREHOUSE_UPGRADE",
    coins: 0,
    ore: 140,
    wood: 140,
    salt: 70,
    fruit: 50,
    initial_capacity: 100,
};

/// Road repair tier cost and toll reduction (`POST /road/repair`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoadRepairSpec {
    pub tier: &'static str,
    pub ore: u32,
    pub wood: u32,
    pub salt: u32,
    pub toll_reduction: u32,
    pub allows_naming: bool,
}

pub const ROAD_REPAIR_SPECS: &[RoadRepairSpec] = &[
    RoadRepairSpec {
        tier: "small",
        ore: 20,
        wood: 15,
        salt: 5,
        toll_reduction: 1,
        allows_naming: false,
    },
    RoadRepairSpec {
        tier: "medium",
        ore: 120,
        wood: 90,
        salt: 30,
        toll_reduction: 10,
        allows_naming: false,
    },
    RoadRepairSpec {
        tier: "large",
        ore: 200,
        wood: 150,
        salt: 50,
        toll_reduction: 20,
        allows_naming: true,
    },
];

pub fn lookup_road_repair(tier: &str) -> Option<&'static RoadRepairSpec> {
    let norm = tier.trim().to_ascii_lowercase();
    ROAD_REPAIR_SPECS.iter().find(|r| r.tier == norm)
}

// ============================================================================
// Dynamic Grid Coordinates & Grid ID Parsing (supports 5×5, 7×7, 9×9)
// ============================================================================

/// A 2D block coordinate `(x, y)` on a `grid_dim × grid_dim` town map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BlockCoord {
    pub x: u8,
    pub y: u8,
}

impl BlockCoord {
    pub const fn new(x: u8, y: u8) -> Self {
        Self { x, y }
    }

    /// Town center spawn square for a given `grid_dim` (`5 -> 2,2`, `7 -> 3,3`, `9 -> 4,4`).
    pub const fn center(grid_dim: u8) -> Self {
        let c = grid_dim / 2;
        Self { x: c, y: c }
    }

    /// Parse `"x,y"` without bounds checking.
    pub fn parse_unbounded(s: &str) -> Result<Self, String> {
        let s = s.trim();
        let (xs, ys) = s
            .split_once(',')
            .ok_or_else(|| format!("invalid block coordinate {s:?}, expected \"x,y\""))?;
        let x: u8 = xs
            .trim()
            .parse()
            .map_err(|_| format!("invalid block x coordinate in {s:?}"))?;
        let y: u8 = ys
            .trim()
            .parse()
            .map_err(|_| format!("invalid block y coordinate in {s:?}"))?;
        Ok(Self { x, y })
    }

    /// Parse `"x,y"` and verify `x < grid_dim && y < grid_dim`.
    pub fn parse_with_dim(s: &str, grid_dim: u8) -> Result<Self, String> {
        let coord = Self::parse_unbounded(s)?;
        if !coord.in_bounds(grid_dim) {
            return Err(format!(
                "block coordinate {coord} out of bounds for {grid_dim}x{grid_dim} map (0..{})",
                grid_dim.saturating_sub(1)
            ));
        }
        Ok(coord)
    }

    pub const fn in_bounds(self, grid_dim: u8) -> bool {
        self.x < grid_dim && self.y < grid_dim
    }

    pub const fn manhattan_distance(self, other: Self) -> u8 {
        self.x.abs_diff(other.x) + self.y.abs_diff(other.y)
    }

    pub const fn is_adjacent(self, other: Self) -> bool {
        self.manhattan_distance(other) == 1
    }

    /// Chebyshev distance (`max(|dx|, |dy|)`) from town center (`0` = center, `1` = inner ring, etc.).
    pub const fn ring_from_center(self, grid_dim: u8) -> u8 {
        let c = Self::center(grid_dim);
        let dx = self.x.abs_diff(c.x);
        let dy = self.y.abs_diff(c.y);
        if dx > dy {
            dx
        } else {
            dy
        }
    }

    /// Orthogonal neighbors within `[0, grid_dim)`.
    pub fn neighbors(self, grid_dim: u8) -> Vec<Self> {
        let mut out = Vec::with_capacity(4);
        if self.x > 0 {
            out.push(Self::new(self.x - 1, self.y));
        }
        if self.x + 1 < grid_dim {
            out.push(Self::new(self.x + 1, self.y));
        }
        if self.y > 0 {
            out.push(Self::new(self.x, self.y - 1));
        }
        if self.y + 1 < grid_dim {
            out.push(Self::new(self.x, self.y + 1));
        }
        out
    }
}

impl fmt::Display for BlockCoord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{},{}", self.x, self.y)
    }
}

impl FromStr for BlockCoord {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_with_dim(s, DEFAULT_GRID_DIM)
    }
}

/// Road subsidy per toll point reduced on a road between `a` and `b` (`v1.5.1` ring rules).
/// - Direct connection to center (`Ring 0`): 350 coins/point
/// - Inner ring (`max_ring == 1`): 210 coins/point
/// - Mid ring (`max_ring == 2`): 105 coins/point
/// - Outer ring (`max_ring >= 3`): 35 coins/point
pub fn road_subsidy_per_point(a: BlockCoord, b: BlockCoord, grid_dim: u8) -> u32 {
    let center = BlockCoord::center(grid_dim);
    if a == center || b == center {
        return 350;
    }
    let ring = a
        .ring_from_center(grid_dim)
        .max(b.ring_from_center(grid_dim));
    match ring {
        0 | 1 => 210,
        2 => 105,
        _ => 35,
    }
}

/// WhaleTown `v1.5.1` perennial rubber tree tapping regrowth interval (`90 minutes` = `5400s`).
pub const RUBBER_REGROW_SEC: u32 = 5400;

/// WhaleTown `v1.5.1` batch-mining crowding exemption percentage by ring from center:
/// - Inner ring (`ring <= 1`, including center): `0%` (zero crowding exemption!)
/// - Mid ring (`ring == 2`): `15%`
/// - Outer ring (`ring >= 3`): `30%`
pub const fn batch_mining_crowding_exemption_pct(coord: BlockCoord, grid_dim: u8) -> u8 {
    match coord.ring_from_center(grid_dim) {
        0 | 1 => 0,
        2 => 15,
        _ => 30,
    }
}

/// Official `POST /grid/reclaim` & `GET /grid/quote` cost specification by Chebyshev ring (`0..=3`).
/// Total valuation across all rings is 10,000 units (`1` material unit = `25` coins):
/// - Ring 0 (`3,3`): `10,000` coins + `0` materials (`0h` tax holiday)
/// - Ring 1 (`max(|dx|,|dy|) == 1`, e.g. `4,2` / `3,2`): `6,500` coins + `140` materials (`56 ORE + 56 WOOD + 28 SALT`, `24h` tax holiday)
/// - Ring 2 (`max(|dx|,|dy|) == 2`, e.g. `5,x` / `1,x`): `3,000` coins + `280` materials (`112 ORE + 112 WOOD + 56 SALT`, `48h` tax holiday)
/// - Ring >= 3 (`max(|dx|,|dy|) >= 3`, outer ring): `0` coins + `400` materials (`160 ORE + 160 WOOD + 80 SALT`, `72h` tax holiday)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReclaimRingSpec {
    pub ring: u8,
    pub required_coins: u32,
    pub ore: u32,
    pub wood: u32,
    pub salt: u32,
    pub free_tax_hours: u32,
}

pub const fn reclaim_ring_cost(coord: BlockCoord, grid_dim: u8) -> ReclaimRingSpec {
    let ring = coord.ring_from_center(grid_dim);
    match ring {
        0 => ReclaimRingSpec {
            ring: 0,
            required_coins: 10_000,
            ore: 0,
            wood: 0,
            salt: 0,
            free_tax_hours: 0,
        },
        1 => ReclaimRingSpec {
            ring: 1,
            required_coins: 6_500,
            ore: 56,
            wood: 56,
            salt: 28,
            free_tax_hours: 24,
        },
        2 => ReclaimRingSpec {
            ring: 2,
            required_coins: 3_000,
            ore: 112,
            wood: 112,
            salt: 56,
            free_tax_hours: 48,
        },
        r => ReclaimRingSpec {
            ring: r,
            required_coins: 0,
            ore: 160,
            wood: 160,
            salt: 80,
            free_tax_hours: 72,
        },
    }
}

/// WhaleTown `v1.5.1` expedition consumable crafting recipe (`POST /expedition/craft`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpeditionConsumableCost {
    pub code: &'static str,
    pub name_zh: &'static str,
    pub wood: u32,
    pub ore: u32,
    pub salt: u32,
    pub fruit: u32,
    pub rubber: u32,
    pub flower_choice_qty: u32,
    pub requires_workshop: bool,
}

pub const EXPEDITION_RECIPES: &[ExpeditionConsumableCost] = &[
    ExpeditionConsumableCost {
        code: "VOYAGE_KIT",
        name_zh: "远洋航行补给包",
        wood: 20,
        ore: 15,
        salt: 15,
        fruit: 0,
        rubber: 4,
        flower_choice_qty: 0,
        requires_workshop: false,
    },
    ExpeditionConsumableCost {
        code: "WHALE_LURE",
        name_zh: "安抚鲸铃",
        wood: 15,
        ore: 20,
        salt: 15,
        fruit: 0,
        rubber: 3,
        flower_choice_qty: 0,
        requires_workshop: true,
    },
    ExpeditionConsumableCost {
        code: "GOLDEN_LURE",
        name_zh: "精制鲸歌笛",
        wood: 30,
        ore: 40,
        salt: 30,
        fruit: 0,
        rubber: 6,
        flower_choice_qty: 1,
        requires_workshop: true,
    },
    ExpeditionConsumableCost {
        code: "SALT_MINT",
        name_zh: "晶盐薄荷锭",
        wood: 4,
        ore: 0,
        salt: 8,
        fruit: 6,
        rubber: 0,
        flower_choice_qty: 0,
        requires_workshop: false,
    },
];

pub fn lookup_expedition_recipe(code: &str) -> Option<&'static ExpeditionConsumableCost> {
    let norm = code.trim().to_ascii_uppercase();
    EXPEDITION_RECIPES.iter().find(|r| r.code == norm)
}

/// WhaleTown `v1.5.1` expedition dungeon tier specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpeditionTierSpec {
    pub tier: u8,
    pub name_zh: &'static str,
    pub total_nodes: u8,
    pub boss_enemy_count: u8,
    pub boss_lineup: &'static str,
    pub first_clear_coins: u32,
    pub clear_crystals: u8,
    pub max_claim_wilds: u8,
}

pub const EXPEDITION_TIERS: &[ExpeditionTierSpec] = &[
    ExpeditionTierSpec {
        tier: 1,
        name_zh: "鲸口浅滩",
        total_nodes: 6,
        boss_enemy_count: 2,
        boss_lineup: "Lv.4 Boss + Lv.3",
        first_clear_coins: 100,
        clear_crystals: 1,
        max_claim_wilds: 1,
    },
    ExpeditionTierSpec {
        tier: 2,
        name_zh: "鲸胃迷宫",
        total_nodes: 9,
        boss_enemy_count: 3,
        boss_lineup: "Tier 2 Boss 编队",
        first_clear_coins: 300,
        clear_crystals: 2,
        max_claim_wilds: 2,
    },
    ExpeditionTierSpec {
        tier: 3,
        name_zh: "深渊心腔",
        total_nodes: 12,
        boss_enemy_count: 3,
        boss_lineup: "Tier 3 深渊 Boss 编队",
        first_clear_coins: 800,
        clear_crystals: 4,
        max_claim_wilds: 2,
    },
];

pub const fn lookup_expedition_tier(tier: u8) -> Option<&'static ExpeditionTierSpec> {
    match tier {
        1 => Some(&EXPEDITION_TIERS[0]),
        2 => Some(&EXPEDITION_TIERS[1]),
        3 => Some(&EXPEDITION_TIERS[2]),
        _ => None,
    }
}

/// Parsed WhaleTown grid identifier:
/// - Personal starter locker: `starter:res_<hex>` (located at town center `BlockCoord::center(grid_dim)`)
/// - World tile grid: `<Town>:<bx>,<by>:<gx>,<gy>` (e.g. `A:6,4:0,0`)
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ParsedGridId {
    Starter {
        resident_id: String,
    },
    WorldTile {
        town: String,
        block: BlockCoord,
        gx: u8,
        gy: u8,
    },
}

impl ParsedGridId {
    /// Parse a grid ID and validate block coordinates against `grid_dim` (and local `gx, gy <= 14`).
    pub fn parse_with_dim(s: &str, grid_dim: u8) -> Result<Self, String> {
        let s = s.trim();
        if let Some(rid) = s.strip_prefix("starter:") {
            if is_valid_resident_id(rid) {
                return Ok(ParsedGridId::Starter {
                    resident_id: rid.to_string(),
                });
            }
            return Err(format!("invalid starter warehouse grid_id {s:?}"));
        }
        let mut parts = s.split(':');
        let town = parts
            .next()
            .ok_or_else(|| format!("invalid grid_id {s:?}"))?;
        let blk_str = parts
            .next()
            .ok_or_else(|| format!("invalid grid_id {s:?}"))?;
        let local_str = parts
            .next()
            .ok_or_else(|| format!("invalid grid_id {s:?}"))?;
        if parts.next().is_some()
            || town.is_empty()
            || !town.chars().all(|c| c.is_ascii_uppercase())
        {
            return Err(format!("invalid grid_id {s:?}"));
        }
        let block = BlockCoord::parse_with_dim(blk_str, grid_dim)?;
        let (gxs, gys) = local_str
            .split_once(',')
            .ok_or_else(|| format!("invalid local coordinates in grid_id {s:?}"))?;
        let gx: u8 = gxs
            .parse()
            .map_err(|_| format!("invalid gx in grid_id {s:?}"))?;
        let gy: u8 = gys
            .parse()
            .map_err(|_| format!("invalid gy in grid_id {s:?}"))?;
        if gx > 14 || gy > 14 {
            return Err(format!(
                "local grid coordinates ({gx},{gy}) out of range 0..=14 in {s:?}"
            ));
        }
        Ok(ParsedGridId::WorldTile {
            town: town.to_string(),
            block,
            gx,
            gy,
        })
    }

    /// Return the block coordinate where this grid resides.
    pub fn block(&self, grid_dim: u8) -> BlockCoord {
        match self {
            ParsedGridId::Starter { .. } => BlockCoord::center(grid_dim),
            ParsedGridId::WorldTile { block, .. } => *block,
        }
    }
}

/// Extract block string `"x,y"` for a `grid_id` under `grid_dim` (default `7` -> starter at `"3,3"`, `5` -> `"2,2"`, `9` -> `"4,4"`).
pub fn grid_block_with_dim(grid_id: &str, grid_dim: u8) -> Option<BlockCoord> {
    ParsedGridId::parse_with_dim(grid_id, grid_dim)
        .ok()
        .map(|g| g.block(grid_dim))
}

/// Extract block coordinate using default 7×7 grid dimension.
pub fn grid_block(grid_id: &str) -> Option<BlockCoord> {
    grid_block_with_dim(grid_id, DEFAULT_GRID_DIM)
}

/// Validate `res_<hex>` format (`^res_[0-9a-f]{6,}$`).
pub fn is_valid_resident_id(s: &str) -> bool {
    let Some(hex_part) = s.strip_prefix("res_") else {
        return false;
    };
    hex_part.len() >= 6
        && hex_part
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_base_resource_case_and_whitespace_insensitive() {
        assert!(is_base_resource("ORE"));
        assert!(is_base_resource(" ore "));
        assert!(is_base_resource("\tFruit\n"));
        assert!(is_base_resource("salt"));
        assert!(!is_base_resource("RUBBER"));
        assert!(!is_base_resource(""));
        assert!(!is_base_resource("  "));
    }

    #[test]
    fn test_quality_tier_from_str_trims_and_reports_original_input() {
        assert_eq!(" rare ".parse::<QualityTier>(), Ok(QualityTier::Rare));
        assert_eq!("Fine".parse::<QualityTier>(), Ok(QualityTier::Fine));
        let err = " nope ".parse::<QualityTier>().unwrap_err();
        // Reports the caller's trimmed input, not the upper-cased temporary.
        assert!(err.contains("\"nope\""), "{err}");
        assert!(!err.contains("NOPE"), "{err}");
        // The hint is derived from `ALL`, so a new variant cannot drift from it.
        for t in QualityTier::ALL {
            assert!(err.contains(t.as_str()), "{t}: {err}");
        }
    }

    #[test]
    fn test_quality_tier_all_round_trips_through_display_and_from_str() {
        assert_eq!(QualityTier::ALL.len(), 3);
        assert!(QualityTier::ALL
            .iter()
            .all(|t| t.to_string().parse::<QualityTier>().ok() == Some(*t)));
        // Multiplier stays aligned with the documented tiers.
        for t in QualityTier::ALL {
            assert!((1.0..=1.5).contains(&t.multiplier()), "{t}: {}", t.multiplier());
        }
    }

    #[test]
    fn test_dynamic_grid_dim_centers_and_bounds() {
        assert_eq!(BlockCoord::center(5), BlockCoord::new(2, 2));
        assert_eq!(BlockCoord::center(7), BlockCoord::new(3, 3));
        assert_eq!(BlockCoord::center(9), BlockCoord::new(4, 4));

        assert!(BlockCoord::parse_with_dim("4,4", 5).is_ok());
        assert!(BlockCoord::parse_with_dim("5,0", 5).is_err());
        assert!(BlockCoord::parse_with_dim("6,6", 7).is_ok());
        assert!(BlockCoord::parse_with_dim("7,6", 7).is_err());
        assert!(BlockCoord::parse_with_dim("8,8", 9).is_ok());

        assert_eq!(
            grid_block_with_dim("starter:res_aa00bb11", 5),
            Some(BlockCoord::new(2, 2))
        );
        assert_eq!(
            grid_block_with_dim("starter:res_aa00bb11", 7),
            Some(BlockCoord::new(3, 3))
        );
        assert_eq!(
            grid_block_with_dim("starter:res_aa00bb11", 9),
            Some(BlockCoord::new(4, 4))
        );
        assert_eq!(
            grid_block_with_dim("A:8,7:0,14", 9),
            Some(BlockCoord::new(8, 7))
        );
    }

    #[test]
    fn test_food_catalog_and_picky_decay() {
        // Check limited expedition dishes exist
        let soup = lookup_food("WHALE_BELLY_SOUP").expect("WHALE_BELLY_SOUP");
        assert!(soup.is_expedition_limited);
        assert_eq!(soup.dish_tier, 2);

        let banquet = lookup_food("ABYSSAL_WHALE_BANQUET").expect("ABYSSAL_WHALE_BANQUET");
        assert!(banquet.is_expedition_limited);
        assert_eq!(banquet.dish_tier, 3);

        // Eat 4 portions of NORMAL FIELD_BREAD (65 base) from 100 hunger with empty history:
        // 1st: +65 (100%) -> 165
        // 2nd: +33 (65 * 0.5 = 32.5 -> 33) -> 198
        // 3rd: +26 (65 * 0.4 = 26.0) -> 224
        // 4th: +26 (65 * 0.4 = 26.0, 40% floor!) -> 250
        let (after, hist) =
            estimate_eat_recovery("FIELD_BREAD", QualityTier::Normal, 4, 100, &[]).unwrap();
        assert_eq!(after, 250);
        assert_eq!(hist.len(), 3);

        // SPICED_PALATE_TEA clears picky history
        let (_h2, hist2) =
            estimate_eat_recovery("SPICED_PALATE_TEA", QualityTier::Normal, 1, after, &hist)
                .unwrap();
        assert!(hist2.is_empty());
    }

    #[test]
    fn test_building_costs_and_subsidies() {
        let lm = lookup_building_cost("LANDMARK").unwrap();
        assert_eq!(lm.coins, 0);
        assert_eq!(lm.total_materials(), 400);

        let wh = lookup_building_cost("WAREHOUSE").unwrap();
        assert_eq!(wh.coins, 1500);
        assert_eq!(wh.initial_capacity, 200);

        assert_eq!(
            road_subsidy_per_point(BlockCoord::new(3, 3), BlockCoord::new(3, 2), 7),
            350
        );
        assert_eq!(
            road_subsidy_per_point(BlockCoord::new(2, 2), BlockCoord::new(3, 2), 7),
            210
        );
        assert_eq!(
            road_subsidy_per_point(BlockCoord::new(1, 1), BlockCoord::new(2, 1), 7),
            105
        );
        assert_eq!(
            road_subsidy_per_point(BlockCoord::new(0, 0), BlockCoord::new(0, 1), 7),
            35
        );

        // v1.5.1 batch mining crowding exemption (0% inner / 15% mid / 30% outer)
        assert_eq!(
            batch_mining_crowding_exemption_pct(BlockCoord::new(3, 3), 7),
            0
        );
        assert_eq!(
            batch_mining_crowding_exemption_pct(BlockCoord::new(2, 2), 7),
            0
        );
        assert_eq!(
            batch_mining_crowding_exemption_pct(BlockCoord::new(1, 2), 7),
            15
        );
        assert_eq!(
            batch_mining_crowding_exemption_pct(BlockCoord::new(6, 4), 7),
            30
        );

        // v1.5.1 VOYAGE_KIT = 20 WOOD + 15 ORE + 15 SALT + 4 RUBBER (0 FRUIT) & T1 Boss 2 enemies
        let vk = lookup_expedition_recipe("VOYAGE_KIT").unwrap();
        assert_eq!(
            (vk.wood, vk.ore, vk.salt, vk.rubber, vk.fruit),
            (20, 15, 15, 4, 0)
        );
        let t1 = lookup_expedition_tier(1).unwrap();
        assert_eq!(t1.boss_enemy_count, 2);
        assert_eq!(t1.total_nodes, 6);
    }
}
