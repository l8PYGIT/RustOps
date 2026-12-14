use chrono::{DateTime, Datelike, Duration, TimeZone, Timelike, Utc};

/// Standard 5-field UTC cron expression (`minute hour day-of-month month day-of-week`)
/// plus common shorthands (`@hourly`, `@daily`, `@weekly`, `@monthly`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronExpr {
    raw: String,
    minutes: Vec<u32>,
    hours: Vec<u32>,
    doms: Vec<u32>,
    dom_wildcard: bool,
    months: Vec<u32>,
    dows: Vec<u32>,
    dow_wildcard: bool,
}

impl CronExpr {
    pub fn parse(input: &str) -> Result<Self, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err("cron schedule must not be empty".to_owned());
        }
        let expanded = match trimmed.to_ascii_lowercase().as_str() {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            _ => trimmed,
        };
        let fields: Vec<&str> = expanded.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(format!(
                "cron schedule must have 5 space-separated fields (min hour dom month dow) or @hourly/@daily/@weekly/@monthly, got {} field(s)",
                fields.len()
            ));
        }

        let minutes = parse_field(fields[0], 0, 59, false, "minute")?;
        let hours = parse_field(fields[1], 0, 23, false, "hour")?;
        let dom_wildcard = fields[2] == "*";
        let doms = parse_field(fields[2], 1, 31, false, "day-of-month")?;
        let months = parse_field(fields[3], 1, 12, false, "month")?;
        let dow_wildcard = fields[4] == "*";
        let dows = parse_field(fields[4], 0, 7, true, "day-of-week")?;

        Ok(Self {
            raw: trimmed.to_owned(),
            minutes,
            hours,
            doms,
            dom_wildcard,
            months,
            dows,
            dow_wildcard,
        })
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// Computes the next matching UTC timestamp strictly after `after` (rounded to the next minute).
    pub fn next_after(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let base = Utc
            .with_ymd_and_hms(
                after.year(),
                after.month(),
                after.day(),
                after.hour(),
                after.minute(),
                0,
            )
            .single()?;
        let mut cursor = base + Duration::minutes(1);
        let max_year = after.year() + 5;

        while cursor.year() <= max_year {
            if !self.months.contains(&cursor.month()) {
                cursor = next_month_start(cursor)?;
                continue;
            }
            if !self.matches_day(cursor) {
                cursor = next_day_start(cursor)?;
                continue;
            }
            if !self.hours.contains(&cursor.hour()) {
                cursor = next_hour_start(cursor)?;
                continue;
            }
            if !self.minutes.contains(&cursor.minute()) {
                cursor += Duration::minutes(1);
                continue;
            }
            return Some(cursor);
        }
        None
    }

    /// Returns up to `count` upcoming UTC run timestamps strictly after `after`.
    pub fn preview_next(&self, after: DateTime<Utc>, count: usize) -> Vec<DateTime<Utc>> {
        let mut out = Vec::with_capacity(count);
        let mut cursor = after;
        for _ in 0..count {
            match self.next_after(cursor) {
                Some(next) => {
                    out.push(next);
                    cursor = next;
                }
                None => break,
            }
        }
        out
    }

    fn matches_day(&self, dt: DateTime<Utc>) -> bool {
        let dom_match = self.doms.contains(&dt.day());
        let dow = dt.weekday().num_days_from_sunday(); // Sunday = 0 .. Saturday = 6
        let dow_match = self.dows.contains(&dow);
        if self.dom_wildcard && self.dow_wildcard {
            true
        } else if self.dom_wildcard {
            dow_match
        } else if self.dow_wildcard {
            dom_match
        } else {
            // Standard POSIX cron semantics: when both DOM and DOW are restricted, either matches.
            dom_match || dow_match
        }
    }
}

fn next_month_start(dt: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let (year, month) = if dt.month() == 12 {
        (dt.year() + 1, 1)
    } else {
        (dt.year(), dt.month() + 1)
    };
    Utc.with_ymd_and_hms(year, month, 1, 0, 0, 0).single()
}

fn next_day_start(dt: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let start = Utc
        .with_ymd_and_hms(dt.year(), dt.month(), dt.day(), 0, 0, 0)
        .single()?;
    Some(start + Duration::days(1))
}

fn next_hour_start(dt: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let start = Utc
        .with_ymd_and_hms(dt.year(), dt.month(), dt.day(), dt.hour(), 0, 0)
        .single()?;
    Some(start + Duration::hours(1))
}

fn parse_field(
    raw: &str,
    min: u32,
    max: u32,
    is_dow: bool,
    label: &str,
) -> Result<Vec<u32>, String> {
    if raw.is_empty() {
        return Err(format!("empty {label} field"));
    }
    let mut values = Vec::new();
    for part in raw.split(',') {
        if part.is_empty() {
            return Err(format!("empty list item in {label} field '{raw}'"));
        }
        let (range_part, step) = match part.split_once('/') {
            Some((lhs, rhs)) => {
                let s: u32 = rhs
                    .parse()
                    .map_err(|_| format!("invalid step '{rhs}' in {label} field '{raw}'"))?;
                if s == 0 {
                    return Err(format!("step must be >= 1 in {label} field '{raw}'"));
                }
                (lhs, s)
            }
            None => (part, 1),
        };

        let (start, end) = if range_part == "*" {
            (min, if is_dow { 6 } else { max })
        } else if let Some((a_str, b_str)) = range_part.split_once('-') {
            let a = parse_num(a_str, min, max, label, raw)?;
            let b = parse_num(b_str, min, max, label, raw)?;
            if a > b {
                return Err(format!(
                    "range start {a} exceeds end {b} in {label} field '{raw}'"
                ));
            }
            (a, b)
        } else {
            let single = parse_num(range_part, min, max, label, raw)?;
            if part.contains('/') {
                (single, if is_dow { 6 } else { max })
            } else {
                (single, single)
            }
        };

        let mut v = start;
        while v <= end {
            let normalized = if is_dow && v == 7 { 0 } else { v };
            values.push(normalized);
            match v.checked_add(step) {
                Some(next) => v = next,
                None => break,
            }
        }
    }
    values.sort_unstable();
    values.dedup();
    if values.is_empty() {
        return Err(format!("{label} field '{raw}' matched no values"));
    }
    Ok(values)
}

fn parse_num(token: &str, min: u32, max: u32, label: &str, raw: &str) -> Result<u32, String> {
    let n: u32 = token
        .parse()
        .map_err(|_| format!("invalid integer '{token}' in {label} field '{raw}'"))?;
    if n < min || n > max {
        return Err(format!(
            "value {n} out of range {min}..={max} in {label} field '{raw}'"
        ));
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_expressions_and_shorthands() {
        let every_5 = CronExpr::parse("*/5 * * * *").unwrap();
        let base = Utc.with_ymd_and_hms(2026, 12, 14, 10, 2, 30).unwrap();
        assert_eq!(
            every_5.next_after(base),
            Some(Utc.with_ymd_and_hms(2026, 12, 14, 10, 5, 0).unwrap())
        );

        let nightly = CronExpr::parse("0 3 * * *").unwrap();
        let at_3 = Utc.with_ymd_and_hms(2026, 12, 14, 3, 0, 0).unwrap();
        assert_eq!(
            nightly.next_after(at_3),
            Some(Utc.with_ymd_and_hms(2026, 12, 15, 3, 0, 0).unwrap())
        );

        let daily = CronExpr::parse("@daily").unwrap();
        let preview = daily.preview_next(at_3, 3);
        assert_eq!(preview.len(), 3);
        assert_eq!(
            preview[0],
            Utc.with_ymd_and_hms(2026, 12, 15, 0, 0, 0).unwrap()
        );
        assert_eq!(
            preview[2],
            Utc.with_ymd_and_hms(2026, 12, 17, 0, 0, 0).unwrap()
        );

        // Sunday = 7 normalizes to 0
        let sun = CronExpr::parse("30 2 * * 7").unwrap();
        let mon = Utc.with_ymd_and_hms(2026, 12, 14, 0, 0, 0).unwrap(); // Monday
        assert_eq!(
            sun.next_after(mon),
            Some(Utc.with_ymd_and_hms(2026, 12, 20, 2, 30, 0).unwrap())
        );
    }

    #[test]
    fn rejects_invalid_cron_expressions() {
        assert!(CronExpr::parse("").is_err());
        assert!(CronExpr::parse("* * *").is_err());
        assert!(CronExpr::parse("*/0 * * * *").is_err());
        assert!(CronExpr::parse("60 * * * *").is_err());
        assert!(CronExpr::parse("0 24 * * *").is_err());
        assert!(CronExpr::parse("0 0 32 * *").is_err());
        assert!(CronExpr::parse("0 0 * 13 *").is_err());
        assert!(CronExpr::parse("10-5 * * * *").is_err());
    }
}
