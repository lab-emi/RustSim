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

## Scope

<!-- facts:RustSim -->
The mixed-signal bridge case recorded 3.82% idle overhead and 11.11% active overhead. A separate stress workload processed 5,440,063 events in 357.5 ms. These are measurements of the combined simulator and bridge.
<!-- /facts:RustSim -->

Inspect unsupported constructs and validate the timing models against a separate simulator.

## Quick start

Build the command-line tool from a recursive checkout and inspect its
supported options before selecting a backend or process.

```sh
cargo build --locked --release --bin rustsim
target/release/rustsim --help
```

## Documentation

- [CLI guide](docs/cli.md)
- [Architecture](docs/architecture.md)
- [Benchmarks](docs/benchmarks.md)

## Acknowledgments

Icarus Verilog and vvp serve as external references. The SDF reader implements a subset of IEEE 1497.

## License

See the [Apache license](LICENSE), [project notice](NOTICE) and
[third-party notices](THIRD_PARTY_NOTICES.md).
