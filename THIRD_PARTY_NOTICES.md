# RustSim third-party notices

Project code is covered by the [Apache License 2.0](LICENSES/Apache-2.0.txt).
Retain [NOTICE](NOTICE) and all applicable upstream notices with copies.
Dependencies and external inputs keep their own terms.

## Simulation fixtures

[The Icarus comparison harness](crates/rustsim-cli/tests/iverilog_oracle.rs)
is project test code. It invokes an external Icarus Verilog installation
for comparisons. Preserve the [input identities](third-party/inputs.csv)
when reproducing this check. Four-state stimulus and expected test behavior
are specific to those cases.

Standard-cell models, SDF data and simulator outputs from other designs
require their providers' terms. Keep them out of release assets unless their
provenance and distribution scope have been verified. IEEE 1497 is a format
reference.
