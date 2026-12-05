# RustSim

RustSim is the Phase 9C RustEDA gate-level simulator. It runs structural Verilog from RustSys or other netlist writers with four-state logic, behavioral testbenches, SDF back-annotation, and streaming VCD output for RustSTA. The workspace uses Rust 1.100.0 and edition 2024 under Apache-2.0.

## Run a simulation

```sh
cargo build --release -p rustsim-cli
rustsim run --top tb --lib cells.lib --sdf routed.sdf --sdf-corner typ \
  --sdf-scope tb/dut --vcd activity.vcd --json tb.v routed.v
```

Supply `--lib` once per Liberty library. If a Verilog module and a Liberty cell share a name, RustSim uses the Verilog module. Liberty instances should use named pins because the Liberty pin order can differ from the vendor's Verilog port order. Vendor Verilog models can be supplied with their UDP definitions in place of Liberty. Use `--define FUNCTIONAL` or other model-specific macros where applicable. SKY130A functional models also accept `--define UNIT_DELAY=`.

The reader handles named and positional structural connections, packed vectors, scalar and indexed part selects, unpacked register arrays, parameters, primitives, continuous assignments, and procedural testbenches. Testbenches can use `initial`, `always`, edge and delay controls, blocking and nonblocking assignments, `repeat`, `for`, `if`, `case`, and tasks. Common system tasks include `$display`, `$write`, `$strobe`, `$finish`, and `$fatal`. Literal `$dumpfile`, `$dumpvars`, and `$sdf_annotate` calls are recognized in unconditional time-zero statements of the top testbench. Use elaborated Verilog for parameterized generate constructs and other synthesis-language features outside this subset.

## Drive vectors without a Verilog testbench

```json
{
  "vectors": [
    {"time_ps": 0, "drive": {"dut.a": "8'h9c", "dut.clk": 0}},
    {"time_ps": 10.125, "drive": {"dut.clk": 1}},
    {"time_fs": 11125, "expect": {"dut.q": "8'h9c"}}
  ]
}
```

```sh
rustsim run --top dut --lib cells.lib --stimulus vectors.json --json dut.v
```

Each vector supplies one of `time_ps` or `time_fs`. Values may be JSON integers, booleans, four-state bit strings, or Verilog literals. Drives execute in the active region. Expectations use exact four-state equality after all scheduled regions at that timestamp settle.

## Timing, traces, and limits

- Simulation time is an unsigned integer in femtoseconds. The SDF reader scales decimal values exactly, and an omitted corner value preserves the existing delay. Cell paths use inertial delay. Interconnect and port annotations use transport delay. Verilog `specify` path delays and SDF `IOPATH`, `INTERCONNECT`, and `PORT` entries can address individual packed bits. [IEEE 1497 SDF](https://standards.ieee.org/ieee/1497/2235/)
- Active, inactive, nonblocking assignment, and monitor regions settle at each timestamp. Combinational gates are scheduled in level order and sequential outputs commit after sampling. SDF timing checks include `SETUP`, `HOLD`, `SETUPHOLD`, `RECOVERY`, `REMOVAL`, `RECREM`, `WIDTH`, and `PERIOD`. A timing report records the hierarchy, pin, clock edge, signed margin, and exact timestamps. `--no-x-on-violation` keeps the report and disables X injection.
- VCD uses `1fs` ticks and writes each settled timestamp through a bounded buffer. Trace memory depends on the traced signals and is constant with respect to the number of cycles. Use `ruststa power --vcd activity.vcd --vcd-scope tb/dut` with the workspace revision containing the mapped design.
- Default limits are 100 million processed work items, one second of simulated time, 10 million elaboration nodes and storage bits, 8 GiB of VCD, and 10,000 delta cycles at one timestamp. The CLI exposes `--max-events`, `--max-time-ps`, `--max-nodes`, `--max-vcd-bytes`, and `--max-delta-cycles`.
- `--json` writes one `rusteda.v1` report to stdout and sends testbench text to stderr. `sim_time_fs` and `sim_time_ps` carry the exact duration. `wall_ms` defaults to zero for byte-identical reports. Add `--measure-wall` to record elapsed time.
- Exit status `0` means pass, `1` means an assertion or timing failure, and `2` means an input, I/O, or resource-limit error.

## Crates

| Crate | Responsibility |
| --- | --- |
| [rustsim-ir](crates/rustsim-ir) | Dual-rail values, Verilog and Liberty readers, exact time |
| [rustsim-sdf](crates/rustsim-sdf) | SDF syntax, hierarchy paths, transition delays, timing-check data |
| [rustsim-engine](crates/rustsim-engine) | Elaboration, SDF binding, event execution, timing monitors, VCD |
| [rustsim-cli](crates/rustsim-cli) | CLI, vector input, JSON reports, integration gates |

## Verify

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release -p rustsim-cli
cargo test --workspace --release -- --nocapture
```

The release suite requires live Icarus Verilog binaries and the IHP SG13G2, SKY130A, and GF180MCU D installations. The power test uses the sibling `rusteda` release binary to import its fixture and `ruststa power` to analyze the VCD. Tests accept `RUSTSIM_IVERILOG`, `RUSTSIM_VVP`, `RUSTSIM_PDK_ROOT`, `RUSTSIM_RUSTEDA`, and `RUSTSIM_RUSTSTA` path overrides. Benchmarks report the median of five measurements per PDK for compile plus run and for simulation alone. The foundry SRAM oracle runs with Icarus specify disabled because its indexed path declarations fail Icarus elaboration. RustSim's SRAM test also checks the 45 ns specify delay.
