/// The string formats the specification allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextFormat {
    Email,
    Uri,
    Date,
    DateTime,
}

impl TextFormat {
    pub fn name(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::Uri => "uri",
            Self::Date => "date",
            Self::DateTime => "date-time",
        }
    }

    pub(super) fn matches(self, text: &str) -> bool {
        if text.is_empty() || text.chars().any(char::is_whitespace) {
            return false;
        }
        match self {
            Self::Email => text.split_once('@').is_some_and(|(local, domain)| {
                !local.is_empty()
                    && !domain.contains('@')
                    && domain
                        .char_indices()
                        .any(|(i, c)| c == '.' && i > 0 && i + 1 < domain.len())
            }),
            Self::Uri => text.split_once(':').is_some_and(|(scheme, rest)| {
                scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                    && scheme
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
                    && !rest.is_empty()
            }),
            Self::Date => valid_date(text),
            Self::DateTime => text
                .split_once(['T', 't'])
                .is_some_and(|(date, time)| valid_date(date) && valid_time(time)),
        }
    }
}

/// A run of ASCII digits as a number.
fn digits(text: &str) -> Option<u32> {
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// An RFC 3339 `full-date`, such as `2026-02-28`.
fn valid_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    // With dashes at 4 and 7, every slice below falls between characters.
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let (Some(year), Some(month), Some(day)) =
        (digits(&text[..4]), digits(&text[5..7]), digits(&text[8..]))
    else {
        return false;
    };
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    };
    (1..=days).contains(&day)
}

/// An RFC 3339 `full-time`, such as `09:30:00.5+10:00`.
fn valid_time(text: &str) -> bool {
    if !text.is_ascii() {
        return false;
    }
    let below = |text: &str, limit: u32| digits(text).is_some_and(|n| n < limit);
    let (clock, offset_ok) = match text.strip_suffix(['Z', 'z']) {
        Some(clock) => (clock, true),
        None => match text.len().checked_sub(6).map(|at| text.split_at(at)) {
            Some((clock, offset)) => {
                let offset_ok = offset.starts_with(['+', '-'])
                    && offset.as_bytes()[3] == b':'
                    && below(&offset[1..3], 24)
                    && below(&offset[4..], 60);
                (clock, offset_ok)
            }
            None => return false,
        },
    };
    let (hms, fraction) = clock.split_at(clock.len().min(8));
    offset_ok
        && hms.len() == 8
        && hms.as_bytes()[2] == b':'
        && hms.as_bytes()[5] == b':'
        && below(&hms[..2], 24)
        && below(&hms[3..5], 60)
        && below(&hms[6..], 61)
        && (fraction.is_empty()
            || fraction.strip_prefix('.').is_some_and(|fraction| {
                !fraction.is_empty() && fraction.bytes().all(|b| b.is_ascii_digit())
            }))
}
