#![deny(unsafe_code)]

mod liberty;
pub mod time;
mod value;
pub mod verilog;

pub use liberty::{Cell, Library, Pin, Sequential, parse_function, parse_liberty};
pub use value::{Binary, Bit, MAX_BITS, Unary, Value};

use std::fmt;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
}

impl Error {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn input(message: impl Into<String>) -> Self {
        Self::new("INVALID_INPUT", message)
    }

    pub fn at(self, location: impl fmt::Display) -> Self {
        Self::new(self.code, format!("{location}: {}", self.message))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::new("IO_ERROR", error.to_string())
    }
}
