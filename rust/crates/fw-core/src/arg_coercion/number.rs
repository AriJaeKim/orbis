//! Exact string-to-number coercion that never silently loses integral precision.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT), `tools/arg_coercion.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use serde_json::{Number, Value};

/// Maximum exponent magnitude accepted during exact decimal integer parsing.
const MAX_EXACT_INT_EXP: u64 = 1_000;
/// Maximum decimal digits in `u64::MAX` (`18_446_744_073_709_551_615`).
const MAX_U64_DECIMAL_DIGITS: usize = 20;
/// Decimal digits an `f64` holds exactly; exponent literals with more are left as strings.
const F64_EXACT_DECIMAL_DIGITS: usize = 15;

/// What exact integer parsing learned about a literal.
enum Exact {
    /// An integer within `i64::MIN..=u64::MAX`.
    Value(Number),
    /// An integral literal outside that range.
    OutOfRange {
        has_exponent: bool,
        significant_digits: usize,
    },
    /// Not an integral literal this parser handles.
    Unrepresented,
}

pub(super) fn coerce_number(value: &str, integer_only: bool) -> Option<Value> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    match parse_exact_integer(trimmed) {
        Exact::Value(exact) => return Some(Value::Number(exact)),
        // A written-out integer (or one with more digits than `f64` keeps) would be
        // silently rounded; a short scientific literal such as "1e30" is fine.
        Exact::OutOfRange {
            has_exponent,
            significant_digits,
        } if !has_exponent || significant_digits > F64_EXACT_DECIMAL_DIGITS => return None,
        _ => {}
    }
    if integer_only {
        return None;
    }
    // Reject non-ASCII or Rust-only suffixes; only finite decimal/scientific literals qualify.
    if !is_valid_json_like_number_syntax(trimmed) {
        return None;
    }
    let parsed = trimmed.parse::<f64>().ok()?;
    if !parsed.is_finite() {
        return None;
    }
    // Prevent silent underflow of non-zero literals such as "1e-500" to 0.0.
    if parsed == 0.0 && has_nonzero_significand_digit(trimmed) {
        return None;
    }
    Number::from_f64(parsed).map(Value::Number)
}

fn is_valid_json_like_number_syntax(s: &str) -> bool {
    let rest = s.strip_prefix(['+', '-']).unwrap_or(s);
    if rest.is_empty() {
        return false;
    }
    let (sig, exp_opt) = match rest.find(['e', 'E']) {
        Some(idx) => (&rest[..idx], Some(&rest[idx + 1..])),
        None => (rest, None),
    };
    let (int_part, frac_part) = match sig.find('.') {
        Some(idx) => (&sig[..idx], Some(&sig[idx + 1..])),
        None => (sig, None),
    };
    if int_part.is_empty() && frac_part.is_none_or(str::is_empty) {
        return false;
    }
    if !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if let Some(frac) = frac_part
        && !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    if let Some(exp) = exp_opt {
        let exp_digits = exp.strip_prefix(['+', '-']).unwrap_or(exp);
        if exp_digits.is_empty() || !exp_digits.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    true
}

fn has_nonzero_significand_digit(s: &str) -> bool {
    let rest = s.strip_prefix(['+', '-']).unwrap_or(s);
    let sig = match rest.find(['e', 'E']) {
        Some(idx) => &rest[..idx],
        None => rest,
    };
    sig.bytes().any(|b| matches!(b, b'1'..=b'9'))
}

/// Parse an exact integer string (including exact forms like `"2.0"`, `"1e3"`, `"1.5e2"`,
/// and full-precision 64-bit IDs) into a JSON integer within `i64::MIN..=u64::MAX`.
/// Syntax errors, non-zero fractional parts and huge exponents are [`Exact::Unrepresented`].
fn parse_exact_integer(trimmed: &str) -> Exact {
    exact_integer_parts(trimmed).unwrap_or(Exact::Unrepresented)
}

fn exact_integer_parts(trimmed: &str) -> Option<Exact> {
    if !is_valid_json_like_number_syntax(trimmed) {
        return None;
    }
    let (negative, rest) = if let Some(r) = trimmed.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix('+') {
        (false, r)
    } else {
        (false, trimmed)
    };
    let (sig, exp_opt) = match rest.find(['e', 'E']) {
        Some(idx) => (&rest[..idx], Some(&rest[idx + 1..])),
        None => (rest, None),
    };
    let (int_part, frac_part) = match sig.find('.') {
        Some(idx) => (&sig[..idx], &sig[idx + 1..]),
        None => (sig, ""),
    };
    let exp: i64 = match exp_opt {
        None => 0,
        Some(e) => {
            let parsed = e.parse::<i64>().ok()?;
            if parsed.unsigned_abs() > MAX_EXACT_INT_EXP {
                return None;
            }
            parsed
        }
    };
    let frac_trimmed = frac_part.trim_end_matches('0');
    let mut digits = String::with_capacity(int_part.len() + frac_trimmed.len());
    digits.push_str(int_part);
    digits.push_str(frac_trimmed);
    let sig_digits = digits.trim_start_matches('0');
    if sig_digits.is_empty() {
        return Some(Exact::Value(Number::from(0i64)));
    }

    let frac_len = i64::try_from(frac_trimmed.len()).ok()?;
    let mut net_exp = exp.checked_sub(frac_len)?;
    let sig_no_trailing = sig_digits.trim_end_matches('0');
    let trailing_zeros = i64::try_from(sig_digits.len() - sig_no_trailing.len()).ok()?;
    net_exp = net_exp.checked_add(trailing_zeros)?;
    if net_exp < 0 {
        return None;
    }
    let overflow = Exact::OutOfRange {
        has_exponent: exp_opt.is_some(),
        significant_digits: sig_no_trailing.len(),
    };
    let total_digits = sig_no_trailing.len().checked_add(net_exp as usize)?;
    if total_digits > MAX_U64_DECIMAL_DIGITS {
        return Some(overflow);
    }

    let mut mag: u128 = 0;
    for b in sig_no_trailing.bytes() {
        mag = mag.checked_mul(10)?.checked_add(u128::from(b - b'0'))?;
    }
    for _ in 0..net_exp {
        mag = mag.checked_mul(10)?;
    }

    if negative {
        let min_abs = (i64::MAX as u128) + 1;
        if mag > min_abs {
            return Some(overflow);
        }
        let signed = if mag == min_abs {
            i64::MIN
        } else {
            -(mag as i64)
        };
        Some(Exact::Value(Number::from(signed)))
    } else if mag <= i64::MAX as u128 {
        Some(Exact::Value(Number::from(mag as i64)))
    } else if mag <= u64::MAX as u128 {
        Some(Exact::Value(Number::from(mag as u64)))
    } else {
        Some(overflow)
    }
}
