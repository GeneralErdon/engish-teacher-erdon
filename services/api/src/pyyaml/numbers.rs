//! Python's `int(text, base)` and `float(text)` as `SafeConstructor` calls them, with Python's
//! messages, and integers of any size written as decimal digits.

use std::cmp::Ordering;
use std::fmt::Write as _;

use unicode_general_category::{GeneralCategory, get_general_category};
use vt_contracts::python::{points, string_repr};

/// Python's limit on decimal digits converted to or from an int.
const MAX_STR_DIGITS: usize = 4300;

const LIMB: u64 = 1_000_000_000;

/// An integer of any size: a sign and its magnitude in base 10⁹, least significant first.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Big {
    negative: bool,
    limbs: Vec<u32>,
}

impl Big {
    #[must_use]
    pub fn zero() -> Self {
        Self::default()
    }

    fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    fn trim(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
        if self.limbs.is_empty() {
            self.negative = false;
        }
    }

    /// The magnitude times `factor`, plus `add`.
    fn mul_add_small(&mut self, factor: u32, add: u32) {
        let mut carry = u64::from(add);
        for limb in &mut self.limbs {
            let value = u64::from(*limb) * u64::from(factor) + carry;
            *limb = u32::try_from(value % LIMB).unwrap_or(0);
            carry = value / LIMB;
        }
        while carry > 0 {
            self.limbs.push(u32::try_from(carry % LIMB).unwrap_or(0));
            carry /= LIMB;
        }
        self.trim();
    }

    /// `self * factor` (`factor` small).
    #[must_use]
    pub fn times(&self, factor: u32) -> Self {
        let mut product = self.clone();
        product.mul_add_small(factor, 0);
        product
    }

    #[must_use]
    pub fn negated(&self) -> Self {
        let mut negated = self.clone();
        negated.negative = !negated.negative;
        negated.trim();
        negated
    }

    fn compare_magnitude(&self, other: &Self) -> Ordering {
        self.limbs.len().cmp(&other.limbs.len()).then_with(|| {
            for (left, right) in self.limbs.iter().rev().zip(other.limbs.iter().rev()) {
                match left.cmp(right) {
                    Ordering::Equal => {}
                    unequal => return unequal,
                }
            }
            Ordering::Equal
        })
    }

    fn add_magnitudes(left: &[u32], right: &[u32]) -> Vec<u32> {
        let mut sum = Vec::with_capacity(left.len().max(right.len()) + 1);
        let mut carry = 0_u64;
        for index in 0..left.len().max(right.len()) {
            let value = u64::from(left.get(index).copied().unwrap_or(0))
                + u64::from(right.get(index).copied().unwrap_or(0))
                + carry;
            sum.push(u32::try_from(value % LIMB).unwrap_or(0));
            carry = value / LIMB;
        }
        if carry > 0 {
            sum.push(u32::try_from(carry).unwrap_or(0));
        }
        sum
    }

    /// `larger - smaller`, magnitudes only.
    fn subtract_magnitudes(larger: &[u32], smaller: &[u32]) -> Vec<u32> {
        let mut difference = Vec::with_capacity(larger.len());
        let mut borrow = 0_i64;
        for (index, &limb) in larger.iter().enumerate() {
            let mut value =
                i64::from(limb) - i64::from(smaller.get(index).copied().unwrap_or(0)) - borrow;
            borrow = 0;
            if value < 0 {
                value += i64::try_from(LIMB).unwrap_or(0);
                borrow = 1;
            }
            difference.push(u32::try_from(value).unwrap_or(0));
        }
        difference
    }

    #[must_use]
    pub fn plus(&self, other: &Self) -> Self {
        let mut sum = if self.negative == other.negative {
            Self {
                negative: self.negative,
                limbs: Self::add_magnitudes(&self.limbs, &other.limbs),
            }
        } else if self.compare_magnitude(other) == Ordering::Less {
            Self {
                negative: other.negative,
                limbs: Self::subtract_magnitudes(&other.limbs, &self.limbs),
            }
        } else {
            Self {
                negative: self.negative,
                limbs: Self::subtract_magnitudes(&self.limbs, &other.limbs),
            }
        };
        sum.trim();
        sum
    }

    /// Decimal digits, `-` for a negative number.
    #[must_use]
    pub fn digits(&self) -> String {
        if self.is_zero() {
            return "0".to_owned();
        }
        let mut text = String::new();
        if self.negative {
            text.push('-');
        }
        let mut limbs = self.limbs.iter().rev();
        if let Some(first) = limbs.next() {
            text.push_str(&first.to_string());
        }
        for limb in limbs {
            let _ = write!(text, "{limb:09}");
        }
        text
    }
}

/// Python's `int(text, base)`, for the bases `SafeConstructor` uses (2, 8, 10, 16).
///
/// # Errors
/// Python's `ValueError` text ("invalid literal for `int()` with base 16: ''"), or the 4300-digit
/// limit's.
pub fn py_int(text: &str, base: u32) -> Result<Big, String> {
    // CPython formats the literal with `%.200R`: its repr, cut after 200 characters.
    let invalid = || {
        let repr: String = string_repr(&points(text)).chars().take(200).collect();
        format!("invalid literal for int() with base {base}: {repr}")
    };
    let ascii = ascii_digits(text);
    let stripped = c_strip(&ascii);
    let (negative, unsigned) = match stripped.as_bytes().first() {
        Some(b'-') => (true, &stripped[1..]),
        Some(b'+') => (false, &stripped[1..]),
        _ => (false, stripped),
    };
    let prefixes: &[&str] = match base {
        16 => &["0x", "0X"],
        8 => &["0o", "0O"],
        2 => &["0b", "0B"],
        _ => &[],
    };
    let digits = prefixes
        .iter()
        .find_map(|prefix| unsigned.strip_prefix(prefix))
        .unwrap_or(unsigned);
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(base)) {
        return Err(invalid());
    }
    if base == 10 && digits.len() > MAX_STR_DIGITS {
        return Err(format!(
            "Exceeds the limit ({MAX_STR_DIGITS} digits) for integer string conversion: value has \
             {} digits; use sys.set_int_max_str_digits() to increase the limit",
            digits.len()
        ));
    }
    let mut number = Big::zero();
    for digit in digits.chars().filter_map(|c| c.to_digit(base)) {
        number.mul_add_small(base, digit);
    }
    number.negative = negative;
    number.trim();
    Ok(number)
}

/// Python's `float(text)`.
///
/// # Errors
/// "could not convert string to float: 'x'".
pub fn py_float(text: &str) -> Result<f64, String> {
    let ascii = ascii_digits(text);
    let stripped = c_strip(&ascii);
    // Rust reads what Python reads, for ASCII: signs, `inf`, `infinity`, `nan` in any case,
    // `.5`, `5.`, exponents.
    let valid = !stripped.is_empty()
        && stripped
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'));
    match stripped.parse::<f64>() {
        Ok(float) if valid => Ok(float),
        _ => Err(format!(
            "could not convert string to float: {}",
            string_repr(&points(text))
        )),
    }
}

/// CPython's `_PyUnicode_TransformDecimalAndSpaceToASCII`, which `int()` and `float()` read
/// through: a white space past ASCII becomes a space, a decimal digit of any script its ASCII
/// digit, and any other character past ASCII `?`, which no number holds.
pub(crate) fn ascii_digits(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii() {
                c
            } else if c.is_whitespace() {
                ' '
            } else {
                decimal(c).map_or('?', |digit| char::from(b'0' + digit))
            }
        })
        .collect()
}

/// `unicodedata.decimal`: the value of a decimal digit (category Nd) of any script. Unicode
/// assigns them in runs of ten, from zero up, so a digit's value is its place in its run.
fn decimal(c: char) -> Option<u8> {
    let is_decimal = |c: char| get_general_category(c) == GeneralCategory::DecimalNumber;
    if !is_decimal(c) {
        return None;
    }
    let mut zero = u32::from(c);
    while let Some(before) = zero.checked_sub(1).and_then(char::from_u32) {
        if !is_decimal(before) {
            break;
        }
        zero -= 1;
    }
    u8::try_from((u32::from(c) - zero) % 10).ok()
}

/// The ASCII white space C's `isspace` knows, which `int()` and `float()` strip: not `\x1c` to
/// `\x1f`, which `str.strip()` also strips.
pub(crate) fn c_strip(text: &str) -> &str {
    text.trim_matches([' ', '\t', '\n', '\u{b}', '\u{c}', '\r'])
}
