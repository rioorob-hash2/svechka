//! A number a person typed, read the one way every field that takes one agrees on.
//!
//! A Russian keyboard has a comma where a decimal point would be, so `1,5` is one and a half. The
//! same comma is what the panel itself puts between thousands of a price, so `46,000` is forty-six
//! thousand. The two are told apart by what each could only mean: a thousandth or a millionth is
//! written with a leading zero (`0,003`), while a grouped price is not. Getting this wrong is not
//! cosmetic — reading `0,003` as three shares sends an order three hundred times the size somebody
//! asked for, and the exchange refuses it for want of balance.

/// The number in `text`, or `None` when the text is not one.
///
/// Spaces group a price's thousands (`47 555,8`) — the panel writes them that way itself — and a
/// group that is not three digits long is a typo rather than a number: `1 2` is nobody's twelve.
/// A dot is the decimal point; a comma is one unless it can only be grouping.
pub fn read(text: &str) -> Option<f64> {
    let text = text.trim().replace('\u{a0}', " ");
    if text.is_empty() {
        return None;
    }
    // A leading plus is a sign a person may type; a minus is refused below, since a field that takes
    // a price or a size has no negative one.
    let text = text.strip_prefix('+').unwrap_or(&text).trim();
    // The whole part may group its thousands with spaces; a fraction never does.
    let split = text
        .find(|character| character == '.' || character == ',')
        .unwrap_or(text.len());
    let (whole, rest) = text.split_at(split);
    let groups: Vec<&str> = whole.split_whitespace().collect();
    let digits = |group: &str| {
        !group.is_empty() && group.chars().all(|character| character.is_ascii_digit())
    };
    // A number written without spaces may be as long as it likes; a spaced one groups in threes.
    let grouped = match groups.as_slice() {
        [single] => digits(single),
        [first, rest @ ..] => {
            digits(first)
                && first.len() <= 3
                && rest.iter().all(|group| digits(group) && group.len() == 3)
        }
        [] => false,
    };
    if !grouped {
        return None;
    }
    let cleaned: String = format!("{}{}", groups.concat(), rest);
    let signed: f64 = if cleaned.contains('.') {
        // A dot is the decimal point, so every comma can only be grouping.
        cleaned.replace(',', "").parse().ok()?
    } else {
        let parts: Vec<&str> = cleaned.split(',').collect();
        match parts.as_slice() {
            [whole] => whole.parse().ok()?,
            [whole, fraction] if is_grouping(whole, fraction) => {
                format!("{whole}{fraction}").parse().ok()?
            }
            [whole, fraction] => format!("{whole}.{fraction}").parse().ok()?,
            [first, rest @ ..]
                if rest
                    .iter()
                    .all(|part| part.len() == 3 && part.chars().all(|c| c.is_ascii_digit())) =>
            {
                format!("{first}{}", rest.concat()).parse().ok()?
            }
            _ => return None,
        }
    };
    (signed.is_finite() && signed >= 0.0).then_some(signed)
}

/// Whether a comma between these two parts groups thousands rather than marking a decimal point: a
/// price's whole part is one to three digits and the group after it exactly three, while a decimal
/// written with a comma starts its fraction from a zero (`0,003`) or from a length that is not
/// three.
fn is_grouping(whole: &str, fraction: &str) -> bool {
    let digits = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_digit());
    digits(whole)
        && digits(fraction)
        && fraction.len() == 3
        && whole.len() <= 3
        && !whole.starts_with('0')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A comma is the key a Russian keyboard has for a decimal point, and a size typed that way is a
    /// thousandth, not three.
    #[test]
    fn a_comma_is_a_decimal_point_when_it_can_only_be_one() {
        assert_eq!(read("0,003"), Some(0.003));
        assert_eq!(read("0,0034"), Some(0.0034));
        assert_eq!(read("1,5"), Some(1.5));
        assert_eq!(read("0.006"), Some(0.006));
        assert_eq!(read(" 12 "), Some(12.0));
    }

    /// A price written with thousands commas is the number a person reads, and the same goes for
    /// the spaces the panel itself writes.
    #[test]
    fn a_comma_groups_thousands_where_that_is_the_only_reading() {
        assert_eq!(read("46,000"), Some(46_000.0));
        assert_eq!(read("47 555,8"), Some(47_555.8));
        assert_eq!(read("1,234,567"), Some(1_234_567.0));
        assert_eq!(read("12,345"), Some(12_345.0));
    }

    /// Text that is not a number is no number: a field holding it says so rather than reading a
    /// prefix of it.
    #[test]
    fn text_that_is_not_a_number_reads_as_nothing() {
        assert_eq!(read(""), None);
        assert_eq!(read("   "), None);
        assert_eq!(read("abc"), None);
        assert_eq!(read("1,2,3"), None);
        assert_eq!(read("-5"), None);
    }
}
