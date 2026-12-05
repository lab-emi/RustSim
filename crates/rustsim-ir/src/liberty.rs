use crate::verilog::{Direction, Expr};
use crate::{Binary, Bit, Error, Result, Unary};
use std::collections::BTreeMap;

pub type Library = BTreeMap<String, Cell>;

#[derive(Debug)]
pub struct Cell {
    pub name: String,
    pub pins: Vec<Pin>,
    pub sequential: Option<Sequential>,
}

#[derive(Debug)]
pub struct Pin {
    pub name: String,
    pub direction: Direction,
    pub function: Option<String>,
    pub three_state: Option<String>,
}

#[derive(Debug)]
pub struct Sequential {
    pub output: String,
    pub inverted_output: String,
    pub latch: bool,
    pub clock: String,
    pub data: String,
    pub clear: Option<String>,
    pub preset: Option<String>,
    pub simultaneous: (Option<Bit>, Option<Bit>),
}

pub fn parse_liberty(source: &str) -> Result<Library> {
    let mut parser = Liberty { input: source };
    let mut cells = BTreeMap::new();
    if parser.next()? != Some("library") {
        return Err(Error::input("Liberty file must start with library(...)"));
    }
    parser.parameters()?;
    parser.need("{")?;
    while let Some(item) = parser.entry()? {
        if let Entry::Group("cell", names) = item {
            let name = first(&names, "cell")?;
            let cell = parser.cell(name)?;
            if cells.insert(cell.name.clone(), cell).is_some() {
                return Err(Error::input(format!("duplicate Liberty cell {name}")));
            }
        } else {
            parser.skip(item)?;
        }
    }
    Ok(cells)
}

enum Entry<'a> {
    Attribute(&'a str, &'a str),
    Group(&'a str, Vec<&'a str>),
    Ignored,
}

struct Liberty<'a> {
    input: &'a str,
}

impl<'a> Liberty<'a> {
    fn cell(&mut self, name: &str) -> Result<Cell> {
        let mut cell = Cell {
            name: name.to_owned(),
            pins: Vec::new(),
            sequential: None,
        };
        while let Some(entry) = self.entry()? {
            match entry {
                Entry::Group("pin", names) => {
                    let mut pin = Pin {
                        name: first(&names, "pin")?.to_owned(),
                        direction: Direction::Internal,
                        function: None,
                        three_state: None,
                    };
                    while let Some(entry) = self.entry()? {
                        match entry {
                            Entry::Attribute("direction", value) => {
                                pin.direction = match value {
                                    "input" => Direction::Input,
                                    "output" => Direction::Output,
                                    "inout" => Direction::Inout,
                                    _ => Direction::Internal,
                                }
                            }
                            Entry::Attribute("function", value) => {
                                pin.function = Some(value.to_owned())
                            }
                            Entry::Attribute("three_state", value) => {
                                pin.three_state = Some(value.to_owned())
                            }
                            _ => self.skip(entry)?,
                        }
                    }
                    cell.pins.push(pin);
                }
                Entry::Group(kind @ ("ff" | "latch"), names) => {
                    if names.len() != 2 || cell.sequential.is_some() {
                        return Err(Error::input(format!(
                            "unsupported sequential Liberty group in {name}"
                        )));
                    }
                    let mut sequential = Sequential {
                        output: names[0].to_owned(),
                        inverted_output: names[1].to_owned(),
                        latch: kind == "latch",
                        clock: String::new(),
                        data: String::new(),
                        clear: None,
                        preset: None,
                        simultaneous: (None, None),
                    };
                    while let Some(entry) = self.entry()? {
                        match entry {
                            Entry::Attribute("clocked_on" | "enable", value) => {
                                sequential.clock = value.to_owned()
                            }
                            Entry::Attribute("next_state" | "data_in", value) => {
                                sequential.data = value.to_owned()
                            }
                            Entry::Attribute("clear", value) => {
                                sequential.clear = Some(value.to_owned())
                            }
                            Entry::Attribute("preset", value) => {
                                sequential.preset = Some(value.to_owned())
                            }
                            Entry::Attribute("clear_preset_var1", value) => {
                                sequential.simultaneous.0 = simultaneous(value)
                            }
                            Entry::Attribute("clear_preset_var2", value) => {
                                sequential.simultaneous.1 = simultaneous(value)
                            }
                            _ => self.skip(entry)?,
                        }
                    }
                    cell.sequential = Some(sequential);
                }
                _ => self.skip(entry)?,
            }
        }
        Ok(cell)
    }

    fn entry(&mut self) -> Result<Option<Entry<'a>>> {
        let name = self
            .next()?
            .ok_or_else(|| Error::input("unclosed Liberty group"))?;
        if name == "}" {
            return Ok(None);
        }
        let entry = match self.next()? {
            Some(":") => {
                let value = self
                    .next()?
                    .ok_or_else(|| Error::input("missing Liberty attribute value"))?;
                while self.next()? != Some(";") {
                    if self.input.is_empty() {
                        return Err(Error::input("unclosed Liberty attribute"));
                    }
                }
                Entry::Attribute(name, strip_quotes(value))
            }
            Some("(") => {
                let names = self.parameters_tail()?;
                match self.next()? {
                    Some("{") => Entry::Group(name, names),
                    Some(";") => Entry::Ignored,
                    _ => {
                        return Err(Error::input(format!(
                            "missing Liberty group or semicolon after {name}"
                        )));
                    }
                }
            }
            _ => return Err(Error::input(format!("invalid Liberty entry {name}"))),
        };
        Ok(Some(entry))
    }

    fn parameters(&mut self) -> Result<Vec<&'a str>> {
        self.need("(")?;
        self.parameters_tail()
    }

    fn parameters_tail(&mut self) -> Result<Vec<&'a str>> {
        let mut values = Vec::new();
        let mut depth = 1;
        loop {
            let value = self
                .next()?
                .ok_or_else(|| Error::input("unclosed Liberty argument list"))?;
            match value {
                "," => {}
                "(" => depth += 1,
                ")" => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ if depth == 1 => values.push(strip_quotes(value)),
                _ => {}
            }
        }
        Ok(values)
    }

    fn skip(&mut self, entry: Entry<'_>) -> Result<()> {
        if !matches!(entry, Entry::Group(..)) {
            return Ok(());
        }
        let mut depth = 1;
        while depth > 0 {
            self.input = self.input.trim_start();
            let index = self
                .input
                .bytes()
                .position(|byte| matches!(byte, b'{' | b'}' | b'"' | b'/'));
            if let Some(index) = index {
                self.input = &self.input[index..];
            } else {
                return Err(Error::input("unclosed Liberty group"));
            }
            match self.input.as_bytes()[0] {
                b'{' => {
                    depth += 1;
                    self.input = &self.input[1..];
                }
                b'}' => {
                    depth -= 1;
                    self.input = &self.input[1..];
                }
                b'/' if self.skip_comment()? => {}
                b'"' => {
                    let end = quoted_end(self.input)?;
                    self.input = &self.input[end..];
                }
                _ => self.input = &self.input[1..],
            }
        }
        Ok(())
    }

    fn skip_comment(&mut self) -> Result<bool> {
        if let Some(comment) = self.input.strip_prefix("/*") {
            let end = comment
                .find("*/")
                .ok_or_else(|| Error::input("unclosed Liberty comment"))?;
            self.input = &comment[end + 2..];
            return Ok(true);
        }
        if self.input.starts_with("//") {
            self.input = self.input.split_once('\n').map_or("", |(_, tail)| tail);
            return Ok(true);
        }
        Ok(false)
    }

    fn need(&mut self, token: &str) -> Result<()> {
        if self.next()? == Some(token) {
            Ok(())
        } else {
            Err(Error::input(format!("expected {token:?} in Liberty")))
        }
    }

    fn next(&mut self) -> Result<Option<&'a str>> {
        loop {
            self.input = self.input.trim_start();
            if let Some(tail) = self.input.strip_prefix("\\\n") {
                self.input = tail;
            } else if !self.skip_comment()? {
                break;
            }
        }
        let Some(first) = self.input.bytes().next() else {
            return Ok(None);
        };
        let end = match first {
            b'"' => quoted_end(self.input)?,
            b'(' | b')' | b'{' | b'}' | b':' | b',' | b';' => 1,
            _ => self
                .input
                .bytes()
                .position(|byte| byte.is_ascii_whitespace() || b"(){}:,;\"".contains(&byte))
                .unwrap_or(self.input.len()),
        };
        let (token, rest) = self.input.split_at(end);
        self.input = rest;
        Ok(Some(token))
    }
}

fn first<'a>(names: &[&'a str], kind: &str) -> Result<&'a str> {
    names
        .first()
        .copied()
        .ok_or_else(|| Error::input(format!("unnamed Liberty {kind}")))
}

fn strip_quotes(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value)
}

fn quoted_end(source: &str) -> Result<usize> {
    let mut escape = false;
    for (index, byte) in source.bytes().enumerate().skip(1) {
        if byte == b'"' && !escape {
            return Ok(index + 1);
        }
        escape = byte == b'\\' && !escape;
    }
    Err(Error::input("unclosed Liberty string"))
}

fn simultaneous(value: &str) -> Option<Bit> {
    match value {
        "L" => Some(Bit::Zero),
        "H" => Some(Bit::One),
        "N" => None,
        _ => Some(Bit::X),
    }
}

pub fn parse_function(source: &str) -> Result<Expr> {
    let mut parser = Function {
        input: source,
        depth: 0,
    };
    let expression = parser.expr(0)?;
    if parser.peek().is_some() {
        return Err(Error::input(format!("invalid Liberty function {source:?}")));
    }
    Ok(expression)
}

struct Function<'a> {
    input: &'a str,
    depth: usize,
}

impl Function<'_> {
    fn peek(&mut self) -> Option<char> {
        self.input = self.input.trim_start();
        self.input.chars().next()
    }

    fn eat(&mut self, ch: char) -> bool {
        if self.peek() == Some(ch) {
            self.input = &self.input[ch.len_utf8()..];
            true
        } else {
            false
        }
    }

    fn expr(&mut self, minimum: u8) -> Result<Expr> {
        if self.depth >= 128 {
            return Err(Error::input("Liberty function nesting limit exceeded"));
        }
        self.depth += 1;
        let mut value = self.atom()?;
        let mut operators = 0;
        while let Some(ch) = self.peek() {
            let (op, rank, consume) = match ch {
                '|' | '+' => (Binary::Or, 1, true),
                '^' => (Binary::Xor, 3, true),
                '&' | '*' => (Binary::And, 2, true),
                '(' | '!' | '~' | '_' | '\\' => (Binary::And, 2, false),
                c if c.is_ascii_alphanumeric() => (Binary::And, 2, false),
                _ => break,
            };
            if rank < minimum {
                break;
            }
            if consume {
                self.eat(ch);
            }
            operators += 1;
            if operators > 128 {
                return Err(Error::input("Liberty function exceeds the operator limit"));
            }
            value = Expr::Binary(op, Box::new(value), Box::new(self.expr(rank + 1)?));
        }
        self.depth -= 1;
        Ok(value)
    }

    fn atom(&mut self) -> Result<Expr> {
        if self.eat('!') || self.eat('~') {
            if self.depth >= 128 {
                return Err(Error::input("Liberty function nesting limit exceeded"));
            }
            self.depth += 1;
            let value = self.atom()?;
            self.depth -= 1;
            return Ok(Expr::Unary(Unary::Not, Box::new(value)));
        }
        let mut atom = if self.eat('(') {
            let value = self.expr(0)?;
            if !self.eat(')') {
                return Err(Error::input("unclosed Liberty expression"));
            }
            value
        } else {
            self.peek();
            let length = self
                .input
                .bytes()
                .take_while(|byte| byte.is_ascii_alphanumeric() || b"_$[]\\.".contains(byte))
                .count();
            let (name, rest) = self.input.split_at(length);
            self.input = rest;
            match name {
                "" => return Err(Error::input("expected Liberty function operand")),
                "0" => Expr::Fill(Bit::Zero),
                "1" => Expr::Fill(Bit::One),
                _ => Expr::Name(name.trim_start_matches('\\').to_owned()),
            }
        };
        while self.eat('\'') {
            atom = Expr::Unary(Unary::Not, Box::new(atom));
        }
        Ok(atom)
    }
}
