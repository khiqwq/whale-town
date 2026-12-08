//! `mingyue-core`: High-performance, event-driven Rust runtime for Mingyue Hub (溟月中枢).
//!
//! - Zero-polling `DirtyTracker` (`AtomicU64` versions + `tokio::sync::Notify`) and per-lane MCP `Notify`;
//! - On-demand per-account priority work-order worker (`Engine`) backed by `wt-wo` & `wt-protocol`;
//! - Pluggable `ToolRegistry` (`AgentTool` trait + 40 built-in tools) with concurrent read-only batching;
//! - Pluggable `RoutineRunner` (`RoutineTask` trait + all 15 deterministic automations);
//! - Crash/hot-swap durable MCP possession leases (`possess_leases.json`) and embedded `MockWorld`.

pub mod accounts;
pub mod app;
pub mod brain;
pub mod bus;
pub mod config;
pub mod context;
pub mod engine;
pub mod exams;
pub mod inbox;
pub mod llm;
pub mod magpie;
pub mod mcp;
pub mod memory;
pub mod mock_game;
pub mod policy;
pub mod possess;
pub mod roster;
pub mod routines;
pub mod settings;
pub mod team;
pub mod tools;
pub mod util;
pub mod world_cache;

pub use app::{AppOptions, MingyueApp};
pub use brain::Brains;
pub use bus::Bus;
pub use context::HubContext;
pub use engine::Engine;
pub use mcp::{
    default_mcp_token_file, ensure_mcp_token, verify_bearer_token, McpHttpOutcome, McpServer,
};
pub use mock_game::{MockServer, MockWorld};
pub use policy::Policy;
pub use possess::{LeaseHolder, PersistedMcpSession, Possession};
pub use roster::{Resident, Roster};
pub use routines::{RoutineRunner, RoutineTask};
pub use team::Team;
pub use tools::{AgentTool, ToolRegistry, ToolScope};
pub use util::{DirtyTracker, DirtyVersions};
pub use world_cache::WorldCache;
