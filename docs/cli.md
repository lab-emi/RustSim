---
title: RustSim CLI Reference
description: Command-line usage, Liberty/UDP/SDF flags, JSON stimulus format, VCD output, resource caps, and exit codes for rustsim.
---

# CLI Reference

## Global Options

Accepted before or after `run`:

- `--device <auto|cpu|gpu|metal|cuda>` (default: `auto`, honoring `$RUSTEDA_DEVICE`): event-driven simulation executes deterministically on CPU via `rusteda-compute` and reports the device decision under `--verbose` / `--format json`.
- `--threads <N>` (default: `0` = all logical cores): worker thread budget for deterministic Rayon level-parallel combinational evaluation (`≥ 1,024` gates/level).
- `--format <text|json>` (`--json` alias), `-q`/`--quiet`, `-v`/`--verbose`, `-V`/`--version`.

## `rustsim run`

```sh
rustsim [--device auto|cpu|gpu|metal|cuda] [--threads 0] [--format text|json] run \
  --top <TOP_MODULE> \
  [--lib <cells.lib> ...] \
  [--define <MACRO[=VAL]> ...] \
  [--sdf <routed.sdf> --sdf-corner <min|typ|max> --sdf-scope <tb/dut>] \
  [--stimulus <vectors.json>] \
  [--vcd <activity.vcd>] \
  [--no-x-on-violation] \
  [--json] [--measure-wall] \
  <verilog_files...>
```

Note: SystemVerilog `interface`/`modport` declarations are outside the direct gate-level simulator subset and emit an actionable diagnostic directing users to flatten interface ports or elaborate with `rustsys` first.

### Resource Caps

| Flag | Default | Purpose |
| --- | ---: | --- |
| `--max-events` | `100,000,000` | Caps processed event-queue work items |
| `--max-time-ps` | `1,000,000,000,000` (`1 s`) | Caps simulated time horizon |
| `--max-nodes` | `10,000,000` | Caps elaborated nodes and storage bits |
| `--max-vcd-bytes` | `8 GiB` | Bounds streaming VCD file size |
| `--max-delta-cycles` | `10,000` | Detects zero-delay combinational oscillation loops |

### Exit Codes

- **`0`**: Simulation completed with zero assertion and zero timing-check failures.
- **`1`**: Testbench `$fatal`, stimulus expectation mismatch, or SDF timing-check violation.
- **`2`**: Input parse error, I/O error, or resource-limit exhaustion.
