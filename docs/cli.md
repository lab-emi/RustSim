---
title: RustSim CLI Reference
description: Command-line usage, Liberty/UDP/SDF flags, JSON stimulus format, VCD output, resource caps, and exit codes for rustsim.
---

# CLI Reference

## `rustsim run`

```sh
rustsim run \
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
