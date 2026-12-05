#![deny(unsafe_code)]

mod common;

use common::{Pdk, Scratch, binary, pdks, report, success};
use rustsim_engine::{ResourceLimits, RunOptions, compile};
use rustsim_ir::parse_liberty;
use rustsim_ir::verilog::{Design, Reader};
use rustsim_sdf::Corner;
use std::fmt::Write as _;
use std::fs;
use std::process::Command;
use std::time::{Duration, Instant};

const CYCLES: usize = 8192;
const STAGES: usize = 24;
const TRIALS: usize = 5;

fn benchmark(pdk: &Pdk) -> String {
    let mut rtl = String::from(
        r"
`timescale 1ns/1ps
module datapath(input clk, rn, we, input [5:0] addr, input [1:0] op,
    input [31:0] a, b, output reg [31:0] result, readback, output [23:0] shift);
  reg [31:0] alu;
  reg [31:0] ram [0:63];
  always @(*) begin
    case (op)
      0: alu = a + b;
      1: alu = (a ^ b) + (a << 7);
      2: alu = a - (b >> 3);
      default: alu = (a >> 4) ^ (b << 11);
    endcase
  end
  always @(posedge clk) begin
    result <= alu;
    if (we) ram[addr] <= alu;
    else readback <= ram[addr];
  end
  wire q0;
  assign q0 = result[0] ^ result[20];
",
    );
    for i in 1..=STAGES {
        writeln!(rtl, "  wire x{i}, q{i};").unwrap();
        writeln!(
            rtl,
            "  {} buf{i}(.{}(q{}), .{}(x{i}));",
            pdk.buffer,
            pdk.buffer_input,
            i - 1,
            pdk.buffer_output
        )
        .unwrap();
        writeln!(
            rtl,
            "  {} ff{i}(.CLK(clk), .D(x{i}), .{}(rn), .Q(q{i}));",
            pdk.flop, pdk.reset
        )
        .unwrap();
    }
    let bits = (1..=STAGES)
        .rev()
        .map(|index| format!("q{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    writeln!(rtl, "  assign shift = {{{bits}}};").unwrap();
    writeln!(rtl, "endmodule").unwrap();
    writeln!(
        rtl,
        r#"
module tb;
  reg clk=0, rn=0, we=0;
  reg [5:0] addr=0;
  reg [1:0] op=0;
  reg [31:0] a=0, b=1;
  wire [31:0] result, readback;
  wire [23:0] shift;
  reg [31:0] expected [0:63];
  integer i;
  datapath dut(.clk(clk), .rn(rn), .we(we), .addr(addr), .op(op), .a(a), .b(b),
               .result(result), .readback(readback), .shift(shift));
  always #5 clk=~clk;
  initial begin
    #12 rn=1;
    for (i=0;i<{CYCLES};i=i+1) begin
      @(negedge clk);
      addr = i >> 1;
      op = i;
      we = ~i[0];
      a = a * 32'd1664525 + 32'd1013904223;
      b = {{b[30:0], b[31] ^ b[21] ^ b[1] ^ b[0]}};
      @(posedge clk);
      #1;
      if (we) expected[addr] = result;
      else if (expected[addr] !== readback)
        $fatal(1,"SRAM address %0d got %h expected %h",addr,readback,expected[addr]);
      $display("cycle %0d %h %h %h", i, result, readback, shift);
    end
    for (i=0;i<64;i=i+1) $display("state %0d %h", i, dut.ram[i]);
    $display("state final %h %h %h",result, readback, shift);
    $finish;
  end
endmodule"#
    )
    .unwrap();
    rtl
}

fn trace(stdout: &[u8]) -> Vec<&str> {
    std::str::from_utf8(stdout)
        .unwrap()
        .lines()
        .filter(|line| line.starts_with("cycle ") || line.starts_with("state "))
        .collect()
}

fn iverilog(dir: &Scratch, compiler: &std::path::Path) -> Command {
    let mut command = dir.command(compiler);
    command.args([
        "-g2012",
        "-gspecify",
        "-DFUNCTIONAL",
        "-DUNIT_DELAY=",
        "-s",
        "tb",
        "-o",
        "design.vvp",
    ]);
    command
}

fn vvp_runtime(stdout: &[u8]) -> Duration {
    let output = std::str::from_utf8(stdout).unwrap();
    let seconds = output
        .lines()
        .skip_while(|line| !line.contains("execute Postsim callbacks"))
        .skip(1)
        .find_map(|line| {
            let time = line.trim().strip_prefix("... ")?.split_once(" seconds,")?.0;
            time.parse::<f64>().ok()
        })
        .expect("vvp -v must report its simulation phase");
    Duration::try_from_secs_f64(seconds).unwrap()
}

fn median(mut trials: Vec<Duration>) -> Duration {
    trials.sort_unstable();
    trials[trials.len() / 2]
}

#[test]
fn live_iverilog_parity_and_speed_on_three_pdks() {
    let compiler = binary("RUSTSIM_IVERILOG", "/Users/cgao/bin/iverilog");
    let runtime = binary("RUSTSIM_VVP", "/Users/cgao/bin/vvp");
    for pdk in pdks() {
        let dir = Scratch::new("oracle");
        let text = benchmark(&pdk);
        let source = dir.write("bench.v", &text);
        let liberty = fs::read_to_string(&pdk.library).unwrap();
        let mut rust_wall = Vec::new();
        let mut rust_sim = Vec::new();
        let mut iverilog_wall = Vec::new();
        let mut vvp_sim = Vec::new();
        for _ in 0..TRIALS {
            let start = Instant::now();
            success(
                iverilog(&dir, &compiler)
                    .arg(&source)
                    .arg(&pdk.models)
                    .arg(&pdk.udp),
            );
            let oracle = success(dir.command(&runtime).args(["-v", "design.vvp"]));
            vvp_sim.push(vvp_runtime(&oracle.stdout));
            iverilog_wall.push(start.elapsed());
            let expected = trace(&oracle.stdout);
            assert_eq!(expected.len(), CYCLES + 65, "{}", pdk.label);

            let start = Instant::now();
            let cli = success(
                dir.rustsim()
                    .args(["run", "--top", "tb", "--json", "--lib"])
                    .arg(&pdk.library)
                    .arg(&source),
            );
            rust_wall.push(start.elapsed());
            let payload = report(&cli, 0);
            assert_eq!(payload["assertions_failed"], 0);
            assert_eq!(trace(&cli.stderr), expected, "{}", pdk.label);

            let mut design = Design::default();
            Reader::default().read(&text, &mut design).unwrap();
            let library = parse_liberty(&liberty).unwrap();
            let mut simulation = compile(
                &design,
                &library,
                "tb",
                &[],
                Corner::Typ,
                ResourceLimits::default(),
            )
            .unwrap();
            let mut output = Vec::new();
            let sim_start = Instant::now();
            let run = simulation.run(RunOptions {
                stimulus: &[],
                output: &mut output,
                trace: None,
                x_on_violation: true,
            });
            rust_sim.push(sim_start.elapsed());
            assert!(run.passed(), "{run:?}");
            assert_eq!(trace(&output), expected, "{}", pdk.label);
        }
        let (rust_wall, rust_sim, oracle_wall, oracle_sim) = (
            median(rust_wall),
            median(rust_sim),
            median(iverilog_wall),
            median(vvp_sim),
        );
        eprintln!(
            "{}: {}/{} matched, wall {:?} vs {:?} ({:.2}x), simulate {:?} vs {:?} ({:.2}x)",
            pdk.label,
            CYCLES + 65,
            CYCLES + 65,
            rust_wall,
            oracle_wall,
            oracle_wall.as_secs_f64() / rust_wall.as_secs_f64(),
            rust_sim,
            oracle_sim,
            oracle_sim.as_secs_f64() / rust_sim.as_secs_f64()
        );
        if !cfg!(debug_assertions) {
            assert!(
                rust_wall < oracle_wall,
                "{} compile + simulation speed gate",
                pdk.label
            );
            assert!(rust_sim < oracle_sim, "{} simulation speed gate", pdk.label);
        }
    }
}

#[test]
fn behavioral_pdk_models_and_udps_match_the_oracle() {
    let dir = Scratch::new("udp");
    let compiler = binary("RUSTSIM_IVERILOG", "/Users/cgao/bin/iverilog");
    let runtime = binary("RUSTSIM_VVP", "/Users/cgao/bin/vvp");
    for pdk in pdks() {
        let rtl = format!(
            r#"
`timescale 1ns/1ps
module tb;
reg clk=0, rn=0, d=0;
wire q;
{} flip(.CLK(clk), .D(d), .{}(rn), .Q(q));
initial begin
  #1; $display("state reset %b", q);
  #1 rn=1;
  #1 d=1;
  #1 clk=1;
  #1; $display("state capture %b", q);
  #1 d=1'bx; clk=0;
  #1 clk=1;
  #1; $display("state unknown %b", q);
  #1 rn=0;
  #1; $display("state cleared %b", q);
  $finish;
end
endmodule"#,
            pdk.flop, pdk.reset
        );
        let source = dir.write("bench.v", rtl);
        success(
            iverilog(&dir, &compiler)
                .arg(&source)
                .arg(&pdk.models)
                .arg(&pdk.udp),
        );
        let oracle = success(dir.command(&runtime).arg("design.vvp"));
        let rust = dir
            .rustsim()
            .args([
                "run",
                "--top",
                "tb",
                "--json",
                "--define",
                "FUNCTIONAL",
                "--define",
                "UNIT_DELAY=",
            ])
            .arg(source)
            .arg(pdk.models)
            .arg(pdk.udp)
            .output()
            .unwrap();
        report(&rust, 0);
        assert_eq!(trace(&rust.stderr), trace(&oracle.stdout), "{}", pdk.label);
    }
}

#[test]
fn foundry_gf180_sram_matches_live_verilog_read_write_and_mask_behavior() {
    let dir = Scratch::new("foundry-sram");
    let compiler = binary("RUSTSIM_IVERILOG", "/Users/cgao/bin/iverilog");
    let runtime = binary("RUSTSIM_VVP", "/Users/cgao/bin/vvp");
    let [_, _, gf] = pdks();
    let macro_model = gf
        .models
        .parent()
        .unwrap()
        .join("../../gf180mcu_fd_ip_sram/verilog/gf180mcu_fd_ip_sram__sram512x8m8wm1.v");
    let source = dir.write(
        "sram.v",
        r#"
`timescale 1ns/1ps
module tb;
  reg clk=0, cen=0, gwen=1;
  reg [7:0] wen=8'hff, d=0;
  reg [8:0] a=0;
  wire [7:0] q;
  supply1 vdd;
  supply0 vss;
  gf180mcu_fd_ip_sram__sram512x8m8wm1 dut(
    .CLK(clk), .CEN(cen), .GWEN(gwen), .WEN(wen), .A(a), .D(d),
    .Q(q), .VDD(vdd), .VSS(vss)
  );
  always #65 clk=~clk;
  task observe(input [7:0] before_read, expected);
    @(posedge clk);
    #44;
    `ifndef ORACLE
    $display("early %h", q);
    if (q!==before_read) $fatal(1,"read became visible before the specify path delay");
    `endif
    #2;
    $display("state result %h", q);
    if (q!==expected) $fatal(1,"unexpected foundry SRAM data");
  endtask
  initial begin
    #5 cen=1; #20 cen=0;
    @(negedge clk);
    gwen=0; wen=0; a=511; d=8'h3c;
    @(negedge clk);
    gwen=1;
    observe(0,8'h3c);
    @(negedge clk);
    gwen=0; wen=8'h0f; d=8'ha5;
    @(negedge clk);
    gwen=1;
    observe(8'h3c,8'hac);
    $display("state word %h",dut.mem[511]);
    $finish;
  end
endmodule"#,
    );
    // Icarus cannot elaborate the model's indexed parallel specify paths.
    // The RustSim run additionally checks both samples before the path delay.
    success(
        iverilog(&dir, &compiler)
            .args(["-gno-specify", "-DORACLE"])
            .arg(&source)
            .arg(&macro_model),
    );
    let oracle = success(dir.command(&runtime).arg("design.vvp"));
    let simulation = dir
        .rustsim()
        .args(["run", "--top", "tb", "--json"])
        .arg(source)
        .arg(macro_model)
        .output()
        .unwrap();
    report(&simulation, 0);
    assert_eq!(trace(&simulation.stderr), trace(&oracle.stdout));
    assert_eq!(trace(&simulation.stderr).len(), 3);
    assert_eq!(
        String::from_utf8_lossy(&simulation.stderr)
            .lines()
            .filter(|line| line.starts_with("early "))
            .count(),
        2
    );
}

#[test]
fn four_state_operators_and_drivers_match_the_live_oracle() {
    let dir = Scratch::new("four-state");
    let compiler = binary("RUSTSIM_IVERILOG", "/Users/cgao/bin/iverilog");
    let runtime = binary("RUSTSIM_VVP", "/Users/cgao/bin/vvp");
    let mut rtl = String::from(
        r#"
`timescale 1ps/1fs
module tb;
reg a,b;
wire drivers, primitive_buf;
pullup (drivers);
assign (strong0, strong1) drivers = a;
buf (primitive_buf, b);
reg signed [7:0] s=-3;
reg [15:0] wide;
reg [1:0] uns;
reg [0:3] ascending;
initial begin
  wide=8'hff + 8'h01;
  uns=2'bx1;
  ascending=4'b1010;
  $display("state arithmetic %h %h %h %h %b %b",wide,s>>>2,(s * 8'sd3),4'bx1 & 4'b0010,uns,ascending[1+:2]);
  $display("state widths %b %b %b %b",4'b1x == 4'b0x,8'sd1 > -3,4'bxx === 4'bxx,4'bxx !== 4'bzz);
"#,
    );
    for a in ['0', '1', 'x', 'z'] {
        for b in ['0', '1', 'x', 'z'] {
            writeln!(
                rtl,
                r#"
a=1'b{a}; b=1'b{b}; #1;
$display("state {a}{b} %b%b%b%b %b%b%b%b %b%b%b %b%b",
 a&b,a|b,a^b,~b,a&&b,a||b,a==b,a===b,a?b:1'bz, ^{{a,b}}, &{{a,b}}, drivers, primitive_buf);
"#
            )
            .unwrap();
        }
    }
    rtl.push_str("$finish;\nend\nendmodule\n");
    let source = dir.write("logic.v", rtl);
    success(iverilog(&dir, &compiler).arg(&source));
    let oracle = success(dir.command(&runtime).arg("design.vvp"));
    let simulation = dir
        .rustsim()
        .args(["run", "--top", "tb", "--json"])
        .arg(source)
        .output()
        .unwrap();
    report(&simulation, 0);
    assert_eq!(trace(&simulation.stderr), trace(&oracle.stdout));
}
