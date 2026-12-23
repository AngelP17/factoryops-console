//! FactoryOps Console: checks plant-floor devices over the network and explains failures.
//!
//! The pieces are separate so each can be tested alone:
//! `probe` talks to one device, `monitor` turns results into states and events,
//! `engine` schedules checks, and everything else presents or stores the outcome.

pub mod alive;
pub mod config;
pub mod demo;
pub mod engine;
pub mod events;
pub mod hook;
pub mod import;
pub mod metrics;
pub mod mock;
pub mod monitor;
pub mod probe;
pub mod session;
pub mod ui;
