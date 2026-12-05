#![deny(unsafe_code)]

mod common;

use common::{Scratch, pdks, report};
use std::fs;

#[test]
fn gf180_65ns_clock_tree_requires_propagation_delays() {
    let dir = Scratch::new("cts");
    let [_, _, pdk] = pdks();
    let source = dir.write(
        "cts.v",
        format!(
            r#"
`timescale 1ns/1ps
module shift(input clk, rn, d, output q1, q2);
wire c1, c2;
{buf} clkbuf1(.{i}(clk), .{o}(c1));
{buf} clkbuf2(.{i}(c1), .{o}(c2));
{ff} ff1(.RN(rn), .CLK(c1), .D(d), .Q(q1));
{ff} ff2(.RN(rn), .CLK(c2), .D(q1), .Q(q2));
endmodule
module tb;
reg clk=0, rn=0, d=0;
wire q1, q2;
shift dut(.clk(clk), .rn(rn), .d(d), .q1(q1), .q2(q2));
always #32.5 clk=~clk;
initial begin
  #10 rn=1; d=1;
  #35;
  if (q1!==1 || q2!==0) $fatal(1,"dut.ff2.Q expected 0 after first 65 ns cycle edge, got %b",q2);
  #65;
  if (q1!==1 || q2!==1) $fatal(1,"dut.ff2.Q expected 1 after second edge, got %b",q2);
  $finish;
end
endmodule"#,
            buf = pdk.buffer,
            i = pdk.buffer_input,
            o = pdk.buffer_output,
            ff = pdk.flop
        ),
    );
    let sdf = dir.write(
        "cts.sdf",
        format!(
            r#"
(DELAYFILE (SDFVERSION "3.0") (DESIGN "shift") (DIVIDER /) (TIMESCALE 1 ns)
 (CELL (CELLTYPE "shift") (INSTANCE)
  (DELAY (ABSOLUTE
    (INTERCONNECT clkbuf2/{o} ff2/CLK (0.1:0.2:0.3) (0.1:0.2:0.3))
    (INTERCONNECT ff1/Q ff2/D (0.1:0.2:0.3) (0.1:0.2:0.3)))))
 (CELL (CELLTYPE "{buf}") (INSTANCE clkbuf1)
  (DELAY (ABSOLUTE (IOPATH {i} {o} (0.4:0.6:0.8) (0.4:0.6:0.8)))))
 (CELL (CELLTYPE "{buf}") (INSTANCE clkbuf2)
  (DELAY (ABSOLUTE (IOPATH {i} {o} (0.4:0.6:0.8) (0.4:0.6:0.8)))))
 (CELL (CELLTYPE "{ff}") (INSTANCE ff1)
  (DELAY (ABSOLUTE
   (COND "setup clock" (RN == 1'b1) (IOPATH (posedge CLK) Q (3:4:5) (3:4:5)))
   (CONDELSE (IOPATH (posedge CLK) Q (1:1:1) (1:1:1)))
   (PORT D (0.1:0.25:0.5))))
  (TIMINGCHECK (SETUPHOLD D (posedge CLK) (0.1) (0.1))))
 (CELL (CELLTYPE "{ff}") (INSTANCE ff2)
  (DELAY (ABSOLUTE (IOPATH (posedge CLK) Q (3:4:5) (3:4:5))))
  (TIMINGCHECK (SETUP q_unused (posedge CLK) (0.2))))
)"#,
            buf = pdk.buffer,
            i = pdk.buffer_input,
            o = pdk.buffer_output,
            ff = pdk.flop
        )
        .replace("q_unused", "D"),
    );
    let run = || {
        let mut command = dir.rustsim();
        command
            .args(["run", "--top", "tb", "--json", "--lib"])
            .arg(&pdk.library)
            .arg(&source);
        command
    };
    let zero = run().output().unwrap();
    let failure = report(&zero, 1);
    assert_eq!(failure["sim_time_ps"], 45000);
    assert_eq!(failure["assertions_failed"], 1);
    assert_eq!(failure["assertions"][0]["instance"], "tb");
    assert!(
        failure["assertions"][0]["message"]
            .as_str()
            .unwrap()
            .contains("dut.ff2.Q expected 0")
    );

    for (corner, q1_edge) in [
        ("min", 35_900_000),
        ("typ", 37_100_000),
        ("max", 38_300_000),
    ] {
        let vcd = dir.path().join(format!("{corner}.vcd"));
        let output = run()
            .arg("--sdf")
            .arg(&sdf)
            .args(["--sdf-scope", "tb/dut", "--sdf-corner", corner, "--vcd"])
            .arg(&vcd)
            .output()
            .unwrap();
        let annotated = report(&output, 0);
        assert_eq!(annotated["sim_time_ps"], 110000);
        assert_eq!(annotated["timing_violations"], serde_json::json!([]));
        assert!(
            fs::read_to_string(vcd)
                .unwrap()
                .lines()
                .any(|line| line == format!("#{q1_edge}")),
            "{corner}"
        );
    }
    eprintln!(
        "GF180MCU D, 65 ns clock: zero-delay ff2.Q failure at 45 ns; SDF min/typ/max pass through 110 ns"
    );
}

const CELLS: &str = r#"
library (test) {
  cell (BUF) {
    pin (A) { direction : input; }
    pin (Y) { direction : output; function : "A"; }
  }
  cell (FF) {
    ff (IQ, IQN) { clocked_on : "CLK"; next_state : "D"; clear : "!RN"; }
    pin (CLK) { direction : input; }
    pin (D) { direction : input; }
    pin (RN) { direction : input; }
    pin (Q) { direction : output; function : "IQ"; }
  }
}"#;

const FUNCTIONAL: &str = r"
`timescale 1ns/1ps
module dut(input clk, we, input [5:0] addr, input [31:0] d,
           input a, b, output low, high, inv, output [31:0] q, output [1:0] lane, output uncertain);
  reg mystery;
  reg [31:0] mem [0:63];
  always @(posedge clk) if (we) mem[addr] <= d;
  assign q=mem[addr];
  assign low=1'b0;
  assign high=1'b1;
  assign inv=~a;
  assign lane={a,b};
  assign uncertain=mystery & b;
endmodule";

const VECTORS: &str = r#"{"vectors":[
{"time_ps":0,"drive":{"clk":0,"we":1,"addr":33,"d":"32'had1234ef","a":1,"b":0}},
{"time_ps":2000,"drive":{"clk":1}},
{"time_ps":12000.125,"expect":{"dut.low":0,"dut.high":1,"dut.inv":0,"dut.q":"32'had1234ef","dut.lane":"10","dut.uncertain":0}},
{"time_ps":13000,"drive":{"b":1},"expect":{"dut.uncertain":"x"}}
]}"#;

#[test]
fn functional_and_timing_fault_matrix_detects_every_fault_at_the_expected_location() {
    let dir = Scratch::new("faults");
    let source = dir.write("dut.v", FUNCTIONAL);
    let vectors = dir.write("vectors.json", VECTORS);
    let functional = || {
        let mut command = dir.rustsim();
        command
            .args(["run", "--top", "dut", "--json", "--stimulus"])
            .arg(&vectors)
            .arg(&source);
        command
    };
    report(&functional().output().unwrap(), 0);
    let mut caught = 0;
    for (old, fault, pin) in [
        ("low=1'b0", "low=1'b1", "dut.low"),
        ("high=1'b1", "high=1'b0", "dut.high"),
        ("inv=~a", "inv=a", "dut.inv"),
        ("if (we)", "if (!we)", "dut.q"),
        ("lane={a,b}", "lane={b,a}", "dut.lane"),
        (
            "uncertain=mystery & b",
            "uncertain=mystery | b",
            "dut.uncertain",
        ),
    ] {
        dir.write("dut.v", FUNCTIONAL.replace(old, fault));
        let result = report(&functional().output().unwrap(), 1);
        let assertion = &result["assertions"][0];
        assert_eq!(assertion["instance"], "dut", "{pin}");
        assert_eq!(assertion["signal"], pin);
        assert_eq!(assertion["time_fs"], 12_000_125, "{pin}");
        caught += 1;
    }

    let cells = dir.write("cells.lib", CELLS);
    let timing = dir.path().join("timing.sdf");
    let run = || {
        let mut command = dir.rustsim();
        command
            .args(["run", "--top", "tb", "--json", "--lib"])
            .arg(&cells)
            .arg("--sdf")
            .arg(&timing)
            .arg(&source);
        command
    };
    let make_design = |body: &str| {
        format!(
            r#"
`timescale 1ns/1ps
module tb;
reg clk=0, rn=0, data=0;
wire d, q;
BUF path(.A(data), .Y(d));
FF ff(.CLK(clk), .D(d), .RN(rn), .Q(q));
initial begin {body} #1; $display("q=%b",q); $finish; end
endmodule"#
        )
    };
    let make_sdf = |check: &str, path_delay| {
        format!(
            r#"
(DELAYFILE (SDFVERSION "3.0") (TIMESCALE 1ns)
(CELL (CELLTYPE "FF") (INSTANCE ff) (TIMINGCHECK {check}))
(CELL (CELLTYPE "BUF") (INSTANCE path) (DELAY (ABSOLUTE (IOPATH A Y ({path_delay}) ({path_delay})))))
)"#
        )
    };
    dir.write(
        "dut.v",
        make_design("#2 rn=1; #5 data=1; #3 clk=1; #10 clk=0;"),
    );
    dir.write("timing.sdf", make_sdf("(SETUPHOLD D (posedge CLK) (2) (2)) (RECREM (posedge RN) (posedge CLK) (2) (2)) (WIDTH (posedge CLK) (2))", 0));
    report(&run().output().unwrap(), 0);

    for (check, body, path_delay, kind, pin, time_ns, edge_ns) in [
        (
            "(SETUP D (posedge CLK) (2))",
            "#2 rn=1; #5 data=1; #3 clk=1;",
            2,
            "SETUP",
            "D",
            10,
            10,
        ),
        (
            "(HOLD D (posedge CLK) (2))",
            "#2 rn=1; #8 clk=1; #1 data=1;",
            0,
            "HOLD",
            "D",
            11,
            10,
        ),
        (
            "(RECOVERY (posedge RN) (posedge CLK) (2))",
            "#9 rn=1; #1 clk=1;",
            0,
            "RECOVERY",
            "RN",
            10,
            10,
        ),
        (
            "(REMOVAL (posedge RN) (posedge CLK) (2))",
            "#10 clk=1; #1 rn=1;",
            0,
            "REMOVAL",
            "RN",
            11,
            10,
        ),
        (
            "(WIDTH (posedge CLK) (2))",
            "#2 rn=1; #8 clk=1; #1 clk=0;",
            0,
            "WIDTH",
            "CLK",
            11,
            10,
        ),
        (
            "(WIDTH (negedge CLK) (2))",
            "#2 rn=1; #8 clk=1; #10 clk=0; #1 clk=1;",
            0,
            "WIDTH",
            "CLK",
            21,
            20,
        ),
        (
            "(SETUPHOLD (COND RN (posedge D)) (posedge CLK) (2) (2))",
            "#2 rn=1; #5 data=1; #3 clk=1;",
            2,
            "SETUP",
            "D",
            10,
            10,
        ),
        (
            "(RECREM (posedge RN) (posedge CLK) (2) (2))",
            "#10 clk=1; #1 rn=1;",
            0,
            "REMOVAL",
            "RN",
            11,
            10,
        ),
    ] {
        dir.write("dut.v", make_design(body));
        dir.write("timing.sdf", make_sdf(check, path_delay));
        let output = run().output().unwrap();
        let result = report(&output, 1);
        assert_eq!(result["assertions_failed"], 0);
        let violations = result["timing_violations"].as_array().unwrap();
        assert_eq!(violations.len(), 1, "{check}: {violations:?}");
        let record = &violations[0];
        assert_eq!(record["kind"], kind);
        assert_eq!(record["instance"], "tb.ff");
        assert_eq!(record["pin"], pin);
        assert_eq!(
            record["edge"],
            if kind == "WIDTH" && time_ns == 21 {
                "negedge"
            } else {
                "posedge"
            }
        );
        assert_eq!(record["time_fs"], time_ns * 1_000_000);
        assert_eq!(record["clock_edge_fs"], edge_ns * 1_000_000);
        assert_eq!(record["margin_fs"], -1_000_000);
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("q=x"),
            "{check}: {:?}",
            output.stderr
        );
        if kind == "HOLD" {
            let diagnostic = run().arg("--no-x-on-violation").output().unwrap();
            assert_eq!(
                report(&diagnostic, 1)["timing_violations"],
                result["timing_violations"]
            );
            assert!(String::from_utf8_lossy(&diagnostic.stderr).contains("q=0"));
        }
        caught += 1;
    }
    assert_eq!(caught, 14);
    eprintln!("SDF/functional fault gate: {caught}/14 caught, 0 false passes, baseline passes");
}

#[test]
fn startup_tasks_annotate_indexed_ports_and_write_the_requested_scope() {
    let dir = Scratch::new("indexed");
    let verilog = dir.write(
        "input.v",
        r#"
`timescale 1ps/1fs
module sliced(input [0:2] A, output [0:2] Z);
  assign Z = A;
  specify (A => Z) = 1; endspecify
endmodule
module tb;
  reg [0:2] a=0;
  wire [0:2] z;
  sliced dut(.A(a), .Z(z));
  initial begin
    $sdf_annotate("bus.sdf", dut, , , "MAXIMUM");
    $dumpfile("scope.vcd");
    $dumpvars(1, dut);
    #10 a=3'b101;
    #0.9;
    if (z!==3'b000) $fatal(1,"early z %b",z);
    #0.2;
    if (z!==3'b001) $fatal(1,"unannotated bit %b",z);
    #3.8;
    if (z!==3'b001) $fatal(1,"early annotated bit %b",z);
    #0.2;
    if (z!==3'b101) $fatal(1,"late annotated bit %b",z);
    $finish;
  end
endmodule"#,
    );
    dir.write(
        "bus.sdf",
        r#"
(DELAYFILE (SDFVERSION "3.0") (TIMESCALE 1 ps) (DIVIDER /)
 (CELL (CELLTYPE "sliced") (INSTANCE)
  (DELAY (ABSOLUTE (PORT A[0] (0.5:1:2)) (IOPATH A[0] Z[0] (1:2:3))))))
"#,
    );
    let output = dir
        .rustsim()
        .args(["run", "--top", "tb", "--json"])
        .arg(verilog)
        .output()
        .unwrap();
    let result = report(&output, 0);
    assert_eq!(result["sim_time_fs"], 15100);
    let trace = fs::read_to_string(dir.path().join("scope.vcd")).unwrap();
    assert!(trace.contains("$scope module dut $end"));
    assert!(trace.contains(" Z [0:2] $end"));
    assert!(!trace.contains(" a [0:2] $end"));
    assert!(trace.lines().any(|line| line == "#15000"));
}

#[test]
fn short_pulses_are_rejected_by_iopath_and_propagate_through_interconnect() {
    let dir = Scratch::new("pulses");
    let source = dir.write(
        "dut.v",
        r"
module dut(input a, output inertial, transport);
BUF gate_delay(.A(a), .Y(inertial));
BUF net_delay(.A(a), .Y(transport));
endmodule
",
    );
    let cells = dir.write("cells.lib", CELLS);
    let sdf = dir.write(
        "paths.sdf",
        r#"
(DELAYFILE (SDFVERSION "3.0") (TIMESCALE 1ps)
 (CELL (CELLTYPE "dut") (INSTANCE)
  (DELAY (ABSOLUTE (INTERCONNECT a net_delay.A (3)))))
 (CELL (CELLTYPE "BUF") (INSTANCE gate_delay)
  (DELAY (ABSOLUTE (IOPATH A Y (3)))))
)
"#,
    );
    let stimulus = dir.write(
        "vectors.json",
        r#"[
{"time_ps":0,"drive":{"a":"0"}},
{"time_ps":9,"expect":{"inertial":"0","transport":"0"}},
{"time_ps":10,"drive":{"a":"1"}},
{"time_ps":12,"drive":{"a":"0"}},
{"time_ps":13,"expect":{"inertial":"0","transport":"1"}},
{"time_ps":15,"expect":{"inertial":"0","transport":"0"}}
]"#,
    );
    let output = dir
        .rustsim()
        .args(["run", "--top", "dut", "--json", "--lib"])
        .arg(cells)
        .arg("--sdf")
        .arg(sdf)
        .arg("--stimulus")
        .arg(stimulus)
        .arg(source)
        .output()
        .unwrap();
    report(&output, 0);
}

#[test]
fn negative_combined_limits_place_the_forbidden_window_on_one_side_of_the_clock() {
    let dir = Scratch::new("negative-limits");
    let cells = dir.write("cells.lib", CELLS);
    for (limits, before, after, expect) in [
        (
            "(3) (-1)",
            "#8 d=1; #1.5 d=0; #0.5",
            "",
            Some(("SETUP", 10_000_000)),
        ),
        ("(3) (-1)", "#9.5 d=1; #0.5", "", None),
        (
            "(-1) (3)",
            "#10",
            "#0.5 d=1; #1.5 d=0;",
            Some(("HOLD", 12_000_000)),
        ),
        ("(-1) (3)", "#10", "#0.5 d=1; #2.5 d=0;", None),
    ] {
        let source = dir.write(
            "ff.v",
            format!(
                r"
`timescale 1ns/1ps
module tb;
  reg clk=0, rn=1, d=0;
  wire q;
  FF ff(.CLK(clk), .RN(rn), .D(d), .Q(q));
  initial begin {before} clk=1; {after} #5 $finish; end
endmodule"
            ),
        );
        let sdf = dir.write(
            "ff.sdf",
            format!(
                r#"
(DELAYFILE (SDFVERSION "3.0") (TIMESCALE 1ns)
 (CELL (CELLTYPE "FF") (INSTANCE ff)
  (TIMINGCHECK (SETUPHOLD D (posedge CLK) {limits}))))
"#
            ),
        );
        let output = dir
            .rustsim()
            .args(["run", "--top", "tb", "--json", "--lib"])
            .arg(&cells)
            .arg("--sdf")
            .arg(sdf)
            .arg(source)
            .output()
            .unwrap();
        let result = report(&output, i32::from(expect.is_some()));
        let records = result["timing_violations"].as_array().unwrap();
        if let Some((kind, time)) = expect {
            assert_eq!(records.len(), 1);
            assert_eq!(records[0]["kind"], kind);
            assert_eq!(records[0]["time_fs"], time);
            assert_eq!(records[0]["clock_edge_fs"], 10_000_000);
            assert_eq!(records[0]["margin_fs"], -1_000_000);
        } else {
            assert!(records.is_empty());
        }
    }
}
