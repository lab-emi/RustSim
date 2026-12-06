use super::lex::{Kind, Token, tokens, unquote};
use super::*;

const MAX_SYNTAX_DEPTH: usize = 192;

pub(super) fn parse(source: &str, design: &mut Design) -> Result<()> {
    let tokens = tokens(source)?;
    let mut parser = Parser::new(&tokens);
    let mut timescale = Timescale::default();
    while let Some(token) = parser.peek() {
        if token.kind == Kind::Timescale {
            parser.pos += 1;
            timescale = Timescale::parse(token.text.trim_start_matches("`timescale").trim())?;
        } else if parser.eat("module") {
            let module = parser.module(timescale)?;
            if design.modules.insert(module.name.clone(), module).is_some() {
                return Err(parser.error("duplicate module"));
            }
        } else if parser.eat("primitive") {
            let primitive = parser.primitive()?;
            if design
                .primitives
                .insert(primitive.name.clone(), primitive)
                .is_some()
            {
                return Err(parser.error("duplicate primitive"));
            }
        } else if parser.is("interface") {
            return Err(parser.unsupported_sv_interface("`interface` declaration"));
        } else if !parser.attribute()? {
            return Err(parser.error("expected module or primitive"));
        }
    }
    Ok(())
}

pub fn parse_expression(source: &str) -> Result<Expr> {
    let tokens = tokens(source)?;
    let mut parser = Parser::new(&tokens);
    let expression = parser.expr()?;
    if parser.peek().is_some() {
        return Err(parser.error("unexpected expression suffix"));
    }
    Ok(expression)
}

struct Parser<'a, 't> {
    tokens: &'t [Token<'a>],
    pos: usize,
    depth: usize,
    anonymous: usize,
}

#[derive(Clone, Debug, Default)]
struct DeclType {
    direction: Direction,
    kind: NetKind,
    signed: bool,
    range: Option<Bounds>,
}

impl<'a, 't> Parser<'a, 't> {
    fn new(tokens: &'t [Token<'a>]) -> Self {
        Self {
            tokens,
            pos: 0,
            depth: 0,
            anonymous: 0,
        }
    }

    fn peek(&self) -> Option<Token<'a>> {
        self.tokens.get(self.pos).copied()
    }

    fn is(&self, text: &str) -> bool {
        self.peek().is_some_and(|tok| tok.text == text)
    }

    fn eat(&mut self, text: &str) -> bool {
        if self.is(text) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn next(&mut self) -> Result<Token<'a>> {
        let token = self
            .peek()
            .ok_or_else(|| self.error("unexpected end of Verilog source"))?;
        self.pos += 1;
        Ok(token)
    }

    fn need(&mut self, text: &str) -> Result<()> {
        if self.eat(text) {
            Ok(())
        } else {
            Err(self.error(format!("expected {text:?}")))
        }
    }

    fn error(&self, message: impl std::fmt::Display) -> Error {
        match self.peek() {
            Some(t) => Error::new(
                "VERILOG_SYNTAX",
                format!("{message} at byte {} near {:?}", t.offset, t.text),
            ),
            None => Error::new("VERILOG_SYNTAX", format!("{message} at end of source")),
        }
    }

    fn unsupported_sv_interface(&self, construct: &str) -> Error {
        self.error(format!(
            "unsupported SystemVerilog {construct}: SystemVerilog `interface` and `modport` \
             constructs are not supported in rustsim's synthesizable Verilog-2001/SV subset; \
             flatten interface ports into scalar/vector module ports or elaborate with `rustsys`"
        ))
    }

    fn nest<T>(&mut self, parse: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.depth >= MAX_SYNTAX_DEPTH {
            return Err(self.error("Verilog syntax nesting limit exceeded"));
        }
        self.depth += 1;
        let result = parse(self);
        self.depth -= 1;
        result
    }

    fn attribute(&mut self) -> Result<bool> {
        if !self.eat("(*") {
            return Ok(false);
        }
        while !self.eat("*)") {
            self.next()?;
        }
        Ok(true)
    }

    fn name(&mut self) -> Result<String> {
        let token = self.next()?;
        if token.kind == Kind::Identifier {
            Ok(token
                .text
                .strip_prefix('\\')
                .unwrap_or(token.text)
                .to_owned())
        } else {
            Err(self.error(format!("expected identifier, found {:?}", token.text)))
        }
    }

    fn module(&mut self, timescale: Timescale) -> Result<Module> {
        let mut module = Module {
            name: self.name()?,
            timescale,
            ports: Vec::new(),
            declarations: Vec::new(),
            parameters: Vec::new(),
            items: Vec::new(),
            tasks: BTreeMap::new(),
            delayed_pins: BTreeSet::new(),
            paths: Vec::new(),
            specparams: BTreeMap::new(),
        };
        if self.eat("#") {
            self.need("(")?;
            self.parameters(&mut module.parameters)?;
            self.need(")")?;
        }
        if self.eat("(") && !self.eat(")") {
            let mut ty = None;
            loop {
                while self.attribute()? {}
                if self.is("interface") {
                    return Err(self.unsupported_sv_interface("`interface` port"));
                }
                if self.is_direction() {
                    ty = Some(self.decl_type()?);
                }
                let port = self.name()?;
                if self.is(".") {
                    let detail = match self.tokens.get(self.pos + 1) {
                        Some(tok) if tok.kind == Kind::Identifier => {
                            format!("interface/modport port reference `{port}.{}`", tok.text)
                        }
                        _ => format!("interface port reference `{port}.`"),
                    };
                    return Err(self.unsupported_sv_interface(&detail));
                }
                if let Some(next) = self.peek().filter(|tok| tok.kind == Kind::Identifier)
                    && !matches!(
                        port.as_str(),
                        "wire" | "reg" | "logic" | "bit" | "integer" | "signed" | "unsigned"
                    )
                {
                    return Err(self.unsupported_sv_interface(&format!(
                        "interface or typed port `{port} {}`",
                        next.text
                    )));
                }
                if let Some(ty) = &ty {
                    module
                        .declarations
                        .push(self.declaration(port.clone(), ty)?);
                }
                module.ports.push(port);
                if self.eat(")") {
                    break;
                }
                self.need(",")?;
            }
        }
        self.need(";")?;
        while !self.eat("endmodule") {
            if self.attribute()? {
                continue;
            }
            if self.is_declaration() {
                self.declarations(&mut module.declarations)?;
            } else if self.is("parameter") || self.is("localparam") {
                self.parameters(&mut module.parameters)?;
                self.need(";")?;
            } else if self.eat("assign") {
                let strength = self.strength()?;
                let delays = if self.eat("#") {
                    self.delay_list()?
                } else {
                    Vec::new()
                };
                loop {
                    let target = self.lvalue()?;
                    self.need("=")?;
                    let value = self.expr()?;
                    module.items.push(Item::Continuous {
                        target,
                        value,
                        delays: delays.clone(),
                        strength,
                    });
                    if self.eat(";") {
                        break;
                    }
                    self.need(",")?;
                }
            } else if self.eat("initial") {
                module.items.push(Item::Process {
                    repeat: false,
                    body: self.statement()?,
                });
            } else if self.eat("always") || self.eat("always_ff") {
                module.items.push(Item::Process {
                    repeat: true,
                    body: self.statement()?,
                });
            } else if self.eat("always_comb") || self.eat("always_latch") {
                module.items.push(Item::Process {
                    repeat: true,
                    body: Stmt::Combinational(Box::new(self.statement()?)),
                });
            } else if self.eat("task") {
                let (name, task) = self.task()?;
                if module.tasks.insert(name, task).is_some() {
                    return Err(self.error("duplicate task"));
                }
            } else if self.eat("specify") {
                self.specify(&mut module)?;
            } else if self.is("interface") || self.is("modport") {
                let keyword = self.peek().map_or("interface", |tok| tok.text);
                return Err(self.unsupported_sv_interface(&format!("`{keyword}` construct")));
            } else if !self.eat("generate") && !self.eat("endgenerate") {
                self.instances(&mut module.items)?;
            }
        }
        if self.eat(":") {
            self.name()?;
        }
        Ok(module)
    }

    fn is_direction(&self) -> bool {
        self.peek()
            .is_some_and(|tok| matches!(tok.text, "input" | "output" | "inout"))
    }

    fn is_declaration(&self) -> bool {
        self.is_direction()
            || self.peek().is_some_and(|tok| {
                matches!(
                    tok.text,
                    "wire"
                        | "tri"
                        | "uwire"
                        | "wand"
                        | "wor"
                        | "reg"
                        | "logic"
                        | "bit"
                        | "integer"
                        | "int"
                        | "longint"
                        | "shortint"
                        | "byte"
                        | "time"
                        | "supply0"
                        | "supply1"
                )
            })
    }

    fn decl_type(&mut self) -> Result<DeclType> {
        let direction = if self.eat("input") {
            Direction::Input
        } else if self.eat("output") {
            Direction::Output
        } else if self.eat("inout") {
            Direction::Inout
        } else {
            Direction::Internal
        };
        let mut signed = false;
        let mut range = None;
        let mut kind = NetKind::Wire;
        if let Some(token) = self.peek() {
            let width = match token.text {
                "byte" => 8,
                "shortint" => 16,
                "integer" | "int" => 32,
                "time" | "longint" => 64,
                _ => 0,
            };
            let declared = match token.text {
                "wire" | "tri" | "uwire" => Some(NetKind::Wire),
                "wand" | "wor" => return Err(self.error("wired AND/OR nets are unsupported")),
                "reg" | "logic" | "bit" | "var" => Some(NetKind::Variable),
                "supply0" => Some(NetKind::Supply(Bit::Zero)),
                "supply1" => Some(NetKind::Supply(Bit::One)),
                _ if width != 0 => Some(NetKind::Variable),
                _ => None,
            };
            if let Some(declared) = declared {
                self.pos += 1;
                kind = declared;
                if width != 0 {
                    signed = token.text != "time";
                    range = Some(Bounds(Expr::number(width - 1), Expr::number(0)));
                }
            }
        }
        if self.eat("signed") {
            signed = true;
        } else if self.eat("unsigned") {
            signed = false;
        }
        if self.is("[") {
            range = Some(self.bounds()?);
        }
        Ok(DeclType {
            direction,
            kind,
            signed,
            range,
        })
    }

    fn declaration(&mut self, name: String, ty: &DeclType) -> Result<Declaration> {
        let array = if self.is("[") {
            Some(self.bounds()?)
        } else {
            None
        };
        let initial = if self.eat("=") {
            Some(self.expr()?)
        } else {
            None
        };
        Ok(Declaration {
            name,
            direction: ty.direction,
            kind: ty.kind,
            signed: ty.signed,
            range: ty.range.clone(),
            array,
            initial,
        })
    }

    fn declarations(&mut self, out: &mut Vec<Declaration>) -> Result<()> {
        let ty = self.decl_type()?;
        loop {
            let name = self.name()?;
            out.push(self.declaration(name, &ty)?);
            if self.eat(";") {
                return Ok(());
            }
            self.need(",")?;
        }
    }

    fn bounds(&mut self) -> Result<Bounds> {
        self.need("[")?;
        let left = self.expr()?;
        self.need(":")?;
        let right = self.expr()?;
        self.need("]")?;
        Ok(Bounds(left, right))
    }

    fn parameters(&mut self, out: &mut Vec<Parameter>) -> Result<()> {
        let mut local = false;
        loop {
            if self.eat("parameter") {
                local = false;
            } else if self.eat("localparam") {
                local = true;
            }
            if matches!(
                self.peek().map(|t| t.text),
                Some("integer" | "int" | "logic" | "reg" | "signed" | "unsigned" | "[")
            ) {
                self.decl_type()?;
            }
            let name = self.name()?;
            self.need("=")?;
            out.push(Parameter {
                name,
                value: self.expr()?,
                local,
            });
            if !self.eat(",") {
                return Ok(());
            }
        }
    }

    fn instances(&mut self, items: &mut Vec<Item>) -> Result<()> {
        let kind = self.name()?;
        let strength = if is_builtin(&kind) {
            self.strength()?
        } else {
            None
        };
        let (parameters, delays) = if self.eat("#") {
            if is_builtin(&kind) {
                (Vec::new(), self.delay_list()?)
            } else {
                self.need("(")?;
                let mut parameters = Vec::new();
                if !self.eat(")") {
                    loop {
                        let name = if self.eat(".") {
                            let name = self.name()?;
                            self.need("(")?;
                            Some(name)
                        } else {
                            None
                        };
                        let value = self.expr()?;
                        if name.is_some() {
                            self.need(")")?;
                        }
                        parameters.push((name, value));
                        if self.eat(")") {
                            break;
                        }
                        self.need(",")?;
                    }
                }
                (parameters, Vec::new())
            }
        } else {
            (Vec::new(), Vec::new())
        };
        loop {
            let name = if self.is("(") {
                self.anonymous += 1;
                format!("$gate{}", self.anonymous)
            } else {
                self.name()?
            };
            self.need("(")?;
            let mut connections = Vec::new();
            if !self.eat(")") {
                loop {
                    let (port, connection) = if self.eat(".") {
                        let name = self.name()?;
                        if self.eat("(") {
                            let value = if self.is(")") {
                                None
                            } else {
                                Some(self.expr()?)
                            };
                            self.need(")")?;
                            (Some(name), value)
                        } else {
                            (Some(name.clone()), Some(Expr::Name(name)))
                        }
                    } else {
                        let value = if self.is(",") || self.is(")") {
                            None
                        } else {
                            Some(self.expr()?)
                        };
                        (None, value)
                    };
                    connections.push((port, connection));
                    if self.eat(")") {
                        break;
                    }
                    self.need(",")?;
                }
            }
            items.push(Item::Instance(Instance {
                kind: kind.clone(),
                name,
                strength,
                parameters: parameters.clone(),
                connections,
                delays: delays.clone(),
            }));
            if self.eat(";") {
                return Ok(());
            }
            self.need(",")?;
        }
    }

    fn strength(&mut self) -> Result<Option<Strength>> {
        let rank = |text: &str| match text.strip_suffix(['0', '1']) {
            Some("supply") => Some(4),
            Some("strong") => Some(3),
            Some("pull") => Some(2),
            Some("weak") => Some(1),
            Some("highz") => Some(0),
            _ => None,
        };
        if !self.is("(")
            || self
                .tokens
                .get(self.pos + 1)
                .and_then(|token| rank(token.text))
                .is_none()
        {
            return Ok(None);
        }
        self.need("(")?;
        let first = self.next()?.text;
        let strength = if self.eat(",") {
            let second = self.next()?.text;
            let (zero, one) = if first.ends_with('0') {
                (first, second)
            } else {
                (second, first)
            };
            if !zero.ends_with('0') || !one.ends_with('1') {
                return Err(self.error("drive strength requires one zero and one one strength"));
            }
            Strength {
                zero: rank(zero).ok_or_else(|| self.error("invalid zero drive strength"))?,
                one: rank(one).ok_or_else(|| self.error("invalid one drive strength"))?,
            }
        } else {
            let level = rank(first).ok_or_else(|| self.error("invalid pull strength"))?;
            Strength {
                zero: level,
                one: level,
            }
        };
        self.need(")")?;
        Ok(Some(strength))
    }

    fn delay_value(&mut self) -> Result<DelayValue> {
        let min = self.expr()?;
        if self.eat(":") {
            let typ = self.expr()?;
            self.need(":")?;
            Ok(DelayValue::Triple(Box::new([min, typ, self.expr()?])))
        } else {
            Ok(DelayValue::Single(min))
        }
    }

    fn delay_list(&mut self) -> Result<Vec<DelayValue>> {
        if !self.eat("(") {
            return Ok(vec![DelayValue::Single(self.delay_term()?)]);
        }
        let mut values = Vec::new();
        loop {
            values.push(self.delay_value()?);
            if self.eat(")") {
                return Ok(values);
            }
            self.need(",")?;
        }
    }

    fn delay_term(&mut self) -> Result<Expr> {
        if self.eat("(") {
            let value = self.expr()?;
            self.need(")")?;
            Ok(value)
        } else {
            self.primary()
        }
    }

    fn specify(&mut self, module: &mut Module) -> Result<()> {
        let mut parameters = BTreeMap::new();
        while !self.eat("endspecify") {
            if self.eat("specparam") {
                if self.is("[") {
                    self.bounds()?;
                }
                loop {
                    let name = self.name()?;
                    self.need("=")?;
                    let value = if self.eat("(") {
                        let value = self.delay_value()?;
                        self.need(")")?;
                        value
                    } else {
                        self.delay_value()?
                    };
                    parameters.insert(name, value);
                    if self.eat(";") {
                        break;
                    }
                    self.need(",")?;
                }
                continue;
            }
            if self.is("$setuphold") || self.is("$recrem") {
                self.next()?;
                let arguments = self.parenthesized()?;
                let args = split_tokens(arguments, ",");
                if args.len() >= 9 {
                    for (event, alias) in args[..2].iter().zip(&args[7..9]) {
                        if let (Some(pin), [alias]) = (event_pin(event), *alias)
                            && alias.kind == Kind::Identifier
                            && pin != alias.text
                        {
                            module.delayed_pins.insert((pin, alias.text.to_owned()));
                        }
                    }
                }
                self.need(";")?;
                continue;
            }
            let fallback = self.eat("ifnone");
            let condition = if self.eat("if") {
                self.need("(")?;
                let expr = self.expr()?;
                self.need(")")?;
                Some(expr)
            } else {
                None
            };
            if self.is("(") {
                let path = self.parenthesized()?;
                let arrow = path.iter().position(|t| matches!(t.text, "=>" | "*>"));
                self.need("=")?;
                let mut delays = self.delay_list()?;
                self.need(";")?;
                for delay in &mut delays {
                    if let DelayValue::Single(Expr::Name(name)) = delay
                        && let Some(parameter) = parameters.get(name)
                    {
                        *delay = parameter.clone();
                    }
                }
                if let Some(arrow) = arrow {
                    let source = &path[..arrow];
                    let destinations = &path[arrow + 1..];
                    let edge = match source.first().map(|t| t.text) {
                        Some("posedge") => Edge::Pos,
                        Some("negedge") => Edge::Neg,
                        _ => Edge::Any,
                    };
                    for source in split_tokens(source, ",") {
                        if let Some(input) = event_pin(source) {
                            for destination in split_tokens(destinations, ",") {
                                if let Some(output) = event_pin(destination) {
                                    module.paths.push(SpecifyPath {
                                        input: input.clone(),
                                        edge,
                                        output,
                                        condition: condition.clone(),
                                        fallback,
                                        delays: delays.clone(),
                                    });
                                }
                            }
                        }
                    }
                }
            } else {
                while !self.eat(";") {
                    if self.is("endspecify") {
                        return Err(self.error("unterminated specify item"));
                    }
                    self.next()?;
                }
            }
        }
        module.specparams.extend(parameters);
        Ok(())
    }

    fn parenthesized(&mut self) -> Result<&'t [Token<'a>]> {
        self.need("(")?;
        let start = self.pos;
        let mut depth = 1;
        while depth > 0 {
            match self.next()?.text {
                "(" => depth += 1,
                ")" => depth -= 1,
                _ => {}
            }
        }
        Ok(&self.tokens[start..self.pos - 1])
    }

    fn task(&mut self) -> Result<(String, Task)> {
        self.eat("automatic");
        let name = self.name()?;
        let mut arguments = Vec::new();
        let mut locals = Vec::new();
        if self.eat("(") && !self.eat(")") {
            let mut ty = DeclType {
                direction: Direction::Input,
                kind: NetKind::Variable,
                ..DeclType::default()
            };
            loop {
                if self.is_declaration() {
                    ty = self.decl_type()?;
                }
                let name = self.name()?;
                arguments.push(self.declaration(name, &ty)?);
                if self.eat(")") {
                    break;
                }
                self.need(",")?;
            }
        }
        self.need(";")?;
        while self.is_declaration() {
            if self.is_direction() {
                self.declarations(&mut arguments)?;
            } else {
                self.declarations(&mut locals)?;
            }
        }
        let mut body = Vec::new();
        while !self.eat("endtask") {
            body.push(self.statement()?);
        }
        if self.eat(":") {
            self.name()?;
        }
        Ok((
            name,
            Task {
                arguments,
                locals,
                body: Stmt::Block(body),
            },
        ))
    }

    fn statement(&mut self) -> Result<Stmt> {
        self.nest(Self::statement_inner)
    }

    fn statement_inner(&mut self) -> Result<Stmt> {
        if self.eat(";") {
            return Ok(Stmt::Empty);
        }
        if self.eat("begin") {
            if self.eat(":") {
                self.name()?;
            }
            let mut statements = Vec::new();
            while !self.eat("end") {
                statements.push(self.statement()?);
            }
            if self.eat(":") {
                self.name()?;
            }
            return Ok(Stmt::Block(statements));
        }
        if self.eat("#") {
            return Ok(Stmt::Delay(self.delay_term()?, Box::new(self.statement()?)));
        }
        if self.eat("@") {
            let events = self.sensitivities()?;
            return Ok(Stmt::Event(events, Box::new(self.statement()?)));
        }
        if self.eat("if") {
            let condition = self.parenthesized_expr()?;
            let yes = Box::new(self.statement()?);
            let no = if self.eat("else") {
                self.statement()?
            } else {
                Stmt::Empty
            };
            return Ok(Stmt::If(condition, yes, Box::new(no)));
        }
        if self.eat("repeat") {
            return Ok(Stmt::Repeat(
                self.parenthesized_expr()?,
                Box::new(self.statement()?),
            ));
        }
        if self.eat("while") {
            return Ok(Stmt::While(
                self.parenthesized_expr()?,
                Box::new(self.statement()?),
            ));
        }
        if self.eat("forever") {
            return Ok(Stmt::While(Expr::number(1), Box::new(self.statement()?)));
        }
        if self.eat("wait") {
            return Ok(Stmt::Wait(
                self.parenthesized_expr()?,
                Box::new(self.statement()?),
            ));
        }
        if self.eat("for") {
            self.need("(")?;
            let start = if self.is(";") {
                Stmt::Empty
            } else {
                self.simple_statement()?
            };
            self.need(";")?;
            let test = if self.is(";") {
                Expr::number(1)
            } else {
                self.expr()?
            };
            self.need(";")?;
            let step = if self.is(")") {
                Stmt::Empty
            } else {
                self.simple_statement()?
            };
            self.need(")")?;
            return Ok(Stmt::For {
                start: Box::new(start),
                test,
                step: Box::new(step),
                body: Box::new(self.statement()?),
            });
        }
        let case = if self.eat("case") {
            Some(CaseKind::Exact)
        } else if self.eat("casex") {
            Some(CaseKind::X)
        } else if self.eat("casez") {
            Some(CaseKind::Z)
        } else {
            None
        };
        if let Some(kind) = case {
            let value = self.parenthesized_expr()?;
            let mut arms = Vec::new();
            let mut default = Stmt::Empty;
            while !self.eat("endcase") {
                if self.eat("default") {
                    self.eat(":");
                    default = self.statement()?;
                } else {
                    let mut patterns = vec![self.expr()?];
                    while self.eat(",") {
                        patterns.push(self.expr()?);
                    }
                    self.need(":")?;
                    arms.push((patterns, self.statement()?));
                }
            }
            return Ok(Stmt::Case {
                kind,
                value,
                arms,
                default: Box::new(default),
            });
        }
        let statement = self.simple_statement()?;
        self.need(";")?;
        Ok(statement)
    }

    fn simple_statement(&mut self) -> Result<Stmt> {
        let target = self.lvalue()?;
        if self.eat("=") {
            let delay = if self.eat("#") {
                Some(self.delay_term()?)
            } else {
                None
            };
            return Ok(Stmt::Assign(Assignment {
                target,
                value: self.expr()?,
                nonblocking: false,
                delay,
            }));
        }
        if self.eat("<=") {
            let delay = if self.eat("#") {
                Some(self.delay_term()?)
            } else {
                None
            };
            return Ok(Stmt::Assign(Assignment {
                target,
                value: self.expr()?,
                nonblocking: true,
                delay,
            }));
        }
        if let Some(op) = self
            .peek()
            .map(|token| token.text)
            .filter(|text| matches!(*text, "++" | "--" | "+=" | "-="))
        {
            self.pos += 1;
            let rhs = if op.len() == 2 && op.ends_with('=') {
                self.expr()?
            } else {
                Expr::number(1)
            };
            let value = Expr::Binary(
                if op.starts_with('+') {
                    Binary::Add
                } else {
                    Binary::Sub
                },
                Box::new(target.clone()),
                Box::new(rhs),
            );
            return Ok(Stmt::Assign(Assignment {
                target,
                value,
                nonblocking: false,
                delay: None,
            }));
        }
        match target {
            Expr::Name(name) => {
                let args = if self.eat("(") {
                    self.arguments()?
                } else {
                    Vec::new()
                };
                Ok(Stmt::Call(name, args))
            }
            _ => Err(self.error("expected assignment or task call")),
        }
    }

    fn sensitivities(&mut self) -> Result<Option<Vec<Sensitivity>>> {
        if self.eat("*") {
            return Ok(None);
        }
        if self.eat("(*") {
            self.need(")")?;
            return Ok(None);
        }
        if !self.eat("(") {
            return Ok(Some(vec![Sensitivity {
                edge: Edge::Any,
                value: Expr::Name(self.name()?),
            }]));
        }
        if self.eat("*") {
            self.need(")")?;
            return Ok(None);
        }
        let mut events = Vec::new();
        loop {
            let edge = if self.eat("posedge") {
                Edge::Pos
            } else if self.eat("negedge") {
                Edge::Neg
            } else {
                Edge::Any
            };
            events.push(Sensitivity {
                edge,
                value: self.expr()?,
            });
            if self.eat(")") {
                return Ok(Some(events));
            }
            if !self.eat("or") {
                self.need(",")?;
            }
        }
    }

    fn lvalue(&mut self) -> Result<Expr> {
        if self.eat("{") {
            return self.nest(|p| {
                let mut values = vec![p.lvalue()?];
                while p.eat(",") {
                    values.push(p.lvalue()?);
                }
                p.need("}")?;
                Ok(Expr::Concat(values))
            });
        }
        let name = Expr::Name(self.hierarchical_name()?);
        self.selects(name)
    }

    fn hierarchical_name(&mut self) -> Result<String> {
        let mut name = self.name()?;
        while self.eat(".") {
            name.push('.');
            name.push_str(&self.name()?);
        }
        Ok(name)
    }

    fn expr(&mut self) -> Result<Expr> {
        self.pratt(0)
    }

    fn pratt(&mut self, minimum: u8) -> Result<Expr> {
        self.nest(|p| {
            let mut lhs = p.primary()?;
            let mut operators = 0;
            loop {
                if minimum == 0 && p.eat("?") {
                    let yes = p.expr()?;
                    p.need(":")?;
                    let no = p.expr()?;
                    lhs = Expr::Mux(Box::new(lhs), Box::new(yes), Box::new(no));
                    continue;
                }
                let Some((op, precedence)) = p.peek().and_then(|tok| binary(tok.text)) else {
                    break;
                };
                if precedence < minimum {
                    break;
                }
                operators += 1;
                if operators + p.depth >= MAX_SYNTAX_DEPTH {
                    return Err(p.error("Verilog expression exceeds the operator limit"));
                }
                p.pos += 1;
                let rhs = p.pratt(precedence + 1)?;
                lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
            }
            Ok(lhs)
        })
    }

    fn primary(&mut self) -> Result<Expr> {
        let Some(token) = self.peek() else {
            return Err(self.error("expected expression"));
        };
        if let Some(op) = unary(token.text) {
            self.pos += 1;
            return Ok(Expr::Unary(op, Box::new(self.nest(Self::primary)?)));
        }
        let expr = if self.eat("(") {
            let expression = self.expr()?;
            self.need(")")?;
            expression
        } else if self.eat("{") {
            let first = self.expr()?;
            if self.eat("{") {
                let inner = self.expr()?;
                let values = self.concatenation(inner)?;
                self.need("}")?;
                Expr::Replicate(Box::new(first), values)
            } else {
                Expr::Concat(self.concatenation(first)?)
            }
        } else {
            match token.kind {
                Kind::Identifier => {
                    let name = self.hierarchical_name()?;
                    if self.eat("(") {
                        Expr::Call(name, self.arguments()?)
                    } else {
                        Expr::Name(name)
                    }
                }
                Kind::Number => {
                    self.pos += 1;
                    if let Some(fill) = token.text.strip_prefix('\'').filter(|text| text.len() == 1)
                    {
                        Expr::Fill(
                            Bit::parse(fill.as_bytes()[0])
                                .ok_or_else(|| self.error("invalid unbased literal"))?,
                        )
                    } else if !token.text.contains('\'') && token.text.contains(['.', 'e', 'E']) {
                        Expr::Real(token.text.to_owned())
                    } else {
                        let (value, signed) = Value::parse(token.text)
                            .map_err(|error| error.at(format!("byte {}", token.offset)))?;
                        Expr::Literal(value, signed)
                    }
                }
                Kind::String => {
                    self.pos += 1;
                    Expr::String(unquote(token.text))
                }
                _ => return Err(self.error("expected expression")),
            }
        };
        self.selects(expr)
    }

    fn parenthesized_expr(&mut self) -> Result<Expr> {
        self.need("(")?;
        let value = self.expr()?;
        self.need(")")?;
        Ok(value)
    }

    fn concatenation(&mut self, first: Expr) -> Result<Vec<Expr>> {
        let mut values = vec![first];
        while self.eat(",") {
            values.push(self.expr()?);
        }
        self.need("}")?;
        Ok(values)
    }

    fn arguments(&mut self) -> Result<Vec<Expr>> {
        let mut args = Vec::new();
        if self.eat(")") {
            return Ok(args);
        }
        loop {
            let expression = if self.is(",") || self.is(")") {
                Expr::String(String::new())
            } else {
                self.expr()?
            };
            args.push(expression);
            if self.eat(")") {
                return Ok(args);
            }
            self.need(",")?;
        }
    }

    fn selects(&mut self, mut value: Expr) -> Result<Expr> {
        let mut selections = 0;
        while self.eat("[") {
            selections += 1;
            if selections > 2 {
                return Err(self.error("multidimensional selections are unsupported"));
            }

            let base = Box::new(self.expr()?);
            let select = if self.eat(":") {
                Select::Part(base, Box::new(self.expr()?))
            } else if self.is("+:") || self.is("-:") {
                let up = self.next()?.text == "+:";
                Select::Indexed {
                    base,
                    width: Box::new(self.expr()?),
                    up,
                }
            } else {
                Select::Bit(base)
            };
            self.need("]")?;
            value = Expr::Select(Box::new(value), select);
        }
        Ok(value)
    }

    fn primitive(&mut self) -> Result<Primitive> {
        let name = self.name()?;
        self.need("(")?;
        let mut ports = vec![self.name()?];
        while self.eat(",") {
            ports.push(self.name()?);
        }
        self.need(")")?;
        self.need(";")?;
        let mut declarations = Vec::new();
        while self.is_declaration() {
            self.declarations(&mut declarations)?;
        }
        let sequential = declarations
            .iter()
            .any(|d| d.name == ports[0] && d.kind == NetKind::Variable);
        let mut initial = Bit::X;
        if self.eat("initial") {
            self.name()?;
            self.need("=")?;
            initial = match self.expr()? {
                Expr::Literal(value, _) => value.bit(0),
                Expr::Fill(bit) => bit,
                _ => return Err(self.error("invalid UDP initial value")),
            };
            self.need(";")?;
        }
        self.need("table")?;
        let mut rows = Vec::new();
        while !self.eat("endtable") {
            let mut row = String::new();
            while !self.eat(";") {
                row.push_str(self.next()?.text);
            }
            let row = row.to_ascii_lowercase();
            let fields: Vec<_> = row.split(':').collect();
            let (inputs, state, output) = match fields.as_slice() {
                [inputs, state, output] if sequential => (*inputs, Some(*state), *output),
                [inputs, output] if !sequential => (*inputs, None, *output),
                _ => return Err(self.error(format!("invalid UDP row {row}"))),
            };
            let inputs = udp_symbols(inputs)?;
            if inputs.len() + 1 != ports.len() {
                return Err(self.error(format!("UDP input count mismatch in {row}")));
            }
            let state = state
                .map(udp_symbols)
                .transpose()?
                .map(|symbols| match symbols.as_slice() {
                    [symbol] => Ok(*symbol),
                    _ => Err(self.error("invalid UDP current state")),
                })
                .transpose()?;
            let output = match output.as_bytes() {
                [b'-'] if sequential => None,
                [byte] => Some(
                    Bit::parse(*byte)
                        .filter(|bit| *bit != Bit::Z)
                        .ok_or_else(|| self.error("invalid UDP output state"))?,
                ),
                _ => return Err(self.error("invalid UDP output state")),
            };
            rows.push(UdpRow {
                inputs,
                state,
                output,
            });
        }
        self.need("endprimitive")?;
        Ok(Primitive {
            name,
            ports,
            sequential,
            initial,
            rows,
        })
    }
}

fn udp_symbols(text: &str) -> Result<Vec<UdpSymbol>> {
    let mut symbols = Vec::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        let symbol = match ch {
            '?' => UdpSymbol::Any,
            'b' => UdpSymbol::Binary,
            '0' => UdpSymbol::Level(Bit::Zero),
            '1' => UdpSymbol::Level(Bit::One),
            'x' => UdpSymbol::Level(Bit::X),
            'r' => UdpSymbol::Pair('0', '1'),
            'f' => UdpSymbol::Pair('1', '0'),
            'p' => UdpSymbol::Edge(Edge::Pos),
            'n' => UdpSymbol::Edge(Edge::Neg),
            '*' => UdpSymbol::Edge(Edge::Any),
            '(' => match (chars.next(), chars.next(), chars.next()) {
                (
                    Some(a @ ('0' | '1' | 'x' | '?' | 'b')),
                    Some(b @ ('0' | '1' | 'x' | '?' | 'b')),
                    Some(')'),
                ) => UdpSymbol::Pair(a, b),
                _ => return Err(Error::input(format!("invalid UDP transition {text}"))),
            },
            _ => return Err(Error::input(format!("invalid UDP symbol {ch}"))),
        };
        symbols.push(symbol);
    }
    Ok(symbols)
}

fn split_tokens<'a, 't>(tokens: &'t [Token<'a>], separator: &str) -> Vec<&'t [Token<'a>]> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    for (index, token) in tokens.iter().enumerate() {
        match token.text {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth = depth.saturating_sub(1),
            text if depth == 0 && text == separator => {
                parts.push(&tokens[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&tokens[start..]);
    parts
}

fn event_pin(tokens: &[Token<'_>]) -> Option<String> {
    let (index, token) = tokens.iter().enumerate().find(|(_, token)| {
        token.kind == Kind::Identifier && !matches!(token.text, "posedge" | "negedge" | "edge")
    })?;
    let name = token.text.strip_prefix('\\').unwrap_or(token.text);
    match tokens.get(index + 1..) {
        Some([open, lane, close, ..]) if open.text == "[" && close.text == "]" => {
            Some(format!("{name}[{}]", lane.text))
        }
        _ => Some(name.to_owned()),
    }
}

pub fn is_builtin(name: &str) -> bool {
    matches!(
        name,
        "and"
            | "nand"
            | "or"
            | "nor"
            | "xor"
            | "xnor"
            | "buf"
            | "not"
            | "bufif0"
            | "bufif1"
            | "notif0"
            | "notif1"
            | "pullup"
            | "pulldown"
    )
}

fn unary(text: &str) -> Option<Unary> {
    Some(match text {
        "+" => Unary::Plus,
        "-" => Unary::Neg,
        "~" => Unary::Not,
        "!" => Unary::LogicalNot,
        "&" => Unary::And,
        "~&" => Unary::Nand,
        "|" => Unary::Or,
        "~|" => Unary::Nor,
        "^" => Unary::Xor,
        "~^" | "^~" => Unary::Xnor,
        _ => return None,
    })
}

fn binary(text: &str) -> Option<(Binary, u8)> {
    Some(match text {
        "||" => (Binary::LogicalOr, 1),
        "&&" => (Binary::LogicalAnd, 2),
        "|" => (Binary::Or, 3),
        "^" => (Binary::Xor, 4),
        "~^" | "^~" => (Binary::Xnor, 4),
        "&" => (Binary::And, 5),
        "==" => (Binary::Eq, 6),
        "!=" => (Binary::Ne, 6),
        "===" => (Binary::CaseEq, 6),
        "!==" => (Binary::CaseNe, 6),
        "<" => (Binary::Lt, 7),
        "<=" => (Binary::Le, 7),
        ">" => (Binary::Gt, 7),
        ">=" => (Binary::Ge, 7),
        "<<" | "<<<" => (Binary::Shl, 8),
        ">>" => (Binary::Shr, 8),
        ">>>" => (Binary::Ashr, 8),
        "+" => (Binary::Add, 9),
        "-" => (Binary::Sub, 9),
        "*" => (Binary::Mul, 10),
        "/" => (Binary::Div, 10),
        "%" => (Binary::Mod, 10),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sv_interface_and_modport_emit_actionable_diagnostics() {
        let cases = [
            "interface bus_if; logic valid; endinterface",
            "module dut(input clk, bus_if.master bus); endmodule",
            "module dut(bus_if.slave bus, input clk); endmodule",
            "module dut(bus_if bus, input clk); endmodule",
            "module dut(interface.master bus); endmodule",
            "module dut; modport master(output a); endmodule",
        ];
        for src in cases {
            let mut design = Design::default();
            let err = Reader::default()
                .read(src, &mut design)
                .expect_err("SV interface/modport should be rejected");
            assert_eq!(err.code, "VERILOG_SYNTAX", "{src}: {err}");
            assert!(
                err.message.contains("interface")
                    && err.message.contains("modport")
                    && err.message.contains("rustsys"),
                "expected actionable SV diagnostic for `{src}`, got: {}",
                err.message
            );
        }
    }
}
