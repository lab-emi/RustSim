use crate::expression::{Binding, Key};
use rustsim_ir::time::{Tick, overflow};
use rustsim_ir::verilog::Edge;
use rustsim_ir::{Bit, Error, Result};
use rustsim_sdf::{Cell, Corner, DelayKind, Instance, Sdf, Triple};
use std::collections::{BTreeMap, BTreeSet};

pub struct Annotation {
    /// Absolute, top-relative or empty (top itself).
    pub scope: Vec<String>,
    pub corner: Corner,
    pub sdf: Sdf,
}

type Scope = Vec<String>;

#[derive(Clone, Copy)]
pub(crate) struct CellAnnotation<'a> {
    pub cell: &'a Cell,
    pub corner: Corner,
}

#[derive(Clone)]
pub(crate) struct WireAnnotation<'a> {
    pub source: Option<Vec<String>>,
    pub values: &'a [Triple],
    pub corner: Corner,
    pub incremental: bool,
}

#[derive(Default)]
pub(crate) struct Index<'a> {
    cells: BTreeMap<Scope, Vec<CellAnnotation<'a>>>,
    wildcards: Vec<(Scope, CellAnnotation<'a>)>,
    wires: BTreeMap<Scope, Vec<WireAnnotation<'a>>>,
    matched: BTreeSet<Scope>,
    matched_wires: BTreeSet<Scope>,
    scopes: Vec<&'a [String]>,
}

impl<'a> Index<'a> {
    pub fn new(annotations: &'a [Annotation], top: &str) -> Result<Self> {
        let mut index = Self::default();
        for annotation in annotations {
            index.scopes.push(&annotation.scope);
            let root = root_scope(top, &annotation.scope);
            for cell in &annotation.sdf.cells {
                let mut scope = root.clone();
                let binding = CellAnnotation {
                    cell,
                    corner: annotation.corner,
                };
                match &cell.instance {
                    Instance::Scope => {}
                    Instance::Path(relative) => scope.extend(relative.iter().cloned()),
                    Instance::Wildcard => {
                        if cell
                            .delays
                            .iter()
                            .any(|delay| !matches!(delay.kind, DelayKind::IoPath { .. }))
                        {
                            return Err(Error::input(
                                "wildcard SDF instances support IOPATH and timing checks",
                            ));
                        }
                        index.wildcards.push((scope, binding));
                        continue;
                    }
                }
                index.cells.entry(scope.clone()).or_default().push(binding);
                for delay in &cell.delays {
                    let (source, destination) = match &delay.kind {
                        DelayKind::Interconnect {
                            source,
                            destination,
                        } => (Some(source.as_slice()), destination),
                        DelayKind::Port(destination) => (None, destination),
                        DelayKind::IoPath { .. } => continue,
                    };
                    if destination.is_empty() || source.is_some_and(<[String]>::is_empty) {
                        return Err(Error::input("empty SDF interconnect endpoint"));
                    }
                    let mut path = scope.clone();
                    path.extend_from_slice(destination);
                    index.wires.entry(path).or_default().push(WireAnnotation {
                        source: source.map(|relative| {
                            let mut source = scope.clone();
                            source.extend_from_slice(relative);
                            source
                        }),
                        values: &delay.values,
                        corner: annotation.corner,
                        incremental: delay.incremental,
                    });
                }
            }
        }
        Ok(index)
    }

    pub fn cell(&mut self, path: &[String], name: &str) -> Result<Vec<CellAnnotation<'a>>> {
        let mut out = Vec::new();
        if let Some(entries) = self.cells.get(path) {
            for entry in entries {
                if entry.cell.cell_type != name {
                    return Err(Error::new(
                        "SDF_CELL_TYPE",
                        format!(
                            "{} is {name}, SDF expects {}",
                            path.join("."),
                            entry.cell.cell_type
                        ),
                    ));
                }
                out.push(*entry);
            }
            self.matched.insert(path.to_vec());
        }
        for (root, entry) in &self.wildcards {
            if path.starts_with(root) && entry.cell.cell_type == name {
                out.push(*entry);
            }
        }
        Ok(out)
    }

    pub fn has_wire(&self, path: &[String], pin: &str) -> bool {
        !self.wires.is_empty() && self.wire_keys(path, pin).next().is_some()
    }

    pub fn wire(
        &mut self,
        path: &[String],
        pin: &str,
    ) -> Vec<(Option<i64>, Vec<WireAnnotation<'a>>)> {
        let keys = self
            .wire_keys(path, pin)
            .map(|(index, key)| (index, key.clone()))
            .collect::<Vec<_>>();
        let mut result = Vec::new();
        for (index, key) in keys {
            self.matched_wires.insert(key.clone());
            result.push((index, self.wires[&key].clone()));
        }
        result
    }

    fn wire_keys<'s>(
        &'s self,
        path: &'s [String],
        pin: &str,
    ) -> impl Iterator<Item = (Option<i64>, &'s Scope)> + 's {
        let mut exact = path.to_vec();
        exact.push(pin.to_owned());
        let index_prefix = format!("{pin}[");
        let mut lower = path.to_vec();
        lower.push(index_prefix.clone());
        self.wires
            .get_key_value(&exact)
            .into_iter()
            .map(|(name, _)| (None, name))
            .chain(
                self.wires
                    .range(lower..)
                    .take_while(move |(key, _)| {
                        key.len() == path.len() + 1
                            && key.starts_with(path)
                            && key
                                .last()
                                .is_some_and(|last| last.starts_with(&index_prefix))
                    })
                    .filter_map(|(key, _)| Some((Some(indexed(key.last()?)?.1), key))),
            )
    }

    pub fn finish(&self, top: &str, instances: &BTreeSet<Scope>) -> Result<()> {
        for scope in &self.scopes {
            let path = root_scope(top, scope);
            if !instances.contains(&path) {
                return Err(Error::new(
                    "SDF_SCOPE",
                    format!("unknown SDF scope {}", path.join(".")),
                ));
            }
        }
        if let Some(path) = self.cells.keys().find(|path| !self.matched.contains(*path)) {
            return Err(Error::new(
                "SDF_INSTANCE",
                format!("unknown SDF instance {}", path.join(".")),
            ));
        }
        if let Some(path) = self
            .wires
            .keys()
            .find(|path| !self.matched_wires.contains(*path))
        {
            return Err(Error::new(
                "SDF_ENDPOINT",
                format!("unknown or disconnected SDF input {}", path.join(".")),
            ));
        }
        Ok(())
    }
}

pub(crate) fn indexed(name: &str) -> Option<(&str, i64)> {
    let (base, index) = name.strip_suffix(']')?.rsplit_once('[')?;
    Some((base, index.parse().ok()?))
}

pub(crate) fn root_scope(top: &str, scope: &[String]) -> Vec<String> {
    if scope.first().is_some_and(|first| first == top) {
        scope.to_vec()
    } else {
        std::iter::once(top.to_owned())
            .chain(scope.iter().cloned())
            .collect()
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Delays([Tick; 12]);

impl Delays {
    pub fn from_verilog(values: &[Tick]) -> Result<Self> {
        if values.is_empty() {
            return Ok(Self::default());
        }
        let mut values = values
            .iter()
            .map(|value| Some(i128::from(*value)))
            .collect::<Vec<_>>();
        if let [rise, fall] = values.as_slice() {
            values.push(min(*rise, *fall));
        }
        let mut result = Self::default();
        result.apply_values(&values, false)?;
        Ok(result)
    }

    pub fn apply(&mut self, values: &[Triple], corner: Corner, incremental: bool) -> Result<()> {
        let values = values
            .iter()
            .map(|triple| triple.select(corner))
            .collect::<Vec<_>>();
        self.apply_values(&values, incremental)
    }

    fn apply_values(&mut self, values: &[Option<i128>], incremental: bool) -> Result<()> {
        if values.is_empty() || values.len() > self.0.len() {
            return Err(Error::input("invalid transition delay count"));
        }
        let rise = values[0];
        let fall = if values.len() == 1 { rise } else { values[1] };
        let expanded = match values.len() {
            1 => [rise; 12],
            2 => [
                rise,
                fall,
                rise,
                rise,
                fall,
                fall,
                rise,
                rise,
                fall,
                fall,
                max(rise, fall),
                min(rise, fall),
            ],
            3 => {
                let off = values[2];
                [
                    rise,
                    fall,
                    off,
                    rise,
                    off,
                    fall,
                    min(rise, off),
                    rise,
                    min(fall, off),
                    fall,
                    off,
                    min(rise, fall),
                ]
            }
            _ => {
                let mut selected = [None; 12];
                selected[..values.len()].copy_from_slice(values);
                if values.len() <= 6 {
                    let [rise, fall, low_z, z_high, high_z, z_low, ..] = selected;
                    selected[6..].copy_from_slice(&[
                        min(rise, low_z),
                        max(rise, z_high),
                        min(fall, high_z),
                        max(fall, z_low),
                        max(low_z, high_z),
                        min(z_high, z_low),
                    ]);
                }
                selected
            }
        };
        for (delay, value) in self.0.iter_mut().zip(expanded) {
            if let Some(value) = value {
                let combined = if incremental {
                    i128::from(*delay).checked_add(value).ok_or_else(overflow)?
                } else {
                    value
                };
                *delay = Tick::try_from(combined).map_err(|_| {
                    if combined < 0 {
                        Error::new(
                            "SDF_NEGATIVE_DELAY",
                            "negative propagation delay cannot be scheduled",
                        )
                    } else {
                        overflow()
                    }
                })?;
            }
        }
        Ok(())
    }

    pub fn zero(self) -> bool {
        self == Self::default()
    }

    pub fn shortest(&mut self, other: Self) {
        for (delay, candidate) in self.0.iter_mut().zip(other.0) {
            *delay = (*delay).min(candidate);
        }
    }

    pub fn transition(self, old: Bit, new: Bit) -> Tick {
        let index = match (old, new) {
            (Bit::Zero, Bit::One) => 0,
            (Bit::One, Bit::Zero) => 1,
            (Bit::Zero, Bit::Z) => 2,
            (Bit::Z, Bit::One) => 3,
            (Bit::One, Bit::Z) => 4,
            (Bit::Z, Bit::Zero) => 5,
            (Bit::Zero, Bit::X) => 6,
            (Bit::X, Bit::One) => 7,
            (Bit::One, Bit::X) => 8,
            (Bit::X, Bit::Zero) => 9,
            (Bit::X, Bit::Z) => 10,
            (Bit::Z, Bit::X) => 11,
            _ => return 0,
        };
        self.0[index]
    }
}

fn min(a: Option<i128>, b: Option<i128>) -> Option<i128> {
    Some(a?.min(b?))
}

fn max(a: Option<i128>, b: Option<i128>) -> Option<i128> {
    Some(a?.max(b?))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Pin {
    pub key: Key,
    pub bit: usize,
    pub edge: Edge,
}

impl Pin {
    pub fn new(binding: Binding, bit: usize, edge: Edge) -> Self {
        Self {
            key: binding.key,
            bit,
            edge,
        }
    }
}
