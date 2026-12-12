#![deny(unsafe_code)]

//! A bounded, deterministic four-state simulator for structural Verilog.
mod annotation;
mod compile;
mod expression;
mod process;
mod simulation;
mod vcd;

pub use annotation::Annotation;
pub use compile::compile;
pub use simulation::{
    AssertionFailure, CircuitStats, DeltaReport, DigitalChange, DigitalSession, DriverHandle,
    PortHandle, Report, Simulation, TimingViolation,
};

use rustsim_ir::Value;
use rustsim_ir::time::Tick;
use std::collections::BTreeMap;
use std::io::Write;

#[derive(Clone, Copy, Debug)]
pub struct ResourceLimits {
    pub max_events: u64,
    pub max_time: Tick,
    pub max_nodes: usize,
    pub max_vcd_bytes: u64,
    pub max_delta_cycles: u64,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_events: 100_000_000,
            max_time: 1_000_000_000_000_000,
            max_nodes: 10_000_000,
            max_vcd_bytes: 8 * 1024 * 1024 * 1024,
            max_delta_cycles: 10_000,
        }
    }
}

#[derive(Default)]
pub struct Vector {
    pub at: Tick,
    pub drive: BTreeMap<String, Value>,
    pub expect: BTreeMap<String, Value>,
}

pub struct Trace<'a> {
    pub writer: &'a mut dyn Write,
    /// Optional hierarchy filter in absolute or top-relative components.
    pub scopes: Vec<Vec<String>>,
    /// Zero includes every descendant.
    pub depth: usize,
}

pub struct RunOptions<'a> {
    pub stimulus: &'a [Vector],
    pub output: &'a mut dyn Write,
    pub trace: Option<Trace<'a>>,
    pub x_on_violation: bool,
}
