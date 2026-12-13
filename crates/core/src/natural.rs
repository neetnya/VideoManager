//! 自然排序比较器：保证 "02" 排在 "10" 前面，无正则分配，不溢出整数范围。

use std::cmp::Ordering;

pub fn compare_natural(a: &str, b: &str) -> Ordering {
    let ba = a.as_bytes();
    let bb = b.as_bytes();
    let mut ia = 0usize;
    let mut ib = 0usize;

    while ia < ba.len() && ib < bb.len() {
        let da = ba[ia].is_ascii_digit();
        let db = bb[ib].is_ascii_digit();

        if da && db {
            let sa = ia;
            while ia < ba.len() && ba[ia].is_ascii_digit() {
                ia += 1;
            }
            let sb = ib;
            while ib < bb.len() && bb[ib].is_ascii_digit() {
                ib += 1;
            }
            let ord = compare_digits(&ba[sa..ia], &bb[sb..ib]);
            if ord != Ordering::Equal {
                return ord;
            }
        } else if da != db {
            return if da { Ordering::Less } else { Ordering::Greater };
        } else {
            let ca = a[ia..].chars().next().unwrap();
            let cb = b[ib..].chars().next().unwrap();
            ia += ca.len_utf8();
            ib += cb.len_utf8();

            let ord = compare_char_ci(ca, cb);
            if ord != Ordering::Equal {
                return ord;
            }
        }
    }

    ba.len().cmp(&bb.len()).then_with(|| compare_str_ci(a, b))
}

/// 大小写不敏感的 Unicode 字符串比较。
pub fn compare_str_ci(a: &str, b: &str) -> Ordering {
    let mut ca = a.chars().flat_map(|c| c.to_lowercase());
    let mut cb = b.chars().flat_map(|c| c.to_lowercase());
    loop {
        match (ca.next(), cb.next()) {
            (Some(x), Some(y)) => {
                let ord = x.cmp(&y);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (None, None) => return Ordering::Equal,
        }
    }
}

fn compare_char_ci(a: char, b: char) -> Ordering {
    if a.is_ascii() && b.is_ascii() {
        return a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase());
    }
    a.to_lowercase().cmp(b.to_lowercase())
}

fn compare_digits(a: &[u8], b: &[u8]) -> Ordering {
    let ta = trim_leading_zeros(a);
    let tb = trim_leading_zeros(b);
    ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb))
}

fn trim_leading_zeros(bytes: &[u8]) -> &[u8] {
    let mut idx = 0;
    while idx < bytes.len() && bytes[idx] == b'0' {
        idx += 1;
    }
    &bytes[idx..]
}
