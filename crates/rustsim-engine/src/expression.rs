use rustsim_ir::time::{Tick, Timescale};
use rustsim_ir::verilog::{Bounds, Expr, Select};
use rustsim_ir::{Binary, Bit, Error, MAX_BITS, Result, Unary, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Key {
    Signal(usize),
    Memory(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Range {
    pub left: i64,
    pub right: i64,
    pub width: usize,
}

impl Range {
    pub const SCALAR: Self = Self {
        left: 0,
        right: 0,
        width: 1,
    };

    pub fn new(left: i64, right: i64) -> Result<Self> {
        let width = i128::from(left).abs_diff(i128::from(right)) + 1;
        if width > MAX_BITS as u128 {
            return Err(Error::new(
                "NODE_LIMIT",
                format!("range [{left}:{right}] exceeds {MAX_BITS} bits"),
            ));
        }
        Ok(Self {
            left,
            right,
            width: width as usize,
        })
    }

    fn descending(self) -> bool {
        self.left >= self.right
    }

    pub fn index(self, lane: usize) -> i64 {
        if self.descending() {
            self.right + lane as i64
        } else {
            self.right - lane as i64
        }
    }

    pub fn offset(self, index: i128) -> i128 {
        if self.descending() {
            index - i128::from(self.right)
        } else {
            i128::from(self.right) - index
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Binding {
    pub key: Key,
    pub range: Range,
    pub array: Option<Range>,
    pub signed: bool,
}

#[derive(Clone, Debug)]
pub(crate) enum Symbol {
    Binding(Binding),
    Constant(Expression),
    Real(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Expression {
    pub width: usize,
    pub signed: bool,
    kind: Eval,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Eval {
    Literal(Value),
    Fill(Bit),
    Read(Binding),
    Word {
        binding: Binding,
        index: Box<Expression>,
    },
    Select(Box<Expression>, Index),
    Unary(Unary, Box<Expression>),
    Binary(Binary, Box<Expression>, Box<Expression>),
    Mux(Box<Expression>, Box<Expression>, Box<Expression>),
    Concat {
        items: Vec<Expression>,
        repeat: usize,
    },
    Cast(Box<Expression>),
    Clog2(Box<Expression>),
    Time {
        unit: Tick,
        realtime: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Index {
    Fixed(i128),
    Dynamic {
        value: Box<Expression>,
        range: Range,
        adjust: i128,
    },
}

#[derive(Default)]
pub(crate) struct Data {
    pub signals: Vec<Value>,
    pub memories: Vec<Vec<Value>>,
    pub time: Tick,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Place {
    pub key: Key,
    pub word: usize,
    pub offset: i128,
    pub width: usize,
}

pub(crate) enum Targets {
    Single(Option<Place>),
    Multiple(Vec<(Option<Place>, usize)>),
}

impl Expression {
    pub fn read(binding: Binding) -> Self {
        Self {
            width: binding.range.width,
            signed: binding.signed,
            kind: Eval::Read(binding),
        }
    }

    pub fn literal(value: Value, signed: bool) -> Self {
        Self {
            width: value.width(),
            signed,
            kind: Eval::Literal(value),
        }
    }

    pub fn select(value: Self, offset: i128, width: usize) -> Self {
        Self {
            width,
            signed: false,
            kind: Eval::Select(Box::new(value), Index::Fixed(offset)),
        }
    }

    pub fn unary(op: Unary, value: Self) -> Self {
        let (width, signed) = if matches!(op, Unary::Plus | Unary::Neg | Unary::Not) {
            (value.width, value.signed)
        } else {
            (1, false)
        };
        Self {
            width,
            signed,
            kind: Eval::Unary(op, Box::new(value)),
        }
    }

    pub fn binary(op: Binary, lhs: Self, rhs: Self) -> Self {
        let (width, signed) = if comparison(op) || logical(op) {
            (1, false)
        } else if shift(op) {
            (lhs.width, lhs.signed)
        } else {
            (lhs.width.max(rhs.width), lhs.signed && rhs.signed)
        };
        Self {
            width,
            signed,
            kind: Eval::Binary(op, Box::new(lhs), Box::new(rhs)),
        }
    }

    pub fn mux(test: Self, yes: Self, no: Self) -> Self {
        Self {
            width: yes.width.max(no.width),
            signed: yes.signed && no.signed,
            kind: Eval::Mux(Box::new(test), Box::new(yes), Box::new(no)),
        }
    }

    pub fn time_ticks(&self, data: &Data) -> Option<Tick> {
        match self.kind {
            Eval::Time { realtime: true, .. } => Some(data.time),
            Eval::Time { unit, .. } => self.value(data).to_u64()?.checked_mul(unit),
            _ => None,
        }
    }

    pub fn value(&self, data: &Data) -> Value {
        self.sized(data, self.width, self.signed)
    }

    pub fn assigned(&self, data: &Data, width: usize) -> Value {
        if width < self.width {
            self.value(data).resize(width, false)
        } else {
            self.sized(data, width, self.signed)
        }
    }

    pub(crate) fn sized(&self, data: &Data, width: usize, signed: bool) -> Value {
        match &self.kind {
            Eval::Literal(value) => value.resize(width, signed),
            Eval::Fill(bit) => Value::fill(width, *bit),
            Eval::Read(binding) => match binding.key {
                Key::Signal(id) => data.signals[id].resize(width, signed),
                Key::Memory(_) => Value::fill(width, Bit::X),
            },
            Eval::Word { binding, index } => {
                let place = word(*binding, index, data);
                if let Some((id, address)) = place {
                    data.memories[id][address].resize(width, signed)
                } else {
                    Value::fill(width, Bit::X)
                }
            }
            Eval::Select(value, index) => {
                let offset = index.evaluate(data);
                let inner = value.value(data);
                let selected = match offset {
                    Some(offset) if offset >= 0 => {
                        inner.slice(usize::try_from(offset).unwrap_or(usize::MAX), self.width)
                    }
                    Some(offset) => {
                        let mut out = Value::fill(self.width, Bit::X);
                        for bit in 0..self.width {
                            if let Ok(index) = usize::try_from(offset + bit as i128) {
                                out.set_bit(bit, inner.bit(index));
                            }
                        }
                        out
                    }
                    None => Value::fill(self.width, Bit::X),
                };
                selected.resize(width, signed)
            }
            Eval::Unary(op, operand) => {
                if matches!(op, Unary::Plus | Unary::Neg | Unary::Not) {
                    operand.sized(data, width, signed).unary(*op)
                } else {
                    operand.value(data).unary(*op).resize(width, false)
                }
            }
            Eval::Binary(op, lhs, rhs) if comparison(*op) => {
                let size = lhs.width.max(rhs.width);
                let signed = lhs.signed && rhs.signed;
                lhs.sized(data, size, signed)
                    .binary(*op, rhs.sized(data, size, signed), signed)
                    .resize(width, false)
            }
            Eval::Binary(op, lhs, rhs) if logical(*op) => {
                let lhs = lhs.value(data);
                let bit = lhs.truth();
                if (*op == Binary::LogicalAnd && bit == Bit::Zero)
                    || (*op == Binary::LogicalOr && bit == Bit::One)
                {
                    Value::from_u64(width, u64::from(bit == Bit::One))
                } else {
                    lhs.binary(*op, rhs.value(data), false).resize(width, false)
                }
            }
            Eval::Binary(op, lhs, rhs) if shift(*op) => {
                lhs.sized(data, width, signed)
                    .binary(*op, rhs.value(data), signed)
            }
            Eval::Binary(op, lhs, rhs) => {
                lhs.sized(data, width, signed)
                    .binary(*op, rhs.sized(data, width, signed), signed)
            }
            Eval::Mux(test, yes, no) => {
                let test = test.value(data);
                match test.truth() {
                    Bit::One => yes.sized(data, width, signed),
                    Bit::Zero => no.sized(data, width, signed),
                    _ => Value::mux(
                        &test,
                        yes.sized(data, width, signed),
                        no.sized(data, width, signed),
                    ),
                }
            }
            Eval::Concat { items, repeat } => {
                let mut out = Value::fill(self.width, Bit::Zero);
                let mut offset = 0;
                for item in items.iter().rev() {
                    out.write_slice(offset, &item.value(data));
                    offset += item.width;
                }
                if *repeat > 1 {
                    let unit = out.slice(0, offset);
                    for i in 1..*repeat {
                        out.write_slice(i * offset, &unit);
                    }
                }
                out.resize(width, signed)
            }
            Eval::Cast(value) => value.value(data).resize(width, signed),
            Eval::Clog2(value) => {
                let value = value.value(data);
                if value.known() {
                    let mut high = 0;
                    let mut ones = 0;
                    for i in 0..value.width() {
                        if value.bit(i) == Bit::One {
                            high = i;
                            ones += 1;
                        }
                    }
                    Value::from_u64(width, (high + usize::from(ones > 1)) as u64)
                } else {
                    Value::fill(self.width, Bit::X).resize(width, signed)
                }
            }
            Eval::Time { unit, .. } => {
                let time = data.time / unit + u64::from(data.time % unit >= unit / 2 + unit % 2);
                Value::from_u64(width, time)
            }
        }
    }

    pub fn dependencies(&self, keys: &mut Vec<Key>) {
        match &self.kind {
            Eval::Read(binding) => keys.push(binding.key),
            Eval::Word { binding, index } => {
                keys.push(binding.key);
                index.dependencies(keys);
            }
            Eval::Select(value, index) => {
                value.dependencies(keys);
                if let Index::Dynamic { value, .. } = index {
                    value.dependencies(keys);
                }
            }
            Eval::Unary(_, value) | Eval::Clog2(value) | Eval::Cast(value) => {
                value.dependencies(keys)
            }
            Eval::Binary(_, lhs, rhs) => {
                lhs.dependencies(keys);
                rhs.dependencies(keys);
            }
            Eval::Mux(test, yes, no) => {
                test.dependencies(keys);
                yes.dependencies(keys);
                no.dependencies(keys);
            }
            Eval::Concat { items, .. } => {
                for item in items {
                    item.dependencies(keys);
                }
            }
            _ => {}
        }
    }

    fn constant(&self) -> bool {
        match &self.kind {
            Eval::Literal(_) | Eval::Fill(_) => true,
            Eval::Read(_) | Eval::Word { .. } | Eval::Time { .. } => false,
            Eval::Select(value, index) => {
                value.constant()
                    && match index {
                        Index::Fixed(_) => true,
                        Index::Dynamic { value, .. } => value.constant(),
                    }
            }
            Eval::Unary(_, value) | Eval::Clog2(value) | Eval::Cast(value) => value.constant(),
            Eval::Binary(_, lhs, rhs) => lhs.constant() && rhs.constant(),
            Eval::Mux(a, b, c) => a.constant() && b.constant() && c.constant(),
            Eval::Concat { items, .. } => items.iter().all(Self::constant),
        }
    }

    pub fn const_value(&self) -> Result<Value> {
        if self.constant() {
            Ok(self.value(&Data::default()))
        } else {
            Err(Error::input("constant expression required"))
        }
    }

    pub fn const_number(&self) -> Result<i64> {
        self.const_value()?
            .to_i64(self.signed)
            .ok_or_else(|| Error::input("integer constant out of range or unknown"))
    }

    pub fn assignable(&self) -> bool {
        match &self.kind {
            Eval::Read(binding) => binding.array.is_none(),
            Eval::Word { .. } => true,
            Eval::Select(inner, _) => inner.assignable(),
            Eval::Concat { items, repeat: 1 } => items.iter().all(Self::assignable),
            _ => false,
        }
    }

    pub fn fixed_places(&self) -> bool {
        match &self.kind {
            Eval::Read(binding) => binding.array.is_none(),
            Eval::Word { index, .. } => index.constant(),
            Eval::Select(inner, index) => {
                inner.fixed_places()
                    && match index {
                        Index::Fixed(_) => true,
                        Index::Dynamic { value, .. } => value.constant(),
                    }
            }
            Eval::Concat { items, repeat: 1 } => items.iter().all(Self::fixed_places),
            _ => false,
        }
    }

    pub fn targets(&self, data: &Data) -> Targets {
        if let Eval::Concat { .. } = self.kind {
            let mut pieces = Vec::new();
            self.pieces(data, &mut pieces);
            Targets::Multiple(pieces)
        } else {
            Targets::Single(self.place(data))
        }
    }

    fn pieces(&self, data: &Data, output: &mut Vec<(Option<Place>, usize)>) {
        if let Eval::Concat { items, .. } = &self.kind {
            for item in items.iter().rev() {
                item.pieces(data, output);
            }
        } else {
            output.push((self.place(data), self.width));
        }
    }

    pub fn place(&self, data: &Data) -> Option<Place> {
        match &self.kind {
            Eval::Read(binding) if binding.array.is_none() => Some(Place {
                key: binding.key,
                word: 0,
                offset: 0,
                width: self.width,
            }),
            Eval::Word { binding, index } => {
                let (_, word) = word(*binding, index, data)?;
                Some(Place {
                    key: binding.key,
                    word,
                    offset: 0,
                    width: self.width,
                })
            }
            Eval::Select(value, index) => {
                let mut place = value.place(data)?;
                place.offset += index.evaluate(data)?;
                place.width = self.width;
                Some(place)
            }
            _ => None,
        }
    }

    pub fn direct_binding(&self) -> Option<Binding> {
        match self.kind {
            Eval::Read(binding) if binding.array.is_none() => Some(binding),
            _ => None,
        }
    }
}

impl Index {
    fn evaluate(&self, data: &Data) -> Option<i128> {
        match self {
            Self::Fixed(index) => Some(*index),
            Self::Dynamic {
                value,
                range,
                adjust,
            } => Some(range.offset(i128::from(value.value(data).to_i64(value.signed)?) + adjust)),
        }
    }
}

fn word(binding: Binding, index: &Expression, data: &Data) -> Option<(usize, usize)> {
    let range = binding.array?;
    let Key::Memory(id) = binding.key else {
        return None;
    };
    let address =
        usize::try_from(range.offset(i128::from(index.value(data).to_i64(index.signed)?))).ok()?;
    (address < range.width).then_some((id, address))
}

fn comparison(op: Binary) -> bool {
    matches!(
        op,
        Binary::Eq
            | Binary::Ne
            | Binary::CaseEq
            | Binary::CaseNe
            | Binary::Lt
            | Binary::Le
            | Binary::Gt
            | Binary::Ge
    )
}

fn logical(op: Binary) -> bool {
    matches!(op, Binary::LogicalAnd | Binary::LogicalOr)
}

fn shift(op: Binary) -> bool {
    matches!(op, Binary::Shl | Binary::Shr | Binary::Ashr)
}

pub(crate) struct Resolver<'a> {
    pub name: &'a dyn Fn(&str) -> Option<Symbol>,
    pub timescale: Timescale,
}

impl Resolver<'_> {
    pub fn range(&self, bounds: Option<&Bounds>) -> Result<Range> {
        match bounds {
            Some(Bounds(left, right)) => Range::new(
                self.expr(left)?.const_number()?,
                self.expr(right)?.const_number()?,
            ),
            None => Ok(Range::SCALAR),
        }
    }

    pub fn expr(&self, ast: &Expr) -> Result<Expression> {
        self.compile(ast, 0)
    }

    fn compile(&self, ast: &Expr, depth: usize) -> Result<Expression> {
        if depth >= 256 {
            return Err(Error::input("Verilog expression nesting limit exceeded"));
        }
        let compile = |expr| self.compile(expr, depth + 1);
        let expression = match ast {
            Expr::Literal(value, signed) => Expression::literal(value.clone(), *signed),
            Expr::Fill(bit) => Expression {
                width: 1,
                signed: false,
                kind: Eval::Fill(*bit),
            },
            Expr::Real(text) => {
                return Err(Error::input(format!(
                    "real expression {text:?} is only supported in delays"
                )));
            }
            Expr::String(text) => {
                if text.len() > MAX_BITS / 8 {
                    return Err(Error::input("Verilog string exceeds maximum width"));
                }
                let mut value = Value::fill(text.len() * 8, Bit::Zero);
                for (i, byte) in text.bytes().rev().enumerate() {
                    value.write_slice(i * 8, &Value::from_u64(8, u64::from(byte)));
                }
                Expression::literal(value, false)
            }
            Expr::Name(name) if matches!(name.as_str(), "$time" | "$stime" | "$realtime") => {
                self.time(name)
            }
            Expr::Name(name) => match (self.name)(name) {
                Some(Symbol::Binding(binding)) if binding.array.is_none() => {
                    Expression::read(binding)
                }
                Some(Symbol::Binding(_)) => {
                    return Err(Error::input(format!("memory {name} requires an index")));
                }
                Some(Symbol::Constant(value)) => value,
                Some(Symbol::Real(_)) => {
                    return Err(Error::input(format!(
                        "real parameter {name:?} is only supported in delays"
                    )));
                }
                None => {
                    return Err(Error::new(
                        "UNKNOWN_SIGNAL",
                        format!("unknown Verilog identifier {name}"),
                    ));
                }
            },
            Expr::Select(value, select) => {
                let binding = if let Expr::Name(name) = value.as_ref() {
                    match (self.name)(name) {
                        Some(Symbol::Binding(binding)) => Some(binding),
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(binding) = binding.filter(|binding| binding.array.is_some()) {
                    let Select::Bit(index) = select else {
                        return Err(Error::input("memory word index required"));
                    };
                    Expression {
                        width: binding.range.width,
                        signed: binding.signed,
                        kind: Eval::Word {
                            binding,
                            index: Box::new(compile(index)?),
                        },
                    }
                } else {
                    let value = compile(value)?;
                    let range = binding.map_or_else(
                        || {
                            if let Eval::Word { binding, .. } = &value.kind {
                                binding.range
                            } else {
                                Range {
                                    left: (value.width - 1) as i64,
                                    right: 0,
                                    width: value.width,
                                }
                            }
                        },
                        |binding| binding.range,
                    );
                    let (width, index) = match select {
                        Select::Bit(index) => (1, make_index(compile(index)?, range, 0)),
                        Select::Part(left, right) => {
                            let (left, right) = (
                                compile(left)?.const_number()?,
                                compile(right)?.const_number()?,
                            );
                            let selection = Range::new(left, right)?;
                            if left != right && range.descending() != selection.descending() {
                                return Err(Error::input(
                                    "part select direction differs from declaration",
                                ));
                            }
                            (
                                selection.width,
                                Index::Fixed(range.offset(i128::from(right))),
                            )
                        }
                        Select::Indexed { base, width, up } => {
                            let width = usize::try_from(compile(width)?.const_number()?)
                                .ok()
                                .filter(|n| (1..=MAX_BITS).contains(n))
                                .ok_or_else(|| Error::input("invalid indexed part select width"))?;
                            let stride = (width - 1) as i128;
                            let adjust = match (range.descending(), up) {
                                (true, false) => -stride,
                                (false, true) => stride,
                                _ => 0,
                            };
                            (width, make_index(compile(base)?, range, adjust))
                        }
                    };
                    Expression {
                        width,
                        signed: false,
                        kind: Eval::Select(Box::new(value), index),
                    }
                }
            }
            Expr::Unary(op, operand) => Expression::unary(*op, compile(operand)?),
            Expr::Binary(op, lhs, rhs) => Expression::binary(*op, compile(lhs)?, compile(rhs)?),
            Expr::Mux(test, yes, no) => {
                let (test, yes, no) = (compile(test)?, compile(yes)?, compile(no)?);
                Expression {
                    width: yes.width.max(no.width),
                    signed: yes.signed && no.signed,
                    kind: Eval::Mux(Box::new(test), Box::new(yes), Box::new(no)),
                }
            }
            Expr::Concat(_) | Expr::Replicate(_, _) => {
                let (repeat, items) = match ast {
                    Expr::Concat(items) => (1, items),
                    Expr::Replicate(times, items) => (
                        usize::try_from(compile(times)?.const_number()?)
                            .map_err(|_| Error::input("negative replication count"))?,
                        items,
                    ),
                    _ => return Err(Error::input("invalid concatenation")),
                };
                let items = items.iter().map(compile).collect::<Result<Vec<_>>>()?;
                let sum = items
                    .iter()
                    .fold(0usize, |width, item| width.saturating_add(item.width));
                let width = sum
                    .checked_mul(repeat)
                    .filter(|n| (1..=MAX_BITS).contains(n))
                    .ok_or_else(|| Error::input("invalid concatenation width"))?;
                Expression {
                    width,
                    signed: false,
                    kind: Eval::Concat { items, repeat },
                }
            }
            Expr::Call(name, args) => match (name.as_str(), args.as_slice()) {
                ("$time" | "$stime" | "$realtime", []) => self.time(name),
                ("$signed" | "$unsigned", [arg]) => {
                    let value = compile(arg)?;
                    Expression {
                        width: value.width,
                        signed: name == "$signed",
                        kind: Eval::Cast(Box::new(value)),
                    }
                }
                ("$clog2", [arg]) => Expression {
                    width: 32,
                    signed: true,
                    kind: Eval::Clog2(Box::new(compile(arg)?)),
                },
                ("$bits", [arg]) => {
                    Expression::literal(Value::from_u64(32, compile(arg)?.width as u64), true)
                }
                _ => return Err(Error::input(format!("unsupported Verilog function {name}"))),
            },
        };
        Ok(expression)
    }

    fn time(&self, name: &str) -> Expression {
        Expression {
            width: if name == "$stime" { 32 } else { 64 },
            signed: false,
            kind: Eval::Time {
                unit: self.timescale.unit,
                realtime: name == "$realtime",
            },
        }
    }
}

fn make_index(value: Expression, range: Range, adjust: i128) -> Index {
    match value.const_number() {
        Ok(index) => Index::Fixed(range.offset(i128::from(index) + adjust)),
        Err(_) => Index::Dynamic {
            value: Box::new(value),
            range,
            adjust,
        },
    }
}
