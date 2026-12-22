<p align="center">
  <img src="docs/assets/rustsim-wordmark.svg" alt="RustSim" width="360">
</p>

# RustSim

Digital simulation, implemented in Rust. Run four-state events, annotate SDF delays and record VCD traces.

[Documentation](docs/index.md) · [RustEDA](https://github.com/lab-emi/RustEDA) · [License](LICENSE)

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/assets/rustsim-banner.svg">
  <img src="docs/assets/rustsim-banner.gif" alt="RustSim workflow for digital simulation" width="1200">
</picture>

## What it does

RustSim runs event-driven digital simulations. Use it to inspect a reset sequence,
follow a signal through a mapped circuit or check whether an annotated delay changes
behavior. Four-state values distinguish a known logic level from an unknown or
high-impedance driver. A waveform can help locate the first cycle where the observed
behavior departs from the testbench.

## Try it

From this repository, use the pinned Rust toolchain. This command builds the CLI and
shows the available inputs without installing a PDK.

```console
$ cargo run --locked --release --bin rustsim -- run --help
```

Find the arguments for the top module, input files and simulation limits. Begin with
a clock, a reset and an assertion about the first state after reset. Put a time
bound on the test so a missing event produces a useful failure.

## Use it with other tools

Use a Verilog testbench and matching cell models for the selected process. Annotate
supported delays with SDF and record activity as VCD for a waveform viewer or a
power analysis in RustSTA. Keep timescales and hierarchical names consistent. For
mixed-signal work, inspect the bridge thresholds and event order at the boundary.

## How it is checked

Contract tests exercise event ordering, unknown values and resource limits. Timing
tests check pulse behavior and delay annotation. Compare the trace with Icarus
Verilog on the same stimulus. Inspect the first divergent event before comparing
runtime. Some integration tests need installed PDK libraries and companion
executables.

See the [CLI guide](docs/cli.md) for details.

## Results

<!-- facts:RustSim -->
The mixed-signal bridge case recorded 3.82% idle overhead and 11.11% active overhead. A separate stress workload processed 5,440,063 events in 357.5 ms. These are measurements of the combined simulator and bridge.
<!-- /facts:RustSim -->

## Limits

Language and timing annotation support is limited to the documented subset. An
unannotated path can change the outcome of a timing-sensitive test. Passing a finite
stimulus leaves unexercised states open. Keep simulation and formal equivalence as
separate checks.

## Acknowledgements

Icarus Verilog and vvp serve as external references. The SDF reader implements a subset of IEEE 1497.

## Contribute and license

Include the testbench, timescale, failing cycle and a small waveform or trace with
the expected transitions. Sign off contributions with `git commit -s`. See the
[Apache license](LICENSE), [project notice](NOTICE) and [third-party
notices](THIRD_PARTY_NOTICES.md).
