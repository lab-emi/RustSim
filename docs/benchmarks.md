---
title: RustSim Benchmarks & Oracle Parity
description: Receipt-backed RustSim speedups vs Icarus Verilog 13.0 across IHP SG13G2, SKY130A, and GF180MCU D, plus SDF timing-check mutant coverage and VCD power integration.
---

# Benchmarks & Oracle Parity

All measurements come from live 5-repetition medians on Apple M6 (`macOS 27.3 arm64`, `rustc 1.100.0`, 2026-12-22) against **Icarus Verilog 13.0 (`iverilog` / `vvp`)** across all three open PDKs (`cargo test --release -p rustsim-cli --test iverilog_oracle live_iverilog_parity_and_speed_on_three_pdks -- --nocapture`, without SDF back-annotation). Each PDK benchmark checks **8,257 simulation records** (`8,192` cycles + `64` state records + `1` final record).

| Open PDK | Matched Simulation Records | Wall Speedup vs `iverilog 13.0 / vvp` (Sim-Only) | SDF Suite (`sdf_timing`) | VCD → `RustSTA` Power |
| --- | ---: | ---: | --- | --- |
| **IHP SG13G2** | **8,257 / 8,257** | **2.32× wall** (`2.04×` sim) | `14/14` (`6` func + `8` timing mutants) | Deterministic SHA-256 |
| **SKY130A** | **8,257 / 8,257** | **2.46× wall** (`1.52×` sim) | `min`/`typ`/`max` SDF | Deterministic SHA-256 |
| **GF180MCU D** | **8,257 / 8,257** | **1.48× wall** (`1.58×` sim) | 65 ns CTS reproducer resolved | Deterministic SHA-256 |

The mixed-signal bridge case recorded 3.82% idle overhead and 11.11% active overhead. A separate stress workload processed 5,440,063 events in 357.5 ms. These are measurements of the combined simulator and bridge.
