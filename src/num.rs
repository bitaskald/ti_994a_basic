//! The TI-99/4A floating point format: 8 bytes, radix 100.
//!
//! Byte 0 is the exponent (a power of 100) plus 0x40; bytes 1-7 are base-100
//! digits, most significant first, with the radix point after the first one.
//! Negative numbers have their first 16-bit word two's-complement negated, and
//! zero has a zero first word. A leading digit below 10 costs a decimal digit,
//! so precision wobbles between 13 and 14 decimal digits.

use std::cmp::Ordering;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Num([u8; 8]);

/// 100^6: the weight of the leading digit in the 7-digit integer mantissa.
const LEAD: u128 = 1_000_000_000_000;
const FULL: u128 = LEAD * 100;

impl Num {
    pub const ZERO: Num = Num([0; 8]);
    pub const ONE: Num = Num([0x40, 1, 0, 0, 0, 0, 0, 0]);

    #[cfg(test)]
    pub fn bytes(self) -> [u8; 8] {
        self.0
    }

    fn max(neg: bool) -> Num {
        Num::pack(neg, 63, (FULL - 1) as u64)
    }

    fn pack(neg: bool, exp: i32, mut m: u64) -> Num {
        let mut b = [0u8; 8];
        for i in (1..8).rev() {
            b[i] = (m % 100) as u8;
            m /= 100;
        }
        b[0] = (exp + 0x40) as u8;
        if neg {
            let w = u16::from_be_bytes([b[0], b[1]]).wrapping_neg().to_be_bytes();
            b[0] = w[0];
            b[1] = w[1];
        }
        Num(b)
    }

    /// (negative, exponent, mantissa); the value is mantissa * 100^(exponent-6).
    fn unpack(self) -> (bool, i32, u64) {
        let mut w = u16::from_be_bytes([self.0[0], self.0[1]]);
        if w == 0 {
            return (false, 0, 0);
        }
        let neg = w & 0x8000 != 0;
        if neg {
            w = w.wrapping_neg();
        }
        let m = self.0[2..].iter().fold((w & 0xff) as u64, |m, &d| m * 100 + d as u64);
        (neg, (w >> 8) as i32 - 0x40, m)
    }

    /// Build m * 100^e, rounding half up on the first lost radix-100 digit.
    /// Overflow sets `big` and saturates; underflow quietly becomes zero.
    fn make(neg: bool, mut m: u128, e: i32, big: &mut bool) -> Num {
        if m == 0 {
            return Num::ZERO;
        }
        let mut exp = e.saturating_add(6);
        while m < LEAD {
            m *= 100;
            exp = exp.saturating_sub(1);
        }
        let mut div = 1u128;
        while m / div >= FULL {
            div *= 100;
            exp = exp.saturating_add(1);
        }
        let mut q = m / div;
        if (m % div) * 2 >= div {
            q += 1;
            if q == FULL {
                q = LEAD;
                exp = exp.saturating_add(1);
            }
        }
        if exp > 63 {
            *big = true;
            Num::max(neg)
        } else if exp < -64 {
            Num::ZERO
        } else {
            Num::pack(neg, exp, q as u64)
        }
    }

    pub fn from_i64(v: i64) -> Num {
        Num::make(v < 0, v.unsigned_abs() as u128, 0, &mut false)
    }

    pub fn from_f64(v: f64, big: &mut bool) -> Num {
        if v.is_infinite() || v.is_nan() {
            *big = true;
            return Num::max(v < 0.0);
        }
        Num::parse(format!("{v:.17e}").as_bytes(), big).unwrap_or(Num::ZERO)
    }

    pub fn to_f64(self) -> f64 {
        let (neg, e, m) = self.unpack();
        let v: f64 = format!("{}e{}", m, (e - 6) * 2).parse().unwrap_or(0.0);
        if neg { -v } else { v }
    }

    /// Assemble RND's result directly from radix-100 digits.
    pub fn from_digits(exp: i32, digits: [u8; 7]) -> Num {
        if exp < -64 {
            return Num::ZERO;
        }
        Num::pack(false, exp, digits.iter().fold(0, |m, &d| m * 100 + d as u64))
    }

    /// First word of the representation; RANDOMIZE takes its seed from it.
    pub fn first_word(self) -> u16 {
        u16::from_be_bytes([self.0[0], self.0[1]])
    }

    /// Parse a complete number: [sign] digits [. digits] [E [sign] digits].
    pub fn parse(s: &[u8], big: &mut bool) -> Option<Num> {
        let mut i = 0;
        let neg = s.first() == Some(&b'-');
        if matches!(s.first(), Some(b'-' | b'+')) {
            i += 1;
        }
        let (mut m, mut kept, mut scale) = (0u128, 0, 0i64);
        let (mut any, mut point) = (false, false);
        while let Some(&c) = s.get(i) {
            match c {
                b'0'..=b'9' => {
                    any = true;
                    // 20 significant digits always cover the 14 stored plus the
                    // radix-100 guard digit that alone decides rounding.
                    if kept < 20 {
                        m = m * 10 + (c - b'0') as u128;
                        kept += (m != 0) as i32;
                        scale -= point as i64;
                    } else {
                        scale += !point as i64;
                    }
                }
                b'.' if !point => point = true,
                _ => break,
            }
            i += 1;
        }
        if !any {
            return None;
        }
        if matches!(s.get(i), Some(b'E' | b'e')) {
            i += 1;
            let eneg = s.get(i) == Some(&b'-');
            if matches!(s.get(i), Some(b'-' | b'+')) {
                i += 1;
            }
            let (start, mut e) = (i, 0i64);
            while let Some(c @ b'0'..=b'9') = s.get(i) {
                e = e.saturating_mul(10).saturating_add((c - b'0') as i64);
                i += 1;
            }
            if i == start {
                return None;
            }
            scale = scale.saturating_add(if eneg { -e } else { e });
        }
        if i != s.len() {
            return None;
        }
        if scale.rem_euclid(2) == 1 {
            m *= 10;
            scale -= 1;
        }
        // Clamping cannot change the outcome: both ends are far out of range.
        Some(Num::make(neg, m, (scale / 2).clamp(-1_000_000, 1_000_000) as i32, big))
    }

    pub fn is_zero(self) -> bool {
        self.first_word() == 0
    }

    pub fn is_neg(self) -> bool {
        self.0[0] & 0x80 != 0
    }

    pub fn neg(self) -> Num {
        let w = self.first_word().wrapping_neg().to_be_bytes();
        let mut b = self.0;
        b[0] = w[0];
        b[1] = w[1];
        Num(b)
    }

    pub fn abs(self) -> Num {
        if self.is_neg() { self.neg() } else { self }
    }

    pub fn add(self, o: Num, big: &mut bool) -> Num {
        if self.is_zero() {
            return o;
        }
        if o.is_zero() {
            return self;
        }
        let (mut a, mut b) = (self.unpack(), o.unpack());
        if a.1 < b.1 {
            std::mem::swap(&mut a, &mut b);
        }
        let shift = a.1 - b.1;
        if shift > 8 {
            return Num::pack(a.0, a.1, a.2);
        }
        let x = a.2 as i128 * 100i128.pow(shift as u32) * if a.0 { -1 } else { 1 };
        let y = b.2 as i128 * if b.0 { -1 } else { 1 };
        let s = x + y;
        Num::make(s < 0, s.unsigned_abs(), b.1 - 6, big)
    }

    pub fn sub(self, o: Num, big: &mut bool) -> Num {
        self.add(o.neg(), big)
    }

    pub fn mul(self, o: Num, big: &mut bool) -> Num {
        let (a, b) = (self.unpack(), o.unpack());
        Num::make(a.0 != b.0, a.2 as u128 * b.2 as u128, a.1 + b.1 - 12, big)
    }

    pub fn div(self, o: Num, big: &mut bool) -> Num {
        let (a, b) = (self.unpack(), o.unpack());
        if b.2 == 0 {
            *big = true;
            return Num::max(a.0);
        }
        // Eight extra radix-100 digits guarantee a full guard digit.
        let q = a.2 as u128 * 10u128.pow(16) / b.2 as u128;
        Num::make(a.0 != b.0, q, a.1 - b.1 - 8, big)
    }

    /// None for a negative base with a fractional exponent.
    pub fn pow(self, o: Num, big: &mut bool) -> Option<Num> {
        if o.is_zero() {
            return Some(Num::ONE);
        }
        if self.is_zero() {
            if o.is_neg() {
                *big = true;
                return Some(Num::max(false));
            }
            return Some(Num::ZERO);
        }
        let whole = o.int() == o;
        if whole && o.abs().cmp(Num::from_i64(32767)) != Ordering::Greater {
            let mut n = o.abs().round()?;
            let (mut r, mut b, mut over) = (Num::ONE, self, false);
            while n > 0 {
                if n & 1 == 1 {
                    r = r.mul(b, &mut over);
                }
                n >>= 1;
                if n > 0 {
                    b = b.mul(b, &mut over);
                }
            }
            if !o.is_neg() {
                *big |= over;
                return Some(r);
            }
            return Some(if over || r.is_zero() {
                *big |= !over;
                if over { Num::ZERO } else { Num::max(self.is_neg()) }
            } else {
                Num::ONE.div(r, big)
            });
        }
        if self.is_neg() && !whole {
            return None;
        }
        // Above 32767 an integer exponent is odd only if halving leaves a half.
        let half = o.div(Num::from_i64(2), &mut false);
        let odd = whole && half.int() != half;
        let r = Num::from_f64(self.abs().to_f64().powf(o.to_f64()), big);
        Some(if self.is_neg() && odd { r.neg() } else { r })
    }

    pub fn cmp(self, o: Num) -> Ordering {
        let key = |n: Num| {
            let (neg, e, m) = n.unpack();
            if m == 0 {
                (0, 0, 0)
            } else if neg {
                (-1, -e, -(m as i64))
            } else {
                (1, e, m as i64)
            }
        };
        key(self).cmp(&key(o))
    }

    /// INT: the floor.
    pub fn int(self) -> Num {
        let (neg, e, m) = self.unpack();
        if e >= 6 || m == 0 {
            return self;
        }
        if e < 0 {
            return if neg { Num::ONE.neg() } else { Num::ZERO };
        }
        let frac = m % 100u64.pow((6 - e) as u32);
        let t = Num::pack(neg, e, m - frac);
        if neg && frac != 0 { t.sub(Num::ONE, &mut false) } else { t }
    }

    /// Nearest integer, as BASIC converts subscripts, codes and so on.
    pub fn round(self) -> Option<i64> {
        let half = Num([0x3f, 50, 0, 0, 0, 0, 0, 0]);
        let (neg, e, m) = self.add(half, &mut false).int().unpack();
        if e > 6 {
            return None;
        }
        let v = (m / 100u64.pow((6 - e) as u32)) as i64;
        Some(if neg { -v } else { v })
    }

    /// The text STR$ gives; PRINT adds a sign column and a trailing space.
    pub fn text(self) -> String {
        let (neg, e, m) = self.unpack();
        if m == 0 {
            return "0".into();
        }
        // value = 0.DIGITS * 10^point
        let mut digits = format!("{m:014}").into_bytes();
        let mut point = 2 * (e + 1);
        if digits[0] == b'0' {
            digits.remove(0);
            point -= 1;
        }
        strip(&mut digits);
        let n = digits.len() as i32;
        let scientific = if n <= point || point > 0 {
            point > 10
        } else {
            n.min(10 + point) < n.min(6)
        };
        let mut s = String::new();
        if neg {
            s.push('-');
        }
        if scientific {
            let full = digits.clone();
            round_digits(&mut digits, 6, &mut point);
            if point > 128 {
                // Rounding up would leave the format's range: the console
                // shows its largest number as 9.99999E+**.
                digits = full[..6].to_vec();
                point = 128;
            }
            s.push(digits[0] as char);
            s.push('.');
            s.extend(digits[1..].iter().map(|&c| c as char));
            let x = point - 1;
            s.push_str(if x < 0 { "E-" } else { "E+" });
            if x.abs() > 99 {
                s.push_str("**");
            } else {
                s.push_str(&format!("{:02}", x.abs()));
            }
            return s;
        }
        round_digits(&mut digits, if point > 0 { 10 } else { (10 + point) as usize }, &mut point);
        if point <= 0 {
            s.push('.');
            s.extend((point..0).map(|_| '0'));
            s.extend(digits.iter().map(|&c| c as char));
        } else {
            for i in 0..(point as usize).max(digits.len()) {
                if i == point as usize {
                    s.push('.');
                }
                s.push(*digits.get(i).unwrap_or(&b'0') as char);
            }
        }
        s
    }
}

fn strip(d: &mut Vec<u8>) {
    while d.len() > 1 && d.last() == Some(&b'0') {
        d.pop();
    }
}

fn round_digits(d: &mut Vec<u8>, keep: usize, point: &mut i32) {
    if d.len() > keep {
        let up = d[keep] >= b'5';
        d.truncate(keep);
        if up {
            let mut i = keep;
            loop {
                if i == 0 {
                    d.insert(0, b'1');
                    *point += 1;
                    break;
                }
                i -= 1;
                if d[i] == b'9' {
                    d[i] = b'0';
                } else {
                    d[i] += 1;
                    break;
                }
            }
        }
    }
    strip(d);
}

#[cfg(test)]
mod tests {
    use super::*;
    fn n(s: &str) -> Num {
        Num::parse(s.as_bytes(), &mut false).unwrap()
    }

    #[test]
    fn representation() {
        assert_eq!(n("1").bytes(), [0x40, 1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(n("-1").bytes(), [0xbf, 0xff, 0, 0, 0, 0, 0, 0]);
        assert_eq!(n("123.45").bytes(), [0x41, 1, 23, 45, 0, 0, 0, 0]);
        assert_eq!(n(".5").bytes(), [0x3f, 50, 0, 0, 0, 0, 0, 0]);
        assert_eq!(n("0").bytes(), [0; 8]);
    }

    #[test]
    fn printing() {
        for (a, b) in [
            ("0", "0"), ("-4.7E-3", "-.0047"), ("1E10", "1.E+10"), ("9999999999", "9999999999"),
            (".000000001978531", "1.97853E-09"), ("-98.7E21", "-9.87E+22"), ("1E-10", ".0000000001"),
            ("1E-11", "1.E-11"), ("1E100", "1.E+**"), ("100", "100"), ("3.14159265358979", "3.141592654"),
            (".99999999999", "1"), ("1234567.5", "1234567.5"), ("007.50", "7.5"),
        ] {
            assert_eq!(n(a).text(), b, "{a}");
        }
    }

    #[test]
    fn arithmetic() {
        let mut big = false;
        // Radix 100 gives 1/3 fourteen digits, but 4/3 only thirteen.
        assert_eq!(n("1").div(n("3"), &mut big), n(".33333333333333"));
        assert_eq!(n("4").div(n("3"), &mut big), n("1.333333333333"));
        assert_eq!(n("2").div(n("3"), &mut big), n(".66666666666667"));
        // Decimal fractions are exact, unlike in binary.
        assert_eq!(n(".1").add(n(".2"), &mut big), n(".3"));
        assert_eq!(n("1").sub(n("1"), &mut big), Num::ZERO);
        assert_eq!(n("2").pow(n("10"), &mut big).unwrap().text(), "1024");
        assert_eq!(n("2").pow(n("-1"), &mut big).unwrap().text(), ".5");
        assert_eq!(n("2").pow(n(".5"), &mut big).unwrap().text(), "1.414213562");
        assert!(n("-2").pow(n(".5"), &mut big).is_none());
        assert_eq!(n("-2").pow(n("3"), &mut big).unwrap(), n("-8"));
        assert!(!big);
        assert_eq!(n("9E127").add(n("9E127"), &mut big).text(), "9.99999E+**");
        assert!(big);
        big = false;
        assert_eq!(n("1E-100").mul(n("1E-100"), &mut big), Num::ZERO);
        assert!(!big);
        n("5").div(Num::ZERO, &mut big);
        assert!(big);
    }

    #[test]
    fn integers() {
        assert_eq!(n("-3.2").int(), n("-4"));
        assert_eq!(n("-.5").int(), n("-1"));
        assert_eq!(n("3.9").int(), n("3"));
        assert_eq!(n("2.5").round(), Some(3));
        assert_eq!(n("-7").round(), Some(-7));
        assert_eq!(n("12345").round(), Some(12345));
        assert!(n("-5").cmp(n("-4")).is_lt());
        assert!(n("-500").cmp(n("-4")).is_lt());
        assert!(n("0").cmp(n("-4")).is_gt());
        assert!(n("0").cmp(n(".001")).is_lt());
        assert!(n("100").cmp(n("99")).is_gt());
    }
}
