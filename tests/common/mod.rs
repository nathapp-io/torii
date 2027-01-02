//! Integration test harness: a scripted upstream and a gateway, both on loopback.
#![allow(dead_code, unused_imports)] // each test binary uses its own part

mod accounts;
mod closed;
mod command;
mod db;
mod gateway;
mod link;
mod listening;
mod raw;
pub mod ui;
mod upstream;

pub use closed::CLOSED_PORT;
pub use command::{give_key, setup, torii, torii_serve};
pub use db::{Cell, TestDb};
pub use gateway::TestGateway;
pub use link::Link;
pub use listening::{ANY_PORT, Served, serve_listening, serve_logged};
pub use raw::{raw_request, raw_send};
pub use upstream::{Canned, FakeUpstream, Seen};
