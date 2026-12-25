use chrono::{Datelike, NaiveDateTime, Timelike};
use std::fmt::Write;

pub(super) fn format(spec: &str, mut time: NaiveDateTime) -> Option<String> {
    let mut mask = spec.strip_prefix(':').unwrap_or("YMDhms");
    let offset = if spec.starts_with(['+', '-']) {
        Some(parse_offset(spec)?)
    } else {
        mask.rfind(['+', '-']).and_then(|index| parse_offset(&mask[index..]).map(|offset| {
            mask = &mask[..index];
            offset
        }))
    };
    if let Some((value, unit)) = offset {
        time = match unit {
            's' => time.checked_add_signed(chrono::TimeDelta::try_seconds(value)?),
            'm' => time.checked_add_signed(chrono::TimeDelta::try_minutes(value)?),
            'h' => time.checked_add_signed(chrono::TimeDelta::try_hours(value)?),
            'D' => time.checked_add_signed(chrono::TimeDelta::try_days(value)?),
            'M' | 'Y' => {
                let count = u32::try_from(value.unsigned_abs()).ok()?;
                let months = chrono::Months::new(if unit == 'Y' { count.checked_mul(12)? } else { count });
                if value < 0 { time.checked_sub_months(months) } else { time.checked_add_months(months) }
            }
            _ => return None,
        }?;
    }
    let mut letters = mask.chars().peekable();
    let mut value = String::new();
    while let Some(letter) = letters.next() {
        match letter {
            'Y' => write!(value, "{:04}", time.year()),
            'y' => write!(value, "{:02}", time.year().rem_euclid(100)),
            'M' => write!(value, "{:02}", time.month()),
            'D' => write!(value, "{:02}", time.day()),
            'h' => write!(value, "{:02}", time.hour()),
            'H' => write!(value, "{:02}", time.hour12().1),
            'm' => write!(value, "{:02}", time.minute()),
            's' => write!(value, "{:02}", time.second()),
            'i' => {
                value.push(if time.hour12().0 { 'p' } else { 'a' });
                if letters.next_if_eq(&'1').is_none() { value.push('m'); }
                Ok(())
            }
            _ => { value.push(letter); Ok(()) }
        }.ok()?;
    }
    Some(value)
}

fn parse_offset(text: &str) -> Option<(i64, char)> {
    let unit = text.chars().last()?;
    if !matches!(unit, 's' | 'm' | 'h' | 'D' | 'M' | 'Y') { return None; }
    let amount = text[..text.len() - 1].parse().ok()?;
    Some((amount, unit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_date_offsets_preserve_month_boundaries_and_mask_punctuation() {
        let date = chrono::NaiveDate::from_ymd_opt(2024, 1, 31).unwrap().and_hms_opt(23, 45, 59).unwrap();
        assert_eq!(format("", date).as_deref(), Some("20240131234559"));
        assert_eq!(format(":Y-M-D.H-m-s.i1+1M", date).as_deref(), Some("2024-02-29.11-45-59.p"));
        assert_eq!(format("+30m", date).as_deref(), Some("20240201001559"));
        assert_eq!(format("-1Y", date).as_deref(), Some("20230131234559"));
        assert_eq!(format("+99999999999999999Y", date), None);
    }
}
