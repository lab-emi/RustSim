use crate::{Error, Result};
use std::collections::BTreeMap;

const MAX_PREPROCESS_DEPTH: usize = 32;

pub(super) fn preprocess(
    input: &str,
    defines: &mut BTreeMap<String, String>,
    include: &mut dyn FnMut(&str) -> Result<String>,
) -> Result<String> {
    let mut result = String::with_capacity(input.len());
    expand(input, defines, include, &mut result, 0)?;
    Ok(result)
}

fn expand(
    mut input: &str,
    defines: &mut BTreeMap<String, String>,
    include: &mut dyn FnMut(&str) -> Result<String>,
    result: &mut String,
    depth: usize,
) -> Result<()> {
    if depth >= MAX_PREPROCESS_DEPTH {
        return Err(Error::input(
            "Verilog include or macro recursion limit reached",
        ));
    }
    let mut enabled = true;
    let mut branches = Vec::new();
    while !input.is_empty() {
        let bytes = input.as_bytes();
        let size = match bytes[0] {
            b'/' if input.starts_with("//") => line_end(input),
            b'/' if input.starts_with("/*") => {
                input
                    .find("*/")
                    .filter(|end| *end >= 2)
                    .ok_or_else(|| Error::input("unclosed comment"))?
                    + 2
            }
            b'"' => string_end(input)?,
            b'\\' => bytes
                .iter()
                .position(u8::is_ascii_whitespace)
                .unwrap_or(bytes.len()),
            b'`' => {
                let (directive, rest) = word(&input[1..]);
                input = rest;
                match directive {
                    "ifdef" | "ifndef" => {
                        let (name, rest) = word(input.trim_start());
                        if name.is_empty() {
                            return Err(Error::input("missing preprocessor condition name"));
                        }
                        input = rest;
                        let matched = defines.contains_key(name) == (directive == "ifdef");
                        branches.push((enabled, matched, false));
                        enabled &= matched;
                    }
                    "elsif" | "else" => {
                        let (outer, matched, seen_else) = branches.last_mut().ok_or_else(|| {
                            Error::input("unmatched Verilog conditional directive")
                        })?;
                        if *seen_else {
                            return Err(Error::input("duplicate Verilog else directive"));
                        }
                        let take = if directive == "else" {
                            *seen_else = true;
                            true
                        } else {
                            let (name, rest) = word(input.trim_start());
                            input = rest;
                            defines.contains_key(name)
                        };
                        enabled = *outer && !*matched && take;
                        *matched |= take;
                    }
                    "endif" => {
                        enabled = branches
                            .pop()
                            .ok_or_else(|| Error::input("unmatched Verilog endif"))?
                            .0;
                    }
                    "define" | "undef" => {
                        let end = line_end(input);
                        let (name, value) = word(input[..end].trim_start());
                        if enabled {
                            if directive == "define" {
                                defines.insert(name.to_owned(), value.trim().to_owned());
                            } else {
                                defines.remove(name);
                            }
                        }
                        input = &input[end..];
                    }
                    "include" => {
                        let end = line_end(input);
                        if enabled {
                            let name = input[..end]
                                .trim()
                                .strip_prefix('"')
                                .and_then(|s| s.split_once('"'))
                                .map(|(name, _)| name)
                                .ok_or_else(|| Error::input("include requires a quoted path"))?;
                            let included = include(name)?;
                            expand(&included, defines, include, result, depth + 1)?;
                        }
                        input = &input[end..];
                    }
                    "timescale" | "resetall" => {
                        let end = line_end(input);
                        if enabled {
                            result.push_str(if directive == "timescale" {
                                "`timescale "
                            } else {
                                "`timescale 1ns/1ps"
                            });
                            if directive == "timescale" {
                                result
                                    .push_str(input[..end].split("//").next().unwrap_or("").trim());
                            }
                        }
                        input = &input[end..];
                    }
                    "default_nettype" | "unconnected_drive" | "line" | "pragma" => {
                        input = &input[line_end(input)..]
                    }
                    "celldefine" | "endcelldefine" | "nounconnected_drive" => {}
                    name if enabled => {
                        let value = defines.get(name).cloned().ok_or_else(|| {
                            Error::input(format!("undefined Verilog macro {name}"))
                        })?;
                        expand(&value, defines, include, result, depth + 1)?;
                    }
                    _ => {}
                }
                result.push(' ');
                continue;
            }
            _ => bytes
                .iter()
                .position(|c| matches!(c, b'/' | b'"' | b'\\' | b'`'))
                .filter(|n| *n > 0)
                .unwrap_or_else(|| {
                    if matches!(bytes[0], b'/') {
                        1
                    } else {
                        bytes.len()
                    }
                }),
        };
        let chunk = &input[..size];
        if enabled {
            result.push_str(chunk);
        } else {
            for c in chunk.chars().filter(|c| *c == '\n') {
                result.push(c);
            }
        }
        input = &input[size..];
    }
    if !branches.is_empty() {
        return Err(Error::input("unterminated Verilog conditional directive"));
    }
    Ok(())
}

fn line_end(text: &str) -> usize {
    text.find('\n').unwrap_or(text.len())
}

fn word(text: &str) -> (&str, &str) {
    text.split_at(
        text.bytes()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == b'_')
            .count(),
    )
}

fn string_end(text: &str) -> Result<usize> {
    let mut escaped = false;
    for (i, c) in text.bytes().enumerate().skip(1) {
        if !escaped && c == b'"' {
            return Ok(i + 1);
        }
        escaped = !escaped && c == b'\\';
    }
    Err(Error::input("unterminated string"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Identifier,
    Number,
    String,
    Symbol,
    Timescale,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Token<'a> {
    pub kind: Kind,
    pub text: &'a str,
    pub offset: usize,
}

pub(super) fn tokens(source: &str) -> Result<Vec<Token<'_>>> {
    let mut tokens = Vec::new();
    let mut offset = 0;
    while offset < source.len() {
        let tail = &source[offset..];
        let first = tail.as_bytes()[0];
        let (kind, size) = match first {
            b if b.is_ascii_whitespace() => {
                offset += tail.bytes().take_while(u8::is_ascii_whitespace).count();
                continue;
            }
            b'/' if tail.starts_with("//") => {
                offset += line_end(tail);
                continue;
            }
            b'/' if tail.starts_with("/*") => {
                offset += tail
                    .find("*/")
                    .filter(|end| *end >= 2)
                    .ok_or_else(|| Error::input("unclosed comment"))?
                    + 2;
                continue;
            }
            b'"' => (Kind::String, string_end(tail)?),
            b'\\' => (
                Kind::Identifier,
                tail.bytes()
                    .position(|c| c.is_ascii_whitespace())
                    .unwrap_or(tail.len()),
            ),
            b if b.is_ascii_alphabetic() || matches!(b, b'_' | b'$') => (
                Kind::Identifier,
                tail.bytes()
                    .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$'))
                    .count(),
            ),
            b if b.is_ascii_digit()
                || b == b'\''
                || (b == b'.' && tail.as_bytes().get(1).is_some_and(u8::is_ascii_digit)) =>
            {
                (Kind::Number, number_end(tail))
            }
            b'`' if tail.starts_with("`timescale") => (Kind::Timescale, line_end(tail)),
            b if b.is_ascii_punctuation() => {
                let operators = [
                    "===", "!==", "<<<", ">>>", "&&&", "==?", "!=?", "<=", ">=", "==", "!=", "&&",
                    "||", "<<", ">>", "~&", "~|", "~^", "^~", "=>", "*>", "+:", "-:", "++", "--",
                    "+=", "-=", "**", "(*", "*)",
                ];
                (
                    Kind::Symbol,
                    operators
                        .iter()
                        .find(|op| tail.starts_with(**op))
                        .map_or(1, |op| op.len()),
                )
            }
            _ => {
                return Err(Error::input(format!(
                    "unexpected Verilog byte at offset {offset}"
                )));
            }
        };
        tokens.push(Token {
            kind,
            text: &tail[..size],
            offset,
        });
        offset += size;
    }
    Ok(tokens)
}

fn number_end(tail: &str) -> usize {
    let mut size = tail
        .bytes()
        .take_while(|c| c.is_ascii_digit() || *c == b'_')
        .count();
    let bytes = tail.as_bytes();
    if bytes.get(size) == Some(&b'\'') {
        size += 1;
        if bytes.get(size).is_some_and(|c| matches!(c, b's' | b'S')) {
            size += 1;
        }
        if bytes
            .get(size)
            .is_some_and(|c| matches!(c, b'b' | b'B' | b'o' | b'O' | b'd' | b'D' | b'h' | b'H'))
        {
            size += 1;
            return size
                + tail[size..]
                    .bytes()
                    .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'?'))
                    .count();
        }
        return size
            + usize::from(
                bytes
                    .get(size)
                    .is_some_and(|c| matches!(c, b'0' | b'1' | b'x' | b'X' | b'z' | b'Z')),
            );
    }
    if bytes.get(size) == Some(&b'.') {
        size += 1;
        size += tail[size..]
            .bytes()
            .take_while(|c| c.is_ascii_digit() || *c == b'_')
            .count();
    }
    if bytes.get(size).is_some_and(|c| matches!(c, b'e' | b'E')) {
        let start = size;
        size += 1;
        if bytes.get(size).is_some_and(|c| matches!(c, b'+' | b'-')) {
            size += 1;
        }
        let count = tail[size..]
            .bytes()
            .take_while(|c| c.is_ascii_digit() || *c == b'_')
            .count();
        return if count == 0 { start } else { size + count };
    }
    size
}

pub(super) fn unquote(text: &str) -> String {
    let mut output = String::new();
    let mut chars = text[1..text.len() - 1].chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            output.push(c);
        } else if let Some(escaped) = chars.next() {
            output.push(match escaped {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                other => other,
            });
        }
    }
    output
}
