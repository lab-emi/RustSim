use rustsim_engine::Vector;
use rustsim_ir::time::{FS_PER_PS, Tick, exact};
use rustsim_ir::{Bit, Error, Result, Value};
use serde::Deserialize;
use serde_json::Number;
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(untagged)]
enum Document {
    Object { vectors: Vec<RawVector> },
    List(Vec<RawVector>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawVector {
    #[serde(alias = "at_ps")]
    time_ps: Option<Number>,
    time_fs: Option<Tick>,
    #[serde(default)]
    drive: BTreeMap<String, RawValue>,
    #[serde(default)]
    expect: BTreeMap<String, RawValue>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawValue {
    Integer(u64),
    Boolean(bool),
    Bits(String),
}

pub fn parse(source: &str) -> Result<Vec<Vector>> {
    let document: Document = serde_json::from_str(source)
        .map_err(|err| Error::new("STIMULUS_SYNTAX", err.to_string()))?;
    let vectors = match document {
        Document::Object { vectors } | Document::List(vectors) => vectors,
    };
    vectors
        .into_iter()
        .enumerate()
        .map(|(index, raw)| {
            let at = match (raw.time_fs, raw.time_ps) {
                (Some(at), None) => at,
                (None, Some(at)) => Tick::try_from(exact(&at.to_string(), FS_PER_PS)?)
                    .map_err(|_| Error::input("vector timestamp overflows integer time"))?,
                _ => {
                    return Err(Error::input(format!(
                        "vector {} requires one time_fs or time_ps field",
                        index + 1
                    )));
                }
            };
            Ok(Vector {
                at,
                drive: values(raw.drive)?,
                expect: values(raw.expect)?,
            })
        })
        .collect()
}

fn values(raw: BTreeMap<String, RawValue>) -> Result<BTreeMap<String, Value>> {
    raw.into_iter()
        .map(|(signal, value)| {
            let parsed = match value {
                RawValue::Integer(value) => Value::from_u64(64, value),
                RawValue::Boolean(value) => Value::scalar(Bit::from(value)),
                RawValue::Bits(value) => {
                    let digits = value.trim();
                    if let Some(bit) = digits
                        .strip_prefix('\'')
                        .unwrap_or(digits)
                        .as_bytes()
                        .first()
                        .filter(|_| digits.strip_prefix('\'').unwrap_or(digits).len() == 1)
                        .and_then(|byte| Bit::parse(*byte))
                    {
                        Value::scalar(bit)
                    } else if digits
                        .bytes()
                        .filter(|byte| *byte != b'_')
                        .all(|byte| Bit::parse(byte).is_some())
                    {
                        Value::parse(&format!(
                            "{}'b{digits}",
                            digits.bytes().filter(|byte| *byte != b'_').count()
                        ))?
                        .0
                    } else {
                        Value::parse(digits)?.0
                    }
                }
            };
            Ok((signal, parsed))
        })
        .collect()
}
