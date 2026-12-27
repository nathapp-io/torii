//! Integration test harness: a scripted upstream and a gateway, both on loopback.
#![allow(dead_code, unused_imports)] // each test binary uses its own part

mod command;
mod db;
mod gateway;
mod link;
mod raw;
mod upstream;

pub use command::{give_key, setup, torii_serve};
pub use db::{Cell, TestDb};
pub use gateway::TestGateway;
pub use link::Link;
pub use raw::{raw_request, raw_send};
pub use upstream::{Canned, FakeUpstream, Seen};
