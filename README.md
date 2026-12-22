<p align="center">
  <img src="docs/assets/rustsim-wordmark.svg" alt="RustSim — 4-state Verilog &amp; SDF sim" width="360">
</p>

<p align="center">
  <strong>Clean-room, pure-Rust 4-state Verilog &amp; IEEE 1497 SDF gate-level simulator with O(1) streaming VCD for RustSTA power &amp; IR-drop analysis.</strong><br>
  1.48×–2.46× faster wall time than Icarus Verilog (iverilog / vvp) · 8,257/8,257 records exact match across 3 open PDKs · 14/14 SDF gate suite · 1 fs precision<br><br>
  <a href="https://lab-emi.github.io/RustEDA/modules/rustsim/">Documentation</a> ·
  <a href="https://github.com/lab-emi/RustEDA">RustEDA Suite</a> ·
  <a href="docs/benchmarks.md">Benchmarks</a> ·
  <a href="docs/architecture.md">Architecture</a> ·
  <a href="docs/cli.md">CLI Reference</a> ·
  <a href="LICENSE">Apache-2.0</a>
</p>

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/assets/rustsim-banner.svg">
  <img src="docs/assets/rustsim-banner.gif" alt="RustSim pipeline: gate-level Verilog netlists, Liberty libraries, and IEEE 1497 SDF timing files drive a 4-state event simulator with setup/hold timing monitors and streaming VCD output for RustSTA power analysis" width="1200">
</picture>

## Why RustSim?

Post-route gate-level simulation with SDF back-annotation and VCD activity capture traditionally depends on **Icarus Verilog (`iverilog`/`vvp`)** — which adds slow compile+run overhead, breaks on indexed Verilog `specify` declarations in foundry SRAM models, and sits outside the native RustEDA workspace. **RustSim** is a clean-room, **100% pure-Rust** replacement for `iverilog`/`vvp` in post-synthesis and post-route RTL-to-GDS signoff across **IHP SG13G2**, **SKY130A**, and **GF180MCU D**:

- **1.48×–2.46× Faster Wall Time Than Icarus Verilog (`iverilog 13.0 / vvp`, without SDF)**: Single-step native elaboration and event-driven execution runs **2.32× faster wall (`2.04×` sim) on IHP SG13G2**, **2.46× faster wall (`1.52×` sim) on SKY130A**, and **1.48× faster wall (`1.58×` sim) on GF180MCU D**, matching **8,257 / 8,257** simulation records per PDK (`8,192` cycles + `64` state records + `1` final summary) identically.
- **Exact Femtosecond IEEE 1497 SDF Back-Annotation & Timing Monitors**: Supports `IOPATH` (inertial delay), `INTERCONNECT` and `PORT` (transport delay), `min`/`typ`/`max` corner scaling, and full `SETUP`, `HOLD`, `SETUPHOLD`, `RECOVERY`, `REMOVAL`, `RECREM`, `WIDTH`, and `PERIOD` timing monitors — passing the **14 / 14** SDF test suite (**6** functional + **8** timing-check mutant cases) and resolving the GF180 65 ns CTS hold reproducer across all three SDF corners.
- **Direct Liberty + Vendor UDP Models**: Simulates structural gate netlists directly from `.lib` Liberty timing/function definitions OR vendor Verilog cell models + UDPs (`--define FUNCTIONAL`), including foundry SRAM `specify` delays.
- **Constant-Memory `O(1)` Trace-Length Streaming VCD → `RustSTA Power` & `RustROAD IR-Drop`**: Streams deterministic, byte-identical `1 fs` VCD traces through a bounded output buffer (constant memory in trace duration; signal/event tables scale with design size) directly into `ruststa power --vcd` and `rustroad ir-drop` — closing the dynamic power & IR-drop loop with zero Python and zero `iverilog`.
- **Persistent Mixed-Signal `DigitalSession` API (`rusteda-ams`)**: Exposes a lock-step `DigitalSession` engine with external analog-to-digital driver registration, exact femtosecond lookahead (`next_event_fs`), bounded delta-cycle stepping, and byte-identical VCD parity vs standalone `rustsim run` — powering `rusteda-ams` analog+digital co-simulation up to **5.44M digital events in `351.7 ms`** across both RTL and SDF-annotated routed gate netlists.
- **Deterministic Multi-Core Evaluation & Unified Suite CLI**: Evaluates wide combinational levels (`≥ 1,024` gates/level) deterministically across Rayon worker threads (`--threads 0` = all logical cores) and exposes the suite-wide `clap` 4 CLI contract (`--device <auto|cpu|gpu|metal|cuda>` defaulting to `auto` with safe CPU execution for event-driven simulation, `--format <text|json>`, `-q`/`--quiet`, `-v`/`--verbose`, `-V`/`--version`) plus actionable diagnostics when encountering unsupported SystemVerilog `interface`/`modport` declarations.

---

## Verified Benchmarks & Oracle Parity

All measurements come from live same-host Apple M6 black-box comparisons against **Icarus Verilog 13.0 (`iverilog` / `vvp`)** across all three open PDKs (Phase 9C & Phase 10 receipts in [RustEDA Benchmarks](https://lab-emi.github.io/RustEDA/benchmarks/phase10-pure-rust-campaign/)). All `RustSim` event-driven simulations run **100% CPU (`0% GPU`)**:

| Benchmark / Verification Gate | Compute / GPU | RustSim | Reference (`iverilog 13.0 / vvp`) | Result / Speedup |
| --- | --- | ---: | ---: | --- |
| **IHP SG13G2 gate-level sim** (`8,257` records, no SDF) | **CPU (0% GPU)** | **8,257 / 8,257 match** | `iverilog` + `vvp` | **2.32× wall** (`2.04×` sim) |
| **SKY130A gate-level sim** (`8,257` records, no SDF) | **CPU (0% GPU)** | **8,257 / 8,257 match** | `iverilog` + `vvp` | **2.46× wall** (`1.52×` sim) |
| **GF180MCU D gate-level sim** (`8,257` records, no SDF) | **CPU (0% GPU)** | **8,257 / 8,257 match** | `iverilog` + `vvp` | **1.48× wall** (`1.58×` sim) |
| **IEEE 1497 SDF verification suite** | **CPU (0% GPU)** | **14 / 14 PASS** | `6` functional + `8` timing-check mutants | **100% caught** |
| **Phase 10 3-PDK live campaign** (`15` routed chips) | **CPU (0% GPU)** | Native `rusteda flow` sim | `iverilog 13.0 / vvp` (`15/15 PASS`) | **0 false negatives** |
| **VCD → `RustSTA power` → `RustROAD ir-drop`** | **CPU (0% GPU)** | Deterministic VCD SHA-256 | Streams `O(1)` RAM (`1 fs` ticks) | **Closed native loop** |

---

## Architecture & Crate Graph

| Crate | Responsibility |
| --- | --- |
| [`rustsim-ir`](crates/rustsim-ir) | Dual-rail 4-state (`0`/`1`/`X`/`Z`) values, structural + testbench Verilog and Liberty readers, and exact `u64` femtosecond time types. |
| [`rustsim-sdf`](crates/rustsim-sdf) | IEEE 1497 SDF parser, hierarchy path resolution, exact decimal-scaled `min`/`typ`/`max` transition delays, and timing-check records. |
| [`rustsim-engine`](crates/rustsim-engine) | Elaboration, SDF delay/monitor binding, active/inactive/NBA/monitor event scheduling, deterministic Rayon level-parallel combinational evaluation (`≥ 1,024` gates/level), timing violation & X-injection monitors, and `O(1)` streaming VCD writer. |
| [`rustsim-cli`](crates/rustsim-cli) | Unified `clap` 4 `rustsim` binary (`run`) with global `--device <auto|cpu|gpu|metal|cuda>` (default `auto`), `--threads 0`, `--format <text|json>`, JSON vector stimulus mode, `rusteda.v1` JSON reports, resource caps, and 3-PDK oracle integration gates. |

See [Architecture](docs/architecture.md), [CLI Reference](docs/cli.md), and [Benchmarks](docs/benchmarks.md).

---

## Quick Start

```sh
# Build release CLI (Rust 1.100+, edition 2024)
cargo build --release -p rustsim-cli

# Post-route SDF-annotated simulation with streaming VCD output for RustSTA power (--device auto & --threads 0 default)
rustsim run --top tb --lib cells.lib --sdf routed.sdf --sdf-corner typ \
  --sdf-scope tb/dut --vcd activity.vcd --format json tb.v routed.v

# Drive vectors directly from JSON without writing a Verilog testbench
rustsim run --top dut --lib cells.lib --stimulus vectors.json --format json dut.v
```

Example JSON vector stimulus (`vectors.json`):

```json
{
  "vectors": [
    {"time_ps": 0, "drive": {"dut.a": "8'h9c", "dut.clk": 0}},
    {"time_ps": 10.125, "drive": {"dut.clk": 1}},
    {"time_fs": 11125, "expect": {"dut.q": "8'h9c"}}
  ]
}
```

Pipe the resulting VCD straight into `RustSTA` power analysis:

```sh
ruststa power -w ws --rev rev2 --lib cells.lib --vcd activity.vcd --vcd-scope tb/dut --format json
```

---

## Verification

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release -p rustsim-cli
cargo test --workspace --release -- --nocapture
```

## Honest Scope & Known Limits

- **Language subset**: Targets structural gate-level netlists (Liberty or vendor UDP models) and behavioral Verilog testbenches (`initial`, `always`, edge/delay controls, blocking/nonblocking assignments, `repeat`, `for`, `if`, `case`, tasks, `$display`, `$strobe`, `$finish`, `$fatal`, literal `$dumpfile`/`$dumpvars`/`$sdf_annotate`). For parameterized RTL `generate` constructs, elaborate/synthesize with `RustSys` first.
- **Deterministic reports**: `wall_ms` defaults to `0` in `--json` for byte-identical receipts; pass `--measure-wall` to capture elapsed time. Default resource caps (`100M` work items, `1 s` sim time, `10M` nodes/bits, `8 GiB` VCD, `10,000` delta cycles) are configurable via CLI flags.

## License

Apache-2.0 — see [LICENSE](LICENSE). External reference tools (`Icarus Verilog`) and foundry cell libraries retain their own licenses and are invoked strictly as black-box verification oracles.
