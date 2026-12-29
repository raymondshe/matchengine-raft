//! Rust public REST functional test harness and directory-discovered cases.

pub mod assertions;
pub mod client;
pub mod delivery;
pub mod fixtures;
pub mod flows;
pub mod options;
pub mod oracle;
pub mod registry;
pub mod routes;
pub mod runner;
pub mod stack;
pub mod trading;

pub mod cases_generated {
    include!(concat!(env!("OUT_DIR"), "/cases_generated.rs"));
}
