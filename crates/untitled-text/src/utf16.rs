use core::ops::Range;

/// Which boundary to use when an offset splits a surrogate pair.
#[derive(Clone, Copy)]
pub enum Surrogate {
    Before,
    After,
}

pub struct Utf16Range(pub Range<usize>);

pub struct ResolvedRange {
    pub bytes: Range<usize>,
    pub actual: Utf16Range,
}

impl Utf16Range {
    pub fn from_bytes(text: &str, bytes: Range<usize>) -> Self {
        let start = text[..bytes.start].encode_utf16().count();
        Self(start..start + text[bytes].encode_utf16().count())
    }

    /// Resolve both endpoints in one pass, clamping past-the-end offsets to EOF.
    pub fn resolve(self, text: &str, rounding: Surrogate) -> ResolvedRange {
        let mut chars = text.char_indices().peekable();
        let mut units = 0;
        let mut boundary = |offset| {
            while let Some(&(byte, c)) = chars.peek() {
                let next = units + c.len_utf16();
                if units >= offset || (next > offset && matches!(rounding, Surrogate::Before)) {
                    return (byte, units);
                }
                units = next;
                chars.next();
            }
            (text.len(), units)
        };
        let (start, a) = boundary(self.0.start);
        let (end, b) = boundary(self.0.end);
        ResolvedRange { bytes: start..end, actual: Self(a..b) }
    }
}

#[test]
fn split_surrogates_report_the_actual_utf16_range() {
    let text = "猫🙂🌍a";
    let before = Utf16Range(2..4).resolve(text, Surrogate::Before);
    assert_eq!(&text[before.bytes], "🙂");
    assert_eq!(before.actual.0, 1..3);
    let after = Utf16Range(2..4).resolve(text, Surrogate::After);
    assert_eq!(&text[after.bytes], "🌍");
    assert_eq!(after.actual.0, 3..5);
    let caret = Utf16Range(2..2).resolve(text, Surrogate::After);
    assert_eq!(caret.bytes, 7..7);
    assert_eq!(caret.actual.0, 3..3);
    let tail = Utf16Range(5..usize::MAX).resolve(text, Surrogate::After);
    assert_eq!(&text[tail.bytes], "a");
    assert_eq!(tail.actual.0, 5..6);
}
