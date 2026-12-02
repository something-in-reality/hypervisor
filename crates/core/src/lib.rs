//! What the hypervisor decides without touching macOS: a guest's configuration and what derives
//! from it, the plan of a change, the balloon's target, and the messages the agents exchange.

pub mod clipboard;
pub mod config;
pub mod display;
pub mod input;
pub mod memory;
pub mod plan;
pub mod protocol;
#[cfg(test)]
mod strategy;
