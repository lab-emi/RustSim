use crate::Trace;
use crate::compile::{Circuit, NamedSignal};
use crate::expression::{Data, Key};
use rustsim_ir::Value;
use rustsim_ir::time::Tick;
use rustsim_ir::verilog::NetKind;
use rustsim_ir::{Error, Result};
use std::io::{self, BufWriter, Write};

pub(crate) struct Vcd<'a> {
    writer: Bounded<BufWriter<&'a mut dyn Write>>,
    states: Vec<Option<TraceState>>,
    touched: Vec<usize>,
    stamp: Option<Tick>,
    started: bool,
    digits: Vec<u8>,
}

struct TraceState {
    identifier: String,
    value: Option<Value>,
    changed: bool,
}

impl<'a> Vcd<'a> {
    pub fn new(trace: Trace<'a>, circuit: &Circuit, max: u64) -> Result<Self> {
        let writer = Bounded {
            inner: BufWriter::with_capacity(64 * 1024, trace.writer),
            size: 0,
            max,
            exhausted: false,
        };
        let mut vcd = Self {
            writer,
            states: (0..circuit.signals.len()).map(|_| None).collect(),
            touched: Vec::new(),
            started: false,
            stamp: None,
            digits: Vec::new(),
        };
        let top = circuit
            .names
            .first_key_value()
            .and_then(|(path, _)| path.first());
        let scopes = trace
            .scopes
            .iter()
            .map(|scope| {
                if let Some(top) = top {
                    crate::annotation::root_scope(top, scope)
                } else {
                    scope.clone()
                }
            })
            .collect::<Vec<_>>();
        let mut current: &[String] = &[];
        let write_header = (|| {
            writeln!(vcd.writer, "$timescale 1fs $end")?;
            for (path, named) in &circuit.names {
                let Some((name, parents)) = path.split_last() else {
                    continue;
                };
                if !scopes.is_empty()
                    && !scopes.iter().any(|scope| {
                        parents.starts_with(scope)
                            && (trace.depth == 0 || parents.len() - scope.len() < trace.depth)
                    })
                {
                    continue;
                }
                let Key::Signal(id) = named.binding.key else {
                    continue;
                };
                let shared = current
                    .iter()
                    .zip(parents)
                    .take_while(|(a, b)| a == b)
                    .count();
                for _ in shared..current.len() {
                    writeln!(vcd.writer, "$upscope $end")?;
                }
                for scope in &parents[shared..] {
                    writeln!(vcd.writer, "$scope module {} $end", scoped(scope))?;
                }
                current = parents;
                let state = vcd.states[id].get_or_insert_with(|| TraceState {
                    identifier: identifier(id),
                    value: None,
                    changed: false,
                });
                declaration(&mut vcd.writer, named, name, &state.identifier)?;
            }
            for _ in current {
                writeln!(vcd.writer, "$upscope $end")?;
            }
            writeln!(vcd.writer, "$enddefinitions $end")
        })();
        vcd.writer.result(write_header)?;
        Ok(vcd)
    }

    pub fn mark(&mut self, signal: usize) {
        if let Some(state) = &mut self.states[signal]
            && !state.changed
        {
            state.changed = true;
            self.touched.push(signal);
        }
    }

    pub fn sample(&mut self, data: &Data) -> Result<()> {
        let result = if self.started {
            self.changes(data)
        } else {
            self.initial(data)
        };
        self.writer.result(result)
    }

    fn initial(&mut self, data: &Data) -> io::Result<()> {
        writeln!(self.writer, "#{}\n$dumpvars", data.time)?;
        for (id, state) in self.states.iter_mut().enumerate() {
            if let Some(state) = state {
                record(
                    &mut self.writer,
                    &mut self.digits,
                    &data.signals[id],
                    &state.identifier,
                )?;
                state.value = Some(data.signals[id].clone());
                state.changed = false;
            }
        }
        self.touched.clear();
        writeln!(self.writer, "$end")?;
        self.stamp = Some(data.time);
        self.started = true;
        Ok(())
    }

    fn changes(&mut self, data: &Data) -> io::Result<()> {
        for id in self.touched.drain(..) {
            let Some(state) = &mut self.states[id] else {
                continue;
            };
            state.changed = false;
            let value = &data.signals[id];
            if state.value.as_ref() == Some(value) {
                continue;
            }
            if self.stamp != Some(data.time) {
                writeln!(self.writer, "#{}", data.time)?;
                self.stamp = Some(data.time);
            }
            record(&mut self.writer, &mut self.digits, value, &state.identifier)?;
            state.value = Some(value.clone());
        }
        Ok(())
    }

    pub fn finish(&mut self, data: &Data) -> Result<()> {
        let result = (|| {
            if self.stamp != Some(data.time) {
                writeln!(self.writer, "#{}", data.time)?;
            }
            self.writer.flush()
        })();
        self.writer.result(result)
    }

    pub fn bytes(&self) -> u64 {
        self.writer.size
    }
}

fn scoped(name: &str) -> String {
    if name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$'))
    {
        name.to_owned()
    } else {
        format!("\\{name}")
    }
}

fn declaration(
    writer: &mut impl Write,
    signal: &NamedSignal,
    name: &str,
    id: &str,
) -> io::Result<()> {
    let range = signal.binding.range;
    let kind = if signal.kind == NetKind::Variable {
        "reg"
    } else {
        "wire"
    };
    write!(writer, "$var {kind} {} {id} {}", range.width, scoped(name))?;
    if range.width > 1 {
        write!(writer, " [{}:{}]", range.left, range.right)?;
    } else if range.left != 0 {
        write!(writer, " [{}]", range.left)?;
    }
    writeln!(writer, " $end")
}

fn identifier(mut id: usize) -> String {
    let mut name = String::new();
    loop {
        name.push(char::from(b'!' + (id % 94) as u8));
        if id < 94 {
            return name;
        }
        id = id / 94 - 1;
    }
}

fn record(
    writer: &mut impl Write,
    digits: &mut Vec<u8>,
    value: &Value,
    id: &str,
) -> io::Result<()> {
    if value.width() == 1 {
        return writeln!(writer, "{}{id}", value.bit(0).digit());
    }
    digits.clear();
    digits.push(b'b');
    let mut most = value.width() - 1;
    let leading = value.bit(most).digit() as u8;
    if matches!(leading, b'0' | b'x' | b'z') {
        while most > 0 && value.bit(most - 1).digit() as u8 == leading {
            most -= 1;
        }
        if leading == b'0' && most > 0 && value.bit(most - 1).digit() == '1' {
            most -= 1;
        }
    }
    digits.extend((0..=most).rev().map(|i| value.bit(i).digit() as u8));
    digits.push(b' ');
    digits.extend(id.bytes());
    digits.push(b'\n');
    writer.write_all(digits)
}

struct Bounded<W> {
    inner: W,
    size: u64,
    max: u64,
    exhausted: bool,
}

impl<W: Write> Write for Bounded<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.size.saturating_add(bytes.len() as u64) > self.max {
            self.exhausted = true;
            return Err(io::Error::other("VCD byte limit"));
        }
        let count = self.inner.write(bytes)?;
        self.size += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<W> Bounded<W> {
    fn result<T>(&self, result: io::Result<T>) -> Result<T> {
        result.map_err(|error| {
            if self.exhausted {
                Error::new("VCD_LIMIT", format!("VCD exceeded {} bytes", self.max))
            } else {
                error.into()
            }
        })
    }
}
