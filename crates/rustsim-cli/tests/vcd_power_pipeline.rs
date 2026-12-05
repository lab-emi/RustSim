#![deny(unsafe_code)]

mod common;

use common::{Scratch, pdks, report, success, workspace_binary};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::fs;

const NETLIST: &str = r"
module mapped(input a, output y, output z);
  sg13g2_inv_1 i0(.A(a), .Y(y));
  sg13g2_inv_1 i1(.A(a), .Y(z));
endmodule
";

const BENCH: &str = r"
`timescale 1ns/1ps
module tb;
  reg a=0;
  wire y, z;
  mapped dut(.a(a), .y(y), .z(z));
  initial begin
    #2.5 a=1; repeat(19) #5 a=~a;
    #2.5;
    if (y!==1 || z!==1) $fatal(1);
    $finish;
  end
endmodule
";

const CONSTRAINTS: &str = "\
set_input_transition 0.0186 [get_ports a]
set_load 0.001 [get_ports {y z}]
";

fn exact(got: &Value, want: f64, field: &str) {
    let got = got[field].as_f64().unwrap();
    assert!(
        got > 0.0 && (got - want).abs() <= want * 1e-8,
        "{field}: {got:.15e}, expected {want:.15e}"
    );
}

#[test]
fn rustsim_streams_deterministic_vcd_directly_into_ruststa_power() {
    let dir = Scratch::new("power");
    let [pdk, _, _] = pdks();
    let ruststa = workspace_binary("RUSTSIM_RUSTSTA", "RustSTA", "ruststa");
    let rusteda = workspace_binary("RUSTSIM_RUSTEDA", "RustEDA", "rusteda");
    let netlist = dir.write("mapped.v", NETLIST);
    let bench = dir.write("bench.v", BENCH);
    let sdc = dir.write("constraints.sdc", CONSTRAINTS);
    let workspace = dir.path().join("power-workspace");
    success(dir.command(&rusteda).arg("init").arg("-w").arg(&workspace));
    success(
        dir.command(&rusteda)
            .args(["import", "--base-rev", "rev0", "-w"])
            .arg(&workspace)
            .arg("--lib")
            .arg(&pdk.library)
            .args(["--corner", "tt", "--netlist"])
            .arg(&netlist)
            .arg("--sdc")
            .arg(sdc),
    );

    let mut previous = None;
    for name in ["first.vcd", "second.vcd"] {
        let vcd = dir.path().join(name);
        let simulation = success(
            dir.rustsim()
                .args(["run", "--top", "tb", "--json", "--lib"])
                .arg(&pdk.library)
                .arg("--vcd")
                .arg(&vcd)
                .arg(&bench)
                .arg(&netlist),
        );
        let simulation_report = report(&simulation, 0);
        let bytes = fs::read(&vcd).unwrap();
        assert_eq!(simulation_report["vcd_bytes"], bytes.len());
        assert_eq!(simulation_report["sim_time_ps"], 100000);
        let mut sha = String::new();
        for byte in Sha256::digest(&bytes) {
            write!(sha, "{byte:02x}").unwrap();
        }
        if let Some((previous_hash, previous_json)) = &previous {
            assert_eq!(&sha, previous_hash);
            assert_eq!(&simulation.stdout, previous_json);
            continue;
        }
        previous = Some((sha.clone(), simulation.stdout));
        let power = success(
            dir.command(&ruststa)
                .args(["power", "-w"])
                .arg(&workspace)
                .args([
                    "--corner",
                    "tt",
                    "--format",
                    "json",
                    "--threads",
                    "1",
                    "--lib",
                ])
                .arg(&pdk.library)
                .args(["--vcd-scope", "tb/dut", "--vcd"])
                .arg(vcd),
        );
        let result: Value = serde_json::from_slice(&power.stdout).unwrap();
        assert_eq!(result["schema"], "rusteda.v1");
        assert_eq!(result["ok"], true);
        assert_eq!(result["activity_source"], "vcd");
        assert_eq!(result["annotated_nets"], 3);
        assert!(
            power.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&power.stderr)
        );

        // Each output has ten rises and ten falls in 100 ns, with a 1 fF load.
        // The input slew and load are the first grid point of the IHP energy LUTs.
        let rate_per_edge = 100_000_000.0;
        exact(
            &result,
            2.0 * rate_per_edge * 0.001e-12 * 1.2_f64.powi(2),
            "total_switching_w",
        );
        exact(
            &result,
            2.0 * rate_per_edge * (0.00151837 + 0.00154942) * 1e-12,
            "total_internal_w",
        );
        exact(&result, (82.469 + 43.5374) * 1e-12, "total_leakage_w");
        eprintln!(
            "IHP VCD to ruststa: 3 annotated nets; switching {} W, internal {} W, leakage {} W; SHA-256 {sha}",
            result["total_switching_w"], result["total_internal_w"], result["total_leakage_w"]
        );
    }
}
