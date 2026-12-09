//! WhaleTown v1.5 core protocol, declarative VerbRegistry, pooled HTTP client & credential store.

pub mod client;
pub mod creds;
pub mod domain;
pub mod roads;
pub mod verbs;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use reqwest::Method;

// Types, then functions, then constants (rustfmt-stable grouping; no API change).
pub use client::{classify_error, parse_api_error, redact_token};
pub use client::{
    BackpressureLimiter, BackpressureSlot, CircuitBreaker, CircuitState, ClientConfig, ErrorClass,
    LatencyTracker, OpClass, ParsedApiError, RawHttpOutcome, TimeoutTiers, WhaleClient, WtApiError,
};
pub use client::{BENIGN_WAKE_CODES, DEFAULT_BASE_URL, MAX_TRANSIENT_WAIT_SEC};
pub use creds::{AccountCred, CredError, CredentialStore};
pub use domain::{
    batch_mining_crowding_exemption_pct, estimate_eat_recovery, grid_block, grid_block_with_dim,
    is_base_resource, is_valid_resident_id, lookup_building_cost, lookup_expedition_recipe,
    lookup_expedition_tier, lookup_food, lookup_road_repair, picky_eater_multiplier,
    reclaim_ring_cost, road_subsidy_per_point, BlockCoord, BuildingCost, ExpeditionConsumableCost,
    ExpeditionTierSpec, FoodSpec, ParsedGridId, QualityTier, ReclaimRingSpec, RoadRepairSpec,
    BASE_RESOURCES, BUILDING_COSTS, DEFAULT_GRID_DIM, EXPEDITION_RECIPES, EXPEDITION_TIERS,
    FOOD_CATALOG, MAX_HUNGER, MIN_SAFE_HUNGER_AFTER_MOVES, MOVE_HUNGER_COST, ROAD_REPAIR_SPECS,
    RUBBER_REGROW_SEC, WAREHOUSE_UPGRADE_PER_LEVEL,
};
pub use roads::{RoadGraph, RoadHop, RoutePlan};
pub use verbs::{
    build_http_request, build_http_request_with_dim, global_registry, register_custom_verb,
    Bookend, LocatedRule, OneOfGroup, OneOfMode, ParamSpec, ParamType, ResidentResolver, VerbArgs,
    VerbBuildError, VerbCustomHook, VerbRegistry, VerbSpec,
};
