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
