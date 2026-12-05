mod lex;
mod parse;

use crate::time::Timescale;
use crate::{Binary, Bit, Error, Result, Unary, Value};
use std::collections::{BTreeMap, BTreeSet};

pub use parse::{is_builtin, parse_expression};

#[derive(Default, Debug)]
pub struct Design {
    pub modules: BTreeMap<String, Module>,
    pub primitives: BTreeMap<String, Primitive>,
}

#[derive(Default, Debug)]
pub struct Reader {
    pub defines: BTreeMap<String, String>,
}

impl Reader {
    pub fn read(&mut self, source: &str, design: &mut Design) -> Result<()> {
        self.read_with(source, design, |_| {
            Err(Error::input("Verilog include has no source resolver"))
        })
    }

    pub fn read_with(
        &mut self,
        source: &str,
        design: &mut Design,
        mut include: impl FnMut(&str) -> Result<String>,
    ) -> Result<()> {
        let processed = lex::preprocess(source, &mut self.defines, &mut include)?;
        parse::parse(&processed, design)
    }
}

#[derive(Clone, Debug)]
pub struct Module {
    pub name: String,
    pub timescale: Timescale,
    pub ports: Vec<String>,
    pub declarations: Vec<Declaration>,
    pub parameters: Vec<Parameter>,
    pub items: Vec<Item>,
    pub tasks: BTreeMap<String, Task>,
    pub delayed_pins: BTreeSet<(String, String)>,
    pub paths: Vec<SpecifyPath>,
    pub specparams: BTreeMap<String, DelayValue>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    #[default]
    Internal,
    Input,
    Output,
    Inout,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NetKind {
    #[default]
    Wire,
    Variable,
    Supply(Bit),
}

#[derive(Clone, Debug)]
pub struct Declaration {
    pub name: String,
    pub direction: Direction,
    pub kind: NetKind,
    pub signed: bool,
    pub range: Option<Bounds>,
    pub array: Option<Bounds>,
    pub initial: Option<Expr>,
}

#[derive(Clone, Debug)]
pub struct Parameter {
    pub name: String,
    pub value: Expr,
    pub local: bool,
}

#[derive(Clone, Debug)]
pub struct Bounds(pub Expr, pub Expr);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expr {
    Literal(Value, bool),
    Fill(Bit),
    Real(String),
    String(String),
    Name(String),
    Select(Box<Expr>, Select),
    Unary(Unary, Box<Expr>),
    Binary(Binary, Box<Expr>, Box<Expr>),
    Mux(Box<Expr>, Box<Expr>, Box<Expr>),
    Concat(Vec<Expr>),
    Replicate(Box<Expr>, Vec<Expr>),
    Call(String, Vec<Expr>),
}

impl Expr {
    pub fn number(value: u64) -> Self {
        Self::Literal(Value::from_u64(32, value), true)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Select {
    Bit(Box<Expr>),
    Part(Box<Expr>, Box<Expr>),
    Indexed {
        base: Box<Expr>,
        width: Box<Expr>,
        up: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Any,
    Pos,
    Neg,
    Transition(Bit, Bit),
}

impl Edge {
    pub fn matches(self, old: Bit, new: Bit) -> bool {
        if old == new {
            return false;
        }
        match self {
            Self::Any => true,
            Self::Pos => old == Bit::Zero || new == Bit::One,
            Self::Neg => old == Bit::One || new == Bit::Zero,
            Self::Transition(from, to) => old == from && new == to,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Pos => "posedge",
            Self::Neg => "negedge",
            Self::Transition(..) => "transition",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Sensitivity {
    pub edge: Edge,
    pub value: Expr,
}

#[derive(Clone, Debug)]
pub struct SpecifyPath {
    pub input: String,
    pub edge: Edge,
    pub output: String,
    pub condition: Option<Expr>,
    pub fallback: bool,
    pub delays: Vec<DelayValue>,
}

#[derive(Clone, Debug)]
pub enum DelayValue {
    Single(Expr),
    Triple(Box<[Expr; 3]>),
}

#[derive(Clone, Debug)]
pub struct Assignment {
    pub target: Expr,
    pub value: Expr,
    pub nonblocking: bool,
    pub delay: Option<Expr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Strength {
    pub zero: u8,
    pub one: u8,
}

impl Strength {
    pub const STRONG: Self = Self { zero: 3, one: 3 };
    pub const PULL: Self = Self { zero: 2, one: 2 };
}

#[derive(Clone, Debug)]
pub struct Instance {
    pub kind: String,
    pub name: String,
    pub strength: Option<Strength>,
    pub parameters: Vec<(Option<String>, Expr)>,
    pub connections: Vec<(Option<String>, Option<Expr>)>,
    pub delays: Vec<DelayValue>,
}

#[derive(Clone, Debug)]
pub enum Item {
    Continuous {
        target: Expr,
        value: Expr,
        delays: Vec<DelayValue>,
        strength: Option<Strength>,
    },
    Process {
        repeat: bool,
        body: Stmt,
    },
    Instance(Instance),
}

#[derive(Clone, Copy, Debug)]
pub enum CaseKind {
    Exact,
    X,
    Z,
}

#[derive(Clone, Debug)]
pub enum Stmt {
    Empty,
    Block(Vec<Stmt>),
    Assign(Assignment),
    Delay(Expr, Box<Stmt>),
    Event(Option<Vec<Sensitivity>>, Box<Stmt>),
    Combinational(Box<Stmt>),
    Wait(Expr, Box<Stmt>),
    If(Expr, Box<Stmt>, Box<Stmt>),
    Case {
        kind: CaseKind,
        value: Expr,
        arms: Vec<(Vec<Expr>, Stmt)>,
        default: Box<Stmt>,
    },
    Repeat(Expr, Box<Stmt>),
    For {
        start: Box<Stmt>,
        test: Expr,
        step: Box<Stmt>,
        body: Box<Stmt>,
    },
    While(Expr, Box<Stmt>),
    Call(String, Vec<Expr>),
}

#[derive(Clone, Debug)]
pub struct Task {
    pub arguments: Vec<Declaration>,
    pub locals: Vec<Declaration>,
    pub body: Stmt,
}

#[derive(Clone, Copy, Debug)]
pub enum UdpSymbol {
    Any,
    Binary,
    Level(Bit),
    Edge(Edge),
    Pair(char, char),
}

impl UdpSymbol {
    pub fn matches(self, old: Bit, new: Bit) -> bool {
        let normalize = |bit| if bit == Bit::Z { Bit::X } else { bit };
        let (old, new) = (normalize(old), normalize(new));
        match self {
            Self::Any => true,
            Self::Binary => new.known(),
            Self::Level(bit) => bit == new,
            Self::Edge(edge) => edge.matches(old, new),
            Self::Pair(from, to) => {
                let allows = |char, bit: Bit| match char {
                    '?' => true,
                    'b' => bit.known(),
                    c => c == bit.digit(),
                };
                old != new && allows(from, old) && allows(to, new)
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct UdpRow {
    pub inputs: Vec<UdpSymbol>,
    pub state: Option<UdpSymbol>,
    pub output: Option<Bit>,
}

#[derive(Clone, Debug)]
pub struct Primitive {
    pub name: String,
    pub ports: Vec<String>,
    pub sequential: bool,
    pub initial: Bit,
    pub rows: Vec<UdpRow>,
}
