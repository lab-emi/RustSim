#![deny(unsafe_code)]

//! SDF 3.0 delay and timing-check data in exact femtoseconds.
use rustsim_ir::time::{Tick, exact, scale};
use rustsim_ir::verilog::{Edge, Expr, parse_expression};
use rustsim_ir::{Bit, Error, Result};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Corner {
    Min,
    #[default]
    Typ,
    Max,
}

impl std::str::FromStr for Corner {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        match text {
            "min" | "MINIMUM" => Ok(Self::Min),
            "typ" | "TYPICAL" => Ok(Self::Typ),
            "max" | "MAXIMUM" => Ok(Self::Max),
            _ => Err(Error::input(format!("invalid SDF corner {text:?}"))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Triple(pub [Option<i128>; 3]);

impl Triple {
    pub fn select(self, corner: Corner) -> Option<i128> {
        self.0[match corner {
            Corner::Min => 0,
            Corner::Typ => 1,
            Corner::Max => 2,
        }]
    }
}

#[derive(Clone, Debug)]
pub struct Sdf {
    pub version: Option<String>,
    pub design: Option<String>,
    pub timescale_fs: Tick,
    pub divider: char,
    pub cells: Vec<Cell>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Instance {
    Scope,
    Path(Vec<String>),
    Wildcard,
}

#[derive(Clone, Debug)]
pub struct Cell {
    pub cell_type: String,
    pub instance: Instance,
    pub delays: Vec<Delay>,
    pub checks: Vec<TimingCheck>,
}

#[derive(Clone, Debug)]
pub struct Delay {
    pub kind: DelayKind,
    pub values: Vec<Triple>,
    pub incremental: bool,
}

#[derive(Clone, Debug)]
pub enum Condition {
    Always,
    If(Expr),
    Else,
}

#[derive(Clone, Debug)]
pub enum DelayKind {
    IoPath {
        input: PortEvent,
        output: String,
        condition: Condition,
    },
    Interconnect {
        source: Vec<String>,
        destination: Vec<String>,
    },
    Port(Vec<String>),
}

#[derive(Clone, Debug)]
pub struct PortEvent {
    pub port: String,
    pub edge: Edge,
    pub condition: Option<Expr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckKind {
    Setup,
    Hold,
    Recovery,
    Removal,
    Width,
    Period,
}

impl CheckKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Setup => "SETUP",
            Self::Hold => "HOLD",
            Self::Recovery => "RECOVERY",
            Self::Removal => "REMOVAL",
            Self::Width => "WIDTH",
            Self::Period => "PERIOD",
        }
    }
}

#[derive(Clone, Debug)]
pub struct TimingCheck {
    pub kind: CheckKind,
    pub data: PortEvent,
    pub reference: Option<PortEvent>,
    pub limit: Triple,
    pub companion: Option<Triple>,
}

pub fn parse(source: &str) -> Result<Sdf> {
    let mut parser = Parser {
        input: source,
        total: source.len(),
    };
    let root = parser.node(0)?;
    parser.whitespace()?;
    if !parser.input.is_empty() {
        return Err(parser.error("trailing SDF data"));
    }
    let (tag, fields) = root.tagged()?;
    if tag != "DELAYFILE" {
        return Err(syntax("SDF root must be DELAYFILE"));
    }
    let mut sdf = Sdf {
        version: None,
        design: None,
        timescale_fs: 1_000_000,
        divider: '.',
        cells: Vec::new(),
    };
    for field in fields {
        let (key, values) = field.tagged()?;
        match key {
            "SDFVERSION" => sdf.version = Some(single(values)?.atom()?.to_owned()),
            "DESIGN" => sdf.design = Some(single(values)?.atom()?.to_owned()),
            "TIMESCALE" => sdf.timescale_fs = scale(&atom_text(values)?)?,
            "DIVIDER" => {
                sdf.divider = match single(values)?.atom()? {
                    "." => '.',
                    "/" => '/',
                    value => return Err(syntax(format!("invalid SDF divider {value:?}"))),
                }
            }
            _ => {}
        }
    }
    for field in fields {
        let (key, values) = field.tagged()?;
        if key == "CELL" {
            sdf.cells
                .push(parse_cell(values, sdf.timescale_fs, sdf.divider)?);
        }
    }
    Ok(sdf)
}

fn parse_cell(fields: &[Node<'_>], unit: Tick, divider: char) -> Result<Cell> {
    let mut cell = Cell {
        cell_type: String::new(),
        instance: Instance::Scope,
        delays: Vec::new(),
        checks: Vec::new(),
    };
    let mut instance = false;
    for field in fields {
        let (tag, values) = field.tagged()?;
        match tag {
            "CELLTYPE" => cell.cell_type = single(values)?.atom()?.to_owned(),
            "INSTANCE" => {
                instance = true;
                cell.instance = match values {
                    [] => Instance::Scope,
                    [value] if value.atom()? == "*" => Instance::Wildcard,
                    [value] => Instance::Path(path(value.atom()?, divider)),
                    _ => return Err(syntax("SDF INSTANCE requires one hierarchy path")),
                };
            }
            "DELAY" => {
                for delay in values {
                    let (mode, list) = delay.tagged()?;
                    let incremental = match mode {
                        "ABSOLUTE" => false,
                        "INCREMENT" | "INCREMENTAL" => true,
                        _ => return Err(syntax(format!("unsupported SDF delay mode {mode}"))),
                    };
                    for entry in list {
                        let (kind, values) = entry.tagged()?;
                        cell.delays
                            .push(parse_delay(kind, values, unit, divider, incremental)?);
                    }
                }
            }
            "TIMINGCHECK" => {
                for entry in values {
                    let (kind, values) = entry.tagged()?;
                    timing_check(kind, values, unit, &mut cell.checks)?;
                }
            }
            _ => return Err(syntax(format!("unsupported SDF CELL entry {tag}"))),
        }
    }
    if cell.cell_type.is_empty() || !instance {
        return Err(syntax("SDF CELL requires CELLTYPE and INSTANCE"));
    }
    Ok(cell)
}

fn parse_delay(
    kind: &str,
    values: &[Node<'_>],
    unit: Tick,
    divider: char,
    incremental: bool,
) -> Result<Delay> {
    let (kind, delays) = match (kind, values) {
        ("IOPATH", [input, output, delays @ ..]) => (
            DelayKind::IoPath {
                input: port_event(input)?,
                output: identifier(output.atom()?),
                condition: Condition::Always,
            },
            delays,
        ),
        ("INTERCONNECT", [source, destination, delays @ ..]) => (
            DelayKind::Interconnect {
                source: path(source.atom()?, divider),
                destination: path(destination.atom()?, divider),
            },
            delays,
        ),
        ("PORT", [port, delays @ ..]) => (DelayKind::Port(path(port.atom()?, divider)), delays),
        ("COND" | "CONDELSE", [condition @ .., io]) => {
            let (tag, args) = io.tagged()?;
            if tag != "IOPATH" {
                return Err(syntax("SDF conditional delay requires IOPATH"));
            }
            let mut parsed = parse_delay(tag, args, unit, divider, incremental)?;
            if let DelayKind::IoPath {
                condition: gate, ..
            } = &mut parsed.kind
            {
                *gate = if kind == "CONDELSE" {
                    Condition::Else
                } else {
                    Condition::If(expression(condition)?)
                };
            }
            return Ok(parsed);
        }
        _ => return Err(syntax(format!("invalid or unsupported SDF delay {kind}"))),
    };
    if delays.is_empty() || delays.len() > 12 {
        return Err(syntax("SDF delay requires one to twelve delay values"));
    }
    let values = delays
        .iter()
        .map(|delay| triple(delay, unit))
        .collect::<Result<_>>()?;
    Ok(Delay {
        kind,
        values,
        incremental,
    })
}

fn timing_check(
    kind: &str,
    args: &[Node<'_>],
    unit: Tick,
    checks: &mut Vec<TimingCheck>,
) -> Result<()> {
    let (first, second) = match kind {
        "SETUP" => (CheckKind::Setup, None),
        "HOLD" => (CheckKind::Hold, None),
        "SETUPHOLD" => (CheckKind::Setup, Some(CheckKind::Hold)),
        "RECOVERY" => (CheckKind::Recovery, None),
        "REMOVAL" => (CheckKind::Removal, None),
        "RECREM" => (CheckKind::Recovery, Some(CheckKind::Removal)),
        "WIDTH" => (CheckKind::Width, None),
        "PERIOD" => (CheckKind::Period, None),
        _ => return Err(syntax(format!("unsupported SDF timing check {kind}"))),
    };
    match (first, second, args) {
        (CheckKind::Width | CheckKind::Period, _, [data, limit]) => {
            checks.push(TimingCheck {
                kind: first,
                data: port_event(data)?,
                reference: None,
                limit: triple(limit, unit)?,
                companion: None,
            });
        }
        (_, None, [data, reference, limit]) => {
            checks.push(TimingCheck {
                kind: first,
                data: port_event(data)?,
                reference: Some(port_event(reference)?),
                limit: triple(limit, unit)?,
                companion: None,
            });
        }
        (_, Some(second), [data, reference, first_limit, second_limit, conditions @ ..]) => {
            let data = port_event(data)?;
            let reference = port_event(reference)?;
            let first_limit = triple(first_limit, unit)?;
            let second_limit = triple(second_limit, unit)?;
            let mut stamp = None;
            let mut check = None;
            for condition in conditions {
                let (tag, args) = condition.tagged()?;
                match tag {
                    "SCOND" if stamp.is_none() => stamp = Some(expression(args)?),
                    "CCOND" if check.is_none() => check = Some(expression(args)?),
                    _ => return Err(syntax(format!("invalid SDF {kind} timing condition {tag}"))),
                }
            }
            let qualified = |mut port: PortEvent, condition: &Option<Expr>| {
                if condition.is_some() {
                    port.condition.clone_from(condition);
                }
                port
            };
            checks.push(TimingCheck {
                kind: first,
                data: qualified(data.clone(), &stamp),
                reference: Some(qualified(reference.clone(), &check)),
                limit: first_limit,
                companion: Some(second_limit),
            });
            checks.push(TimingCheck {
                kind: second,
                data: qualified(data, &check),
                reference: Some(qualified(reference, &stamp)),
                limit: second_limit,
                companion: Some(first_limit),
            });
        }
        _ => return Err(syntax(format!("invalid arguments for SDF {kind}"))),
    }
    Ok(())
}

fn triple(node: &Node<'_>, unit: Tick) -> Result<Triple> {
    let list = node.list()?;
    if matches!(list.first(), Some(Node::List(_))) {
        return Err(syntax("explicit SDF pulse limits are unsupported"));
    }
    let text = atom_text(list)?;
    let fields: Vec<_> = text.split(':').collect();
    let number = |value: &str| {
        if value.is_empty() {
            Ok(None)
        } else {
            exact(value, unit).map(Some)
        }
    };
    let values = match fields.as_slice() {
        [one] => [number(one)?; 3],
        [min, typ, max] => [number(min)?, number(typ)?, number(max)?],
        _ => return Err(syntax(format!("invalid SDF delay value {text:?}"))),
    };
    Ok(Triple(values))
}

fn port_event(node: &Node<'_>) -> Result<PortEvent> {
    if let Node::Atom(port, _) = node {
        return Ok(PortEvent {
            port: identifier(port),
            edge: Edge::Any,
            condition: None,
        });
    }
    let (tag, values) = node.tagged()?;
    if tag == "COND" {
        let (port, condition) = values
            .split_last()
            .ok_or_else(|| syntax("empty SDF port condition"))?;
        let mut event = port_event(port)?;
        event.condition = Some(expression(condition)?);
        return Ok(event);
    }
    let edge = match tag {
        "posedge" => Edge::Pos,
        "negedge" => Edge::Neg,
        transition if transition.len() == 2 => {
            let digits = transition.as_bytes();
            let from = Bit::parse(digits[0]).ok_or_else(|| syntax("invalid SDF edge"))?;
            let to = Bit::parse(digits[1]).ok_or_else(|| syntax("invalid SDF edge"))?;
            Edge::Transition(from, to)
        }
        _ => return Err(syntax(format!("invalid SDF port edge {tag:?}"))),
    };
    Ok(PortEvent {
        port: identifier(single(values)?.atom()?),
        edge,
        condition: None,
    })
}

fn expression(values: &[Node<'_>]) -> Result<Expr> {
    fn render(node: &Node<'_>, out: &mut String) {
        match node {
            Node::Atom(text, _) => {
                out.push_str(text);
                out.push(' ');
            }
            Node::List(list) => {
                out.push('(');
                for child in list {
                    render(child, out);
                }
                out.push_str(") ");
            }
        }
    }
    let mut text = String::new();
    for node in values.iter().filter(|n| !matches!(n, Node::Atom(_, true))) {
        render(node, &mut text);
    }
    parse_expression(&text).map_err(|error| error.at("SDF condition"))
}

pub fn path(text: &str, divider: char) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut segment = String::new();
    let mut escaped = false;
    for ch in text.chars() {
        if escaped {
            segment.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == divider {
            if !segment.is_empty() {
                pieces.push(std::mem::take(&mut segment));
            }
        } else {
            segment.push(ch);
        }
    }
    if !segment.is_empty() {
        pieces.push(segment);
    }
    pieces
}

fn identifier(text: &str) -> String {
    text.replace('\\', "")
}

fn single<'n, 'a>(values: &'n [Node<'a>]) -> Result<&'n Node<'a>> {
    match values {
        [one] => Ok(one),
        _ => Err(syntax("expected one SDF argument")),
    }
}

fn atom_text(values: &[Node<'_>]) -> Result<String> {
    let mut text = String::new();
    for value in values {
        text.push_str(value.atom()?);
    }
    Ok(text)
}

enum Node<'a> {
    Atom(&'a str, bool),
    List(Vec<Node<'a>>),
}

impl<'a> Node<'a> {
    fn atom(&self) -> Result<&'a str> {
        match self {
            Self::Atom(text, _) => Ok(text),
            _ => Err(syntax("expected an SDF atom")),
        }
    }

    fn list(&self) -> Result<&[Self]> {
        match self {
            Self::List(list) => Ok(list),
            _ => Err(syntax("expected an SDF list")),
        }
    }

    fn tagged(&self) -> Result<(&'a str, &[Self])> {
        match self.list()? {
            [tag, values @ ..] => Ok((tag.atom()?, values)),
            [] => Err(syntax("expected a tagged SDF list")),
        }
    }
}

struct Parser<'a> {
    input: &'a str,
    total: usize,
}

impl<'a> Parser<'a> {
    fn node(&mut self, depth: usize) -> Result<Node<'a>> {
        self.whitespace()?;
        if depth >= 128 {
            return Err(self.error("SDF nesting limit exceeded"));
        }
        if let Some(rest) = self.input.strip_prefix('(') {
            self.input = rest;
            let mut items = Vec::new();
            loop {
                self.whitespace()?;
                if let Some(rest) = self.input.strip_prefix(')') {
                    self.input = rest;
                    return Ok(Node::List(items));
                }
                items.push(self.node(depth + 1)?);
            }
        }
        let Some(first) = self.input.bytes().next() else {
            return Err(self.error("unexpected end of SDF"));
        };
        let mut escaped = false;
        if first == b'"' {
            let mut end = None;
            for (i, byte) in self.input.bytes().enumerate().skip(1) {
                if byte == b'"' && !escaped {
                    end = Some(i);
                    break;
                }
                escaped = byte == b'\\' && !escaped;
            }
            let end = end.ok_or_else(|| self.error("unterminated SDF string"))?;
            let text = &self.input[1..end];
            self.input = &self.input[end + 1..];
            return Ok(Node::Atom(text, true));
        }
        let mut end = self.input.len();
        for (i, byte) in self.input.bytes().enumerate() {
            if !escaped && (byte.is_ascii_whitespace() || matches!(byte, b'(' | b')')) {
                end = i;
                break;
            }
            escaped = byte == b'\\' && !escaped;
        }
        if end == 0 {
            return Err(self.error("unexpected SDF delimiter"));
        }
        let (text, rest) = self.input.split_at(end);
        self.input = rest;
        Ok(Node::Atom(text, false))
    }

    fn whitespace(&mut self) -> Result<()> {
        loop {
            self.input = self.input.trim_start();
            if self.input.starts_with("//") {
                self.input = self.input.split_once('\n').map_or("", |(_, tail)| tail);
            } else if let Some(comment) = self.input.strip_prefix("/*") {
                let (_, tail) = comment
                    .split_once("*/")
                    .ok_or_else(|| self.error("unclosed SDF comment"))?;
                self.input = tail;
            } else {
                return Ok(());
            }
        }
    }

    fn error(&self, message: impl std::fmt::Display) -> Error {
        syntax(format!(
            "{message} at byte {}",
            self.total - self.input.len()
        ))
    }
}

fn syntax(message: impl Into<String>) -> Error {
    Error::new("SDF_SYNTAX", message)
}
