#![deny(unsafe_code)]

mod common;

use common::{Scratch, report, success};
use std::fs;

#[test]
fn resource_exhaustion_is_coded_and_never_overshoots_vcd_limit() {
    let dir = Scratch::new("limits");
    let source = dir.write(
        "loop.v",
        r"
`timescale 1ns/1ps
module tb;
  reg en=0;
  wire a;
  assign a=en ? ~a : 1'b0;
  initial #1 en=1;
endmodule
",
    );
    let run = || {
        let mut command = dir.rustsim();
        command.args(["run", "--top", "tb", "--json"]).arg(&source);
        command
    };
    for (flag, value, code) in [
        ("--max-delta-cycles", "16", "DELTA_LIMIT"),
        ("--max-events", "8", "EVENT_LIMIT"),
        ("--max-time-ps", "500", "TIME_LIMIT"),
        ("--max-nodes", "1", "NODE_LIMIT"),
    ] {
        let output = run().args([flag, value]).output().unwrap();
        assert_eq!(report(&output, 2)["error"]["code"], code);
    }

    dir.write(
        "loop.v",
        r"
`timescale 1ns/1ps
module tb;
  reg clk=0;
  always #1 clk=~clk;
  initial #400 $finish;
endmodule
",
    );
    let vcd = dir.path().join("bounded.vcd");
    let output = run()
        .args(["--max-vcd-bytes", "340", "--vcd"])
        .arg(&vcd)
        .output()
        .unwrap();
    let report = report(&output, 2);
    assert_eq!(report["error"]["code"], "VCD_LIMIT");
    assert!(fs::metadata(vcd).unwrap().len() <= 340);
}

#[test]
fn nba_inactive_monitor_and_task_ordering() {
    let dir = Scratch::new("regions");
    let source = dir.write(
        "regions.v",
        r#"
`timescale 1ns/1ps
module tb;
  reg clk=0, a=0;
  reg [7:0] q=0;
  reg [7:0] sampled=0;
  reg [7:0] mem [0:7];
  integer i;
  always @(posedge clk) begin q<=q+1; mem[i]<=q+2; end
  task sample(input integer address, output reg [7:0] value);
    @(negedge clk);
    value=mem[address];
  endtask
  initial begin
    i=4;
    #1 clk=1;
    #0;
    if (q!==0) $fatal(1,"NBA occurred in the inactive region");
    $strobe("monitor q=%0d",q);
    i=5;
    #1 clk=0;
  end
  initial begin
    sample(4,sampled);
    if(sampled!==2 || mem[5]!==8'hxx || q!==1) $fatal(1,"NBA capture or task output");
    #1 a=1;
    wait(a);
    $finish;
  end
endmodule
"#,
    );
    let output = success(
        dir.rustsim()
            .args(["run", "--top", "tb", "--json"])
            .arg(source),
    );
    report(&output, 0);
    assert_eq!(String::from_utf8(output.stderr).unwrap(), "monitor q=1\n");
}

#[test]
fn liberty_latch_transparency_and_behavioral_latch_agree() {
    let dir = Scratch::new("latch");
    let lib = dir.write(
        "latch.lib",
        r#"
library (example) {
  cell (LAT) {
    latch (IQ, IQN) { enable : "G"; data_in : "D"; clear : "!RN"; }
    pin (G) { direction : input; }
    pin (D) { direction : input; }
    pin (RN) { direction : input; }
    pin (Q) { direction : output; function : "IQ"; }
    pin (QN) { direction : output; function : "IQN"; }
  }
}"#,
    );
    let source = dir.write(
        "latch.v",
        r#"
`timescale 1ns/1ps
module tb;
  reg g=0, rn=0, d=0;
  reg behavioral;
  wire q, qn;
  LAT model(.G(g),.RN(rn),.D(d),.Q(q),.QN(qn));
  always_latch begin
    if(!rn) behavioral=0;
    else if(g) behavioral=d;
  end
  task check(input expected);
    #1;
    if(q!==expected || qn!==~expected || behavioral!==expected)
      $fatal(1,"latch q=%b qn=%b behavioral=%b expected=%b",q,qn,behavioral,expected);
  endtask
  initial begin
    check(0); rn=1; d=1; check(0);
    g=1; check(1); d=0; check(0);
    g=0; d=1; check(0);
    g=1; check(1); rn=0; check(0);
    $finish;
  end
endmodule"#,
    );
    let output = success(
        dir.rustsim()
            .args(["run", "--top", "tb", "--json", "--lib"])
            .arg(lib)
            .arg(source),
    );
    report(&output, 0);
}

#[test]
fn unified_cli_options_device_scheduling_and_sv_interface_diagnostics() {
    let dir = Scratch::new("cli-unified");
    let source = dir.write(
        "simple.v",
        r#"
`timescale 1ns/1ps
module tb;
  reg a = 0;
  wire y;
  assign y = ~a;
  initial begin
    #1 a = 1;
    #1 if (y !== 0) $fatal(1, "bad y");
    $finish;
  end
endmodule
"#,
    );

    // --version / -V and --help
    let ver = success(dir.rustsim().arg("-V"));
    assert!(
        String::from_utf8_lossy(&ver.stdout).starts_with("rustsim "),
        "{:?}",
        ver.stdout
    );
    let help = success(dir.rustsim().arg("--help"));
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("Getting Started:"), "{help_text}");
    assert!(help_text.contains("--device"), "{help_text}");
    assert!(help_text.contains("--threads"), "{help_text}");
    assert!(help_text.contains("--format"), "{help_text}");

    // Global options work both before and after `run`
    let auto_out = success(
        dir.rustsim()
            .args([
                "--device",
                "auto",
                "--threads",
                "2",
                "--format",
                "json",
                "run",
                "--top",
                "tb",
            ])
            .arg(&source),
    );
    let auto_json = report(&auto_out, 0);
    assert_eq!(auto_json["device"], "cpu");
    assert_eq!(auto_json["device_requested"], "auto");
    assert_eq!(auto_json["device_decision"]["task"], "sim_level_eval");
    assert_eq!(
        auto_json["device_decision"]["reason"],
        "command_has_no_gpu_kernel"
    );
    // Non-verbose auto mode keeps stderr clean
    assert!(
        auto_out.stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&auto_out.stderr)
    );

    // Explicit --device metal cleanly falls back to CPU with diagnostic note
    let metal_out = success(
        dir.rustsim()
            .args(["run", "--top", "tb", "--device", "metal", "--json"])
            .arg(&source),
    );
    let metal_json = report(&metal_out, 0);
    assert_eq!(metal_json["device"], "cpu");
    assert_eq!(metal_json["device_requested"], "metal");
    assert!(
        metal_json["device_decision"]["reason"]
            .as_str()
            .unwrap()
            .contains("fallback_to_cpu"),
        "{metal_json}"
    );
    assert!(
        String::from_utf8_lossy(&metal_out.stderr).contains("falling back to cpu"),
        "{}",
        String::from_utf8_lossy(&metal_out.stderr)
    );

    // RUSTEDA_DEVICE env var works and --quiet suppresses fallback note
    let env_out = success(
        dir.rustsim()
            .env("RUSTEDA_DEVICE", "gpu")
            .args(["run", "--top", "tb", "--quiet", "--format", "json"])
            .arg(&source),
    );
    let env_json = report(&env_out, 0);
    assert_eq!(env_json["device"], "cpu");
    assert_eq!(env_json["device_requested"], "gpu");
    assert!(env_out.stderr.is_empty());

    // Verbose text mode prints device scheduling note
    let verb_out = success(
        dir.rustsim()
            .args(["run", "--top", "tb", "--device", "auto", "-v"])
            .arg(&source),
    );
    let verb_err = String::from_utf8_lossy(&verb_out.stderr);
    assert!(verb_err.contains("PASS"), "{verb_err}");
    assert!(verb_err.contains("device=cpu"), "{verb_err}");

    // Actionable SystemVerilog interface/modport error message
    let sv = dir.write(
        "iface.sv",
        r#"
module dut(input logic clk, bus_if.master bus);
  assign bus.valid = clk;
endmodule
"#,
    );
    let sv_out = dir
        .rustsim()
        .args(["run", "--top", "dut", "--format", "json"])
        .arg(&sv)
        .output()
        .unwrap();
    let sv_json = report(&sv_out, 2);
    assert_eq!(sv_json["error"]["code"], "VERILOG_SYNTAX");
    let msg = sv_json["error"]["message"].as_str().unwrap();
    assert!(
        msg.contains("interface") && msg.contains("modport") && msg.contains("rustsys"),
        "expected actionable SV diagnostic, got: {msg}"
    );
}
