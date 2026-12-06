use crate::annotation::{Delays, Pin};
use crate::compile::{Check, Circuit, Gate, GateEval, NetDrive, Sequential};
use crate::expression::{Binding, Data, Key, Place, Targets};
use crate::process::{Argument, Instruction, System, Wait, case_matches};
use crate::vcd::Vcd;
use crate::{ResourceLimits, RunOptions, Vector};
use rayon::prelude::*;
use rustsim_ir::time::{Tick, overflow};
use rustsim_ir::verilog::Edge;
use rustsim_ir::{Bit, Error, Result, Value};
use rustsim_sdf::CheckKind;
use serde::Serialize;
use std::cmp::Ordering;
use std::collections::{BinaryHeap, VecDeque};
use std::fmt::Write as _;
use std::io::Write;

/// Minimum number of same-level, cycle-free combinational gates queued consecutively before
/// evaluating their pure expressions in parallel with Rayon. Chosen so multi-core evaluation
/// amortizes fork-join barrier cost while preserving zero overhead on small netlists.
const PARALLEL_GATE_THRESHOLD: usize = 1024;

/// Compiled netlist structure summary for device/thread scheduling and diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CircuitStats {
    pub gates: usize,
    pub combinational_gates: usize,
    pub signals: usize,
    pub processes: usize,
    pub max_level: usize,
    pub max_level_width: usize,
}

#[derive(Debug, Default)]
pub struct Report {
    pub time_fs: Tick,
    pub events_processed: u64,
    pub timing_violations: Vec<TimingViolation>,
    pub assertions: Vec<AssertionFailure>,
    pub vcd_bytes: u64,
    pub error: Option<Error>,
}

impl Report {
    pub fn passed(&self) -> bool {
        self.error.is_none() && self.timing_violations.is_empty() && self.assertions.is_empty()
    }
}

#[derive(Debug, Serialize)]
pub struct TimingViolation {
    pub kind: &'static str,
    pub instance: String,
    pub pin: String,
    pub clock: String,
    pub edge: &'static str,
    pub margin_fs: i128,
    pub limit_fs: i128,
    pub time_fs: Tick,
    pub clock_edge_fs: Tick,
}

#[derive(Debug, Serialize)]
pub struct AssertionFailure {
    pub instance: String,
    pub signal: Option<String>,
    pub message: String,
    pub time_fs: Tick,
}

pub struct Simulation {
    circuit: Circuit,
    data: Data,
    limits: ResourceLimits,
    threads: usize,
}

impl Simulation {
    pub(crate) fn new(circuit: Circuit, data: Data, limits: ResourceLimits) -> Self {
        Self {
            circuit,
            data,
            limits,
            threads: 0,
        }
    }

    /// Configures the worker thread budget (`0` = Rayon default / all logical cores,
    /// `1` = strictly single-threaded evaluation).
    pub fn set_threads(&mut self, threads: usize) {
        self.threads = threads;
    }

    /// Returns static statistics of the compiled circuit for workload scheduling.
    pub fn stats(&self) -> CircuitStats {
        let mut combinational_gates = 0usize;
        let mut max_level = 0usize;
        for gate in &self.circuit.gates {
            if gate.parallel_safe {
                combinational_gates += 1;
                max_level = max_level.max(gate.level);
            }
        }
        let max_level_width = if combinational_gates == 0 {
            0
        } else {
            let mut counts = vec![0usize; max_level + 1];
            for gate in &self.circuit.gates {
                if gate.parallel_safe {
                    counts[gate.level] += 1;
                }
            }
            counts.into_iter().max().unwrap_or(0)
        };
        CircuitStats {
            gates: self.circuit.gates.len(),
            combinational_gates,
            signals: self.circuit.signals.len(),
            processes: self.circuit.programs.len(),
            max_level,
            max_level_width,
        }
    }

    pub fn value(&self, name: &str) -> Option<&Value> {
        let binding = self.circuit.signal(name)?;
        match binding.key {
            Key::Signal(id) => self.data.signals.get(id),
            Key::Memory(_) => None,
        }
    }

    pub fn run(&mut self, options: RunOptions<'_>) -> Report {
        let vcd = options
            .trace
            .map(|trace| Vcd::new(trace, &self.circuit, self.limits.max_vcd_bytes))
            .transpose();
        let vcd = match vcd {
            Ok(vcd) => vcd,
            Err(error) => {
                return Report {
                    error: Some(error),
                    ..Report::default()
                };
            }
        };
        let mut sim = Runtime::new(self, options.output, vcd, options.x_on_violation);
        sim.report.error = sim.run(options.stimulus).err();
        if let Some(vcd) = &mut sim.vcd {
            if sim.report.error.is_none() {
                sim.report.error = vcd.finish(sim.data).err();
            }
            sim.report.vcd_bytes = vcd.bytes();
        }
        sim.report.time_fs = sim.data.time;
        sim.report
    }
}

struct Runtime<'a, 'io> {
    circuit: &'a mut Circuit,
    data: &'a mut Data,
    output: &'io mut dyn Write,
    vcd: Option<Vcd<'io>>,
    limits: ResourceLimits,
    report: Report,
    states: Vec<GateState>,
    procs: Vec<ProcessState>,
    checks: Vec<CheckState>,
    forced: Vec<Option<Tick>>,
    queue: BinaryHeap<Scheduled>,
    active: VecDeque<Action>,
    dirty: Vec<(usize, usize)>,
    inactive: VecDeque<Action>,
    nba: VecDeque<Action>,
    monitor: VecDeque<Action>,
    order: u64,
    delta: u64,
    stopped: bool,
    x_on_violation: bool,
    parallel_eval: bool,
    parallel_batch: Vec<usize>,
}

struct GateState {
    wanted: Value,
    applied: Value,
    stored: Value,
    clock: Bit,
    udp_inputs: Vec<Bit>,
    udp_scratch: Vec<Bit>,
    queued: bool,
    tickets: Vec<u64>,
    generation: u64,
    poisoned: Option<Tick>,
    arc_stamps: Vec<Option<Tick>>,
}

impl GateState {
    fn new(gate: &Gate) -> Self {
        let udp_size = match &gate.eval {
            GateEval::Udp { inputs, .. } => inputs.len(),
            _ => 0,
        };
        let initial = match &gate.eval {
            GateEval::Udp { initial, .. } => *initial,
            _ => Bit::X,
        };
        Self {
            wanted: Value::fill(gate.width, Bit::Z),
            applied: Value::fill(gate.width, Bit::Z),
            stored: Value::fill(gate.width, initial),
            clock: Bit::X,
            udp_inputs: vec![Bit::X; udp_size],
            udp_scratch: vec![Bit::X; udp_size],
            queued: false,
            tickets: if gate.width > 1
                && (!gate.timing.default.zero() || !gate.timing.arcs.is_empty())
            {
                vec![0; gate.width]
            } else {
                Vec::new()
            },
            generation: 0,
            poisoned: None,
            arc_stamps: vec![None; gate.timing.arcs.len()],
        }
    }
}

struct ProcessState {
    pc: usize,
    waiting: Option<usize>,
    counters: Vec<u64>,
    previous: Vec<Value>,
}

#[derive(Default)]
struct CheckState {
    stamp: Option<Tick>,
}

#[derive(Clone, Copy)]
enum Region {
    Active,
    Inactive,
    Nba,
    Monitor,
}

enum Action {
    Process(usize),
    Resume {
        process: usize,
        targets: Targets,
        value: Value,
    },
    Gate(usize),
    Commit {
        gate: usize,
        update: Update,
        ticket: Option<u64>,
    },
    Assign {
        targets: Targets,
        value: Value,
    },
    VectorDrive(Vec<(Place, Value)>),
    Verify(Vec<Expectation>),
    Strobe {
        process: usize,
        instruction: usize,
    },
    TimingStamp {
        check: usize,
        origin: Tick,
    },
    Poison(usize),
}

enum Update {
    Full(Value),
    Bit { lane: usize, bit: Bit },
}

struct Expectation {
    name: String,
    place: Place,
    value: Value,
}

struct Scheduled {
    at: Tick,
    order: u64,
    region: Region,
    action: Action,
}

impl PartialEq for Scheduled {
    fn eq(&self, other: &Self) -> bool {
        (self.at, self.order) == (other.at, other.order)
    }
}
impl Eq for Scheduled {}
impl PartialOrd for Scheduled {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Scheduled {
    fn cmp(&self, other: &Self) -> Ordering {
        (other.at, other.order).cmp(&(self.at, self.order))
    }
}

impl<'a, 'io> Runtime<'a, 'io> {
    fn new(
        sim: &'a mut Simulation,
        output: &'io mut dyn Write,
        vcd: Option<Vcd<'io>>,
        x_on_violation: bool,
    ) -> Self {
        let states = sim.circuit.gates.iter().map(GateState::new).collect();
        let procs = sim
            .circuit
            .programs
            .iter()
            .map(|program| ProcessState {
                pc: program.start,
                waiting: None,
                counters: vec![0; program.counters],
                previous: Vec::new(),
            })
            .collect();
        let checks = (0..sim.circuit.checks.len())
            .map(|_| CheckState::default())
            .collect();
        let forced = vec![None; sim.circuit.signals.len()];
        let parallel_eval = sim.threads != 1;
        Self {
            circuit: &mut sim.circuit,
            data: &mut sim.data,
            output,
            vcd,
            limits: sim.limits,
            report: Report::default(),
            states,
            procs,
            checks,
            forced,
            queue: BinaryHeap::new(),
            active: VecDeque::new(),
            dirty: Vec::new(),
            inactive: VecDeque::new(),
            nba: VecDeque::new(),
            monitor: VecDeque::new(),
            order: 0,
            delta: 0,
            stopped: false,
            x_on_violation,
            parallel_eval,
            parallel_batch: Vec::new(),
        }
    }

    fn run(&mut self, stimulus: &[Vector]) -> Result<()> {
        self.vectors(stimulus)?;
        for id in 0..self.procs.len() {
            self.active.push_back(Action::Process(id));
        }
        for id in 0..self.states.len() {
            self.dirty(id);
        }
        loop {
            self.settle()?;
            if let Some(vcd) = &mut self.vcd {
                vcd.sample(self.data)?;
            }
            if self.stopped {
                break;
            }
            let Some(first) = self.next_event() else {
                break;
            };
            if first.at > self.limits.max_time {
                return Err(Error::new(
                    "TIME_LIMIT",
                    format!(
                        "event at {} fs exceeds the {} fs simulation time limit",
                        first.at, self.limits.max_time
                    ),
                ));
            }
            self.data.time = first.at;
            self.delta = 0;
            self.ready(first.region, first.action);
            while self
                .queue
                .peek()
                .is_some_and(|event| event.at == self.data.time)
            {
                if let Some(event) = self.queue.pop()
                    && !self.cancelled(&event.action)
                {
                    self.ready(event.region, event.action);
                }
            }
        }
        self.output.flush()?;
        Ok(())
    }

    fn next_event(&mut self) -> Option<Scheduled> {
        while let Some(event) = self.queue.pop() {
            if !self.cancelled(&event.action) {
                return Some(event);
            }
        }
        None
    }

    fn settle(&mut self) -> Result<()> {
        loop {
            while !self.stopped {
                if self.parallel_eval && self.active.len() >= PARALLEL_GATE_THRESHOLD {
                    let batch_len = self.parallel_level_run();
                    if batch_len >= PARALLEL_GATE_THRESHOLD {
                        self.evaluate_parallel_batch(batch_len)?;
                        continue;
                    }
                }
                let Some(action) = self.active.pop_front() else {
                    break;
                };
                self.action(action)?;
            }
            if self.stopped {
                break;
            }
            if !self.dirty.is_empty() {
                self.delta()?;
                if !self.dirty.is_sorted() {
                    self.dirty.sort_unstable();
                }
                self.active
                    .extend(self.dirty.drain(..).map(|(_, gate)| Action::Gate(gate)));
            } else if !self.inactive.is_empty() {
                self.delta()?;
                std::mem::swap(&mut self.active, &mut self.inactive);
            } else if !self.nba.is_empty() {
                self.delta()?;
                std::mem::swap(&mut self.active, &mut self.nba);
            } else {
                break;
            }
        }
        while let Some(action) = self.monitor.pop_front() {
            self.action(action)?;
        }
        Ok(())
    }

    fn action(&mut self, action: Action) -> Result<()> {
        if self.cancelled(&action) {
            return Ok(());
        }
        if !matches!(action, Action::Process(_)) {
            self.event()?;
        }
        match action {
            Action::Process(id) => self.process(id)?,
            Action::Resume {
                process,
                targets,
                value,
            } => {
                self.assign(targets, &value)?;
                self.process(process)?;
            }
            Action::Gate(gate) => self.evaluate(gate)?,
            Action::Commit { gate, update, .. } => self.commit(gate, update)?,
            Action::Assign { targets, value } => self.assign(targets, &value)?,
            Action::VectorDrive(updates) => {
                for (place, value) in updates {
                    self.event()?;
                    self.write(place, &value)?;
                }
            }
            Action::Verify(expected) => {
                for entry in expected {
                    self.event()?;
                    let observed = self.read(entry.place);
                    if observed != entry.value {
                        let instance = entry
                            .name
                            .rsplit_once(['.', '/'])
                            .map_or("", |(parent, _)| parent);
                        self.report.assertions.push(AssertionFailure {
                            instance: instance.to_owned(),
                            signal: Some(entry.name),
                            message: format!(
                                "expected {}, observed {}",
                                entry.value.binary_digits(),
                                observed.binary_digits()
                            ),
                            time_fs: self.data.time,
                        });
                    }
                }
            }
            Action::Strobe {
                process,
                instruction,
            } => {
                if let Instruction::System(_, args) =
                    &self.circuit.programs[process].code[instruction]
                {
                    writeln!(
                        self.output,
                        "{}",
                        display(
                            args,
                            self.data,
                            self.circuit.precision,
                            &self.circuit.programs[process].scope
                        )
                    )?;
                }
            }
            Action::TimingStamp { check, origin } => self.checks[check].stamp = Some(origin),
            Action::Poison(check) => self.poison(check)?,
        }
        Ok(())
    }

    fn event(&mut self) -> Result<()> {
        if self.report.events_processed >= self.limits.max_events {
            return Err(Error::new(
                "EVENT_LIMIT",
                format!(
                    "event limit {} reached at {} fs",
                    self.limits.max_events, self.data.time
                ),
            ));
        }
        self.report.events_processed += 1;
        Ok(())
    }

    fn delta(&mut self) -> Result<()> {
        if self.delta >= self.limits.max_delta_cycles {
            return Err(Error::new(
                "DELTA_LIMIT",
                format!(
                    "zero-delay activity did not settle after {} delta cycles at {} fs",
                    self.limits.max_delta_cycles, self.data.time
                ),
            ));
        }
        self.delta += 1;
        Ok(())
    }

    fn schedule(&mut self, at: Tick, region: Region, action: Action) -> Result<()> {
        if at == self.data.time {
            self.ready(region, action);
        } else {
            if self.queue.len() as u64 >= self.limits.max_events {
                return Err(Error::new(
                    "EVENT_LIMIT",
                    "scheduled event queue reached the event limit",
                ));
            }
            let order = self.order;
            self.order = self.order.checked_add(1).ok_or_else(overflow)?;
            self.queue.push(Scheduled {
                at,
                order,
                region,
                action,
            });
        }
        Ok(())
    }

    fn ready(&mut self, region: Region, action: Action) {
        match region {
            Region::Active => &mut self.active,
            Region::Inactive => &mut self.inactive,
            Region::Nba => &mut self.nba,
            Region::Monitor => &mut self.monitor,
        }
        .push_back(action);
    }

    fn dirty(&mut self, gate: usize) {
        if !self.states[gate].queued {
            self.states[gate].queued = true;
            self.dirty.push((self.circuit.gates[gate].level, gate));
        }
    }

    fn cancelled(&self, action: &Action) -> bool {
        if let Action::Commit {
            gate,
            update,
            ticket: Some(ticket),
        } = action
        {
            let state = &self.states[*gate];
            return match update {
                Update::Full(_) => state.generation != *ticket,
                Update::Bit { lane, .. } => state.tickets[*lane] != *ticket,
            };
        }
        false
    }

    fn vectors(&mut self, vectors: &[Vector]) -> Result<()> {
        for vector in vectors {
            let mut updates = Vec::new();
            for (name, value) in &vector.drive {
                let place = self.vector_signal(name, true)?;
                updates.push((place, vector_value(value, place.width)));
            }
            if !updates.is_empty() {
                self.schedule(vector.at, Region::Active, Action::VectorDrive(updates))?;
            }
            let mut expected = Vec::new();
            for (name, value) in &vector.expect {
                let place = self.vector_signal(name, false)?;
                expected.push(Expectation {
                    name: name.clone(),
                    place,
                    value: vector_value(value, place.width),
                });
            }
            if !expected.is_empty() {
                self.schedule(vector.at, Region::Monitor, Action::Verify(expected))?;
            }
        }
        Ok(())
    }

    fn vector_signal(&self, name: &str, drive: bool) -> Result<Place> {
        let binding = self.circuit.signal(name).ok_or_else(|| {
            Error::new("UNKNOWN_SIGNAL", format!("unknown stimulus signal {name}"))
        })?;
        let Binding {
            key, range, array, ..
        } = if drive {
            self.circuit
                .stimulus_pins
                .get(&binding.key)
                .copied()
                .unwrap_or(binding)
        } else {
            binding
        };
        if array.is_some() {
            return Err(Error::input(format!(
                "vector stimulus requires a packed signal: {name}"
            )));
        }
        Ok(Place {
            key,
            word: 0,
            offset: 0,
            width: range.width,
        })
    }

    fn parallel_level_run(&self) -> usize {
        let Some(&Action::Gate(first)) = self.active.front() else {
            return 0;
        };
        let first_gate = &self.circuit.gates[first];
        if !first_gate.parallel_safe {
            return 0;
        }
        let target_level = first_gate.level;
        let mut count = 0;
        for action in &self.active {
            match action {
                Action::Gate(id) => {
                    let gate = &self.circuit.gates[*id];
                    if gate.parallel_safe && gate.level == target_level {
                        count += 1;
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }
        count
    }

    fn evaluate_parallel_batch(&mut self, count: usize) -> Result<()> {
        self.parallel_batch.clear();
        self.parallel_batch.reserve(count);
        for _ in 0..count {
            if let Some(Action::Gate(id)) = self.active.pop_front() {
                self.parallel_batch.push(id);
            }
        }
        let gates = &self.circuit.gates;
        let data = &*self.data;
        let values: Vec<Value> = self
            .parallel_batch
            .par_iter()
            .map(|&id| eval_combinational(&gates[id], data))
            .collect();
        let batch = std::mem::take(&mut self.parallel_batch);
        let result = (|| -> Result<()> {
            for (&id, value) in batch.iter().zip(values) {
                self.event()?;
                self.states[id].queued = false;
                self.request(id, value, false)?;
            }
            Ok(())
        })();
        self.parallel_batch = batch;
        result
    }

    fn evaluate(&mut self, id: usize) -> Result<()> {
        self.states[id].queued = false;
        let gate = &self.circuit.gates[id];
        let state = &mut self.states[id];
        let next = match &gate.eval {
            GateEval::Expr(_) | GateEval::Liberty(..) => eval_combinational(gate, self.data),
            GateEval::Sequential(seq) => {
                let Some(value) = sample_sequential(seq, state, self.data) else {
                    return Ok(());
                };
                value
            }
            GateEval::Udp {
                inputs,
                rows,
                sequential,
                ..
            } => {
                for (old, input) in state.udp_scratch.iter_mut().zip(inputs) {
                    *old = input.value(self.data).bit(0);
                }
                let previous = state.stored.bit(0);
                let mut next = previous;
                if !*sequential || state.udp_inputs != state.udp_scratch {
                    let matched = rows.iter().find(|row| {
                        row.state
                            .is_none_or(|symbol| symbol.matches(previous, previous))
                            && row
                                .inputs
                                .iter()
                                .zip(state.udp_inputs.iter().zip(&state.udp_scratch))
                                .all(|(symbol, (old, new))| symbol.matches(*old, *new))
                    });
                    next = matched.map_or(Bit::X, |row| row.output.unwrap_or(previous));
                }
                std::mem::swap(&mut state.udp_inputs, &mut state.udp_scratch);
                Value::scalar(next)
            }
        };
        let sequential = gate.eval.sequential();
        let value = if sequential && state.poisoned == Some(self.data.time) {
            Value::fill(gate.width, Bit::X)
        } else {
            next
        };
        if sequential {
            state.stored.clone_from(&value);
        }
        self.request(id, value, sequential)
    }

    fn request(&mut self, gate: usize, value: Value, sequential: bool) -> Result<()> {
        let model = &self.circuit.gates[gate];
        let state = &mut self.states[gate];
        if state.wanted == value {
            return Ok(());
        }
        let old = std::mem::replace(&mut state.wanted, value.clone());
        if model.timing.default.zero() && model.timing.arcs.is_empty() {
            if sequential {
                state.generation += 1;
                self.active.push_back(Action::Commit {
                    gate,
                    update: Update::Full(value),
                    ticket: Some(state.generation),
                });
                return Ok(());
            }
            return self.commit(gate, Update::Full(value));
        }
        let (delays, elapsed) = selected_delays(model, state, self.data.time);
        let inertial = !model.timing.transport;
        if model.width == 1 {
            state.generation += 1;
            let ticket = inertial.then_some(state.generation);
            if inertial && state.applied == value {
                return Ok(());
            }
            let ticks = delays
                .transition(old.bit(0), value.bit(0))
                .saturating_sub(elapsed);
            let at = self.data.time.checked_add(ticks).ok_or_else(overflow)?;
            if ticks == 0 && !sequential {
                self.commit(gate, Update::Full(value))?;
            } else {
                self.schedule(
                    at,
                    Region::Active,
                    Action::Commit {
                        gate,
                        update: Update::Full(value),
                        ticket,
                    },
                )?;
            }
        } else {
            for lane in 0..model.width {
                let (from, to) = (old.bit(lane), value.bit(lane));
                if from == to {
                    continue;
                }
                let state = &mut self.states[gate];
                state.tickets[lane] += 1;
                let ticket = inertial.then_some(state.tickets[lane]);
                if inertial && state.applied.bit(lane) == to {
                    continue;
                }
                let ticks = delays.transition(from, to).saturating_sub(elapsed);
                let update = Update::Bit { lane, bit: to };
                let at = self.data.time.checked_add(ticks).ok_or_else(overflow)?;
                if ticks == 0 && !sequential {
                    self.commit(gate, update)?;
                } else {
                    self.schedule(
                        at,
                        Region::Active,
                        Action::Commit {
                            gate,
                            update,
                            ticket,
                        },
                    )?;
                }
            }
        }
        Ok(())
    }

    fn commit(&mut self, gate: usize, update: Update) -> Result<()> {
        let applied = &mut self.states[gate].applied;
        match &update {
            Update::Full(value) => applied.clone_from(value),
            Update::Bit { lane, bit } => applied.set_bit(*lane, *bit),
        }
        let count = self.circuit.gates[gate].drives.len();
        for index in 0..count {
            let drive = &self.circuit.gates[gate].drives[index];
            let signal = drive.signal;
            let net = &mut self.circuit.signals[signal];
            let driver = &mut net.drivers[drive.driver].value;
            match &update {
                Update::Full(value) => {
                    let value = value.slice(drive.rhs_offset, drive.width);
                    driver.write_slice(drive.offset, &value);
                }
                Update::Bit { lane, bit }
                    if (drive.rhs_offset..drive.rhs_offset + drive.width).contains(lane) =>
                {
                    driver.set_bit(drive.offset + lane - drive.rhs_offset, *bit);
                }
                Update::Bit { .. } => continue,
            }
            let width = driver.width();
            let value = if net.mixed_strength {
                resolve_strength(&net.drivers, width)
            } else {
                let mut drivers = net.drivers.iter();
                let Some(mut value) = drivers.next().map(|driver| driver.value.clone()) else {
                    continue;
                };
                for other in drivers {
                    value.resolve(&other.value);
                }
                value
            };
            self.set_signal(signal, value)?;
        }
        Ok(())
    }

    fn assign(&mut self, targets: Targets, value: &Value) -> Result<()> {
        match targets {
            Targets::Single(Some(place)) => self.write(place, value)?,
            Targets::Single(None) => {}
            Targets::Multiple(pieces) => {
                let mut offset = 0;
                for (place, width) in pieces {
                    if let Some(place) = place {
                        self.write(place, &value.slice(offset, width))?;
                    }
                    offset += width;
                }
            }
        }
        Ok(())
    }

    fn read(&self, place: Place) -> Value {
        let value = match place.key {
            Key::Signal(id) => &self.data.signals[id],
            Key::Memory(id) => &self.data.memories[id][place.word],
        };
        value.slice(
            usize::try_from(place.offset).unwrap_or(usize::MAX),
            place.width,
        )
    }

    fn write(&mut self, place: Place, new: &Value) -> Result<()> {
        match place.key {
            Key::Signal(id) => {
                let current = &self.data.signals[id];
                let value = patch(current, new, place.offset);
                self.set_signal(id, value)?;
            }
            Key::Memory(id) => {
                let current = &mut self.data.memories[id][place.word];
                let value = patch(current, new, place.offset);
                if *current != value {
                    let old = std::mem::replace(current, value.clone());
                    self.changed(place.key, &old, &value)?;
                }
            }
        }
        Ok(())
    }

    fn set_signal(&mut self, id: usize, mut value: Value) -> Result<()> {
        if self.forced[id] == Some(self.data.time) {
            value = Value::fill(value.width(), Bit::X);
        }
        if self.data.signals[id] == value {
            return Ok(());
        }
        let old = std::mem::replace(&mut self.data.signals[id], value.clone());
        if let Some(vcd) = &mut self.vcd {
            vcd.mark(id);
        }
        self.changed(Key::Signal(id), &old, &value)
    }

    fn changed(&mut self, key: Key, old: &Value, new: &Value) -> Result<()> {
        for &(gate, id) in &self.circuit.watches(key).arcs {
            let arcs = &self.circuit.gates[gate].timing.arcs;
            let arc = &arcs[id];
            if !transition(arc.source, key, old, new) {
                continue;
            }
            let applies = |arc: &crate::compile::Arc| {
                arc.condition
                    .as_ref()
                    .is_none_or(|expr| expr.value(self.data).truth() != Bit::Zero)
            };
            let enabled = applies(arc)
                && (!arc.fallback
                    || !arcs.iter().any(|other| {
                        !other.fallback
                            && other.source.bit == arc.source.bit
                            && transition(other.source, key, old, new)
                            && applies(other)
                    }));
            self.states[gate].arc_stamps[id] = enabled.then_some(self.data.time);
        }
        for index in 0..self.circuit.watches(key).gates.len() {
            let gate = self.circuit.watches(key).gates[index];
            if let GateEval::Sequential(seq) = &self.circuit.gates[gate].eval
                && seq.clock_pin == Some(key)
                && !self.states[gate].queued
                && !Edge::Pos.matches(old.bit(0), new.bit(0))
            {
                self.states[gate].clock = if new.bit(0).known() {
                    new.bit(0)
                } else {
                    Bit::X
                };
            } else {
                self.dirty(gate);
            }
        }
        for index in 0..self.circuit.watches(key).programs.len() {
            let id = self.circuit.watches(key).programs[index];
            self.wake(id, key, old, new);
        }
        for index in 0..self.circuit.watches(key).checks.len() {
            let id = self.circuit.watches(key).checks[index];
            self.timing_check(id, key, old, new)?;
        }
        Ok(())
    }

    fn wake(&mut self, id: usize, key: Key, old: &Value, new: &Value) {
        let state = &mut self.procs[id];
        let Some(instruction) = state.waiting else {
            return;
        };
        let Instruction::Await(wait) = &self.circuit.programs[id].code[instruction] else {
            return;
        };
        let triggered = if let Some((edge, pin)) = wait.direct() {
            key == pin
                && (if edge == Edge::Any {
                    old != new
                } else {
                    edge.matches(old.bit(0), new.bit(0))
                })
        } else {
            match wait {
                Wait::Edge(edges) => {
                    let mut matched = false;
                    for ((edge, expr), prior) in edges.iter().zip(&mut state.previous) {
                        let value = expr.value(self.data);
                        matched |= if *edge == Edge::Any {
                            *prior != value
                        } else {
                            edge.matches(prior.bit(0), value.bit(0))
                        };
                        *prior = value;
                    }
                    matched
                }
                Wait::Change(keys) => keys.binary_search(&key).is_ok(),
                Wait::Condition(expr) => expr.value(self.data).truth() == Bit::One,
            }
        };
        if triggered {
            state.waiting = None;
            self.active.push_back(Action::Process(id));
        }
    }

    fn process(&mut self, id: usize) -> Result<()> {
        loop {
            self.event()?;
            let pc = self.procs[id].pc;
            self.procs[id].pc += 1;
            let program = &self.circuit.programs[id];
            match &program.code[pc] {
                Instruction::Set {
                    target,
                    value,
                    nba,
                    delay,
                } => {
                    let value = value.assigned(self.data, target.width);
                    let targets = target.targets(self.data);
                    let ticks = delay
                        .as_ref()
                        .map(|delay| delay.eval(self.data))
                        .transpose()?
                        .unwrap_or(0);
                    if *nba {
                        let at = self.data.time.checked_add(ticks).ok_or_else(overflow)?;
                        self.schedule(at, Region::Nba, Action::Assign { targets, value })?;
                    } else if delay.is_some() {
                        let at = self.data.time.checked_add(ticks).ok_or_else(overflow)?;
                        let region = if ticks == 0 {
                            Region::Inactive
                        } else {
                            Region::Active
                        };
                        self.schedule(
                            at,
                            region,
                            Action::Resume {
                                process: id,
                                targets,
                                value,
                            },
                        )?;
                        return Ok(());
                    } else {
                        self.assign(targets, &value)?;
                    }
                }
                Instruction::Pause(delay) => {
                    let ticks = delay.eval(self.data)?;
                    let at = self.data.time.checked_add(ticks).ok_or_else(overflow)?;
                    let region = if ticks == 0 {
                        Region::Inactive
                    } else {
                        Region::Active
                    };
                    self.schedule(at, region, Action::Process(id))?;
                    return Ok(());
                }
                Instruction::Await(wait) => {
                    if matches!(wait, Wait::Condition(expr) if expr.value(self.data).truth() == Bit::One)
                    {
                        continue;
                    }
                    let state = &mut self.procs[id];
                    state.waiting = Some(pc);
                    if wait.direct().is_none()
                        && let Wait::Edge(edges) = wait
                    {
                        state.previous.clear();
                        state
                            .previous
                            .extend(edges.iter().map(|(_, expr)| expr.value(self.data)));
                    }
                    return Ok(());
                }
                Instruction::Branch { test, otherwise } => {
                    if test.value(self.data).truth() != Bit::One {
                        self.procs[id].pc = *otherwise;
                    }
                }
                Instruction::Case {
                    value,
                    kind,
                    arms,
                    default,
                } => {
                    self.procs[id].pc = arms
                        .iter()
                        .find(|(patterns, _)| {
                            patterns
                                .iter()
                                .any(|pattern| case_matches(value, pattern, *kind, self.data))
                        })
                        .map_or(*default, |(_, pc)| *pc);
                }
                Instruction::Jump(pc) => self.procs[id].pc = *pc,
                Instruction::Repeat { count, slot, end } => {
                    let value = count.value(self.data);
                    let n = if count.signed && value.bit(value.width() - 1) == Bit::One {
                        0
                    } else {
                        value.to_u64().unwrap_or(0)
                    };
                    if n == 0 {
                        self.procs[id].pc = *end;
                    } else {
                        self.procs[id].counters[*slot] = n;
                    }
                }
                Instruction::Next { slot, start } => {
                    let state = &mut self.procs[id];
                    state.counters[*slot] -= 1;
                    if state.counters[*slot] != 0 {
                        state.pc = *start;
                    }
                }
                Instruction::System(system, args) => match system {
                    System::Display | System::Write => {
                        let message =
                            display(args, self.data, self.circuit.precision, &program.scope);
                        if matches!(system, System::Display) {
                            writeln!(self.output, "{message}")?;
                        } else {
                            self.output.write_all(message.as_bytes())?;
                        }
                    }
                    System::Strobe => self.monitor.push_back(Action::Strobe {
                        process: id,
                        instruction: pc,
                    }),
                    System::Finish => {
                        self.stopped = true;
                        return Ok(());
                    }
                    System::Fatal | System::Error => {
                        let fatal = matches!(system, System::Fatal);
                        let args = if fatal && matches!(args.first(), Some(Argument::Expr(_))) {
                            &args[1..]
                        } else {
                            args
                        };
                        let mut message =
                            display(args, self.data, self.circuit.precision, &program.scope);
                        if message.is_empty() {
                            message = if fatal {
                                "$fatal".to_owned()
                            } else {
                                "$error".to_owned()
                            };
                        }
                        self.report.assertions.push(AssertionFailure {
                            instance: program.scope.clone(),
                            signal: None,
                            message,
                            time_fs: self.data.time,
                        });
                        if fatal {
                            self.stopped = true;
                            return Ok(());
                        }
                    }
                },
                Instruction::End => return Ok(()),
            }
        }
    }

    fn timing_check(&mut self, id: usize, key: Key, old: &Value, new: &Value) -> Result<()> {
        let check = &self.circuit.checks[id];
        if check.limit <= i128::from(check.stamp_delay) {
            return Ok(());
        }
        let now = self.data.time;
        let active = |condition: &Option<crate::expression::Expression>| {
            condition
                .as_ref()
                .is_none_or(|condition| condition.value(self.data).truth() != Bit::Zero)
        };
        let data = transition(check.data, key, old, new) && active(&check.data_condition);
        if let Some(reference) = check.reference {
            let reference =
                transition(reference, key, old, new) && active(&check.reference_condition);
            let before = matches!(check.kind, CheckKind::Setup | CheckKind::Recovery);
            let (stamp, verify) = if before {
                (data, reference)
            } else {
                (reference, data)
            };
            if stamp {
                if check.stamp_delay == 0 {
                    self.checks[id].stamp = Some(now);
                } else {
                    // A negative companion limit moves the open boundary away from the
                    // reference edge. Do not select events on that boundary.
                    let at = now
                        .checked_add(check.stamp_delay)
                        .and_then(|at| at.checked_add(1))
                        .ok_or_else(overflow)?;
                    self.schedule(
                        at,
                        Region::Active,
                        Action::TimingStamp {
                            check: id,
                            origin: now,
                        },
                    )?;
                }
            }
            if verify && let Some(start) = self.checks[id].stamp {
                self.violation(id, now - start, if before { now } else { start });
            }
        } else if let Some((separation, edge)) =
            pulse(check, &mut self.checks[id], key, old, new, data, now)
        {
            self.violation(id, separation, edge);
        }
        Ok(())
    }

    fn violation(&mut self, id: usize, separation: Tick, clock_edge: Tick) {
        let check = &self.circuit.checks[id];
        let margin = i128::from(separation).saturating_sub(check.limit);
        if margin >= 0 {
            return;
        }
        let edge = check.reference.unwrap_or(check.data).edge;
        self.report.timing_violations.push(TimingViolation {
            kind: check.kind.name(),
            instance: check.instance.clone(),
            pin: check.data_name.clone(),
            clock: check.clock_name.clone(),
            edge: edge.name(),
            time_fs: self.data.time,
            clock_edge_fs: clock_edge,
            margin_fs: margin,
            limit_fs: check.limit,
        });
        if self.x_on_violation {
            self.active.push_back(Action::Poison(id));
        }
    }

    fn poison(&mut self, check: usize) -> Result<()> {
        let timing = &self.circuit.checks[check];
        if let Some(gate) = timing.sequential {
            let state = &mut self.states[gate];
            state.poisoned = Some(self.data.time);
            let unknown = Value::fill(self.circuit.gates[gate].width, Bit::X);
            state.stored.clone_from(&unknown);
            state.wanted.clone_from(&unknown);
            state.generation += 1;
            for ticket in &mut state.tickets {
                *ticket += 1;
            }
            self.commit(gate, Update::Full(unknown))?;
        } else {
            for index in 0..timing.poison.len() {
                let binding = self.circuit.checks[check].poison[index];
                if let Key::Signal(id) = binding.key {
                    self.forced[id] = Some(self.data.time);
                    self.set_signal(id, Value::fill(binding.range.width, Bit::X))?;
                }
            }
        }
        Ok(())
    }
}

fn resolve_strength(drivers: &[NetDrive], width: usize) -> Value {
    let mut result = Value::fill(width, Bit::Z);
    for lane in 0..width {
        let (mut must_zero, mut must_one, mut may_zero, mut may_one) = (0, 0, 0, 0);
        for driver in drivers {
            match driver.value.bit(lane) {
                Bit::Zero => must_zero = must_zero.max(driver.strength.zero),
                Bit::One => must_one = must_one.max(driver.strength.one),
                Bit::X => {
                    may_zero = may_zero.max(driver.strength.zero);
                    may_one = may_one.max(driver.strength.one);
                }
                Bit::Z => {}
            }
        }
        let bit = if must_zero > must_one.max(may_one) {
            Bit::Zero
        } else if must_one > must_zero.max(may_zero) {
            Bit::One
        } else if must_zero.max(must_one).max(may_zero).max(may_one) == 0 {
            Bit::Z
        } else {
            Bit::X
        };
        result.set_bit(lane, bit);
    }
    result
}

fn patch(current: &Value, new: &Value, offset: i128) -> Value {
    if offset == 0 && current.width() == new.width() {
        return new.clone();
    }
    let mut value = current.clone();
    if offset >= 0 {
        if let Ok(offset) = usize::try_from(offset) {
            value.write_slice(offset, new);
        }
    } else {
        for bit in 0..new.width() {
            if let Ok(index) = usize::try_from(offset + bit as i128) {
                value.set_bit(index, new.bit(bit));
            }
        }
    }
    value
}

fn vector_value(value: &Value, width: usize) -> Value {
    if value.width() == 1 && !value.bit(0).known() {
        Value::fill(width, value.bit(0))
    } else {
        value.resize(width, false)
    }
}

fn normalize(value: Value) -> Value {
    // A logic input reads high impedance as unknown.
    let ones = Value::fill(value.width(), Bit::One);
    value.binary(rustsim_ir::Binary::And, ones, false)
}

fn sample_sequential(seq: &Sequential, state: &mut GateState, data: &Data) -> Option<Value> {
    let clock = seq.clock.value(data).truth();
    let prior = std::mem::replace(&mut state.clock, clock);
    let read = |control: &Option<crate::expression::Expression>| {
        control
            .as_ref()
            .map_or(Bit::Zero, |expr| expr.value(data).truth())
    };
    let clear = read(&seq.clear);
    let preset = read(&seq.preset);
    match (clear, preset) {
        (Bit::One, Bit::Zero) => return Some(pair(Bit::Zero, Bit::One)),
        (Bit::Zero, Bit::One) => return Some(pair(Bit::One, Bit::Zero)),
        _ => {}
    }
    let open = if seq.latch {
        clock != Bit::Zero
    } else {
        Edge::Pos.matches(prior, clock)
    };
    let previous = &state.stored;
    let sample = || {
        let q = seq.data.value(data).bit(0);
        let q = if q.known() { q } else { Bit::X };
        pair(q, invert(q))
    };
    if clear == Bit::Zero && preset == Bit::Zero {
        return if !open {
            None
        } else if clock == Bit::One && (seq.latch || prior == Bit::Zero) {
            Some(sample())
        } else {
            Some(Value::mux(
                &Value::scalar(Bit::X),
                sample(),
                previous.clone(),
            ))
        };
    }
    let next = if !open {
        previous.clone()
    } else if clock == Bit::One && (seq.latch || prior == Bit::Zero) {
        sample()
    } else {
        Value::mux(&Value::scalar(Bit::X), sample(), previous.clone())
    };
    let both = pair(
        seq.simultaneous.0.unwrap_or(previous.bit(0)),
        seq.simultaneous.1.unwrap_or(previous.bit(1)),
    );
    let set = pair(Bit::One, Bit::Zero);
    let reset = pair(Bit::Zero, Bit::One);
    let clear_result = Value::mux(&Value::scalar(preset), both, reset);
    let not_clear = Value::mux(&Value::scalar(preset), set, next);
    Some(Value::mux(&Value::scalar(clear), clear_result, not_clear))
}

fn pair(q: Bit, qn: Bit) -> Value {
    let mut bits = Value::fill(2, q);
    bits.set_bit(1, qn);
    bits
}

fn invert(bit: Bit) -> Bit {
    match bit {
        Bit::One => Bit::Zero,
        Bit::Zero => Bit::One,
        _ => Bit::X,
    }
}

fn transition(pin: Pin, key: Key, old: &Value, new: &Value) -> bool {
    pin.key == key && pin.edge.matches(old.bit(pin.bit), new.bit(pin.bit))
}

fn pulse(
    check: &Check,
    state: &mut CheckState,
    key: Key,
    old: &Value,
    new: &Value,
    opens: bool,
    now: Tick,
) -> Option<(Tick, Tick)> {
    if check.data.key != key {
        return None;
    }
    let (old, new) = (old.bit(check.data.bit), new.bit(check.data.bit));
    let closes = if check.kind == CheckKind::Period {
        opens
    } else {
        match check.data.edge {
            Edge::Pos => Edge::Neg.matches(old, new),
            Edge::Neg => Edge::Pos.matches(old, new),
            Edge::Any => old != new,
            Edge::Transition(from, to) => from == new && to == old,
        }
    };
    let result = if closes {
        state.stamp.take().map(|start| (now - start, start))
    } else {
        None
    };
    if opens {
        state.stamp = Some(now);
    }
    result
}

fn selected_delays(gate: &Gate, state: &GateState, now: Tick) -> (Delays, Tick) {
    let mut latest = None;
    let mut delays = gate.timing.default;
    for (arc, stamp) in gate
        .timing
        .arcs
        .iter()
        .zip(state.arc_stamps.iter().copied())
    {
        let Some(stamp) = stamp else { continue };
        if latest == Some(stamp) {
            delays.shortest(arc.delays);
        } else if latest.is_none_or(|latest| stamp > latest) {
            delays = arc.delays;
            latest = Some(stamp);
        }
    }
    (delays, latest.map_or(0, |time| now - time))
}

fn display(args: &[Argument], data: &Data, precision: Tick, scope: &str) -> String {
    let mut output = String::new();
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        match arg {
            Argument::Text(format) => {
                let mut chars = format.chars().peekable();
                while let Some(ch) = chars.next() {
                    if ch != '%' {
                        output.push(ch);
                        continue;
                    }
                    if chars.next_if_eq(&'%').is_some() {
                        output.push('%');
                        continue;
                    }
                    let mut field = String::new();
                    while chars.peek().is_some_and(char::is_ascii_digit) {
                        field.extend(chars.next());
                    }
                    let Some(format) = chars.next() else { break };
                    if format.eq_ignore_ascii_case(&'m') {
                        output.push_str(scope);
                        continue;
                    }
                    let Some(arg) = args.next() else {
                        output.push('%');
                        output.push(format);
                        continue;
                    };
                    let text = formatted(arg, format, &field, data, precision);
                    output.push_str(&text);
                }
            }
            Argument::Expr(expr) => {
                if !output.is_empty() {
                    output.push(' ');
                }
                output.push_str(&decimal(&expr.value(data), expr.signed));
            }
        }
    }
    output
}

fn formatted(arg: &Argument, format: char, field: &str, data: &Data, precision: Tick) -> String {
    let Argument::Expr(expr) = arg else {
        if let Argument::Text(text) = arg {
            return text.clone();
        }
        return String::new();
    };
    let value = expr.value(data);
    let mut string = match format.to_ascii_lowercase() {
        'b' => value.binary_digits(),
        'h' | 'x' => value.radix_digits(4, false),
        'o' => value.radix_digits(3, false),
        'c' => char::from(value.to_u64().unwrap_or(0) as u8).to_string(),
        's' => (0..value.width().div_ceil(8))
            .rev()
            .filter_map(|index| {
                let byte = value.slice(index * 8, 8).to_u64()? as u8;
                (byte != 0).then_some(char::from(byte))
            })
            .collect(),
        't' => expr.time_ticks(data).map_or_else(
            || decimal(&value, expr.signed),
            |ticks| (ticks / precision.max(1)).to_string(),
        ),
        _ => decimal(&value, expr.signed),
    };
    if field == "0" && matches!(format.to_ascii_lowercase(), 'b' | 'h' | 'x' | 'o') {
        let trimmed = string.trim_start_matches('0');
        string = if trimmed.is_empty() {
            "0".to_owned()
        } else {
            trimmed.to_owned()
        };
    }
    let default = if field.is_empty() && format.eq_ignore_ascii_case(&'d') {
        (expr.width * 30103).div_ceil(100000) + usize::from(expr.signed)
    } else if field.is_empty() && format.eq_ignore_ascii_case(&'t') {
        20
    } else {
        0
    };
    let width = field.parse::<usize>().unwrap_or(default).min(1_048_576);
    if width > string.len() {
        let mut padded = String::new();
        let _ = write!(padded, "{string:>width$}");
        padded
    } else {
        string
    }
}

fn decimal(value: &Value, signed: bool) -> String {
    if signed && let Some(number) = value.to_i64(true) {
        return number.to_string();
    }
    if let Some(number) = value.to_u64() {
        return number.to_string();
    }
    if !value.known() {
        let all_x = (0..value.width()).all(|i| value.bit(i) == Bit::X);
        let all_z = (0..value.width()).all(|i| value.bit(i) == Bit::Z);
        return if all_x {
            "x"
        } else if all_z {
            "z"
        } else if (0..value.width()).any(|i| value.bit(i) == Bit::X) {
            "X"
        } else {
            "Z"
        }
        .to_owned();
    }
    let negative = signed && value.bit(value.width() - 1) == Bit::One;
    let value = if negative {
        value.clone().unary(rustsim_ir::Unary::Neg)
    } else {
        value.clone()
    };
    let mut decimal = vec![0u8];
    for index in (0..value.width()).rev() {
        let mut carry = u8::from(value.bit(index) == Bit::One);
        for digit in &mut decimal {
            let double = 2 * *digit + carry;
            *digit = double % 10;
            carry = double / 10;
        }
        if carry != 0 {
            decimal.push(carry);
        }
    }
    let sign = negative.then_some('-');
    sign.into_iter()
        .chain(
            decimal
                .into_iter()
                .rev()
                .map(|digit| char::from(b'0' + digit)),
        )
        .collect()
}

fn eval_combinational(gate: &Gate, data: &Data) -> Value {
    match &gate.eval {
        GateEval::Expr(expr) => expr.assigned(data, gate.width),
        GateEval::Liberty(expr, off) => {
            let driven = normalize(expr.assigned(data, gate.width));
            if let Some(off) = off {
                Value::mux(&off.value(data), Value::fill(gate.width, Bit::Z), driven)
            } else {
                driven
            }
        }
        GateEval::Sequential(_) | GateEval::Udp { .. } => {
            unreachable!("eval_combinational called only for Expr or Liberty gates")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Trace, compile};
    use rustsim_ir::Library;
    use rustsim_ir::verilog::{Design, Reader};
    use rustsim_sdf::Corner;

    #[test]
    fn parallel_combinational_level_matches_serial_bit_for_bit() {
        let width = 1280usize;
        let mut rtl = String::from("`timescale 1ns/1ps\nmodule tb;\n  reg a=0, b=1;\n");
        for i in 0..width {
            writeln!(rtl, "  wire n{i}, y{i};").unwrap();
            writeln!(
                rtl,
                "  assign n{i} = (a ^ b) & {};",
                if i % 2 == 0 { "1'b1" } else { "a" }
            )
            .unwrap();
            writeln!(rtl, "  assign y{i} = ~n{i} ^ b;").unwrap();
        }
        rtl.push_str(
            r#"
  initial begin
    #1; $display("t1 %b %b %b", y0, y511, y1279);
    #1 a=1; b=0;
    #1; $display("t2 %b %b %b", y0, y511, y1279);
    #1 a=1'bx; b=1;
    #1; $display("t3 %b %b %b", y0, y511, y1279);
    $finish;
  end
endmodule
"#,
        );
        let mut design = Design::default();
        Reader::default().read(&rtl, &mut design).unwrap();
        let library = Library::new();

        let run_with = |threads: usize| {
            let mut sim = compile(
                &design,
                &library,
                "tb",
                &[],
                Corner::Typ,
                ResourceLimits::default(),
            )
            .unwrap();
            let stats = sim.stats();
            assert!(
                stats.max_level_width >= PARALLEL_GATE_THRESHOLD,
                "expected wide combinational level >= {PARALLEL_GATE_THRESHOLD}, got {stats:?}"
            );
            sim.set_threads(threads);
            let mut out = Vec::new();
            let mut vcd = Vec::new();
            let report = sim.run(RunOptions {
                stimulus: &[],
                output: &mut out,
                trace: Some(Trace {
                    writer: &mut vcd,
                    scopes: Vec::new(),
                    depth: 0,
                }),
                x_on_violation: true,
            });
            (report, out, vcd)
        };

        let (r1, out1, vcd1) = run_with(1);
        let (r4, out4, vcd4) = run_with(4);
        assert!(r1.passed(), "{r1:?}");
        assert!(r4.passed(), "{r4:?}");
        assert_eq!(r1.time_fs, r4.time_fs);
        assert_eq!(r1.events_processed, r4.events_processed);
        assert_eq!(r1.vcd_bytes, r4.vcd_bytes);
        assert_eq!(out1, out4);
        assert_eq!(vcd1, vcd4);
    }
}
