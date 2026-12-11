use curve25519_dalek::edwards::CompressedEdwardsY;
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::{Number, Value};
use std::fmt;

/// Release verification trust anchor shipped in every native build.
pub const EMBEDDED_UPDATE_KEY: &[u8] = include_bytes!("../../../assets/update_key.pub");

/// True when `bytes` encode a canonical, prime-order (torsion-free, not small-order) point.
pub(crate) fn prime_order(bytes: &[u8]) -> bool {
    let Ok(encoded) = <[u8; 32]>::try_from(bytes) else {
        return false;
    };
    let compressed = CompressedEdwardsY(encoded);
    compressed.decompress().is_some_and(|point| {
        point.compress() == compressed && !point.is_small_order() && point.is_torsion_free()
    })
}

/// Check both configured trust anchors before accepting a license verification key.
pub fn keys_are_separate(license_key: &[u8], updater_key: &[u8]) -> bool {
    license_key != updater_key && prime_order(license_key) && prime_order(updater_key)
}

pub fn verify_ed25519(public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    let (Ok(key), Ok(signature)) = (public_key.try_into(), Signature::from_slice(signature)) else {
        return false;
    };
    prime_order(public_key)
        && prime_order(signature.r_bytes())
        && VerifyingKey::from_bytes(key)
            .is_ok_and(|key| key.verify_strict(message, &signature).is_ok())
}

#[derive(Debug)]
pub enum SigningError {
    ObjectRequired,
    NonFinite,
}
impl fmt::Display for SigningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid signing document ({self:?})")
    }
}
impl std::error::Error for SigningError {}

// Use serde_json's shortest round-trip significand, then apply Python repr's
// fixed/scientific cutovers, signed two-digit exponent, and integral .0.
fn python_number(n: &Number) -> Result<String, SigningError> {
    let raw = n.as_str();
    if !raw.contains(['.', 'e', 'E']) {
        return Ok(if raw == "-0" { "0" } else { raw }.to_owned());
    }
    let f: f64 = raw.parse().map_err(|_| SigningError::NonFinite)?;
    if !f.is_finite() {
        return Err(SigningError::NonFinite);
    }
    if f == 0.0 {
        return Ok(if f.is_sign_negative() { "-0.0" } else { "0.0" }.into());
    }
    let sign = if f.is_sign_negative() { "-" } else { "" };
    let shortest = Number::from_f64(f.abs()).unwrap().to_string();
    let (mantissa, exponent) = shortest
        .split_once(['e', 'E'])
        .map_or((shortest.as_str(), 0), |(m, e)| {
            (m, e.parse::<i32>().unwrap())
        });
    let point = mantissa.find('.').unwrap_or(mantissa.len()) as i32;
    let digits = mantissa.replace('.', "");
    let first = digits.len() - digits.trim_start_matches('0').len();
    let e = exponent + point - first as i32 - 1;
    let digits = digits[first..].trim_end_matches('0');
    let mut result = sign.to_string();
    if !(-4..16).contains(&e) {
        result.push_str(&digits[..1]);
        if digits.len() > 1 {
            result.push('.');
            result.push_str(&digits[1..])
        }
        result.push_str(&format!("e{e:+03}"));
    } else if e < 0 {
        result.push_str("0.");
        result.push_str(&"0".repeat((-1 - e) as usize));
        result.push_str(digits);
    } else {
        let point = (e + 1) as usize;
        if digits.len() <= point {
            result.push_str(digits);
            result.push_str(&"0".repeat(point - digits.len()));
            result.push_str(".0")
        } else {
            result.push_str(&digits[..point]);
            result.push('.');
            result.push_str(&digits[point..])
        }
    }
    Ok(result)
}

/// Compact sorted UTF-8 JSON matching Python manifest_signing_bytes. Only the
/// top-level signature is excluded; nested signature fields are signed.
pub fn signing_bytes_v1(doc: &Value) -> Result<Vec<u8>, SigningError> {
    if !doc.is_object() {
        return Err(SigningError::ObjectRequired);
    }
    let mut out = String::new();
    write_value(doc, true, &mut out)?;
    Ok(out.into_bytes())
}
fn write_value(value: &Value, top: bool, out: &mut String) -> Result<(), SigningError> {
    match value {
        Value::Object(obj) => {
            out.push('{');
            let mut keys: Vec<_> = obj
                .keys()
                .filter(|k| !top || k.as_str() != "signature")
                .collect();
            keys.sort_unstable();
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',')
                }
                out.push_str(&serde_json::to_string(key).unwrap());
                out.push(':');
                write_value(&obj[key], false, out)?;
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',')
                }
                write_value(item, false, out)?;
            }
            out.push(']')
        }
        Value::Number(n) => out.push_str(&python_number(n)?),
        _ => out.push_str(&value.to_string()),
    }
    Ok(())
}
