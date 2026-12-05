use crate::expression::{Data, Expression, Key, Resolver, Symbol};
use rustsim_ir::time::{Tick, Timescale, overflow};
use rustsim_ir::verilog::{CaseKind, Edge, Expr, Module, Stmt};
use rustsim_ir::{Bit, Error, Result, Value};
use std::collections::BTreeMap;

pub(crate) struct Program {
    pub scope: String,
    pub code: Vec<Instruction>,
    pub counters: usize,
    pub start: usize,
}

pub(crate) enum Instruction {
    Set {
        target: Expression,
        value: Expression,
        nba: bool,
        delay: Option<Delay>,
    },
    Pause(Delay),
    Await(Wait),
    Branch {
        test: Expression,
        otherwise: usize,
    },
    Case {
        value: Expression,
        kind: CaseKind,
        arms: Vec<(Vec<Expression>, usize)>,
        default: usize,
    },
    Jump(usize),
    Repeat {
        count: Expression,
        slot: usize,
        end: usize,
    },
    Next {
        slot: usize,
        start: usize,
    },
    System(System, Vec<Argument>),
    End,
}

pub(crate) enum Wait {
    Edge(Vec<(Edge, Expression)>),
    Change(Vec<Key>),
    Condition(Expression),
}

impl Wait {
    pub fn dependencies(&self, out: &mut Vec<Key>) {
        match self {
            Self::Edge(edges) => {
                for (_, expression) in edges {
                    expression.dependencies(out);
                }
            }
            Self::Change(keys) => out.extend(keys),
            Self::Condition(value) => value.dependencies(out),
        }
    }

    pub fn direct(&self) -> Option<(Edge, Key)> {
        if let Self::Edge(edges) = self
            && let [(edge, expression)] = edges.as_slice()
            && let Some(binding) = expression.direct_binding()
        {
            return Some((*edge, binding.key));
        }
        None
    }
}

pub(crate) enum Delay {
    Fixed(Tick),
    Dynamic(Box<Expression>, Tick),
}

impl Delay {
    pub fn compile(expr: &Expr, resolver: &Resolver<'_>) -> Result<Self> {
        if let Expr::Real(text) = expr {
            return Ok(Self::Fixed(resolver.timescale.delay(text)?));
        }
        if let Expr::Name(name) = expr
            && let Some(Symbol::Real(text)) = (resolver.name)(name)
        {
            return Ok(Self::Fixed(resolver.timescale.delay(&text)?));
        }
        let value = resolver.expr(expr)?;
        if let Ok(constant) = value.const_value() {
            return Ok(Self::Fixed(scaled_integer(
                &constant,
                value.signed,
                resolver.timescale.unit,
            )?));
        }
        Ok(Self::Dynamic(Box::new(value), resolver.timescale.unit))
    }

    pub fn eval(&self, data: &Data) -> Result<Tick> {
        match self {
            Self::Fixed(ticks) => Ok(*ticks),
            Self::Dynamic(value, scale) => scaled_integer(&value.value(data), value.signed, *scale),
        }
    }

    pub fn fixed(&self) -> Result<Tick> {
        match self {
            Self::Fixed(ticks) => Ok(*ticks),
            Self::Dynamic(_, _) => Err(Error::input("constant gate delay required")),
        }
    }
}

fn scaled_integer(value: &Value, signed: bool, scale: Tick) -> Result<Tick> {
    if !value.known() {
        // Verilog treats an X/Z procedural delay as zero.
        return Ok(0);
    }
    if signed && value.bit(value.width() - 1) == Bit::One {
        return Err(Error::input("negative Verilog delay"));
    }
    value
        .to_u64()
        .and_then(|ticks| ticks.checked_mul(scale))
        .ok_or_else(overflow)
}

#[derive(Clone, Copy)]
pub(crate) enum System {
    Display,
    Write,
    Strobe,
    Finish,
    Fatal,
    Error,
}

pub(crate) enum Argument {
    Text(String),
    Expr(Expression),
}

impl Instruction {
    fn reads(&self, out: &mut Vec<Key>) {
        match self {
            Self::Set { value, .. }
            | Self::Branch { test: value, .. }
            | Self::Repeat { count: value, .. } => value.dependencies(out),
            Self::Case { value, arms, .. } => {
                value.dependencies(out);
                for (patterns, _) in arms {
                    for pattern in patterns {
                        pattern.dependencies(out);
                    }
                }
            }
            Self::System(_, args) => {
                for arg in args {
                    if let Argument::Expr(value) = arg {
                        value.dependencies(out);
                    }
                }
            }
            _ => {}
        }
    }
}

pub(crate) fn compile(
    scope: String,
    module: &Module,
    symbols: &dyn Fn(&str) -> Option<Symbol>,
    allocate: &mut dyn FnMut(&rustsim_ir::verilog::Declaration) -> Result<Symbol>,
    body: &Stmt,
    repeat: bool,
) -> Result<Program> {
    let mut compiler = Compiler {
        code: Vec::new(),
        counters: 0,
        timescale: module.timescale,
        tasks: &module.tasks,
        stack: Vec::new(),
        allocate,
    };
    compiler.statement(body, symbols)?;
    compiler.code.push(if repeat {
        Instruction::Jump(0)
    } else {
        Instruction::End
    });
    Ok(Program {
        scope,
        code: compiler.code,
        counters: compiler.counters,
        start: usize::from(matches!(body, Stmt::Combinational(_))),
    })
}

struct Compiler<'a> {
    code: Vec<Instruction>,
    counters: usize,
    timescale: Timescale,
    tasks: &'a BTreeMap<String, rustsim_ir::verilog::Task>,
    stack: Vec<String>,
    allocate: &'a mut dyn FnMut(&rustsim_ir::verilog::Declaration) -> Result<Symbol>,
}

impl Compiler<'_> {
    fn statement(&mut self, body: &Stmt, names: &dyn Fn(&str) -> Option<Symbol>) -> Result<()> {
        let resolver = Resolver {
            name: names,
            timescale: self.timescale,
        };
        match body {
            Stmt::Empty => {}
            Stmt::Block(statements) => {
                for statement in statements {
                    self.statement(statement, names)?;
                }
            }
            Stmt::Assign(assign) => {
                let target = resolver.expr(&assign.target)?;
                if !target.assignable() {
                    return Err(Error::input(
                        "procedural assignment requires a signal or memory target",
                    ));
                }
                self.code.push(Instruction::Set {
                    target,
                    value: resolver.expr(&assign.value)?,
                    nba: assign.nonblocking,
                    delay: assign
                        .delay
                        .as_ref()
                        .map(|delay| Delay::compile(delay, &resolver))
                        .transpose()?,
                });
            }
            Stmt::Delay(delay, statement) => {
                self.code
                    .push(Instruction::Pause(Delay::compile(delay, &resolver)?));
                self.statement(statement, names)?;
            }
            Stmt::Event(events, statement) => {
                if let Some(events) = events {
                    let events = events
                        .iter()
                        .map(|event| Ok((event.edge, resolver.expr(&event.value)?)))
                        .collect::<Result<_>>()?;
                    self.code.push(Instruction::Await(Wait::Edge(events)));
                    self.statement(statement, names)?;
                } else {
                    self.combinational(statement, names)?;
                }
            }
            Stmt::Combinational(statement) => self.combinational(statement, names)?,
            Stmt::Wait(test, statement) => {
                self.code
                    .push(Instruction::Await(Wait::Condition(resolver.expr(test)?)));
                self.statement(statement, names)?;
            }
            Stmt::If(test, yes, no) => {
                let branch = self.hole();
                self.statement(yes, names)?;
                let jump = self.hole();
                self.code[branch] = Instruction::Branch {
                    test: resolver.expr(test)?,
                    otherwise: self.code.len(),
                };
                self.statement(no, names)?;
                self.code[jump] = Instruction::Jump(self.code.len());
            }
            Stmt::Case {
                kind,
                value,
                arms,
                default,
            } => {
                let case = self.hole();
                let mut branches = Vec::new();
                let mut exits = Vec::new();
                for (patterns, stmt) in arms {
                    branches.push((
                        patterns
                            .iter()
                            .map(|pattern| resolver.expr(pattern))
                            .collect::<Result<_>>()?,
                        self.code.len(),
                    ));
                    self.statement(stmt, names)?;
                    exits.push(self.hole());
                }
                let fallback = self.code.len();
                self.statement(default, names)?;
                for exit in exits {
                    self.code[exit] = Instruction::Jump(self.code.len());
                }
                self.code[case] = Instruction::Case {
                    value: resolver.expr(value)?,
                    kind: *kind,
                    arms: branches,
                    default: fallback,
                };
            }
            Stmt::Repeat(count, statement) => {
                let slot = self.counters;
                self.counters += 1;
                let branch = self.hole();
                self.statement(statement, names)?;
                self.code.push(Instruction::Next {
                    slot,
                    start: branch + 1,
                });
                self.code[branch] = Instruction::Repeat {
                    count: resolver.expr(count)?,
                    slot,
                    end: self.code.len(),
                };
            }
            Stmt::While(test, statement) => self.loop_body(test, statement, &Stmt::Empty, names)?,
            Stmt::For {
                start,
                test,
                step,
                body,
            } => {
                self.statement(start, names)?;
                self.loop_body(test, body, step, names)?;
            }
            Stmt::Call(name, args) if name.starts_with('$') => {
                let system = match name.as_str() {
                    "$display" => System::Display,
                    "$write" => System::Write,
                    "$strobe" => System::Strobe,
                    "$finish" | "$stop" => System::Finish,
                    "$fatal" => System::Fatal,
                    "$error" => System::Error,
                    "$dumpfile" | "$dumpvars" | "$sdf_annotate" => return Ok(()),
                    _ => {
                        return Err(Error::input(format!(
                            "unsupported Verilog system task {name}"
                        )));
                    }
                };
                let args = args
                    .iter()
                    .map(|arg| match arg {
                        Expr::String(text) => Ok(Argument::Text(text.clone())),
                        _ => Ok(Argument::Expr(resolver.expr(arg)?)),
                    })
                    .collect::<Result<_>>()?;
                self.code.push(Instruction::System(system, args));
            }
            Stmt::Call(name, args) => {
                let task = self
                    .tasks
                    .get(name)
                    .ok_or_else(|| Error::input(format!("unknown task {name}")))?;
                if task.arguments.len() != args.len()
                    || self.stack.len() >= 32
                    || self.stack.contains(name)
                {
                    return Err(Error::input(format!(
                        "invalid arguments or recursion in task {name}"
                    )));
                }
                let mut locals = BTreeMap::new();
                let mut exported = Vec::new();
                for (arg, value) in task.arguments.iter().zip(args) {
                    let symbol = (self.allocate)(arg)?;
                    let Symbol::Binding(binding) = symbol else {
                        return Err(Error::input("invalid task argument binding"));
                    };
                    let local = Expression::read(binding);
                    let caller = resolver.expr(value)?;
                    if arg.direction != rustsim_ir::verilog::Direction::Output {
                        self.code.push(Instruction::Set {
                            target: local.clone(),
                            value: caller.clone(),
                            nba: false,
                            delay: None,
                        });
                    }
                    if matches!(
                        arg.direction,
                        rustsim_ir::verilog::Direction::Output
                            | rustsim_ir::verilog::Direction::Inout
                    ) {
                        if !caller.assignable() {
                            return Err(Error::input(
                                "task output argument requires an assignable target",
                            ));
                        }
                        exported.push(Instruction::Set {
                            target: caller,
                            value: local,
                            nba: false,
                            delay: None,
                        });
                    }
                    locals.insert(arg.name.clone(), Symbol::Binding(binding));
                }
                for local in &task.locals {
                    locals.insert(local.name.clone(), (self.allocate)(local)?);
                }
                let local_scope = |name: &str| locals.get(name).cloned().or_else(|| names(name));
                for local in &task.locals {
                    if let Some(initial) = &local.initial {
                        let resolver = Resolver {
                            name: &local_scope,
                            timescale: self.timescale,
                        };
                        self.code.push(Instruction::Set {
                            target: resolver.expr(&Expr::Name(local.name.clone()))?,
                            value: resolver.expr(initial)?,
                            nba: false,
                            delay: None,
                        });
                    }
                }
                self.stack.push(name.clone());
                self.statement(&task.body, &local_scope)?;
                self.stack.pop();
                self.code.extend(exported);
            }
        }
        Ok(())
    }

    fn combinational(
        &mut self,
        statement: &Stmt,
        names: &dyn Fn(&str) -> Option<Symbol>,
    ) -> Result<()> {
        let start = self.hole();
        self.statement(statement, names)?;
        let mut keys = Vec::new();
        for instruction in &self.code[start + 1..] {
            instruction.reads(&mut keys);
        }
        keys.sort_unstable();
        keys.dedup();
        self.code[start] = Instruction::Await(Wait::Change(keys));
        Ok(())
    }

    fn loop_body(
        &mut self,
        test: &Expr,
        body: &Stmt,
        step: &Stmt,
        names: &dyn Fn(&str) -> Option<Symbol>,
    ) -> Result<()> {
        let start = self.hole();
        self.statement(body, names)?;
        self.statement(step, names)?;
        self.code.push(Instruction::Jump(start));
        let resolver = Resolver {
            name: names,
            timescale: self.timescale,
        };
        self.code[start] = Instruction::Branch {
            test: resolver.expr(test)?,
            otherwise: self.code.len(),
        };
        Ok(())
    }

    fn hole(&mut self) -> usize {
        let pc = self.code.len();
        self.code.push(Instruction::End);
        pc
    }
}

pub(crate) fn case_matches(
    value: &Expression,
    pattern: &Expression,
    kind: CaseKind,
    data: &Data,
) -> bool {
    let width = value.width.max(pattern.width);
    let signed = value.signed && pattern.signed;
    let a = value.sized(data, width, signed);
    let b = pattern.sized(data, width, signed);
    match kind {
        CaseKind::Exact => a == b,
        _ => (0..width).all(|index| {
            let (a, b) = (a.bit(index), b.bit(index));
            a == b
                || a == Bit::Z
                || b == Bit::Z
                || (matches!(kind, CaseKind::X) && (a == Bit::X || b == Bit::X))
        }),
    }
}
