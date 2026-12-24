//! vpn-server library 入口（main.rs 仅做启动调度）。

#![recursion_limit = "512"]

pub mod app;
pub mod auth;
pub mod cluster;
pub mod cluster_election;
pub mod cluster_gateway;
mod cluster_transit;
pub mod config;
pub mod controller_ha;
pub mod dns_service;
mod dns_upstream;
pub mod error;
pub mod handlers;
pub mod log_time;
pub mod middleware;
pub mod ratelimit;
pub mod repositories;
pub mod services;
pub mod shutdown;
pub mod startup;
pub mod state;
pub mod tls;
pub mod udp_obfs;

pub use app::build_router;
pub use config::ServerConfig;
pub use state::AppState;
