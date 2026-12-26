//! Finds values in text that has them in another form: in Base64, in
//! hexadecimal, or with `%2F` as in an address.
//!
//! It works the other way round: whatever could be such a form is decoded, and
//! the values are looked for in that. So it does not matter what else was
//! encoded together with a value, as in `user:password`, nor where a line ends.

use std::ops::Range;

use regex::bytes::Regex;

/// Blanks at the start of the next line of an encoded text, as in YAML.
const MAX_INDENT: usize = 16;
/// Stands between two decoded texts. No value has it, since each is UTF-8.
const BORDER: u8 = 0xff;
const NONE: u8 = 0xff;

/// What each byte stands for in Base64, also in the alphabet for addresses.
static BASE64: [u8; 256] = {
    let mut table = [NONE; 256];
    let mut at = 0;
    while at < 26 {
        table[b'A' as usize + at] = at as u8;
        table[b'a' as usize + at] = at as u8 + 26;
        at += 1;
    }
    let mut at = 0;
    while at < 10 {
        table[b'0' as usize + at] = at as u8 + 52;
        at += 1;
    }
    table[b'+' as usize] = 62;
    table[b'-' as usize] = 62;
    table[b'/' as usize] = 63;
    table[b'_' as usize] = 63;
    table
};

static HEX: [u8; 256] = {
    let mut table = [NONE; 256];
    let mut at = 0;
    while at < 16 {
        table[b"0123456789abcdef"[at] as usize] = at as u8;
        table[b"0123456789ABCDEF"[at] as usize] = at as u8;
        at += 1;
    }
    table
};

/// The longest text that a value of so many bytes becomes: each byte of it, and
/// the end of a line now and then.
pub fn longest(value: usize) -> usize {
    value * 8 + 256
}

/// A part of the text that has a value, and whether it can go over several
/// lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub range: Range<usize>,
    pub has_breaks: bool,
}

/// What to look for.
pub struct Values<'a> {
    pub pattern: &'a Regex,
    /// Bytes of the shortest value.
    pub shortest: usize,
    /// Whether one has a blank, which an address can have as `+`.
    pub has_blank: bool,
}

/// Every value that stands encoded in the text, in no order.
pub fn find(text: &[u8], values: &Values) -> Vec<Found> {
    let mut found = Vec::new();
    in_digits(text, values, &BASE64, 6, &mut found);
    in_digits(text, values, &HEX, 4, &mut found);
    in_address(text, values, &mut found);
    found
}

/// Digits of Base64 or hexadecimal that follow each other.
#[derive(Default)]
struct Digits {
    values: Vec<u8>,
    /// Where each stands, and how many bytes it has.
    places: Vec<(usize, u8)>,
}

/// Decodes everything that could be Base64 (6 bits) or hexadecimal (4 bits), from
/// each digit with which a byte can begin.
fn in_digits(text: &[u8], values: &Values, table: &[u8; 256], bits: usize, found: &mut Vec<Found>) {
    let least = (values.shortest * 8).div_ceil(bits);
    let mut digits = Digits::default();
    let mut decoded = Vec::new();
    // Where a decoded text begins, and with which digit.
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let mut at = 0;
    while at < text.len() {
        if table[text[at] as usize] == NONE {
            // The second byte of `\n` is no digit.
            let is_escape = matches!(text[at..], [b'\\', b'n' | b'r' | b't', ..]);
            at += 1 + usize::from(is_escape);
            continue;
        }
        let first = digits.values.len();
        at = run(text, at, table, &mut digits);
        let last = digits.values.len();
        if last - first < least {
            digits.values.truncate(first);
            digits.places.truncate(first);
            continue;
        }
        for shift in 0..if bits == 6 { 4 } else { 2 } {
            starts.push((decoded.len(), first + shift));
            decode(&digits.values[first + shift..last], bits, &mut decoded);
            decoded.push(BORDER);
        }
    }
    for value in values.pattern.find_iter(&decoded) {
        let start = starts.partition_point(|(start, _)| *start <= value.start()) - 1;
        let (start, first) = starts[start];
        let digit = |byte: usize, bit: usize| first + ((byte - start) * 8 + bit) / bits;
        let (from, _) = digits.places[digit(value.start(), 0)];
        let (last, length) = digits.places[digit(value.end() - 1, 7)];
        let end = last + usize::from(length);
        found.push(Found {
            range: from..end + if bits == 6 { padding(&text[end..]) } else { 0 },
            has_breaks: true,
        });
    }
}

/// Takes all digits from here on, also over the end of a line. Returns where
/// they end.
fn run(text: &[u8], mut at: usize, table: &[u8; 256], digits: &mut Digits) -> usize {
    loop {
        while let Some(value) = text.get(at).map(|byte| table[*byte as usize])
            && value != NONE
        {
            digits.values.push(value);
            digits.places.push((at, 1));
            at += 1;
        }
        let rest = &text[at..];
        // `/` in JSON, and what an address has instead of these.
        let other = match rest {
            [b'\\', b'/', ..] => Some((b'/', 2)),
            [b'%', b'2', b'b' | b'B', ..] => Some((b'+', 3)),
            [b'%', b'2', b'f' | b'F', ..] => Some((b'/', 3)),
            _ => None,
        };
        if let Some((byte, length)) = other.filter(|(byte, _)| table[*byte as usize] != NONE) {
            digits.values.push(table[byte as usize]);
            digits.places.push((at, length));
            at += usize::from(length);
            continue;
        }
        let next = at + line_break(rest).unwrap_or_default();
        let goes_on = text
            .get(next)
            .is_some_and(|byte| table[*byte as usize] != NONE);
        if next == at || !goes_on {
            return at;
        }
        at = next;
    }
}

fn decode(digits: &[u8], bits: usize, to: &mut Vec<u8>) {
    if bits == 4 {
        to.extend(
            digits
                .as_chunks()
                .0
                .iter()
                .map(|[high, low]| high << 4 | low),
        );
        return;
    }
    let (fours, rest) = digits.as_chunks::<4>();
    for digits in fours {
        let all = digits
            .iter()
            .fold(0, |all, digit| all << 6 | u32::from(*digit));
        to.extend_from_slice(&all.to_be_bytes()[1..]);
    }
    let all = rest
        .iter()
        .fold(0, |all, digit| all << 6 | u32::from(*digit));
    let all = all << (6 * (4 - rest.len()));
    to.extend_from_slice(&all.to_be_bytes()[1..1 + rest.len() * 6 / 8]);
}

/// The bytes of `=`, of which Base64 has at most two at its end.
fn padding(text: &[u8]) -> usize {
    let mut length = 0;
    for _ in 0..2 {
        length += match &text[length..] {
            [b'=', ..] => 1,
            [b'%', b'3', b'd' | b'D', ..] => 3,
            _ => break,
        };
    }
    length
}

/// The bytes of the end of a line, also as in JSON, and of the blanks after it.
pub fn line_break(text: &[u8]) -> Option<usize> {
    let end = match text {
        [b'\n', ..] => 1,
        [b'\r', b'\n', ..] | [b'\\', b'n', ..] => 2,
        [b'\\', b'r', b'\\', b'n', ..] => 4,
        _ => return None,
    };
    let blanks = text[end..].iter().take(MAX_INDENT);
    Some(
        end + blanks
            .take_while(|byte| matches!(byte, b' ' | b'\t'))
            .count(),
    )
}

/// Text without blanks that has `%2F` or, for a value with blanks, a `+`.
fn in_address(text: &[u8], values: &Values, found: &mut Vec<Found>) {
    let mut decoded = Vec::new();
    // Where each decoded byte stands. One more at the end of each text.
    let mut places = Vec::new();
    let is_sign = |at: usize| match text[at] {
        b'%' => escaped(&text[at..]).is_some(),
        b'+' => values.has_blank,
        _ => false,
    };
    let mut at = 0;
    while let Some(sign) = (at..text.len()).find(|sign| is_sign(*sign)) {
        let is_blank = |byte: &u8| byte.is_ascii_whitespace();
        let before = text[at..sign].iter().rposition(is_blank);
        let start = before.map_or(at, |before| at + before + 1);
        let end = text[sign..].iter().position(is_blank);
        let end = end.map_or(text.len(), |end| sign + end);
        let has_plus = values.has_blank && text[start..end].contains(&b'+');
        for plus in b"+ ".iter().take(1 + usize::from(has_plus)) {
            let mut at = start;
            while at < end {
                places.push(at);
                let (byte, length) = match escaped(&text[at..]) {
                    Some(byte) => (byte, 3),
                    None if text[at] == b'+' => (*plus, 1),
                    None => (text[at], 1),
                };
                decoded.push(byte);
                at += length;
            }
            places.push(end);
            decoded.push(BORDER);
        }
        at = end;
    }
    found.extend(values.pattern.find_iter(&decoded).map(|value| Found {
        range: places[value.start()]..places[value.end()],
        has_breaks: false,
    }));
}

/// The byte that `%2F` stands for.
fn escaped(text: &[u8]) -> Option<u8> {
    let [b'%', high, low, ..] = text else {
        return None;
    };
    let (high, low) = (HEX[*high as usize], HEX[*low as usize]);
    (high != NONE && low != NONE).then_some(high << 4 | low)
}
