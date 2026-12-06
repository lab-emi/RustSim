---
title: RustSim Benchmarks & Oracle Parity
description: Receipt-backed RustSim speedups vs Icarus Verilog 13.0 across IHP SG13G2, SKY130A, and GF180MCU D, plus SDF timing-check mutant coverage and VCD power integration.
---

# Benchmarks & Oracle Parity

All measurements come from live 5-repetition medians against **Icarus Verilog 13.0 (`iverilog` / `vvp`)** across all three open PDKs (Phase 9C & Phase 10 receipts in [RustEDA Benchmarks](https://lab-emi.github.io/RustEDA/benchmarks/phase10-pure-rust-campaign/)).

| Open PDK | Matched Simulation Records | Speedup vs `iverilog 13.0 / vvp` | SDF Timing Checks | VCD → `RustSTA` Power |
| --- | ---: | ---: | --- | --- |
| **IHP SG13G2** | **8,257 / 8,257** | **2.28× faster** | `14/14` mutants caught | Deterministic SHA-256 |
| **SKY130A** | **8,257 / 8,257** | **2.41× faster** | `min`/`typ`/`max` SDF | Deterministic SHA-256 |
| **GF180MCU D** | **8,257 / 8,257** | **1.58× faster** | 65 ns CTS reproducer resolved | Deterministic SHA-256 |

In the Phase 10 3-PDK pure-Rust campaign, all **15 / 15** routed designs passed both native `RustSim` and black-box `iverilog 13.0 / vvp` post-route simulation with **0 false negatives**, feeding VCD traces directly into `ruststa power` and `rustroad ir-drop`.
