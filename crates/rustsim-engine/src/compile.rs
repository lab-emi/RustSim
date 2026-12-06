use crate::annotation::{Annotation, CellAnnotation, Delays, Index, Pin, WireAnnotation, indexed};
use crate::expression::{Binding, Data, Expression, Key, Place, Range, Resolver, Symbol, Targets};
use crate::process::{self, Program};
use crate::{ResourceLimits, Simulation};
use rustsim_ir::time::Timescale;
use rustsim_ir::verilog::{
    Declaration, DelayValue, Design, Direction, Edge, Expr, Instance, Item, Module, NetKind,
    Primitive, Stmt, Strength, UdpRow, is_builtin,
};
use rustsim_ir::{Binary, Bit, Cell, Error, Library, Result, Unary, Value, parse_function};
use rustsim_sdf::{CheckKind, Condition, Corner, DelayKind, PortEvent};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const MAX_HIERARCHY: usize = 96;
type Scope = Vec<String>;
type Connections = BTreeMap<String, Expression>;
type Symbols = BTreeMap<String, Symbol>;

pub fn compile(
    design: &Design,
    library: &Library,
    top: &str,
    annotations: &[Annotation],
    corner: Corner,
    limits: ResourceLimits,
) -> Result<Simulation> {
    let top_module = design
        .modules
        .get(top)
        .ok_or_else(|| Error::new("UNKNOWN_TOP", format!("top module {top:?} is missing")))?;
    let mut builder = Builder {
        design,
        library,
        corner,
        index: Index::new(annotations, top)?,
        data: Data::default(),
        circuit: Circuit::default(),
        nodes: 0,
        limits,
        instances: BTreeSet::new(),
        pending: Vec::new(),
        inbound: Vec::new(),
        module_stack: Vec::new(),
    };
    builder.module(
        top_module,
        vec![top.to_owned()],
        Connections::new(),
        Symbols::new(),
    )?;
    builder.resolve_inputs()?;
    builder.index.finish(top, &builder.instances)?;
    builder.compile_processes()?;
    builder.finish();
    Ok(Simulation::new(builder.circuit, builder.data, limits))
}

#[derive(Default)]
pub(crate) struct Circuit {
    pub signals: Vec<Net>,
    pub memories: Vec<Watches>,
    pub gates: Vec<Gate>,
    pub programs: Vec<Program>,
    pub checks: Vec<Check>,
    pub names: BTreeMap<Scope, NamedSignal>,
    pub stimulus_pins: BTreeMap<Key, Binding>,
    pub precision: u64,
}

pub(crate) struct NamedSignal {
    pub binding: Binding,
    pub kind: NetKind,
}

pub(crate) struct Net {
    pub drivers: Vec<NetDrive>,
    pub mixed_strength: bool,
    pub watches: Watches,
}

pub(crate) struct NetDrive {
    pub value: Value,
    pub strength: Strength,
}

#[derive(Default)]
pub(crate) struct Watches {
    pub gates: Vec<usize>,
    pub programs: Vec<usize>,
    pub checks: Vec<usize>,
    pub arcs: Vec<(usize, usize)>,
}

impl Circuit {
    pub fn watches(&self, key: Key) -> &Watches {
        match key {
            Key::Signal(id) => &self.signals[id].watches,
            Key::Memory(id) => &self.memories[id],
        }
    }

    fn watches_mut(&mut self, key: Key) -> &mut Watches {
        match key {
            Key::Signal(id) => &mut self.signals[id].watches,
            Key::Memory(id) => &mut self.memories[id],
        }
    }

    pub fn signal(&self, name: &str) -> Option<Binding> {
        if let Some(binding) = self
            .names
            .get(&name.split('/').map(str::to_owned).collect::<Vec<_>>())
        {
            return Some(binding.binding);
        }
        let parts = name.split('.').map(str::to_owned).collect::<Vec<_>>();
        self.names
            .get(&parts)
            .or_else(|| {
                let top = self.names.first_key_value()?.0.first()?;
                let key = std::iter::once(top.clone())
                    .chain(parts)
                    .collect::<Vec<_>>();
                self.names.get(&key)
            })
            .map(|named| named.binding)
    }
}

pub(crate) struct Gate {
    pub eval: GateEval,
    pub drives: Vec<Drive>,
    pub width: usize,
    pub timing: GateTiming,
    pub level: usize,
    /// True when the gate is a pure combinational (`Expr` or `Liberty`) node outside any
    /// combinational cycle, so all `parallel_safe` gates at the same `level` are mutually
    /// data-independent and can be evaluated in parallel.
    pub parallel_safe: bool,
}

pub(crate) enum GateEval {
    Expr(Expression),
    Liberty(Expression, Option<Expression>),
    Sequential(Box<Sequential>),
    Udp {
        inputs: Vec<Expression>,
        rows: Vec<UdpRow>,
        sequential: bool,
        initial: Bit,
    },
}

impl GateEval {
    fn keys(&self, out: &mut Vec<Key>) {
        match self {
            Self::Expr(expr) => expr.dependencies(out),
            Self::Liberty(expr, enable) => {
                expr.dependencies(out);
                if let Some(enable) = enable {
                    enable.dependencies(out);
                }
            }
            Self::Sequential(seq) => {
                seq.clock.dependencies(out);
                if seq.latch {
                    seq.data.dependencies(out);
                }
                for control in [&seq.clear, &seq.preset].into_iter().flatten() {
                    control.dependencies(out);
                }
            }
            Self::Udp { inputs, .. } => {
                for input in inputs {
                    input.dependencies(out);
                }
            }
        }
    }

    pub fn sequential(&self) -> bool {
        matches!(
            self,
            Self::Sequential(_)
                | Self::Udp {
                    sequential: true,
                    ..
                }
        )
    }
}

pub(crate) struct Sequential {
    pub clock: Expression,
    pub clock_pin: Option<Key>,
    pub data: Expression,
    pub clear: Option<Expression>,
    pub preset: Option<Expression>,
    pub latch: bool,
    pub simultaneous: (Option<Bit>, Option<Bit>),
}

pub(crate) struct GateTiming {
    pub default: Delays,
    pub arcs: Vec<Arc>,
    pub transport: bool,
    pub strength: Strength,
}

impl GateTiming {
    fn inertial(delays: Delays) -> Self {
        Self {
            default: delays,
            arcs: Vec::new(),
            transport: false,
            strength: Strength::STRONG,
        }
    }

    fn transport(delays: Delays) -> Self {
        Self {
            default: delays,
            arcs: Vec::new(),
            transport: true,
            strength: Strength::STRONG,
        }
    }
}

pub(crate) struct Arc {
    pub source: Pin,
    pub condition: Option<Expression>,
    pub fallback: bool,
    pub delays: Delays,
}

pub(crate) struct Drive {
    pub signal: usize,
    pub offset: usize,
    pub width: usize,
    pub rhs_offset: usize,
    pub driver: usize,
}

pub(crate) struct Check {
    pub instance: String,
    pub data_name: String,
    pub clock_name: String,
    pub data: Pin,
    pub reference: Option<Pin>,
    pub data_condition: Option<Expression>,
    pub reference_condition: Option<Expression>,
    pub kind: CheckKind,
    pub limit: i128,
    pub stamp_delay: u64,
    pub poison: Vec<Binding>,
    pub sequential: Option<usize>,
}

struct Pending<'a> {
    module: &'a Module,
    path: Scope,
    symbols: Symbols,
    body: &'a Stmt,
    repeat: bool,
}

struct Inbound<'a> {
    binding: Binding,
    source: Option<Expression>,
    annotations: Vec<(Option<i64>, Vec<WireAnnotation<'a>>)>,
}

struct Builder<'a> {
    design: &'a Design,
    library: &'a Library,
    corner: Corner,
    index: Index<'a>,
    limits: ResourceLimits,
    nodes: usize,
    circuit: Circuit,
    data: Data,
    instances: BTreeSet<Scope>,
    pending: Vec<Pending<'a>>,
    inbound: Vec<Inbound<'a>>,
    module_stack: Vec<String>,
}

impl<'a> Builder<'a> {
    fn reserve(&mut self, amount: usize) -> Result<()> {
        reserve_nodes(&mut self.nodes, self.limits.max_nodes, amount)
    }

    fn bind(
        &mut self,
        range: Range,
        array: Option<Range>,
        signed: bool,
        kind: NetKind,
    ) -> Result<Binding> {
        Allocator {
            data: &mut self.data,
            signals: &mut self.circuit.signals,
            memories: &mut self.circuit.memories,
            nodes: &mut self.nodes,
            limit: self.limits.max_nodes,
        }
        .bind(range, array, signed, kind)
    }

    fn named(
        &mut self,
        path: &[String],
        name: &str,
        binding: Binding,
        kind: NetKind,
    ) -> Result<()> {
        self.reserve(1)?;
        let mut key = path.to_vec();
        key.push(name.to_owned());
        self.circuit
            .names
            .insert(key, NamedSignal { binding, kind });
        Ok(())
    }

    fn module(
        &mut self,
        module: &'a Module,
        path: Scope,
        mut ports: Connections,
        overrides: Symbols,
    ) -> Result<()> {
        if self.module_stack.len() >= MAX_HIERARCHY || self.module_stack.contains(&module.name) {
            return Err(Error::input(format!(
                "recursive or excessively deep instance {}",
                path.join(".")
            )));
        }
        self.module_stack.push(module.name.clone());
        self.register_instance(&path, &module.name)?;
        self.circuit.precision = if self.circuit.precision == 0 {
            module.timescale.precision
        } else {
            self.circuit.precision.min(module.timescale.precision)
        };
        let annotation = self.index.cell(&path, &module.name)?;
        let mut declarations = merge_declarations(module)?;
        for pin in &module.ports {
            declarations
                .entry(pin.clone())
                .or_insert_with(|| default_declaration(pin));
        }
        let mut symbols = Symbols::new();
        for parameter in &module.parameters {
            let constant = if let Some(value) = overrides.get(&parameter.name) {
                value.clone()
            } else {
                let name = |name: &str| symbols.get(name).cloned();
                let resolver = Resolver {
                    name: &name,
                    timescale: module.timescale,
                };
                let expr = resolver.expr(&parameter.value)?;
                Symbol::Constant(Expression::literal(expr.const_value()?, expr.signed))
            };
            symbols.insert(parameter.name.clone(), constant);
        }
        for (name, value) in &module.specparams {
            let value = delay_value(value, self.corner);
            let symbol = if let Expr::Real(text) = value {
                Symbol::Real(text.clone())
            } else {
                let name = |name: &str| symbols.get(name).cloned();
                let resolver = Resolver {
                    name: &name,
                    timescale: module.timescale,
                };
                let expr = resolver.expr(value)?;
                Symbol::Constant(Expression::literal(expr.const_value()?, expr.signed))
            };
            symbols.insert(name.clone(), symbol);
        }
        let mut staged_outputs = Vec::new();
        let mut outputs = Vec::new();
        for declaration in declarations.values() {
            if module
                .delayed_pins
                .iter()
                .any(|(_, alias)| alias == &declaration.name)
            {
                continue;
            }
            let name = |name: &str| symbols.get(name).cloned();
            let resolver = Resolver {
                name: &name,
                timescale: module.timescale,
            };
            let range = resolver.range(declaration.range.as_ref())?;
            let array = declaration
                .array
                .as_ref()
                .map(|bounds| resolver.range(Some(bounds)))
                .transpose()?;
            let connected = ports.remove(&declaration.name);
            let name = &declaration.name;
            let kind = declaration.kind;
            let attributes = NetAttributes {
                range,
                signed: declaration.signed,
                kind,
            };
            let binding = match declaration.direction {
                Direction::Input if array.is_none() => {
                    self.input(&path, name, attributes, connected)?
                }
                Direction::Inout if array.is_none() => self.inout(attributes, connected)?,
                Direction::Output if array.is_none() => {
                    let timed = annotation_has_output(&annotation, name)
                        || module.paths.iter().any(|arc| {
                            path_output_targets(&arc.output, name)
                                && arc
                                    .delays
                                    .iter()
                                    .any(|delay| !literal_zero(delay, self.corner))
                        });
                    let wired = self.index.has_wire(&path, name);
                    let visible = self.output(
                        attributes,
                        connected,
                        !timed && !wired && kind == NetKind::Variable,
                    )?;
                    outputs.push(visible);
                    if timed || wired {
                        let raw = self.bind(range, None, declaration.signed, kind)?;
                        let path_out = if wired && timed {
                            self.bind(range, None, declaration.signed, NetKind::Wire)?
                        } else if wired {
                            raw
                        } else {
                            visible
                        };
                        if timed {
                            staged_outputs.push((name.clone(), raw, path_out));
                        }
                        if wired {
                            let annotations = self.index.wire(&path, name);
                            self.inbound.push(Inbound {
                                binding: visible,
                                source: Some(Expression::read(path_out)),
                                annotations,
                            });
                        }
                        self.named(&path, name, visible, kind)?;
                        symbols.insert(name.clone(), Symbol::Binding(raw));
                        continue;
                    }
                    visible
                }
                Direction::Internal => self.bind(range, array, declaration.signed, kind)?,
                _ => {
                    return Err(Error::input(format!(
                        "unpacked array port {} is unsupported",
                        declaration.name
                    )));
                }
            };
            self.named(&path, name, binding, kind)?;
            symbols.insert(name.clone(), Symbol::Binding(binding));
        }
        for (pin, alias) in &module.delayed_pins {
            if let Some(Symbol::Binding(binding)) = symbols.get(pin).cloned() {
                if let Some(Symbol::Binding(previous)) =
                    symbols.insert(alias.clone(), Symbol::Binding(binding))
                    && previous.key != binding.key
                {
                    return Err(Error::input(format!(
                        "conflicting delayed specify pin {alias}"
                    )));
                }
                self.named(&path, alias, binding, NetKind::Wire)?;
            }
        }
        for declaration in declarations.values() {
            if let Some(initial) = &declaration.initial {
                let binding = binding(&symbols, &declaration.name)?;
                let expression = self.expression(&symbols, &path, module.timescale, initial)?;
                if declaration.kind == NetKind::Wire {
                    self.gate(
                        GateEval::Expr(expression),
                        Expression::read(binding),
                        GateTiming::inertial(Delays::default()),
                    )?;
                } else if let Key::Signal(id) = binding.key {
                    self.data.signals[id] = expression.assigned(&self.data, binding.range.width);
                } else {
                    return Err(Error::input(
                        "memory declaration initializer is unsupported",
                    ));
                }
            }
        }
        for item in &module.items {
            match item {
                Item::Continuous {
                    target,
                    value,
                    delays,
                    strength,
                } => {
                    self.implicit(&mut symbols, &path, target)?;
                    self.implicit(&mut symbols, &path, value)?;
                    let resolve = self.resolver(&symbols, &path, module.timescale);
                    let resolver = Resolver {
                        name: &resolve,
                        timescale: module.timescale,
                    };
                    let target = resolver.expr(target)?;
                    let expr = resolver.expr(value)?;
                    let delays = verilog_delays(delays, &resolver, self.corner)?;
                    let mut timing = GateTiming::inertial(delays);
                    if let Some(strength) = strength {
                        timing.strength = *strength;
                    }
                    self.gate(GateEval::Expr(expr), target, timing)?;
                }
                Item::Instance(instance) => {
                    for (_, expr) in &instance.connections {
                        if let Some(expr) = expr {
                            self.implicit(&mut symbols, &path, expr)?;
                        }
                    }
                    self.instance(instance, &symbols, &path, module.timescale)
                        .map_err(|error| {
                            error.at(format!("{}.{}", path.join("."), instance.name))
                        })?;
                }
                Item::Process { .. } => {}
            }
        }
        self.validate_outputs(&annotation, &symbols, &path)?;
        for (name, raw, visible) in staged_outputs {
            let selects_output =
                |output: &str| indexed(output).is_some_and(|(base, _)| base == name);
            let per_bit = module.paths.iter().any(|arc| selects_output(&arc.output))
                || annotation.iter().any(|entry| {
                    entry.cell.delays.iter().any(|delay| match &delay.kind {
                        DelayKind::IoPath { output, .. } => selects_output(output),
                        _ => false,
                    })
                });
            if per_bit {
                for lane in 0..raw.range.width {
                    let output = format!("{name}[{}]", raw.range.index(lane));
                    let timing = self.output_timing(
                        &symbols,
                        &path,
                        module.timescale,
                        &output,
                        &module.paths,
                        &annotation,
                    )?;
                    let source = Expression::select(Expression::read(raw), lane as i128, 1);
                    let target = Expression::select(Expression::read(visible), lane as i128, 1);
                    self.gate(GateEval::Expr(source), target, timing)?;
                }
            } else {
                let timing = self.output_timing(
                    &symbols,
                    &path,
                    module.timescale,
                    &name,
                    &module.paths,
                    &annotation,
                )?;
                self.gate(
                    GateEval::Expr(Expression::read(raw)),
                    Expression::read(visible),
                    timing,
                )?;
            }
        }
        self.checks(
            &annotation,
            &symbols,
            &path,
            &outputs,
            None,
            module.timescale,
        )?;
        for item in &module.items {
            if let Item::Process { repeat, body } = item {
                self.pending.push(Pending {
                    module,
                    path: path.clone(),
                    symbols: symbols.clone(),
                    body,
                    repeat: *repeat,
                });
            }
        }
        self.module_stack.pop();
        Ok(())
    }

    fn register_instance(&mut self, path: &[String], kind: &str) -> Result<()> {
        self.reserve(1)?;
        if !self.instances.insert(path.to_vec()) {
            return Err(Error::input(format!(
                "duplicate instance {} ({kind})",
                path.join(".")
            )));
        }
        Ok(())
    }

    fn instance(
        &mut self,
        instance: &Instance,
        symbols: &Symbols,
        parent: &[String],
        scale: Timescale,
    ) -> Result<()> {
        let mut path = parent.to_vec();
        path.push(instance.name.clone());
        let resolve = self.resolver(symbols, parent, scale);
        let resolver = Resolver {
            name: &resolve,
            timescale: scale,
        };
        let kind = &instance.kind;
        if let Some(module) = self.design.modules.get(kind) {
            let ports = connections(instance, &module.ports, &resolver)?;
            let mut overrides = Symbols::new();
            for (index, (name, value)) in instance.parameters.iter().enumerate() {
                let parameter = if let Some(name) = name {
                    module
                        .parameters
                        .iter()
                        .find(|parameter| parameter.name == *name && !parameter.local)
                } else {
                    module
                        .parameters
                        .iter()
                        .filter(|parameter| !parameter.local)
                        .nth(index)
                }
                .ok_or_else(|| Error::input(format!("unknown parameter for {kind}")))?;
                let expression = resolver.expr(value)?;
                let value = Expression::literal(expression.const_value()?, expression.signed);
                if overrides
                    .insert(parameter.name.clone(), Symbol::Constant(value))
                    .is_some()
                {
                    return Err(Error::input("duplicate parameter override"));
                }
            }
            self.module(module, path, ports, overrides)
        } else if let Some(cell) = self.library.get(kind) {
            let names = cell
                .pins
                .iter()
                .map(|pin| pin.name.clone())
                .collect::<Vec<_>>();
            let ports = connections(instance, &names, &resolver)?;
            self.liberty(cell, path, ports, scale)
        } else if let Some(primitive) = self.design.primitives.get(kind) {
            let ports = connections(instance, &primitive.ports, &resolver)?;
            self.udp(primitive, path, ports, scale)
        } else if is_builtin(kind) {
            let pins = instance
                .connections
                .iter()
                .map(|(pin, expr)| {
                    if pin.is_some() {
                        return Err(Error::input("built-in gate expects positional connections"));
                    }
                    resolver.expr(
                        expr.as_ref()
                            .ok_or_else(|| Error::input("empty built-in gate connection"))?,
                    )
                })
                .collect::<Result<Vec<_>>>()?;
            let mut timing =
                GateTiming::inertial(verilog_delays(&instance.delays, &resolver, self.corner)?);
            timing.strength = instance.strength.unwrap_or({
                if matches!(kind.as_str(), "pullup" | "pulldown") {
                    Strength::PULL
                } else {
                    Strength::STRONG
                }
            });
            self.builtin(kind, &pins, timing)
        } else {
            Err(Error::new(
                "UNKNOWN_CELL",
                format!("unknown module, primitive or Liberty cell {kind}"),
            ))
        }
    }

    fn liberty(
        &mut self,
        cell: &Cell,
        path: Scope,
        mut ports: Connections,
        scale: Timescale,
    ) -> Result<()> {
        self.register_instance(&path, &cell.name)?;
        let annotation = self.index.cell(&path, &cell.name)?;
        let mut pins = Symbols::new();
        let mut outputs = Vec::new();
        for pin in &cell.pins {
            let connection = ports.remove(&pin.name);
            let binding = match pin.direction {
                Direction::Input => {
                    self.input(&path, &pin.name, NetAttributes::SCALAR, connection)?
                }
                Direction::Inout => self.inout(NetAttributes::SCALAR, connection)?,
                Direction::Output => {
                    let binding = self.output(NetAttributes::SCALAR, connection, false)?;
                    outputs.push(binding);
                    binding
                }
                Direction::Internal => continue,
            };
            self.named(&path, &pin.name, binding, NetKind::Wire)?;
            pins.insert(pin.name.clone(), Symbol::Binding(binding));
        }
        self.validate_outputs(&annotation, &pins, &path)?;
        let mut direct = BTreeSet::new();
        let mut sequential_gate = None;
        let mut poison = outputs;
        if let Some(seq) = &cell.sequential {
            let mut states = Vec::new();
            for state in [&seq.output, &seq.inverted_output] {
                let bound = cell
                    .pins
                    .iter()
                    .find(|pin| {
                        pin.direction == Direction::Output
                            && pin.function.as_deref() == Some(state.as_str())
                            && pin.three_state.is_none()
                            && !annotation_has_output(&annotation, &pin.name)
                    })
                    .map(|pin| pin.name.as_str());
                let binding = if let Some(pin) = bound {
                    direct.insert(pin);
                    binding(&pins, pin)?
                } else {
                    self.bind(Range::SCALAR, None, false, NetKind::Variable)?
                };
                states.push(binding);
                pins.insert(state.clone(), Symbol::Binding(binding));
            }
            let expression =
                |source: &str| self.expression(&pins, &path, scale, &parse_function(source)?);
            let clock = expression(&seq.clock)?;
            let clear = seq.clear.as_deref().map(expression).transpose()?;
            let preset = seq.preset.as_deref().map(expression).transpose()?;
            let mut asynchronous = Vec::new();
            for control in [&clear, &preset].into_iter().flatten() {
                control.dependencies(&mut asynchronous);
            }
            let clock_pin = clock
                .direct_binding()
                .filter(|binding| {
                    !seq.latch && binding.range.width == 1 && !asynchronous.contains(&binding.key)
                })
                .map(|binding| binding.key);
            let sequential = Sequential {
                clock,
                clock_pin,
                data: expression(&seq.data)?,
                clear,
                preset,
                latch: seq.latch,
                simultaneous: seq.simultaneous,
            };
            let targets = Targets::Multiple(
                states
                    .iter()
                    .map(|binding| (Expression::read(*binding).place(&self.data), 1))
                    .collect(),
            );
            let gate = self.add_gate(
                GateEval::Sequential(Box::new(sequential)),
                targets,
                2,
                GateTiming::inertial(Delays::default()),
            )?;
            sequential_gate = Some(gate);
            poison = states;
        }
        for pin in &cell.pins {
            if pin.direction != Direction::Output || direct.contains(pin.name.as_str()) {
                continue;
            }
            let Some(name) = &pin.function else {
                return Err(Error::input(format!(
                    "Liberty output {}.{} has no Boolean function",
                    cell.name, pin.name
                )));
            };
            let expression = self.expression(&pins, &path, scale, &parse_function(name)?)?;
            let three_state = pin
                .three_state
                .as_ref()
                .map(|expr| -> Result<_> {
                    self.expression(&pins, &path, scale, &parse_function(expr)?)
                })
                .transpose()?;
            let target = Expression::read(binding(&pins, &pin.name)?);
            let timing = self.output_timing(&pins, &path, scale, &pin.name, &[], &annotation)?;
            self.gate(GateEval::Liberty(expression, three_state), target, timing)?;
        }
        self.checks(&annotation, &pins, &path, &poison, sequential_gate, scale)
    }

    fn udp(
        &mut self,
        primitive: &Primitive,
        path: Scope,
        mut ports: Connections,
        scale: Timescale,
    ) -> Result<()> {
        self.register_instance(&path, &primitive.name)?;
        let annotation = self.index.cell(&path, &primitive.name)?;
        let Some((output, inputs)) = primitive.ports.split_first() else {
            return Err(Error::input("empty UDP ports"));
        };
        let target = self.output(NetAttributes::SCALAR, ports.remove(output), false)?;
        self.named(&path, output, target, NetKind::Wire)?;
        let mut pins = Symbols::from([(output.clone(), Symbol::Binding(target))]);
        let mut expressions = Vec::new();
        for input in inputs {
            let binding = self.input(&path, input, NetAttributes::SCALAR, ports.remove(input))?;
            expressions.push(Expression::read(binding));
            self.named(&path, input, binding, NetKind::Wire)?;
            pins.insert(input.clone(), Symbol::Binding(binding));
        }
        self.validate_outputs(&annotation, &pins, &path)?;
        let timing = self.output_timing(&pins, &path, scale, output, &[], &annotation)?;
        let eval = GateEval::Udp {
            inputs: expressions,
            rows: primitive.rows.clone(),
            sequential: primitive.sequential,
            initial: primitive.initial,
        };
        let gate = self.gate(eval, Expression::read(target), timing)?;
        self.checks(
            &annotation,
            &pins,
            &path,
            &[target],
            primitive.sequential.then_some(gate),
            scale,
        )
    }

    fn builtin(&mut self, name: &str, pins: &[Expression], timing: GateTiming) -> Result<()> {
        let fail = || Error::input(format!("invalid connections for Verilog gate {name}"));
        let (outputs, value) = match name {
            "pullup" | "pulldown" if !pins.is_empty() => {
                let bit = Bit::from(name == "pullup");
                (pins, Expression::literal(Value::scalar(bit), false))
            }
            "buf" | "not" if pins.len() >= 2 => {
                let (input, outputs) = pins.split_last().ok_or_else(fail)?;
                let value = if name == "not" {
                    Expression::unary(Unary::Not, input.clone())
                } else {
                    logic_buffer(input.clone())
                };
                (outputs, value)
            }
            "bufif0" | "bufif1" | "notif0" | "notif1" if pins.len() == 3 => {
                let condition = if name.ends_with('0') {
                    Expression::unary(Unary::LogicalNot, pins[2].clone())
                } else {
                    pins[2].clone()
                };
                let value = if name.starts_with("not") {
                    Expression::unary(Unary::Not, pins[1].clone())
                } else {
                    logic_buffer(pins[1].clone())
                };
                let z = Expression::literal(Value::scalar(Bit::Z), false);
                (&pins[..1], Expression::mux(condition, value, z))
            }
            "and" | "nand" | "or" | "nor" | "xor" | "xnor" if pins.len() >= 2 => {
                let op = match name {
                    "and" | "nand" => Binary::And,
                    "or" | "nor" => Binary::Or,
                    _ => Binary::Xor,
                };
                let inputs = &pins[1..];
                let value = inputs[1..].iter().fold(inputs[0].clone(), |lhs, rhs| {
                    Expression::binary(op, lhs, rhs.clone())
                });
                let value = if matches!(name, "nand" | "nor" | "xnor") {
                    Expression::unary(Unary::Not, value)
                } else {
                    value
                };
                (&pins[..1], value)
            }
            _ => return Err(fail()),
        };
        for output in outputs {
            let mut driver = GateTiming::inertial(timing.default);
            driver.strength = timing.strength;
            self.gate(GateEval::Expr(value.clone()), output.clone(), driver)?;
        }
        Ok(())
    }

    fn input(
        &mut self,
        path: &[String],
        name: &str,
        attrs: NetAttributes,
        connected: Option<Expression>,
    ) -> Result<Binding> {
        if self.index.has_wire(path, name) {
            let binding = self.bind(attrs.range, None, attrs.signed, attrs.kind)?;
            let annotations = self.index.wire(path, name);
            let source = if connected.is_none() && path.len() == 1 {
                let external = self.bind(attrs.range, None, attrs.signed, attrs.kind)?;
                self.circuit.stimulus_pins.insert(binding.key, external);
                Some(Expression::read(external))
            } else {
                connected
            };
            self.inbound.push(Inbound {
                binding,
                source,
                annotations,
            });
            return Ok(binding);
        }
        if let Some(expression) = connected {
            if let Some(binding) = alias(&expression, attrs.range, attrs.signed) {
                return Ok(binding);
            }
            let binding = self.bind(attrs.range, None, attrs.signed, attrs.kind)?;
            self.gate(
                GateEval::Expr(expression),
                Expression::read(binding),
                GateTiming::inertial(Delays::default()),
            )?;
            Ok(binding)
        } else {
            self.bind(attrs.range, None, attrs.signed, attrs.kind)
        }
    }

    fn inout(&mut self, attrs: NetAttributes, connected: Option<Expression>) -> Result<Binding> {
        if let Some(expression) = connected {
            alias(&expression, attrs.range, attrs.signed)
                .ok_or_else(|| Error::input("inout connection must alias a same-width net"))
        } else {
            self.bind(attrs.range, None, attrs.signed, attrs.kind)
        }
    }

    fn output(
        &mut self,
        attrs: NetAttributes,
        connected: Option<Expression>,
        variable: bool,
    ) -> Result<Binding> {
        if let Some(expression) = connected {
            if !variable && let Some(binding) = alias(&expression, attrs.range, attrs.signed) {
                return Ok(binding);
            }
            let binding = self.bind(attrs.range, None, attrs.signed, attrs.kind)?;
            self.gate(
                GateEval::Expr(Expression::read(binding)),
                expression,
                GateTiming::inertial(Delays::default()),
            )?;
            Ok(binding)
        } else {
            self.bind(attrs.range, None, attrs.signed, attrs.kind)
        }
    }

    fn resolve_inputs(&mut self) -> Result<()> {
        for inbound in std::mem::take(&mut self.inbound) {
            let width = inbound.binding.range.width;
            let source = inbound
                .source
                .unwrap_or_else(|| Expression::literal(Value::fill(width, Bit::Z), false));
            if inbound.annotations.iter().all(|(lane, _)| lane.is_none()) {
                let annotations = inbound
                    .annotations
                    .iter()
                    .flat_map(|(_, annotation)| annotation.iter().map(|wire| (false, wire)));
                self.connect_wire(Expression::read(inbound.binding), source, annotations, None)?;
                continue;
            }

            // Split a packed port only when one of its bits carries a specific delay.
            let mut lanes = BTreeMap::new();
            for (index, annotations) in &inbound.annotations {
                let offset = index
                    .map(|index| {
                        usize::try_from(inbound.binding.range.offset(i128::from(index)))
                            .ok()
                            .filter(|lane| *lane < width)
                            .ok_or_else(|| {
                                Error::new(
                                    "SDF_ENDPOINT",
                                    format!("SDF target bit {index} is outside the port range"),
                                )
                            })
                    })
                    .transpose()?;
                lanes.insert(offset, annotations);
            }
            let source = if source.width == width {
                source
            } else {
                let raw = self.bind(inbound.binding.range, None, source.signed, NetKind::Wire)?;
                self.gate(
                    GateEval::Expr(source),
                    Expression::read(raw),
                    GateTiming::inertial(Delays::default()),
                )?;
                Expression::read(raw)
            };
            for lane in 0..width {
                let annotations = lanes
                    .get(&None)
                    .into_iter()
                    .flat_map(|wires| wires.iter().map(|wire| (false, wire)))
                    .chain(
                        lanes
                            .get(&Some(lane))
                            .into_iter()
                            .flat_map(|wires| wires.iter().map(|wire| (true, wire))),
                    );
                let target = Expression::select(Expression::read(inbound.binding), lane as i128, 1);
                let from = Expression::select(source.clone(), lane as i128, 1);
                self.connect_wire(target, from, annotations, Some((lane, width)))?;
            }
        }
        Ok(())
    }

    fn connect_wire<'s>(
        &mut self,
        target: Expression,
        source: Expression,
        annotations: impl Iterator<Item = (bool, &'s WireAnnotation<'a>)>,
        lane: Option<(usize, usize)>,
    ) -> Result<()>
    where
        'a: 's,
    {
        let mut interconnects = BTreeMap::<_, Delays>::new();
        let mut port = Delays::default();
        for (specific, annotation) in annotations {
            let delay = if let Some(source) = &annotation.source {
                interconnects
                    .entry((source.as_slice(), specific))
                    .or_default()
            } else {
                &mut port
            };
            delay.apply(annotation.values, annotation.corner, annotation.incremental)?;
        }
        if interconnects.is_empty() {
            self.gate(GateEval::Expr(source), target, GateTiming::transport(port))?;
            return Ok(());
        }
        let intermediate = if port.zero() {
            target.clone()
        } else {
            let range = Range::new((target.width - 1) as i64, 0)?;
            Expression::read(self.bind(range, None, false, NetKind::Wire)?)
        };
        for ((endpoint, specific), delay) in interconnects {
            let source = self.named_expression(endpoint)?;
            let source = if let Some((lane, width)) = lane
                && !specific
                && source.width == width
            {
                Expression::select(source, lane as i128, 1)
            } else {
                source
            };
            if source.width != intermediate.width {
                return Err(Error::new(
                    "SDF_ENDPOINT",
                    format!(
                        "interconnect source {} width {} does not match destination width {}",
                        endpoint.join("."),
                        source.width,
                        intermediate.width
                    ),
                ));
            }
            self.gate(
                GateEval::Expr(source),
                intermediate.clone(),
                GateTiming::transport(delay),
            )?;
        }
        if !port.zero() {
            self.gate(
                GateEval::Expr(intermediate),
                target,
                GateTiming::transport(port),
            )?;
        }
        Ok(())
    }

    fn named_expression(&self, path: &[String]) -> Result<Expression> {
        if let Some(signal) = self.circuit.names.get(path) {
            return Ok(Expression::read(signal.binding));
        }
        if let Some((last, parent)) = path.split_last()
            && let Some((pin, index)) = indexed(last)
        {
            let mut key = parent.to_vec();
            key.push(pin.to_owned());
            if let Some(signal) = self.circuit.names.get(&key) {
                return Ok(Expression::select(
                    Expression::read(signal.binding),
                    signal.binding.range.offset(i128::from(index)),
                    1,
                ));
            }
        }
        Err(Error::new(
            "SDF_ENDPOINT",
            format!("unknown SDF source {}", path.join(".")),
        ))
    }

    fn validate_outputs(
        &self,
        annotation: &[CellAnnotation<'_>],
        symbols: &Symbols,
        path: &[String],
    ) -> Result<()> {
        for entry in annotation {
            for delay in &entry.cell.delays {
                if let DelayKind::IoPath { output, .. } = &delay.kind {
                    pin(symbols, output, Edge::Any).map_err(|error| error.at(path.join(".")))?;
                }
            }
        }
        Ok(())
    }

    fn output_timing(
        &self,
        symbols: &Symbols,
        path: &[String],
        scale: Timescale,
        output: &str,
        specify: &[rustsim_ir::verilog::SpecifyPath],
        annotation: &[CellAnnotation<'_>],
    ) -> Result<GateTiming> {
        let lookup = self.resolver(symbols, path, scale);
        let resolver = Resolver {
            name: &lookup,
            timescale: scale,
        };
        let mut arcs = Vec::new();
        let output_matches =
            |name: &str| name == output || indexed(output).is_some_and(|(base, _)| base == name);
        for arc in specify.iter().filter(|arc| output_matches(&arc.output)) {
            let delays = verilog_delays(&arc.delays, &resolver, self.corner)?;
            if !delays.zero() || annotation_has_output(annotation, output) {
                arcs.push(Arc {
                    source: pin(symbols, &arc.input, arc.edge)?,
                    condition: arc
                        .condition
                        .as_ref()
                        .map(|condition| resolver.expr(condition))
                        .transpose()?,
                    fallback: arc.fallback,
                    delays,
                });
            }
        }
        for entry in annotation {
            for delay in &entry.cell.delays {
                let DelayKind::IoPath {
                    input,
                    output: destination,
                    condition,
                } = &delay.kind
                else {
                    continue;
                };
                if !output_matches(destination) {
                    continue;
                }
                let source = pin(symbols, &input.port, input.edge)?;
                let predicate = match condition {
                    Condition::If(expr) => Some(resolver.expr(expr)?),
                    _ => input
                        .condition
                        .as_ref()
                        .map(|expr| resolver.expr(expr))
                        .transpose()?,
                };
                let fallback = matches!(condition, Condition::Else);
                let mut matched = false;
                for arc in arcs.iter_mut().filter(|arc| {
                    arc.source.key == source.key
                        && arc.source.bit == source.bit
                        && (source.edge == Edge::Any || source.edge == arc.source.edge)
                        && arc.fallback == fallback
                        && arc.condition == predicate
                }) {
                    arc.delays
                        .apply(&delay.values, entry.corner, delay.incremental)?;
                    matched = true;
                }
                if matched {
                    continue;
                }
                let mut delays = Delays::default();
                delays.apply(&delay.values, entry.corner, delay.incremental)?;
                arcs.push(Arc {
                    source,
                    condition: predicate,
                    fallback,
                    delays,
                });
            }
        }
        Ok(GateTiming {
            default: Delays::default(),
            arcs,
            transport: false,
            strength: Strength::STRONG,
        })
    }

    fn checks(
        &mut self,
        annotation: &[CellAnnotation<'_>],
        symbols: &Symbols,
        path: &[String],
        poison: &[Binding],
        sequential: Option<usize>,
        scale: Timescale,
    ) -> Result<()> {
        for entry in annotation {
            for check in &entry.cell.checks {
                let Some(limit) = check.limit.select(entry.corner) else {
                    continue;
                };
                let paired_limit = check
                    .companion
                    .and_then(|companion| companion.select(entry.corner));
                if limit < 0 && paired_limit.is_none_or(|paired| paired.saturating_add(limit) < 0) {
                    return Err(Error::new(
                        "SDF_NEGATIVE_LIMIT",
                        format!(
                            "{} {} requires a nonnegative combined timing window",
                            path.join("."),
                            check.kind.name()
                        ),
                    ));
                }
                let stamp_delay = paired_limit
                    .filter(|paired| *paired < 0)
                    .map(|paired| {
                        u64::try_from(paired.unsigned_abs())
                            .map_err(|_| rustsim_ir::time::overflow())
                    })
                    .transpose()?
                    .unwrap_or(0);
                let resolve = self.resolver(symbols, path, scale);
                let resolver = Resolver {
                    name: &resolve,
                    timescale: scale,
                };
                let event = |port: &PortEvent| pin(symbols, &port.port, port.edge);
                let condition = |port: &PortEvent| {
                    port.condition
                        .as_ref()
                        .map(|expr| resolver.expr(expr))
                        .transpose()
                };
                let timing = Check {
                    instance: path.join("."),
                    data_name: check.data.port.clone(),
                    clock_name: check.reference.as_ref().unwrap_or(&check.data).port.clone(),
                    data: event(&check.data)?,
                    reference: check.reference.as_ref().map(event).transpose()?,
                    data_condition: condition(&check.data)?,
                    reference_condition: check
                        .reference
                        .as_ref()
                        .map(condition)
                        .transpose()?
                        .flatten(),
                    kind: check.kind,
                    limit,
                    stamp_delay,
                    poison: poison.to_vec(),
                    sequential,
                };
                if let Some(existing) = self
                    .circuit
                    .checks
                    .iter_mut()
                    .rev()
                    .take_while(|entry| entry.instance == timing.instance)
                    .find(|entry| {
                        entry.kind == timing.kind
                            && entry.data == timing.data
                            && entry.reference == timing.reference
                            && entry.data_condition == timing.data_condition
                            && entry.reference_condition == timing.reference_condition
                    })
                {
                    *existing = timing;
                    continue;
                }
                self.reserve(1)?;
                let id = self.circuit.checks.len();
                self.circuit.watches_mut(timing.data.key).checks.push(id);
                if let Some(reference) = timing.reference
                    && reference.key != timing.data.key
                {
                    self.circuit.watches_mut(reference.key).checks.push(id);
                }
                self.circuit.checks.push(timing);
            }
        }
        Ok(())
    }

    fn expression(
        &self,
        symbols: &Symbols,
        scope: &[String],
        scale: Timescale,
        ast: &Expr,
    ) -> Result<Expression> {
        let name = self.resolver(symbols, scope, scale);
        Resolver {
            name: &name,
            timescale: scale,
        }
        .expr(ast)
    }

    fn resolver<'s>(
        &'s self,
        symbols: &'s Symbols,
        scope: &'s [String],
        _scale: Timescale,
    ) -> impl Fn(&str) -> Option<Symbol> + Copy + 's {
        move |name| {
            symbols
                .get(name)
                .cloned()
                .or_else(|| hierarchical(&self.circuit.names, scope, name))
        }
    }

    fn implicit(
        &mut self,
        symbols: &mut Symbols,
        path: &[String],
        expression: &Expr,
    ) -> Result<()> {
        match expression {
            Expr::Name(name)
                if !name.starts_with('$') && !name.contains('.') && !symbols.contains_key(name) =>
            {
                let binding = self.bind(Range::SCALAR, None, false, NetKind::Wire)?;
                self.named(path, name, binding, NetKind::Wire)?;
                symbols.insert(name.clone(), Symbol::Binding(binding));
            }
            Expr::Concat(parts) => {
                for expr in parts {
                    self.implicit(symbols, path, expr)?;
                }
            }
            Expr::Select(base, _) => self.implicit(symbols, path, base)?,
            _ => {}
        }
        Ok(())
    }

    fn gate(&mut self, eval: GateEval, target: Expression, timing: GateTiming) -> Result<usize> {
        if !target.fixed_places() {
            return Err(Error::input(
                "structural driver requires a static net target",
            ));
        }
        self.add_gate(eval, target.targets(&self.data), target.width, timing)
    }

    fn add_gate(
        &mut self,
        eval: GateEval,
        targets: Targets,
        width: usize,
        timing: GateTiming,
    ) -> Result<usize> {
        self.reserve(1)?;
        let mut drives = Vec::new();
        let mut rhs_offset = 0i128;
        let pieces = match targets {
            Targets::Single(place) => vec![(place, width)],
            Targets::Multiple(pieces) => pieces,
        };
        for (place, piece_width) in pieces {
            if let Some(Place {
                key: Key::Signal(signal),
                offset,
                width,
                ..
            }) = place
            {
                let net_width = self.data.signals[signal].width();
                let start = offset.max(0).min(net_width as i128);
                let end = (offset + width as i128).max(0).min(net_width as i128);
                if end > start {
                    self.reserve(net_width)?;
                    let net = &mut self.circuit.signals[signal];
                    let driver = net.drivers.len();
                    net.mixed_strength |= timing.strength != Strength::STRONG;
                    net.drivers.push(NetDrive {
                        value: Value::fill(net_width, Bit::Z),
                        strength: timing.strength,
                    });
                    drives.push(Drive {
                        signal,
                        offset: start as usize,
                        width: (end - start) as usize,
                        rhs_offset: (rhs_offset + start - offset) as usize,
                        driver,
                    });
                }
            } else if place.is_some() {
                return Err(Error::input(
                    "continuous drive of a memory word is unsupported",
                ));
            }
            rhs_offset += piece_width as i128;
        }
        let mut keys = Vec::new();
        eval.keys(&mut keys);
        keys.sort_unstable();
        keys.dedup();
        let gate = self.circuit.gates.len();
        for key in &keys {
            self.circuit.watches_mut(*key).gates.push(gate);
        }
        for (id, arc) in timing.arcs.iter().enumerate() {
            self.circuit
                .watches_mut(arc.source.key)
                .arcs
                .push((gate, id));
        }
        self.circuit.gates.push(Gate {
            eval,
            drives,
            width,
            timing,
            level: 0,
            parallel_safe: false,
        });
        Ok(gate)
    }

    fn compile_processes(&mut self) -> Result<()> {
        for pending in std::mem::take(&mut self.pending) {
            let names = |name: &str| {
                pending
                    .symbols
                    .get(name)
                    .cloned()
                    .or_else(|| hierarchical(&self.circuit.names, &pending.path, name))
            };
            let resolver = Resolver {
                name: &names,
                timescale: pending.module.timescale,
            };
            let mut allocator = Allocator {
                data: &mut self.data,
                signals: &mut self.circuit.signals,
                memories: &mut self.circuit.memories,
                nodes: &mut self.nodes,
                limit: self.limits.max_nodes,
            };
            let mut allocate = |declaration: &Declaration| {
                let range = resolver.range(declaration.range.as_ref())?;
                let array = declaration
                    .array
                    .as_ref()
                    .map(|bounds| resolver.range(Some(bounds)))
                    .transpose()?;
                Ok(Symbol::Binding(allocator.bind(
                    range,
                    array,
                    declaration.signed,
                    NetKind::Variable,
                )?))
            };
            let program = process::compile(
                pending.path.join("."),
                pending.module,
                &names,
                &mut allocate,
                pending.body,
                pending.repeat,
            )?;
            self.reserve(program.code.len())?;
            let mut keys = Vec::new();
            for instruction in &program.code {
                if let process::Instruction::Await(wait) = instruction {
                    wait.dependencies(&mut keys);
                }
            }
            keys.sort_unstable();
            keys.dedup();
            let id = self.circuit.programs.len();
            for key in keys {
                self.circuit.watches_mut(key).programs.push(id);
            }
            self.circuit.programs.push(program);
        }
        Ok(())
    }

    fn finish(&mut self) {
        let mut visible = vec![false; self.circuit.signals.len()];
        for signal in self.circuit.names.values() {
            if let Key::Signal(id) = signal.binding.key {
                visible[id] = true;
            }
        }
        let signals = &self.circuit.signals;
        for gate in &mut self.circuit.gates {
            gate.drives.retain(|drive| {
                let watches = &signals[drive.signal].watches;
                visible[drive.signal]
                    || !watches.gates.is_empty()
                    || !watches.programs.is_empty()
                    || !watches.checks.is_empty()
                    || !watches.arcs.is_empty()
            });
        }
        let gates = &mut self.circuit.gates;
        let mut fanout = vec![Vec::new(); gates.len()];
        let mut degree = vec![0usize; gates.len()];
        for (id, gate) in gates.iter().enumerate() {
            if gate.eval.sequential() {
                continue;
            }
            for drive in &gate.drives {
                for &next in &self.circuit.signals[drive.signal].watches.gates {
                    fanout[id].push(next);
                    degree[next] += 1;
                }
            }
        }
        let mut ready = degree
            .iter()
            .enumerate()
            .filter_map(|(id, count)| (*count == 0).then_some(id))
            .collect::<VecDeque<_>>();
        while let Some(id) = ready.pop_front() {
            let level = gates[id].level + 1;
            for &next in &fanout[id] {
                gates[next].level = gates[next].level.max(level);
                degree[next] -= 1;
                if degree[next] == 0 {
                    ready.push_back(next);
                }
            }
        }
        for (id, gate) in gates.iter_mut().enumerate() {
            gate.parallel_safe =
                degree[id] == 0 && matches!(gate.eval, GateEval::Expr(_) | GateEval::Liberty(..));
        }
    }
}

fn reserve_nodes(nodes: &mut usize, limit: usize, amount: usize) -> Result<()> {
    *nodes = nodes
        .checked_add(amount)
        .filter(|nodes| *nodes <= limit)
        .ok_or_else(|| {
            Error::new(
                "NODE_LIMIT",
                format!("elaboration exceeded {limit} nodes and storage bits"),
            )
        })?;
    Ok(())
}

struct Allocator<'a> {
    data: &'a mut Data,
    signals: &'a mut Vec<Net>,
    memories: &'a mut Vec<Watches>,
    nodes: &'a mut usize,
    limit: usize,
}

impl Allocator<'_> {
    fn bind(
        &mut self,
        range: Range,
        array: Option<Range>,
        signed: bool,
        kind: NetKind,
    ) -> Result<Binding> {
        let initial = match kind {
            NetKind::Wire => Bit::Z,
            NetKind::Variable => Bit::X,
            NetKind::Supply(bit) => bit,
        };
        let size = range
            .width
            .saturating_mul(array.map_or(1, |range| range.width))
            .saturating_add(1);
        reserve_nodes(self.nodes, self.limit, size)?;
        let key = if let Some(array) = array {
            let id = self.data.memories.len();
            self.data
                .memories
                .push(vec![Value::fill(range.width, initial); array.width]);
            self.memories.push(Watches::default());
            Key::Memory(id)
        } else {
            let id = self.data.signals.len();
            self.data.signals.push(Value::fill(range.width, initial));
            self.signals.push(Net {
                drivers: Vec::new(),
                mixed_strength: false,
                watches: Watches::default(),
            });
            Key::Signal(id)
        };
        Ok(Binding {
            key,
            range,
            array,
            signed,
        })
    }
}

#[derive(Clone, Copy)]
struct NetAttributes {
    range: Range,
    signed: bool,
    kind: NetKind,
}

impl NetAttributes {
    const SCALAR: Self = Self {
        range: Range::SCALAR,
        signed: false,
        kind: NetKind::Wire,
    };
}

fn alias(expression: &Expression, range: Range, signed: bool) -> Option<Binding> {
    let binding = expression.direct_binding()?;
    (binding.range.width == range.width).then_some(Binding {
        range,
        signed,
        ..binding
    })
}

fn default_declaration(name: &str) -> Declaration {
    Declaration {
        name: name.to_owned(),
        direction: Direction::Internal,
        kind: NetKind::Wire,
        signed: false,
        range: None,
        array: None,
        initial: None,
    }
}

fn merge_declarations(module: &Module) -> Result<BTreeMap<String, Declaration>> {
    let mut out: BTreeMap<String, Declaration> = BTreeMap::new();
    for declaration in &module.declarations {
        if let Some(existing) = out.get_mut(&declaration.name) {
            if declaration.direction != Direction::Internal {
                if existing.direction != Direction::Internal {
                    return Err(Error::input(format!(
                        "duplicate port declaration {}",
                        declaration.name
                    )));
                }
                existing.direction = declaration.direction;
            }
            if declaration.kind != NetKind::Wire {
                existing.kind = declaration.kind;
            }
            if declaration.range.is_some() {
                existing.range = declaration.range.clone();
            }
            if declaration.array.is_some() {
                existing.array = declaration.array.clone();
            }
            if declaration.initial.is_some() {
                existing.initial = declaration.initial.clone();
            }
            existing.signed |= declaration.signed;
        } else {
            out.insert(declaration.name.clone(), declaration.clone());
        }
    }
    Ok(out)
}

fn connections(
    instance: &Instance,
    ports: &[String],
    resolver: &Resolver<'_>,
) -> Result<Connections> {
    let mut out = BTreeMap::new();
    for (index, (name, expression)) in instance.connections.iter().enumerate() {
        let port = if let Some(name) = name {
            if !ports.contains(name) {
                return Err(Error::input(format!(
                    "{} has no port {name}",
                    instance.kind
                )));
            }
            name
        } else {
            ports.get(index).ok_or_else(|| {
                Error::input(format!("too many positional ports on {}", instance.kind))
            })?
        };
        if let Some(expression) = expression
            && out
                .insert(port.clone(), resolver.expr(expression)?)
                .is_some()
        {
            return Err(Error::input(format!("duplicate port connection {port}")));
        }
    }
    Ok(out)
}

fn binding(symbols: &Symbols, name: &str) -> Result<Binding> {
    match symbols.get(name) {
        Some(Symbol::Binding(binding)) if binding.array.is_none() => Ok(*binding),
        _ => Err(Error::new("SDF_ENDPOINT", format!("unknown pin {name}"))),
    }
}

fn pin(symbols: &Symbols, name: &str, edge: Edge) -> Result<Pin> {
    if let Ok(binding) = binding(symbols, name) {
        return Ok(Pin::new(binding, 0, edge));
    }
    if let Some((base, index)) = indexed(name) {
        let binding = binding(symbols, base)?;
        if let Ok(offset) = usize::try_from(binding.range.offset(i128::from(index)))
            && offset < binding.range.width
        {
            return Ok(Pin::new(binding, offset, edge));
        }
    }
    Err(Error::new("SDF_ENDPOINT", format!("unknown pin {name}")))
}

fn hierarchical(
    names: &BTreeMap<Scope, NamedSignal>,
    current: &[String],
    name: &str,
) -> Option<Symbol> {
    if !name.contains('.') {
        return None;
    }
    let parts = name.split('.').map(str::to_owned).collect::<Vec<_>>();
    for depth in (0..=current.len()).rev() {
        let mut lookup = current[..depth].to_vec();
        lookup.extend_from_slice(&parts);
        if let Some(signal) = names.get(&lookup) {
            return Some(Symbol::Binding(signal.binding));
        }
    }
    None
}

fn path_output_targets(path: &str, name: &str) -> bool {
    path == name || indexed(path).is_some_and(|(base, _)| base == name)
}

fn logic_buffer(input: Expression) -> Expression {
    Expression::unary(Unary::Not, Expression::unary(Unary::Not, input))
}

fn annotation_has_output(annotations: &[CellAnnotation<'_>], name: &str) -> bool {
    annotations.iter().any(|annotation| {
        annotation.cell.delays.iter().any(|delay| {
        matches!(&delay.kind, DelayKind::IoPath { output, .. } if path_output_targets(output, name))
    })
    })
}

fn delay_value(delay: &DelayValue, corner: Corner) -> &Expr {
    match delay {
        DelayValue::Single(value) => value,
        DelayValue::Triple(values) => {
            &values[match corner {
                Corner::Min => 0,
                Corner::Typ => 1,
                Corner::Max => 2,
            }]
        }
    }
}

fn literal_zero(delay: &DelayValue, corner: Corner) -> bool {
    matches!(delay_value(delay, corner), Expr::Literal(value, _) if value.to_u64() == Some(0))
}

fn verilog_delays(
    delays: &[DelayValue],
    resolver: &Resolver<'_>,
    corner: Corner,
) -> Result<Delays> {
    let delays = delays
        .iter()
        .map(|delay| process::Delay::compile(delay_value(delay, corner), resolver)?.fixed())
        .collect::<Result<Vec<_>>>()?;
    Delays::from_verilog(&delays)
}
