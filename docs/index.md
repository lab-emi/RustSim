---
title: RustSim
description: "Run four-state events, annotate SDF delays and record VCD traces."
---

# RustSim

Run four-state events, annotate SDF delays and record VCD traces. Inspect unsupported constructs and validate the timing models against a separate simulator.

## Scope

<!-- facts:RustSim -->
The mixed-signal bridge case recorded 3.82% idle overhead and 11.11% active overhead. A separate stress workload processed 5,440,063 events in 357.5 ms. These are measurements of the combined simulator and bridge.
<!-- /facts:RustSim -->

## Read the guides

- [CLI guide](cli.md)
- [Architecture](architecture.md)
- [Benchmarks](benchmarks.md)

## Acknowledgments

Icarus Verilog and vvp serve as external references. The SDF reader implements a subset of IEEE 1497.
