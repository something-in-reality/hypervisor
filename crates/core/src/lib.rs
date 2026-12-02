//! What the hypervisor decides without touching macOS: a guest's configuration and what derives
//! from it, the plan of a change, the balloon's target, and the messages the agents exchange.

use std::error::Error;

pub mod clipboard;
pub mod config;
pub mod display;
pub mod input;
pub mod memory;
pub mod plan;
pub mod protocol;
#[cfg(test)]
mod strategy;

/// An error's message and its sources', joined with `: `, as the binaries print an error.
pub fn chain(error: &dyn Error) -> String {
    let mut line = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        line.push_str(": ");
        line.push_str(&cause.to_string());
        source = cause.source();
    }
    line
}
