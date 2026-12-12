// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 RustSim contributors

//! Phase 3A exit-gate tests for `DigitalSession`:
//! - Byte-identical VCD parity against standalone `Simulation::run`
//! - Lock-step external driver stepping (`schedule_drive`, `next_event_fs`, `settle_at`, `drain_changes`)
//! - 4-state `X`/`Z` multi-driver resolution on bidirectional/tri-state nets.

#![deny(unsafe_code)]

use std::collections::BTreeMap;

use rustsim_engine::{DigitalChange, ResourceLimits, RunOptions, Trace, Vector, compile};
use rustsim_ir::verilog::{Design, Reader};
use rustsim_ir::{Bit, Error, Library, Value};
use rustsim_sdf::Corner;

fn compile_sv(src: &str, top: &str) -> rustsim_engine::Simulation {
    let mut design = Design::default();
    let mut reader = Reader::default();
    reader
        .read_with(src, &mut design, |inc| {
            Err(Error::input(format!("unexpected include {inc}")))
        })
        .expect("parse verilog");
    compile(
        &design,
        &Library::new(),
        top,
        &[],
        Corner::Typ,
        ResourceLimits::default(),
    )
    .expect("compile")
}

#[test]
fn digital_session_vcd_is_byte_identical_to_standalone_run() {
    let sv = r#"
`timescale 1ns/1ps
module counter(
    input wire clk,
    input wire rst_n,
    output reg [3:0] q
);
    always @(posedge clk or negedge rst_n) begin
        if (!rst_n)
            q <= 4'd0;
        else
            q <= q + 4'd1;
    end
endmodule
"#;
    let stimulus = vec![
        Vector {
            at: 0,
            drive: BTreeMap::from([
                ("clk".into(), Value::from_u64(1, 0)),
                ("rst_n".into(), Value::from_u64(1, 1)),
            ]),
            expect: BTreeMap::new(),
        },
        Vector {
            at: 1_000_000,
            drive: BTreeMap::from([("rst_n".into(), Value::from_u64(1, 0))]),
            expect: BTreeMap::new(),
        },
        Vector {
            at: 5_000_000,
            drive: BTreeMap::from([("rst_n".into(), Value::from_u64(1, 1))]),
            expect: BTreeMap::new(),
        },
        Vector {
            at: 10_000_000,
            drive: BTreeMap::from([("clk".into(), Value::from_u64(1, 1))]),
            expect: BTreeMap::new(),
        },
        Vector {
            at: 15_000_000,
            drive: BTreeMap::from([("clk".into(), Value::from_u64(1, 0))]),
            expect: BTreeMap::new(),
        },
        Vector {
            at: 20_000_000,
            drive: BTreeMap::from([("clk".into(), Value::from_u64(1, 1))]),
            expect: BTreeMap::new(),
        },
        Vector {
            at: 25_000_000,
            drive: BTreeMap::from([("clk".into(), Value::from_u64(1, 0))]),
            expect: BTreeMap::new(),
        },
        Vector {
            at: 30_000_000,
            drive: BTreeMap::from([("clk".into(), Value::from_u64(1, 1))]),
            expect: BTreeMap::new(),
        },
    ];

    // 1. Standalone run
    let mut sim_a = compile_sv(sv, "counter");
    let mut out_a = Vec::new();
    let mut vcd_a = Vec::new();
    let rep_a = sim_a.run(RunOptions {
        stimulus: &stimulus,
        output: &mut out_a,
        trace: Some(Trace {
            writer: &mut vcd_a,
            scopes: Vec::new(),
            depth: 0,
        }),
        x_on_violation: false,
    });
    assert!(rep_a.passed(), "{:?}", rep_a.error);

    // 2. Lock-step DigitalSession run driving the exact same schedule externally
    let mut sim_b = compile_sv(sv, "counter");
    let mut out_b = Vec::new();
    let mut vcd_b = Vec::new();
    let mut changes = Vec::<DigitalChange>::new();
    let final_q;
    let rep_b = {
        let mut sess = sim_b
            .session(
                &mut out_b,
                Some(Trace {
                    writer: &mut vcd_b,
                    scopes: Vec::new(),
                    depth: 0,
                }),
                false,
            )
            .expect("session");
        let p_clk = sess.bind_port("clk").expect("clk");
        let p_rst = sess.bind_port("rst_n").expect("rst_n");
        let p_q = sess.bind_port("q").expect("q");
        let d_clk = sess.register_driver(p_clk).expect("drv clk");
        let d_rst = sess.register_driver(p_rst).expect("drv rst");
        sess.schedule_drive(0, d_clk, Value::from_u64(1, 0))
            .unwrap();
        sess.schedule_drive(0, d_rst, Value::from_u64(1, 1))
            .unwrap();
        sess.initialize(&[]).unwrap();

        for (t, drv, val) in [
            (1_000_000, d_rst, 0u64),
            (5_000_000, d_rst, 1),
            (10_000_000, d_clk, 1),
            (15_000_000, d_clk, 0),
            (20_000_000, d_clk, 1),
            (25_000_000, d_clk, 0),
            (30_000_000, d_clk, 1),
        ] {
            sess.schedule_drive(t, drv, Value::from_u64(1, val))
                .unwrap();
            assert_eq!(sess.next_event_fs(), Some(t));
            sess.settle_at(t).unwrap();
            sess.drain_changes(&mut changes);
        }
        final_q = sess.sample(p_q).clone();
        sess.finish()
    };
    assert!(rep_b.passed(), "{:?}", rep_b.error);
    assert_eq!(final_q.to_u64(), Some(3));
    assert_eq!(
        vcd_a, vcd_b,
        "DigitalSession VCD must match Simulation::run byte-for-byte"
    );
    assert!(changes.iter().any(|c| c.value.to_u64() == Some(3)));
}

#[test]
fn digital_session_external_driver_preserves_four_state_tristate_resolution() {
    let sv = r#"
`timescale 1ns/1ps
module bus_node(
    input wire oe,
    input wire din,
    inout wire pad
);
    assign pad = oe ? din : 1'bz;
endmodule
"#;
    let mut sim = compile_sv(sv, "bus_node");
    let mut out = Vec::new();
    let mut sess = sim.session(&mut out, None, false).unwrap();
    let p_oe = sess.bind_port("oe").unwrap();
    let p_din = sess.bind_port("din").unwrap();
    let p_pad = sess.bind_port("pad").unwrap();
    let d_oe = sess.register_driver(p_oe).unwrap();
    let d_din = sess.register_driver(p_din).unwrap();
    let d_pad = sess.register_driver(p_pad).unwrap();

    // oe=0 (internal Z), external drives 1 -> pad resolves to 1
    sess.schedule_drive(0, d_oe, Value::from_u64(1, 0)).unwrap();
    sess.schedule_drive(0, d_din, Value::from_u64(1, 0))
        .unwrap();
    sess.schedule_drive(0, d_pad, Value::from_u64(1, 1))
        .unwrap();
    sess.initialize(&[]).unwrap();
    assert_eq!(sess.sample(p_pad).bit(0), Bit::One);
    assert_eq!(
        sess.sample_excluding_driver(p_pad, d_pad).bit(0),
        Bit::Z,
        "internal driver is hi-Z while external drives 1"
    );

    // oe=1, din=0 while external still drives 1 -> contention resolves to X!
    sess.schedule_drive(1_000_000, d_oe, Value::from_u64(1, 1))
        .unwrap();
    sess.settle_at(1_000_000).unwrap();
    assert_eq!(sess.sample(p_pad).bit(0), Bit::X);
    assert_eq!(
        sess.sample_excluding_driver(p_pad, d_pad).bit(0),
        Bit::Zero,
        "excluding external driver cleanly reveals internal digital drive (0)"
    );

    // External releases to Z -> internal 0 wins cleanly!
    sess.schedule_drive(2_000_000, d_pad, Value::fill(1, Bit::Z))
        .unwrap();
    sess.settle_at(2_000_000).unwrap();
    assert_eq!(sess.sample(p_pad).bit(0), Bit::Zero);
    assert_eq!(sess.sample_excluding_driver(p_pad, d_pad).bit(0), Bit::Zero);
}
