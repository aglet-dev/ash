//! `ash stats`

use std::collections::BTreeMap;

use ash::config::variable;
use ash::model::Error;
use ash::stats::{self, Sum, date, today};
use serde::Serialize;

use super::{Context, Response};

/// Bytes that a token has on average. It depends on the text and the model, so
/// this only tells the order of magnitude.
const BYTES_PER_TOKEN: u64 = 4;

/// The `data` object of `ash stats --json`.
#[derive(Serialize)]
struct StatsData {
    /// The first day that was counted.
    since: Option<String>,
    total: SumData,
    today: SumData,
    last_7_days: SumData,
    last_30_days: SumData,
    commands: BTreeMap<String, SumData>,
    /// Whether this call and those after it are counted.
    is_on: bool,
    file: String,
}

#[derive(Serialize)]
struct SumData {
    calls: u64,
    printed_bytes: u64,
    shown_bytes: u64,
}

impl From<Sum> for SumData {
    fn from(sum: Sum) -> Self {
        Self {
            calls: sum.calls,
            printed_bytes: sum.printed,
            shown_bytes: sum.shown,
        }
    }
}

pub fn stats(context: &Context) -> Result<Response, Error> {
    let file = stats::file(variable);
    let file = file.ok_or_else(|| Error::io("nothing is counted, because HOME is not set"))?;
    let failed = |error| Error::io(format!("cannot read {}: {error}", file.display()));
    let sums = stats::read(&file).map_err(failed)?;
    let since = |days: u64| {
        let mut total = Sum::default();
        let first = (today() + 1).saturating_sub(days);
        let chosen = sums.iter().filter(|((day, _), _)| *day >= first);
        chosen.for_each(|(_, sum)| total.add(*sum));
        total
    };
    let mut commands: BTreeMap<String, Sum> = BTreeMap::new();
    for ((_, command), sum) in &sums {
        commands.entry(command.clone()).or_default().add(*sum);
    }
    let first = sums.keys().next().map(|(day, _)| date(*day));
    let total = since(u64::MAX);
    let (day, week, month) = (since(1), since(7), since(30));
    let is_on = stats::is_on(variable);

    let mut text = match &first {
        None => "[ash] nothing was counted so far\n".to_owned(),
        Some(first) => format!("[ash] since {first}: {}\n", line(total)),
    };
    if total.calls > 0 {
        if let Some(saved) = total.printed.checked_sub(total.shown) {
            let tokens = grouped(saved / BYTES_PER_TOKEN);
            text += &format!("      about {tokens} tokens less, at 4 bytes each\n");
        }
        for (name, sum) in [("today", day), ("7 days", week), ("30 days", month)] {
            text += &format!("{:<9}{}\n", format!("{name}:"), line(sum));
        }
        text += "by command\n";
        for (command, sum) in &commands {
            text += &format!("  {:<7}{}\n", format!("{command}:"), line(*sum));
        }
    }
    let state = match is_on {
        true => "ASH_STATS=off stops it",
        false => "ASH_STATS is off, so nothing is added",
    };
    text += &format!(
        "[ash] only these numbers are kept, on this machine: {}; {state}\n",
        file.display()
    );
    let data = StatsData {
        since: first,
        total: total.into(),
        today: day.into(),
        last_7_days: week.into(),
        last_30_days: month.into(),
        commands: commands
            .into_iter()
            .map(|(command, sum)| (command, sum.into()))
            .collect(),
        is_on,
        file: file.display().to_string(),
    };
    Ok(context.respond("stats", data, text))
}

/// `12 calls, 230.1 KB printed, 14.0 KB shown (94% less)`
fn line(sum: Sum) -> String {
    let calls = ash::fold::plural(sum.calls as usize, "call");
    let (printed, shown) = (size(sum.printed), size(sum.shown));
    let change = match (sum.printed, sum.shown) {
        (0, _) => String::new(),
        (printed, shown) if shown <= printed => {
            let left = (shown as f64 * 100.0 / printed as f64).ceil();
            format!(" ({}% less)", 100 - left as u64)
        }
        _ => " (more)".to_owned(),
    };
    format!("{calls}, {printed} printed, {shown} shown{change}")
}

fn size(bytes: u64) -> String {
    match bytes as f64 / 1000.0 {
        kilobytes if kilobytes < 1000.0 => format!("{kilobytes:.1} KB"),
        kilobytes => format!("{:.1} MB", kilobytes / 1000.0),
    }
}

/// `1,234,567`
fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}
