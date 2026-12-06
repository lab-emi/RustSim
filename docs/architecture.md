---
title: RustSim Architecture
description: Four-crate pure-Rust gate-level simulator architecture covering 4-state dual-rail IR, IEEE 1497 SDF timing back-annotation, event-wheel execution, and O(1) VCD streaming.
---

# Architecture

`RustSim` is built from four clean-room Rust crates (Rust 1.100+, edition 2024, Apache-2.0):

| Crate | Core Responsibility |
| --- | --- |
| **`rustsim-ir`** | Dual-rail 4-state (`0`/`1`/`X`/`Z`) signal representation, Verilog structural/testbench parser, Liberty functional/pin parser, vendor UDP support, and exact integer `u64` femtosecond timestamps. |
| **`rustsim-sdf`** | [IEEE 1497 SDF](https://standards.ieee.org/ieee/1497/2235/) parser supporting exact decimal time scaling, hierarchical scopes, per-bit packed `IOPATH`/`INTERCONNECT`/`PORT` delays, and `min`/`typ`/`max` corner selection. |
| **`rustsim-engine`** | Netlist elaboration, SDF delay & timing-check binding, IEEE-style event regions (active, inactive, NBA, monitor), levelized combinational evaluation, inertial (cell) + transport (interconnect/port) delay propagation, timing-check monitors with optional X-injection, and bounded-buffer streaming VCD output. |
| **`rustsim-cli`** | `rustsim run` CLI, JSON vector stimulus driver, `rusteda.v1` JSON reporting, resource-limit guards, and 3-PDK `iverilog` oracle test harnesses. |
