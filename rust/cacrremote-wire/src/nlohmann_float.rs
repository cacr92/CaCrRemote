//! nlohmann 3.11.3 number and string rendering, reproduced exactly.
//!
//! The wire format is produced by `nlohmann::json::dump()`. Its float output
//! (Grisu2, Loitsch) differs from Rust's shortest round-trip formatting for
//! some values, so `to_chars` below is a line-by-line port of
//! `detail::dtoa_impl`; `write_value` mirrors `serializer::dump_escaped` with
//! the default `ensure_ascii = false`. The differential harness under
//! `rust/difftest` holds both to the C++ output.

use std::io;

use serde::Serialize;
use serde_json::Value;

const ALPHA: i32 = -60;

#[derive(Clone, Copy, Debug)]
struct DiyFp {
    f: u64,
    e: i32,
}

impl DiyFp {
    fn sub(x: DiyFp, y: DiyFp) -> DiyFp {
        DiyFp {
            f: x.f.wrapping_sub(y.f),
            e: x.e,
        }
    }

    fn mul(x: DiyFp, y: DiyFp) -> DiyFp {
        let u_lo = x.f & 0xFFFF_FFFF;
        let u_hi = x.f >> 32;
        let v_lo = y.f & 0xFFFF_FFFF;
        let v_hi = y.f >> 32;

        let p0 = u_lo.wrapping_mul(v_lo);
        let p1 = u_lo.wrapping_mul(v_hi);
        let p2 = u_hi.wrapping_mul(v_lo);
        let p3 = u_hi.wrapping_mul(v_hi);

        let p0_hi = p0 >> 32;
        let p1_lo = p1 & 0xFFFF_FFFF;
        let p1_hi = p1 >> 32;
        let p2_lo = p2 & 0xFFFF_FFFF;
        let p2_hi = p2 >> 32;

        let mut q = p0_hi.wrapping_add(p1_lo).wrapping_add(p2_lo);
        q = q.wrapping_add(1u64 << 31);

        DiyFp {
            f: p3
                .wrapping_add(p2_hi)
                .wrapping_add(p1_hi)
                .wrapping_add(q >> 32),
            e: x.e + y.e + 64,
        }
    }

    fn normalize(mut x: DiyFp) -> DiyFp {
        while (x.f >> 63) == 0 {
            x.f <<= 1;
            x.e -= 1;
        }
        x
    }

    fn normalize_to(x: DiyFp, target_exponent: i32) -> DiyFp {
        let delta = x.e - target_exponent;
        DiyFp {
            f: x.f << delta,
            e: target_exponent,
        }
    }
}

struct Boundaries {
    w: DiyFp,
    minus: DiyFp,
    plus: DiyFp,
}

fn compute_boundaries(value: f64) -> Boundaries {
    let bits = value.to_bits();
    let e = bits >> 52;
    let f = bits & ((1u64 << 52) - 1);
    let hidden = 1u64 << 52;
    let k_bias = 1075; // max_exponent - 1 + (p - 1) for f64
    let k_min_exp = 1 - k_bias;

    let v = if e == 0 {
        DiyFp { f, e: k_min_exp }
    } else {
        DiyFp {
            f: f + hidden,
            e: e as i32 - k_bias,
        }
    };

    let lower_boundary_is_closer = f == 0 && e > 1;
    let m_plus = DiyFp {
        f: 2 * v.f + 1,
        e: v.e - 1,
    };
    let m_minus = if lower_boundary_is_closer {
        DiyFp {
            f: 4 * v.f - 1,
            e: v.e - 2,
        }
    } else {
        DiyFp {
            f: 2 * v.f - 1,
            e: v.e - 1,
        }
    };

    let w_plus = DiyFp::normalize(m_plus);
    let w_minus = DiyFp::normalize_to(m_minus, w_plus.e);

    Boundaries {
        w: DiyFp::normalize(v),
        minus: w_minus,
        plus: w_plus,
    }
}

const CACHED_POWERS: [(u64, i32, i32); 79] = [
    (0xAB70FE17C79AC6CA, -1060, -300),
    (0xFF77B1FCBEBCDC4F, -1034, -292),
    (0xBE5691EF416BD60C, -1007, -284),
    (0x8DD01FAD907FFC3C, -980, -276),
    (0xD3515C2831559A83, -954, -268),
    (0x9D71AC8FADA6C9B5, -927, -260),
    (0xEA9C227723EE8BCB, -901, -252),
    (0xAECC49914078536D, -874, -244),
    (0x823C12795DB6CE57, -847, -236),
    (0xC21094364DFB5637, -821, -228),
    (0x9096EA6F3848984F, -794, -220),
    (0xD77485CB25823AC7, -768, -212),
    (0xA086CFCD97BF97F4, -741, -204),
    (0xEF340A98172AACE5, -715, -196),
    (0xB23867FB2A35B28E, -688, -188),
    (0x84C8D4DFD2C63F3B, -661, -180),
    (0xC5DD44271AD3CDBA, -635, -172),
    (0x936B9FCEBB25C996, -608, -164),
    (0xDBAC6C247D62A584, -582, -156),
    (0xA3AB66580D5FDAF6, -555, -148),
    (0xF3E2F893DEC3F126, -529, -140),
    (0xB5B5ADA8AAFF80B8, -502, -132),
    (0x87625F056C7C4A8B, -475, -124),
    (0xC9BCFF6034C13053, -449, -116),
    (0x964E858C91BA2655, -422, -108),
    (0xDFF9772470297EBD, -396, -100),
    (0xA6DFBD9FB8E5B88F, -369, -92),
    (0xF8A95FCF88747D94, -343, -84),
    (0xB94470938FA89BCF, -316, -76),
    (0x8A08F0F8BF0F156B, -289, -68),
    (0xCDB02555653131B6, -263, -60),
    (0x993FE2C6D07B7FAC, -236, -52),
    (0xE45C10C42A2B3B06, -210, -44),
    (0xAA242499697392D3, -183, -36),
    (0xFD87B5F28300CA0E, -157, -28),
    (0xBCE5086492111AEB, -130, -20),
    (0x8CBCCC096F5088CC, -103, -12),
    (0xD1B71758E219652C, -77, -4),
    (0x9C40000000000000, -50, 4),
    (0xE8D4A51000000000, -24, 12),
    (0xAD78EBC5AC620000, 3, 20),
    (0x813F3978F8940984, 30, 28),
    (0xC097CE7BC90715B3, 56, 36),
    (0x8F7E32CE7BEA5C70, 83, 44),
    (0xD5D238A4ABE98068, 109, 52),
    (0x9F4F2726179A2245, 136, 60),
    (0xED63A231D4C4FB27, 162, 68),
    (0xB0DE65388CC8ADA8, 189, 76),
    (0x83C7088E1AAB65DB, 216, 84),
    (0xC45D1DF942711D9A, 242, 92),
    (0x924D692CA61BE758, 269, 100),
    (0xDA01EE641A708DEA, 295, 108),
    (0xA26DA3999AEF774A, 322, 116),
    (0xF209787BB47D6B85, 348, 124),
    (0xB454E4A179DD1877, 375, 132),
    (0x865B86925B9BC5C2, 402, 140),
    (0xC83553C5C8965D3D, 428, 148),
    (0x952AB45CFA97A0B3, 455, 156),
    (0xDE469FBD99A05FE3, 481, 164),
    (0xA59BC234DB398C25, 508, 172),
    (0xF6C69A72A3989F5C, 534, 180),
    (0xB7DCBF5354E9BECE, 561, 188),
    (0x88FCF317F22241E2, 588, 196),
    (0xCC20CE9BD35C78A5, 614, 204),
    (0x98165AF37B2153DF, 641, 212),
    (0xE2A0B5DC971F303A, 667, 220),
    (0xA8D9D1535CE3B396, 694, 228),
    (0xFB9B7CD9A4A7443C, 720, 236),
    (0xBB764C4CA7A44410, 747, 244),
    (0x8BAB8EEFB6409C1A, 774, 252),
    (0xD01FEF10A657842C, 800, 260),
    (0x9B10A4E5E9913129, 827, 268),
    (0xE7109BFBA19C0C9D, 853, 276),
    (0xAC2820D9623BF429, 880, 284),
    (0x80444B5E7AA7CF85, 907, 292),
    (0xBF21E44003ACDD2D, 933, 300),
    (0x8E679C2F5E44FF8F, 960, 308),
    (0xD433179D9C8CB841, 986, 316),
    (0x9E19DB92B4E31BA9, 1013, 324),
];

fn get_cached_power_for_binary_exponent(e: i32) -> (u64, i32, i32) {
    let f = ALPHA - e - 1;
    let k = (f * 78913) / (1 << 18) + i32::from(f > 0);
    let index = (300 + k + 7) / 8;
    CACHED_POWERS[index as usize]
}

fn find_largest_pow10(n: u32) -> (i32, u32) {
    const TABLE: [(u32, i32); 10] = [
        (1_000_000_000, 10),
        (100_000_000, 9),
        (10_000_000, 8),
        (1_000_000, 7),
        (100_000, 6),
        (10_000, 5),
        (1_000, 4),
        (100, 3),
        (10, 2),
        (1, 1),
    ];
    for (pow10, k) in TABLE {
        if n >= pow10 {
            return (k, pow10);
        }
    }
    (1, 1)
}

fn grisu2_round(buf: &mut [u8], len: usize, dist: u64, delta: u64, mut rest: u64, ten_k: u64) {
    while rest < dist
        && delta - rest >= ten_k
        && (rest + ten_k < dist || dist - rest > rest + ten_k - dist)
    {
        buf[len - 1] -= 1;
        rest += ten_k;
    }
}

fn grisu2_digit_gen(
    buffer: &mut Vec<u8>,
    decimal_exponent: &mut i32,
    m_minus: DiyFp,
    w: DiyFp,
    m_plus: DiyFp,
) {
    let mut delta = DiyFp::sub(m_plus, m_minus).f;
    let mut dist = DiyFp::sub(m_plus, w).f;

    let one = DiyFp {
        f: 1u64 << (-m_plus.e),
        e: m_plus.e,
    };

    let mut p1 = (m_plus.f >> -one.e) as u32;
    let mut p2 = m_plus.f & (one.f - 1);

    let (k, mut pow10) = find_largest_pow10(p1);
    let mut n = k;
    while n > 0 {
        let d = p1 / pow10;
        let r = p1 % pow10;
        buffer.push(b'0' + d as u8);
        p1 = r;
        n -= 1;

        let rest = (u64::from(p1) << -one.e) + p2;
        if rest <= delta {
            *decimal_exponent += n;
            let ten_n = u64::from(pow10) << -one.e;
            let len = buffer.len();
            grisu2_round(buffer, len, dist, delta, rest, ten_n);
            return;
        }

        pow10 /= 10;
    }

    let mut m = 0;
    loop {
        p2 = p2.wrapping_mul(10);
        let d = p2 >> -one.e;
        let r = p2 & (one.f - 1);
        buffer.push(b'0' + d as u8);
        p2 = r;
        m += 1;

        delta = delta.wrapping_mul(10);
        dist = dist.wrapping_mul(10);
        if p2 <= delta {
            break;
        }
    }

    *decimal_exponent -= m;
    let ten_m = one.f;
    let len = buffer.len();
    grisu2_round(buffer, len, dist, delta, p2, ten_m);
}

fn grisu2(
    buffer: &mut Vec<u8>,
    decimal_exponent: &mut i32,
    m_minus: DiyFp,
    v: DiyFp,
    m_plus: DiyFp,
) {
    let (cached_f, cached_e, cached_k) = get_cached_power_for_binary_exponent(m_plus.e);
    let c_minus_k = DiyFp {
        f: cached_f,
        e: cached_e,
    };

    let w = DiyFp::mul(v, c_minus_k);
    let w_minus = DiyFp::mul(m_minus, c_minus_k);
    let w_plus = DiyFp::mul(m_plus, c_minus_k);

    let m_minus = DiyFp {
        f: w_minus.f + 1,
        e: w_minus.e,
    };
    let m_plus = DiyFp {
        f: w_plus.f - 1,
        e: w_plus.e,
    };

    *decimal_exponent = -cached_k;
    grisu2_digit_gen(buffer, decimal_exponent, m_minus, w, m_plus);
}

fn append_exponent(out: &mut Vec<u8>, e: i32) {
    let (sign, k) = if e < 0 { (b'-', -e) } else { (b'+', e) };
    out.push(sign);
    let k = k as u32;
    if k < 10 {
        out.push(b'0');
        out.push(b'0' + k as u8);
    } else if k < 100 {
        out.push(b'0' + (k / 10) as u8);
        out.push(b'0' + (k % 10) as u8);
    } else {
        out.push(b'0' + (k / 100) as u8);
        out.push(b'0' + ((k % 100) / 10) as u8);
        out.push(b'0' + (k % 10) as u8);
    }
}

fn format_buffer(out: &mut Vec<u8>, len: usize, decimal_exponent: i32, min_exp: i32, max_exp: i32) {
    let k = len as i32;
    let n = len as i32 + decimal_exponent;
    let start = out.len() - len;
    let digits: Vec<u8> = out[start..].to_vec();
    out.truncate(start);

    if k <= n && n <= max_exp {
        out.extend_from_slice(&digits);
        out.extend(std::iter::repeat(b'0').take((n - k) as usize));
        out.push(b'.');
        out.push(b'0');
    } else if 0 < n && n <= max_exp {
        out.extend_from_slice(&digits[..n as usize]);
        out.push(b'.');
        out.extend_from_slice(&digits[n as usize..]);
    } else if min_exp < n && n <= 0 {
        out.push(b'0');
        out.push(b'.');
        out.extend(std::iter::repeat(b'0').take((-n) as usize));
        out.extend_from_slice(&digits);
    } else {
        if k == 1 {
            out.extend_from_slice(&digits);
        } else {
            out.push(digits[0]);
            out.push(b'.');
            out.extend_from_slice(&digits[1..]);
        }
        out.push(b'e');
        append_exponent(out, n - 1);
    }
}

/// Mirrors `nlohmann::detail::to_chars` for a finite `f64`.
pub fn to_chars(out: &mut Vec<u8>, value: f64) {
    let mut value = value;
    if value.is_sign_negative() {
        value = -value;
        out.push(b'-');
    }
    if value == 0.0 {
        out.extend_from_slice(b"0.0");
        return;
    }

    let mut digits = Vec::with_capacity(17);
    let mut decimal_exponent = 0;
    let b = compute_boundaries(value);
    grisu2(&mut digits, &mut decimal_exponent, b.minus, b.w, b.plus);
    out.extend_from_slice(&digits);
    format_buffer(out, digits.len(), decimal_exponent, -4, 15);
}

/// Writes a `serde_json::Value` exactly as `nlohmann::json::dump()` would.
pub fn to_json_string(value: &Value) -> String {
    let mut out = Vec::with_capacity(256);
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, NlohmannFormatter);
    // Serializing a Value into a Vec cannot fail; the empty fallback only
    // avoids a panic if that assumption ever breaks.
    if value.serialize(&mut serializer).is_err() {
        return String::new();
    }
    String::from_utf8(out).unwrap_or_default()
}

/// Writes a `serde_json::Value` exactly as `nlohmann::json::dump(-1, ' ', true)`:
/// compact, with every code point at U+007F or above escaped as `\uXXXX`
/// (surrogate pairs above U+FFFF).
pub fn to_json_string_ascii(value: &Value) -> String {
    let mut out = Vec::with_capacity(256);
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, NlohmannAsciiFormatter);
    if value.serialize(&mut serializer).is_err() {
        return String::new();
    }
    String::from_utf8(out).unwrap_or_default()
}

/// nlohmann's serializer with `ensure_ascii = true`. Escapes for controls,
/// quotes and backslashes match the default formatter; only raw non-ASCII
/// fragments need rewriting.
struct NlohmannAsciiFormatter;

impl serde_json::ser::Formatter for NlohmannAsciiFormatter {
    fn write_f32<W>(&mut self, writer: &mut W, value: f32) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        self.write_f64(writer, f64::from(value))
    }

    fn write_f64<W>(&mut self, writer: &mut W, value: f64) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        let mut out = Vec::with_capacity(32);
        to_chars(&mut out, value);
        writer.write_all(&out)
    }

    fn write_string_fragment<W>(&mut self, writer: &mut W, fragment: &str) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        let mut start = 0;
        for (index, character) in fragment.char_indices() {
            let codepoint = character as u32;
            if codepoint < 0x7F {
                continue;
            }
            writer.write_all(&fragment.as_bytes()[start..index])?;
            if codepoint <= 0xFFFF {
                write!(writer, "\\u{codepoint:04x}")?;
            } else {
                // nlohmann 3.11 encodes the high surrogate as 0xD7C0 + (cp >> 10).
                write!(
                    writer,
                    "\\u{:04x}\\u{:04x}",
                    0xD7C0 + (codepoint >> 10),
                    0xDC00 + (codepoint & 0x3FF)
                )?;
            }
            start = index + character.len_utf8();
        }
        writer.write_all(&fragment.as_bytes()[start..])
    }
}

/// Float formatting only; every other token matches serde_json's compact form,
/// which is byte-identical to nlohmann's (escapes included).
struct NlohmannFormatter;

impl serde_json::ser::Formatter for NlohmannFormatter {
    fn write_f32<W>(&mut self, writer: &mut W, value: f32) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        // nlohmann stores a float as double before dumping it.
        self.write_f64(writer, f64::from(value))
    }

    fn write_f64<W>(&mut self, writer: &mut W, value: f64) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        let mut out = Vec::with_capacity(32);
        to_chars(&mut out, value);
        writer.write_all(&out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dump(value: Value) -> String {
        to_json_string(&value)
    }

    #[test]
    fn formats_like_nlohmann() {
        // Reference strings produced by nlohmann 3.11.3 `dump()`.
        assert_eq!(dump(json!(0.1)), "0.1");
        assert_eq!(dump(json!(-0.0)), "-0.0");
        assert_eq!(dump(json!(1.0)), "1.0");
        assert_eq!(dump(json!(1e-5)), "1e-05");
        assert_eq!(dump(json!(1e15)), "1e+15");
        assert_eq!(dump(json!(1e16)), "1e+16");
        assert_eq!(dump(json!(0.0001)), "0.0001");
        assert_eq!(dump(json!(123456789012345.0)), "123456789012345.0");
        assert_eq!(
            dump(json!(f64::from(f32::from_bits(0x7F7F_FFFF)))),
            "3.4028234663852886e+38"
        );
        assert_eq!(dump(json!(f64::from(0.1_f32))), "0.10000000149011612");
        assert_eq!(
            dump(json!(2.3081244906779098e300)),
            "2.3081244906779098e+300"
        );
    }

    #[test]
    fn non_finite_becomes_null() {
        assert_eq!(dump(json!(f64::NAN)), "null");
        assert_eq!(dump(json!(f64::INFINITY)), "null");
        assert_eq!(dump(json!(f64::NEG_INFINITY)), "null");
    }

    #[test]
    fn escapes_like_nlohmann() {
        assert_eq!(dump(json!("a\"b\\c")), r#""a\"b\\c""#);
        assert_eq!(
            dump(json!("\u{1}\u{8}\t\n\u{c}\r")),
            r#""\u0001\b\t\n\f\r""#
        );
        assert_eq!(dump(json!("中文")), "\"中文\"");
    }

    #[test]
    fn ascii_dump_escapes_non_ascii() {
        let ascii = to_json_string_ascii;
        assert_eq!(ascii(&json!("中文")), "\"\\u4e2d\\u6587\"");
        assert_eq!(ascii(&json!("a中b")), "\"a\\u4e2db\"");
        assert_eq!(ascii(&json!("\u{7f}")), r#""\u007f""#);
        assert_eq!(ascii(&json!("\u{1}")), r#""\u0001""#);
        assert_eq!(ascii(&json!("😀")), "\"\\ud83d\\ude00\"");
        assert_eq!(ascii(&json!("a\"b\\c")), r#""a\"b\\c""#);
        assert_eq!(
            ascii(&json!({"a": "中", "b": [1.5, true]})),
            "{\"a\":\"\\u4e2d\",\"b\":[1.5,true]}"
        );
    }

    fn render(value: f64) -> String {
        let mut out = Vec::new();
        to_chars(&mut out, value);
        String::from_utf8(out).expect("to_chars emits ASCII")
    }

    #[test]
    fn denormal_and_min_normal_formatting() {
        // Smallest denormal: shortest digits with the full negative exponent.
        assert_eq!(render(f64::from_bits(1)), "5e-324");
        assert_eq!(render(-f64::from_bits(1)), "-5e-324");
        // Smallest normal value keeps its 17 significant digits.
        assert_eq!(render(f64::MIN_POSITIVE), "2.2250738585072014e-308");
    }

    #[test]
    fn extreme_exponents_use_scientific_form() {
        // Three-digit positive and negative exponents exercise append_exponent's
        // last branch.
        assert_eq!(render(1e200), "1e+200");
        assert_eq!(render(1e-300), "1e-300");
        assert_eq!(render(f64::MAX), "1.7976931348623157e+308");
    }

    #[test]
    fn non_finite_is_null_in_ascii_dump_too() {
        // `to_chars` is only defined for finite values; the serializers report
        // nlohmann's non-finite handling as JSON null.
        assert_eq!(to_json_string_ascii(&json!(f64::NAN)), "null");
        assert_eq!(to_json_string_ascii(&json!(f64::INFINITY)), "null");
        assert_eq!(to_json_string_ascii(&json!(f64::NEG_INFINITY)), "null");
    }
}
