---
title: RustSim — Pure-Rust 4-State Verilog & IEEE 1497 SDF Simulator
description: Clean-room pure-Rust 4-state gate-level Verilog simulator with IEEE 1497 SDF back-annotation, timing check monitors, and O(1) streaming VCD for RustSTA power. 1.48x-2.46x faster total wall (1.52x-2.04x sim-only) than Icarus Verilog.
---

# RustSim

Clean-room, 100% pure-Rust 4-state (`0`/`1`/`X`/`Z`) gate-level Verilog and **IEEE 1497 SDF** simulator with timing-check monitors and constant-memory streaming VCD output for `RustSTA` power and `RustROAD` IR-drop analysis across **IHP SG13G2**, **SKY130A**, and **GF180MCU D**.

[All RustEDA modules](https://lab-emi.github.io/RustEDA/) · [Phase 10 Campaign](https://lab-emi.github.io/RustEDA/benchmarks/phase10-pure-rust-campaign/) · [Architecture](architecture.md) · [CLI Reference](cli.md) · [Benchmarks](benchmarks.md)

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="assets/rustsim-banner.svg">
  <img src="assets/rustsim-banner.gif" alt="RustSim pipeline: gate-level Verilog netlists, Liberty libraries, and IEEE 1497 SDF timing files drive a 4-state event simulator with setup/hold timing monitors and streaming VCD output for RustSTA power analysis" width="1200">
</picture>

## Highlights (Apple M6, 100% CPU / 0% GPU, 2026-12-22)

| Verification Metric | Compute / GPU | RustSim | Reference (`iverilog 13.0 / vvp`) | Result |
| --- | --- | ---: | ---: | --- |
| **3-PDK gate-level parity** (IHP / SKY130A / GF180) | **CPU (0% GPU)** | **8,257 / 8,257** per PDK | `iverilog` + `vvp` | **100% cycle-exact** |
| **Speedup** (IHP / SKY130A / GF180) | **CPU (0% GPU)** | **2.32× / 2.46× / 1.48×** wall (**2.04× / 1.52× / 1.58×** sim-only) | `iverilog` + `vvp` | **Faster across all 3 PDKs** |
| **IEEE 1497 SDF timing monitors** | **CPU (0% GPU)** | **14 / 14 checks** (`6` func + `8` timing mutants) | `SETUP`/`HOLD`/`WIDTH`/`PERIOD`/`RECREM` | **100% caught** |
| **Streaming VCD → `RustSTA power`** | **CPU (0% GPU)** | `O(1)` RAM, `1 fs` ticks | Deterministic VCD SHA-256 | **Closed power/IR loop** |
| **Unified CLI & parallel eval** | **CPU (0% GPU)** | `--device auto`, `--threads 0`, `--format` | Deterministic Rayon (`≥ 1,024` gates/lvl) | **Safe CPU execution; actionable SV diagnostics** |
