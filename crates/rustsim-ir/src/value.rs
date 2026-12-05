use crate::{Error, Result};
use std::cmp::Ordering;

pub const MAX_BITS: usize = 1_048_576;
const WORD_BITS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bit {
    Zero,
    One,
    X,
    Z,
}

impl Bit {
    pub fn digit(self) -> char {
        match self {
            Self::Zero => '0',
            Self::One => '1',
            Self::X => 'x',
            Self::Z => 'z',
        }
    }

    pub fn parse(byte: u8) -> Option<Self> {
        match byte.to_ascii_lowercase() {
            b'0' => Some(Self::Zero),
            b'1' => Some(Self::One),
            b'x' => Some(Self::X),
            b'z' | b'?' => Some(Self::Z),
            _ => None,
        }
    }

    pub fn known(self) -> bool {
        matches!(self, Self::Zero | Self::One)
    }

    pub fn resolve(self, other: Self) -> Self {
        match (self, other) {
            (Self::Z, b) | (b, Self::Z) => b,
            (a, b) if a == b => a,
            _ => Self::X,
        }
    }
}

impl From<bool> for Bit {
    fn from(value: bool) -> Self {
        if value { Self::One } else { Self::Zero }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Rails {
    val: u64,
    unk: u64,
}

impl Rails {
    fn fill(bit: Bit) -> Self {
        Self {
            val: if matches!(bit, Bit::One | Bit::Z) {
                u64::MAX
            } else {
                0
            },
            unk: if bit.known() { 0 } else { u64::MAX },
        }
    }

    fn bit(self, shift: usize) -> Bit {
        match ((self.val >> shift) & 1, (self.unk >> shift) & 1) {
            (0, 0) => Bit::Zero,
            (1, 0) => Bit::One,
            (0, _) => Bit::X,
            _ => Bit::Z,
        }
    }

    fn known_one(self) -> u64 {
        self.val & !self.unk
    }

    fn known_zero(self) -> u64 {
        !(self.val | self.unk)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Storage {
    Inline(Rails),
    Wide(Box<[Rails]>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Value {
    rails: Storage,
    width: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unary {
    Plus,
    Neg,
    Not,
    LogicalNot,
    And,
    Nand,
    Or,
    Nor,
    Xor,
    Xnor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Binary {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Shl,
    Shr,
    Ashr,
    And,
    Or,
    Xor,
    Xnor,
    LogicalAnd,
    LogicalOr,
    Eq,
    Ne,
    CaseEq,
    CaseNe,
    Lt,
    Le,
    Gt,
    Ge,
}

fn mask(bits: usize) -> u64 {
    u64::MAX >> (WORD_BITS - bits.min(WORD_BITS))
}

impl Value {
    pub fn width(&self) -> usize {
        self.width
    }

    pub fn fill(width: usize, bit: Bit) -> Self {
        let width = width.clamp(1, MAX_BITS);
        let word = Rails::fill(bit);
        let rails = if width <= WORD_BITS {
            Storage::Inline(word)
        } else {
            Storage::Wide(vec![word; width.div_ceil(WORD_BITS)].into_boxed_slice())
        };
        let mut value = Self { rails, width };
        value.trim();
        value
    }

    pub fn scalar(bit: Bit) -> Self {
        Self::fill(1, bit)
    }

    pub fn from_u64(width: usize, number: u64) -> Self {
        let mut result = Self::fill(width, Bit::Zero);
        result.words_mut()[0].val = number & mask(result.width);
        result
    }

    fn words(&self) -> &[Rails] {
        match &self.rails {
            Storage::Inline(word) => std::slice::from_ref(word),
            Storage::Wide(words) => words,
        }
    }

    fn words_mut(&mut self) -> &mut [Rails] {
        match &mut self.rails {
            Storage::Inline(word) => std::slice::from_mut(word),
            Storage::Wide(words) => words,
        }
    }

    fn trim(&mut self) {
        let index = (self.width - 1) / WORD_BITS;
        let active = mask((self.width - 1) % WORD_BITS + 1);
        let word = &mut self.words_mut()[index];
        word.val &= active;
        word.unk &= active;
    }

    pub fn bit(&self, index: usize) -> Bit {
        if index >= self.width {
            return Bit::X;
        }
        self.words()[index / WORD_BITS].bit(index % WORD_BITS)
    }

    pub fn set_bit(&mut self, index: usize, bit: Bit) {
        if index >= self.width {
            return;
        }
        let lane = 1 << (index % WORD_BITS);
        let word = &mut self.words_mut()[index / WORD_BITS];
        let set = Rails::fill(bit);
        word.val = (word.val & !lane) | (set.val & lane);
        word.unk = (word.unk & !lane) | (set.unk & lane);
    }

    pub fn slice(&self, offset: usize, width: usize) -> Self {
        if width == self.width && offset == 0 {
            return self.clone();
        }
        if width == 1 {
            return Self::scalar(self.bit(offset));
        }
        let mut result = Self::fill(width, Bit::X);
        if offset
            .checked_add(width)
            .is_some_and(|end| end <= self.width)
            && self.width <= WORD_BITS
        {
            let from = self.words()[0];
            result.words_mut()[0] = Rails {
                val: from.val >> offset,
                unk: from.unk >> offset,
            };
            result.trim();
        } else {
            for i in 0..result.width {
                result.set_bit(i, self.bit(offset.saturating_add(i)));
            }
        }
        result
    }

    pub fn resize(&self, width: usize, signed: bool) -> Self {
        if width == self.width {
            return self.clone();
        }
        let pad = if signed {
            self.bit(self.width - 1)
        } else {
            Bit::Zero
        };
        let mut result = Self::fill(width, pad);
        let overlap = result.width.min(self.width);
        let full = overlap / WORD_BITS;
        result.words_mut()[..full].copy_from_slice(&self.words()[..full]);
        if overlap % WORD_BITS != 0 {
            let active = mask(overlap % WORD_BITS);
            let from = self.words()[full];
            let to = &mut result.words_mut()[full];
            to.val = (to.val & !active) | (from.val & active);
            to.unk = (to.unk & !active) | (from.unk & active);
        }
        result
    }

    pub fn write_slice(&mut self, offset: usize, other: &Self) {
        if offset == 0 && self.width == other.width {
            self.clone_from(other);
        } else {
            for index in 0..other.width.min(self.width.saturating_sub(offset)) {
                self.set_bit(offset + index, other.bit(index));
            }
        }
    }

    pub fn known(&self) -> bool {
        self.words().iter().all(|word| word.unk == 0)
    }

    pub fn to_u64(&self) -> Option<u64> {
        (self.known() && self.words()[1..].iter().all(|word| word.val == 0))
            .then(|| self.words()[0].val)
    }

    pub fn to_i64(&self, signed: bool) -> Option<i64> {
        if self.width <= WORD_BITS && signed {
            let shift = WORD_BITS - self.width;
            return Some(((self.to_u64()? << shift) as i64) >> shift);
        }
        i64::try_from(self.to_u64()?).ok()
    }

    pub fn truth(&self) -> Bit {
        if self.words().iter().any(|word| word.known_one() != 0) {
            Bit::One
        } else if self.known() {
            Bit::Zero
        } else {
            Bit::X
        }
    }

    pub fn resolve(&mut self, other: &Self) {
        for (lhs, rhs) in self.words_mut().iter_mut().zip(other.words()) {
            let lhs_z = lhs.val & lhs.unk;
            let rhs_z = rhs.val & rhs.unk;
            let one = (lhs.known_one() & (rhs.known_one() | rhs_z)) | (rhs.known_one() & lhs_z);
            let zero = (lhs.known_zero() & (rhs.known_zero() | rhs_z)) | (rhs.known_zero() & lhs_z);
            *lhs = Rails {
                val: one | (lhs_z & rhs_z),
                unk: !(one | zero),
            };
        }
        self.trim();
    }

    pub fn mux(test: &Self, mut yes: Self, mut no: Self) -> Self {
        if yes.width != no.width {
            let width = yes.width.max(no.width);
            yes = yes.resize(width, false);
            no = no.resize(width, false);
        }
        match test.truth() {
            Bit::One => yes,
            Bit::Zero => no,
            _ => {
                let mut merged = yes;
                for (a, b) in merged.words_mut().iter_mut().zip(no.words()) {
                    let same = !((a.val ^ b.val) | (a.unk ^ b.unk));
                    a.val &= same;
                    a.unk |= !same;
                }
                merged.trim();
                merged
            }
        }
    }

    pub fn unary(mut self, op: Unary) -> Self {
        match op {
            Unary::Plus => self,
            Unary::Neg => Self::fill(self.width, Bit::Zero).binary(Binary::Sub, self, false),
            Unary::Not => {
                for word in self.words_mut() {
                    word.val = word.known_zero();
                }
                self.trim();
                self
            }
            Unary::LogicalNot => Self::scalar(invert(self.truth())),
            Unary::And | Unary::Nand => {
                let has_zero = self
                    .words()
                    .iter()
                    .enumerate()
                    .any(|(i, word)| word.known_zero() & mask(self.width - i * WORD_BITS) != 0);
                let bit = if has_zero {
                    Bit::Zero
                } else if self.known() {
                    Bit::One
                } else {
                    Bit::X
                };
                Self::scalar(if op == Unary::Nand { invert(bit) } else { bit })
            }
            Unary::Or | Unary::Nor => {
                let bit = self.truth();
                Self::scalar(if op == Unary::Nor { invert(bit) } else { bit })
            }
            Unary::Xor | Unary::Xnor => {
                if !self.known() {
                    return Self::scalar(Bit::X);
                }
                let parity = self
                    .words()
                    .iter()
                    .fold(0, |p, word| p ^ word.val)
                    .count_ones()
                    % 2
                    != 0;
                Self::scalar(Bit::from(parity ^ (op == Unary::Xnor)))
            }
        }
    }

    /// Evaluate at the widest operand's width unless the caller has already
    /// applied a larger expression context. Shift counts are self-determined.
    pub fn binary(mut self, op: Binary, mut rhs: Self, signed: bool) -> Self {
        if self.width != rhs.width
            && !matches!(
                op,
                Binary::Shl | Binary::Shr | Binary::Ashr | Binary::LogicalAnd | Binary::LogicalOr
            )
        {
            let size = self.width.max(rhs.width);
            self = self.resize(size, signed);
            rhs = rhs.resize(size, signed);
        }
        match op {
            Binary::CaseEq => return Self::scalar(Bit::from(self == rhs)),
            Binary::CaseNe => return Self::scalar(Bit::from(self != rhs)),
            Binary::Eq | Binary::Ne => {
                let differs = self
                    .words()
                    .iter()
                    .zip(rhs.words())
                    .any(|(a, b)| (a.val ^ b.val) & !(a.unk | b.unk) != 0);
                let bit = if differs {
                    Bit::Zero
                } else if self.known() && rhs.known() {
                    Bit::One
                } else {
                    Bit::X
                };
                return Self::scalar(if op == Binary::Ne { invert(bit) } else { bit });
            }
            Binary::LogicalAnd | Binary::LogicalOr => {
                let (a, b) = (self.truth(), rhs.truth());
                let (dominant, other) = if op == Binary::LogicalAnd {
                    (Bit::Zero, Bit::One)
                } else {
                    (Bit::One, Bit::Zero)
                };
                return Self::scalar(if a == dominant || b == dominant {
                    dominant
                } else if a == other && b == other {
                    other
                } else {
                    Bit::X
                });
            }
            Binary::And | Binary::Or | Binary::Xor | Binary::Xnor => {
                for (a, b) in self.words_mut().iter_mut().zip(rhs.words()) {
                    let (val, unk) = match op {
                        Binary::And => {
                            let one = a.known_one() & b.known_one();
                            (one, !(one | a.known_zero() | b.known_zero()))
                        }
                        Binary::Or => {
                            let one = a.known_one() | b.known_one();
                            (one, !(one | (a.known_zero() & b.known_zero())))
                        }
                        _ => {
                            let unk = a.unk | b.unk;
                            let val = a.val ^ b.val ^ if op == Binary::Xnor { u64::MAX } else { 0 };
                            (val & !unk, unk)
                        }
                    };
                    *a = Rails { val, unk };
                }
                self.trim();
                return self;
            }
            Binary::Shl | Binary::Shr | Binary::Ashr => return self.shift(op, &rhs, signed),
            _ => {}
        }
        if !self.known() || !rhs.known() {
            let result_width = if matches!(op, Binary::Lt | Binary::Le | Binary::Gt | Binary::Ge) {
                1
            } else {
                self.width
            };
            return Self::fill(result_width, Bit::X);
        }
        match op {
            Binary::Lt | Binary::Le | Binary::Gt | Binary::Ge => {
                let ord = self.compare(&rhs, signed);
                let result = match op {
                    Binary::Lt => ord.is_lt(),
                    Binary::Le => ord.is_le(),
                    Binary::Gt => ord.is_gt(),
                    _ => ord.is_ge(),
                };
                Self::scalar(Bit::from(result))
            }
            Binary::Add | Binary::Sub => {
                let mut carry = op == Binary::Sub;
                for (a, b) in self.words_mut().iter_mut().zip(rhs.words()) {
                    let right = if op == Binary::Sub { !b.val } else { b.val };
                    let (sum, first) = a.val.overflowing_add(right);
                    let (sum, second) = sum.overflowing_add(u64::from(carry));
                    carry = first || second;
                    a.val = sum;
                }
                self.trim();
                self
            }
            Binary::Mul => self.multiply(&rhs),
            Binary::Div | Binary::Mod => self.divide(&rhs, signed, op == Binary::Mod),
            _ => self,
        }
    }

    fn compare(&self, rhs: &Self, signed: bool) -> Ordering {
        if signed {
            let signs = rhs
                .bit(rhs.width - 1)
                .digit()
                .cmp(&self.bit(self.width - 1).digit());
            if !signs.is_eq() {
                return signs;
            }
        }
        self.words()
            .iter()
            .rev()
            .map(|word| word.val)
            .cmp(rhs.words().iter().rev().map(|word| word.val))
    }

    fn shift(&self, op: Binary, rhs: &Self, signed: bool) -> Self {
        if !rhs.known() {
            return Self::fill(self.width, Bit::X);
        }
        let count = rhs
            .to_u64()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(self.width)
            .min(self.width);
        let pad = if op == Binary::Ashr && signed {
            self.bit(self.width - 1)
        } else {
            Bit::Zero
        };
        if count == 0 {
            return self.clone();
        }
        let mut result = Self::fill(self.width, pad);
        if self.width <= WORD_BITS && count < self.width {
            let from = self.words()[0];
            let to = &mut result.words_mut()[0];
            if op == Binary::Shl {
                *to = Rails {
                    val: from.val << count,
                    unk: from.unk << count,
                };
            } else {
                let retained = mask(self.width - count);
                to.val = (to.val & !retained) | (from.val >> count);
                to.unk = (to.unk & !retained) | (from.unk >> count);
            }
            result.trim();
        } else if op == Binary::Shl {
            for i in count..self.width {
                result.set_bit(i, self.bit(i - count));
            }
        } else {
            for i in 0..self.width - count {
                result.set_bit(i, self.bit(i + count));
            }
        }
        result
    }

    fn multiply(&self, rhs: &Self) -> Self {
        if self.width <= WORD_BITS {
            return Self::from_u64(
                self.width,
                self.words()[0].val.wrapping_mul(rhs.words()[0].val),
            );
        }
        let mut result = Self::fill(self.width, Bit::Zero);
        let words = result.words_mut();
        for (i, a) in self
            .words()
            .iter()
            .enumerate()
            .filter(|(_, word)| word.val != 0)
        {
            let mut carry = 0u128;
            for (to, b) in words[i..].iter_mut().zip(rhs.words()) {
                let product = u128::from(a.val) * u128::from(b.val) + u128::from(to.val) + carry;
                to.val = product as u64;
                carry = product >> WORD_BITS;
            }
        }
        result.trim();
        result
    }

    fn divide(self, rhs: &Self, signed: bool, modulus: bool) -> Self {
        if rhs.truth() == Bit::Zero {
            return Self::fill(self.width, Bit::X);
        }
        let width = self.width;
        if width <= WORD_BITS {
            let result = if signed {
                let lhs = self.to_i64(true).unwrap_or_default();
                let rhs = rhs.to_i64(true).unwrap_or_default();
                if modulus {
                    lhs.wrapping_rem(rhs) as u64
                } else {
                    lhs.wrapping_div(rhs) as u64
                }
            } else if modulus {
                self.words()[0].val % rhs.words()[0].val
            } else {
                self.words()[0].val / rhs.words()[0].val
            };
            return Self::from_u64(width, result);
        }
        let lhs_negative = signed && self.bit(width - 1) == Bit::One;
        let rhs_negative = signed && rhs.bit(width - 1) == Bit::One;
        let lhs = if lhs_negative {
            self.unary(Unary::Neg)
        } else {
            self
        };
        let rhs = if rhs_negative {
            rhs.clone().unary(Unary::Neg)
        } else {
            rhs.clone()
        };
        let mut quotient = Self::fill(width, Bit::Zero);
        let mut remainder = Self::fill(width, Bit::Zero);
        for i in (0..width).rev() {
            let high = remainder.bit(width - 1) == Bit::One;
            let mut carry = u64::from(lhs.bit(i) == Bit::One);
            for word in remainder.words_mut() {
                let next = word.val >> (WORD_BITS - 1);
                word.val = (word.val << 1) | carry;
                carry = next;
            }
            remainder.trim();
            if high || remainder.compare(&rhs, false).is_ge() {
                remainder = remainder.binary(Binary::Sub, rhs.clone(), false);
                quotient.set_bit(i, Bit::One);
            }
        }
        if modulus {
            if lhs_negative {
                remainder.unary(Unary::Neg)
            } else {
                remainder
            }
        } else if lhs_negative != rhs_negative {
            quotient.unary(Unary::Neg)
        } else {
            quotient
        }
    }

    pub fn binary_digits(&self) -> String {
        (0..self.width).rev().map(|i| self.bit(i).digit()).collect()
    }

    pub fn radix_digits(&self, bits: usize, upper: bool) -> String {
        let bits = bits.clamp(1, 4);
        if bits == 1 {
            return self.binary_digits();
        }
        let mut out = String::with_capacity(self.width.div_ceil(bits));
        if let Some(value) = self.to_u64()
            && self.width <= WORD_BITS
        {
            let digits = if upper {
                b"0123456789ABCDEF"
            } else {
                b"0123456789abcdef"
            };
            for i in (0..self.width.div_ceil(bits)).rev() {
                out.push(char::from(
                    digits[((value >> (i * bits)) & mask(bits)) as usize],
                ));
            }
            return out;
        }
        for start in (0..self.width.div_ceil(bits)).rev() {
            let mut value = 0u32;
            let mut unknown = 0;
            let mut floating = 0;
            let count = bits.min(self.width - start * bits);
            for i in 0..count {
                match self.bit(start * bits + i) {
                    Bit::One => value |= 1 << i,
                    Bit::X => unknown += 1,
                    Bit::Z => floating += 1,
                    Bit::Zero => {}
                }
            }
            let digit = if unknown > 0 {
                if unknown == count { 'x' } else { 'X' }
            } else if floating > 0 {
                if floating == count { 'z' } else { 'Z' }
            } else {
                char::from_digit(value, 16).unwrap_or('?')
            };
            out.push(if upper {
                digit.to_ascii_uppercase()
            } else {
                digit
            });
        }
        out
    }

    pub fn parse(text: &str) -> Result<(Self, bool)> {
        let text = text.replace('_', "");
        let Some((size, suffix)) = text.split_once('\'') else {
            let width = decimal_width(&text)?.max(32);
            return Ok((decimal(&text, width)?, true));
        };
        let signed = suffix.starts_with(['s', 'S']);
        let suffix = if signed { &suffix[1..] } else { suffix };
        let (base, digits) = suffix
            .as_bytes()
            .split_first()
            .ok_or_else(|| Error::input("literal has no base"))?;
        let base = base.to_ascii_lowercase();
        let width = if size.is_empty() {
            match base {
                b'd' if digits.iter().all(u8::is_ascii_digit) => {
                    decimal_width(&suffix[1..])?.max(32)
                }
                b'b' => digits.len().max(32),
                b'o' => digits.len().saturating_mul(3).max(32),
                b'h' => digits.len().saturating_mul(4).max(32),
                _ => 32,
            }
        } else {
            size.parse::<usize>()
                .map_err(|_| Error::input(format!("invalid literal width {size}")))?
        };
        if !(1..=MAX_BITS).contains(&width) || digits.is_empty() {
            return Err(Error::input(format!("invalid literal {text}")));
        }
        let pad = match digits[0].to_ascii_lowercase() {
            b'x' => Bit::X,
            b'z' | b'?' => Bit::Z,
            _ => Bit::Zero,
        };
        let bits = match base {
            b'b' => 1,
            b'o' => 3,
            b'h' => 4,
            b'd' if digits.len() == 1 && !pad.known() => {
                return Ok((Self::fill(width, pad), signed));
            }
            b'd' => return Ok((decimal(&suffix[1..], width)?, signed)),
            _ => return Err(Error::input(format!("invalid base in {text}"))),
        };
        let mut value = Self::fill(width, pad);
        for (i, byte) in digits.iter().copied().rev().enumerate() {
            if let Some(number) = char::from(byte).to_digit(1 << bits) {
                for j in 0..bits {
                    value.set_bit(i * bits + j, Bit::from(number & (1 << j) != 0));
                }
            } else if let Some(bit @ (Bit::X | Bit::Z)) = Bit::parse(byte) {
                for j in 0..bits {
                    value.set_bit(i * bits + j, bit);
                }
            } else {
                return Err(Error::input(format!("invalid digit in {text}")));
            }
        }
        Ok((value, signed))
    }
}

fn invert(bit: Bit) -> Bit {
    match bit {
        Bit::One => Bit::Zero,
        Bit::Zero => Bit::One,
        _ => Bit::X,
    }
}

fn decimal_width(text: &str) -> Result<usize> {
    if let Ok(number) = text.parse::<u128>() {
        return Ok((u128::BITS - number.leading_zeros()) as usize + 1);
    }
    let estimate = text.len().saturating_mul(4).saturating_add(1);
    if estimate > MAX_BITS {
        return Err(Error::input("decimal literal exceeds maximum width"));
    }
    let value = decimal(text, estimate)?;
    Ok(value
        .words()
        .iter()
        .rposition(|word| word.val != 0)
        .map_or(1, |index| {
            index * WORD_BITS + (u64::BITS - value.words()[index].val.leading_zeros()) as usize + 1
        }))
}

fn decimal(digits: &str, width: usize) -> Result<Value> {
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return Err(Error::input(format!("invalid integer literal {digits:?}")));
    }
    let mut result = Value::fill(width, Bit::Zero);
    for digit in digits.bytes() {
        let mut carry = u128::from(digit - b'0');
        for word in result.words_mut() {
            let value = u128::from(word.val) * 10 + carry;
            word.val = value as u64;
            carry = value >> WORD_BITS;
        }
    }
    result.trim();
    Ok(result)
}
